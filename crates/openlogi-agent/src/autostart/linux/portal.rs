//! Autostart from inside a Flatpak, through the XDG Background portal.
//!
//! The systemd arm cannot work in the sandbox: there is no `systemctl` to
//! enable a unit with, and the unit it writes lands in the sandbox's
//! `$XDG_DATA_HOME` (`~/.var/app/<id>/data`), which the host's systemd never
//! reads. The portal is the sandbox's own route instead. `RequestBackground`
//! with `autostart` set has the host write `~/.config/autostart/<id>.desktop`,
//! which launches `commandline` inside this app's sandbox at login; with
//! `autostart` cleared, it removes that file again. It is login launch only,
//! with no crash respawn — the same as on Windows.
//!
//! Enablement goes through the claim the systemd arm keeps, so a disabled
//! setting reaches the portal only to withdraw an autostart this app asked
//! for. That keeps more than tidiness: a desktop may ask the user whether the
//! app may run in the background the first time it requests anything, and a
//! user who never turned the setting on must not be asked.
//!
//! Only the request is awaited, not the user's answer. Reconcile runs at agent
//! startup and inside the `reload_config` RPC, and neither may wait on a
//! person. The answer arrives on a helper thread, and only the answer settles
//! the request: a withdrawn claim is dropped once the portal confirms the
//! removal, so a removal that is refused or never answered is asked for again.
//! A refusal is the portal's to remember, so asking again later does not ask
//! the user again.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread;

use tracing::{debug, info, warn};
use zbus::blocking::Connection;
use zbus::proxy;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};

use super::Withdrawal;

/// Shown by desktops that ask the user before granting the request.
const REASON: &str =
    "Start the OpenLogi agent at login so your device settings apply without opening the app.";

#[proxy(
    interface = "org.freedesktop.portal.Background",
    default_service = "org.freedesktop.portal.Desktop",
    default_path = "/org/freedesktop/portal/desktop",
    gen_blocking = true
)]
trait Background {
    fn request_background(
        &self,
        parent_window: &str,
        options: HashMap<&str, Value<'_>>,
    ) -> zbus::Result<OwnedObjectPath>;
}

#[proxy(
    interface = "org.freedesktop.portal.Request",
    default_service = "org.freedesktop.portal.Desktop",
    gen_blocking = true
)]
trait Request {
    #[zbus(signal)]
    fn response(&self, response: u32, results: HashMap<String, OwnedValue>) -> zbus::Result<()>;
}

/// This process's portal requests. Held across a whole reconcile — claim,
/// request, and marker — and by the response thread while it settles one, so
/// an answer cannot land between a reconcile's claim and its request.
static REQUESTS: Mutex<Requests> = Mutex::new(Requests::new());

fn requests() -> MutexGuard<'static, Requests> {
    REQUESTS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Reconcile the portal autostart with `enabled`.
pub(super) fn reconcile(enabled: bool) {
    let Ok(marker) = super::enablement_marker_path() else {
        return;
    };
    let exe = if enabled {
        match std::env::current_exe() {
            Ok(exe) => Some(exe),
            Err(error) => {
                warn!(%error, "cannot resolve the agent executable; leaving autostart unchanged");
                return;
            }
        }
    } else {
        None
    };
    reconcile_with(&mut requests(), &marker, exe.as_deref(), |autostart, id| {
        request(autostart, id, &marker)
    });
}

/// [`reconcile`] over an injectable claim marker and request sender, so the
/// ownership rules can be tested without a session bus.
///
/// `send` asks the portal for `autostart` as request `id` and reports whether
/// the portal accepted it; the answer is for [`settle`].
fn reconcile_with(
    requests: &mut Requests,
    marker: &Path,
    autostart: Option<&Path>,
    send: impl FnOnce(Option<&Path>, RequestId) -> bool,
) {
    let wanted = autostart.is_some();
    if wanted {
        super::claim_enablement_at(marker, || {
            requests.ask(wanted, |id| send(autostart, id)) != Asked::Failed
        });
    } else {
        super::withdraw_enablement_at(marker, || {
            match requests.ask(wanted, |id| send(autostart, id)) {
                Asked::Sent | Asked::InFlight => Withdrawal::Pending,
                Asked::Confirmed => Withdrawal::Done,
                Asked::Failed => Withdrawal::Failed,
            }
        });
    }
}

/// Apply the portal's `answer` to request `id`, and drop the withdrawn claim
/// at `marker` once the removal it asked for is confirmed.
fn settle(requests: &mut Requests, id: RequestId, answer: Answer, marker: &Path) {
    if requests.answer(id, answer) {
        super::clear_marker_at(marker);
    }
}

/// A request's identity within this process. It also names the request's
/// `handle_token`, which the portal needs unique per connection.
type RequestId = u64;

/// What [`Requests::ask`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Asked {
    /// A new request went out.
    Sent,
    /// A request for the same state is still waiting for its answer.
    InFlight,
    /// The portal already confirmed the same state to this process.
    Confirmed,
    /// The request could not be sent.
    Failed,
}

/// How the portal answered a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Answer {
    /// Completed, with a result that does not contradict the request.
    Granted,
    /// Declined, failed, contradicted, or never answered.
    Refused,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Nothing asked yet, or the last request was refused: the next reconcile
    /// asks again.
    Idle,
    /// Request `id` asked for `wanted` and has not been answered.
    Pending { id: RequestId, wanted: bool },
    /// The portal confirmed `enabled`.
    Confirmed { enabled: bool },
}

/// The portal requests of this process: the one owner of what was last asked
/// and what the portal has confirmed, and the only place either changes.
#[derive(Debug)]
struct Requests {
    next: RequestId,
    state: State,
}

impl Requests {
    const fn new() -> Self {
        Self {
            next: 0,
            state: State::Idle,
        }
    }

    /// Ask for `wanted` through `send`, which gets the new request's id —
    /// unless that state is already pending or confirmed.
    ///
    /// Every settings save reloads the config and reconciles again. A pending
    /// request may still have a dialog in front of the user, and repeating it
    /// would stack a second one behind it. A new process asks again, which is
    /// what restores an autostart file the user deleted by hand.
    ///
    /// A request that cannot be sent changes nothing: one still pending keeps
    /// its claim on the answer.
    fn ask(&mut self, wanted: bool, send: impl FnOnce(RequestId) -> bool) -> Asked {
        match self.state {
            State::Pending {
                wanted: pending, ..
            } if pending == wanted => return Asked::InFlight,
            State::Confirmed { enabled } if enabled == wanted => return Asked::Confirmed,
            _ => {}
        }
        let id = self.next;
        self.next += 1;
        if !send(id) {
            return Asked::Failed;
        }
        self.state = State::Pending { id, wanted };
        Asked::Sent
    }

    /// Settle request `id` with `answer`, reporting whether a withdrawn claim
    /// may now be dropped: only when `id` is the latest request, it asked to
    /// stop, and the portal confirmed it.
    ///
    /// The answer to any earlier request is stale. A later request has
    /// replaced it, and the stale answer must neither settle that one nor
    /// drop the claim it relies on.
    #[must_use]
    fn answer(&mut self, id: RequestId, answer: Answer) -> bool {
        match self.state {
            State::Pending {
                id: pending,
                wanted,
            } if pending == id => match answer {
                Answer::Granted => {
                    self.state = State::Confirmed { enabled: wanted };
                    !wanted
                }
                Answer::Refused => {
                    self.state = State::Idle;
                    false
                }
            },
            _ => {
                debug!(
                    id,
                    "ignoring the answer to a superseded Background portal request"
                );
                false
            }
        }
    }
}

/// Ask the portal to launch `autostart` at login, or with `None` to stop, as
/// request `id`.
///
/// `true` once the portal has accepted the request; its answer is settled from
/// a helper thread when the portal sends it.
fn request(autostart: Option<&Path>, id: RequestId, marker: &Path) -> bool {
    match send(autostart, id, marker.to_path_buf()) {
        Ok(()) => true,
        Err(error) => {
            warn!(%error, autostart = autostart.is_some(), "Background portal request failed");
            false
        }
    }
}

fn send(autostart: Option<&Path>, id: RequestId, marker: PathBuf) -> zbus::Result<()> {
    let connection = Connection::session()?;
    let token = handle_token(id);
    let handle = request_path(&connection, &token)?;
    // Subscribe before asking, or a portal that answers at once (no dialog)
    // could send the response before anything is listening for it.
    let mut responses = RequestProxyBlocking::builder(&connection)
        .path(handle)?
        .build()?
        .receive_response()?;

    let mut options = HashMap::from([
        ("handle_token", Value::from(token.as_str())),
        ("reason", Value::from(REASON)),
        ("autostart", Value::from(autostart.is_some())),
    ]);
    if let Some(exe) = autostart {
        options.insert(
            "commandline",
            Value::from(vec![exe.to_string_lossy().into_owned()]),
        );
    }
    BackgroundProxyBlocking::new(&connection)?.request_background("", options)?;
    debug!(
        id,
        autostart = autostart.is_some(),
        "Background portal request sent"
    );

    // The portal cancels a request whose sender leaves the bus, so the
    // connection stays open, held by the iterator, until the answer arrives.
    let wanted = autostart.is_some();
    let spawned = thread::Builder::new()
        .name("openlogi-autostart-portal".into())
        .spawn(move || {
            let answer = match responses.next() {
                None => {
                    warn!(
                        requested = wanted,
                        "Background portal response stream ended without an answer"
                    );
                    Answer::Refused
                }
                Some(signal) => match signal.args() {
                    Ok(args) => answer_of(wanted, *args.response(), args.results()),
                    Err(error) => {
                        warn!(%error, "unreadable Background portal response");
                        Answer::Refused
                    }
                },
            };
            settle(&mut requests(), id, answer, &marker);
        });
    if let Err(error) = spawned {
        // The request is out already, and nothing will settle it: it stays
        // pending for the rest of this process. A withdrawn claim is kept,
        // and the next process asks again.
        warn!(%error, "could not wait for the Background portal response");
    }
    Ok(())
}

/// A token unique within this connection, as the portal's `handle_token`
/// requires: object-path-element characters only.
fn handle_token(id: RequestId) -> String {
    format!("openlogi_autostart_{id}")
}

/// The object path the portal will give the request with `token`, known in
/// advance so the response can be subscribed to before the call is made.
fn request_path(connection: &Connection, token: &str) -> zbus::Result<ObjectPath<'static>> {
    let unique = connection
        .unique_name()
        .ok_or_else(|| zbus::Error::Failure("session bus connection has no unique name".into()))?;
    let sender = sender_path_element(unique.as_str());
    Ok(ObjectPath::try_from(format!(
        "/org/freedesktop/portal/desktop/request/{sender}/{token}"
    ))?)
}

/// A unique bus name as the portal spells it in a request path: `:1.42`
/// becomes `1_42`.
fn sender_path_element(unique: &str) -> String {
    unique.trim_start_matches(':').replace('.', "_")
}

/// Log the portal's response to a request for `wanted`, and classify it.
///
/// Granted only for a completed request whose `autostart` result does not
/// contradict what was asked. A portal that leaves the result out is taken at
/// its word.
fn answer_of(wanted: bool, response: u32, results: &HashMap<String, OwnedValue>) -> Answer {
    let flag = |key: &str| {
        results
            .get(key)
            .and_then(|value| bool::try_from(value).ok())
    };
    let autostart = flag("autostart");
    match response {
        0 => info!(
            requested = wanted,
            autostart = ?autostart,
            background = ?flag("background"),
            "Background portal answered",
        ),
        1 => warn!(
            requested = wanted,
            "the user declined the Background portal request"
        ),
        _ => warn!(
            requested = wanted,
            response, "the Background portal request did not complete"
        ),
    }
    if response == 0 && autostart != Some(!wanted) {
        Answer::Granted
    } else {
        Answer::Refused
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};

    use super::super::tests::TempDir;
    use super::{
        Answer, OwnedValue, RequestId, Requests, answer_of, reconcile_with, sender_path_element,
        settle,
    };

    #[test]
    fn sender_path_element_matches_the_portal_spelling() {
        assert_eq!(sender_path_element(":1.42"), "1_42");
        assert_eq!(sender_path_element(":1.1024"), "1_1024");
    }

    /// Requests the fake portal accepted, as `(autostart, id)`.
    type Sent = RefCell<Vec<(Option<PathBuf>, RequestId)>>;

    fn reconcile(requests: &mut Requests, marker: &Path, enabled: bool, sent: &Sent) {
        let exe = Path::new("/app/bin/openlogi-agent");
        reconcile_with(requests, marker, enabled.then_some(exe), |autostart, id| {
            sent.borrow_mut()
                .push((autostart.map(Path::to_path_buf), id));
            true
        });
    }

    fn last_id(sent: &Sent) -> RequestId {
        sent.borrow().last().expect("a request was sent").1
    }

    /// A user who never turned the setting on must never meet the portal: a
    /// desktop may ask them about background permission the first time this
    /// app requests anything.
    #[test]
    fn disabling_without_a_claim_sends_nothing() {
        let dir = TempDir::new("portal-unclaimed");
        let marker = dir.path("autostart.enabled");
        let sent = Sent::default();

        reconcile(&mut Requests::new(), &marker, false, &sent);

        assert!(sent.borrow().is_empty(), "no claim, so nothing to withdraw");
        assert!(!marker.exists());
    }

    #[test]
    fn enabling_claims_and_asks_for_the_agent_at_login() {
        let dir = TempDir::new("portal-enable");
        let marker = dir.path("autostart.enabled");
        let sent = Sent::default();

        reconcile(&mut Requests::new(), &marker, true, &sent);

        assert!(marker.exists(), "the enablement is claimed before asking");
        let sent = sent.borrow();
        assert_eq!(sent.len(), 1);
        assert_eq!(
            sent[0].0.as_deref(),
            Some(Path::new("/app/bin/openlogi-agent")),
            "the request launches the agent"
        );
    }

    /// The claim must outlive the request to remove autostart: until the
    /// portal confirms, autostart may still be on, and only the claim lets a
    /// later reconcile withdraw it.
    #[test]
    fn a_withdrawn_claim_is_dropped_only_once_the_portal_confirms() {
        let dir = TempDir::new("portal-confirm");
        let marker = dir.path("autostart.enabled");
        let mut requests = Requests::new();
        let sent = Sent::default();
        reconcile(&mut requests, &marker, true, &sent);
        settle(&mut requests, last_id(&sent), Answer::Granted, &marker);

        reconcile(&mut requests, &marker, false, &sent);
        assert_eq!(sent.borrow().last().expect("removal sent").0, None);
        assert!(marker.exists(), "an unanswered removal keeps the claim");

        settle(&mut requests, last_id(&sent), Answer::Granted, &marker);
        assert!(!marker.exists(), "a confirmed removal drops the claim");
    }

    /// A removal the portal refuses, or never answers, leaves autostart on;
    /// the claim stays and the next reconcile asks again.
    #[test]
    fn a_refused_removal_is_asked_for_again() {
        let dir = TempDir::new("portal-refused");
        let marker = dir.path("autostart.enabled");
        std::fs::write(&marker, b"").expect("claim from an earlier run");
        let mut requests = Requests::new();
        let sent = Sent::default();

        reconcile(&mut requests, &marker, false, &sent);
        settle(&mut requests, last_id(&sent), Answer::Refused, &marker);
        assert!(marker.exists(), "a refused removal keeps the claim");

        reconcile(&mut requests, &marker, false, &sent);
        assert_eq!(sent.borrow().len(), 2, "the removal is asked for again");
    }

    /// Repeated settings saves must not stack dialogs: while a request for
    /// the same state is pending, nothing more is sent.
    #[test]
    fn a_pending_request_is_not_repeated() {
        let dir = TempDir::new("portal-pending");
        let marker = dir.path("autostart.enabled");
        let mut requests = Requests::new();
        let sent = Sent::default();

        reconcile(&mut requests, &marker, true, &sent);
        reconcile(&mut requests, &marker, true, &sent);
        assert_eq!(sent.borrow().len(), 1);

        settle(&mut requests, last_id(&sent), Answer::Granted, &marker);
        reconcile(&mut requests, &marker, true, &sent);
        assert_eq!(
            sent.borrow().len(),
            1,
            "a confirmed state is not asked again"
        );
    }

    /// Off, then on again before the removal is answered: the removal's
    /// answer is stale and must not drop the claim the new enablement holds.
    #[test]
    fn a_stale_removal_answer_keeps_the_newer_claim() {
        let dir = TempDir::new("portal-stale");
        let marker = dir.path("autostart.enabled");
        std::fs::write(&marker, b"").expect("claim from an earlier run");
        let mut requests = Requests::new();
        let sent = Sent::default();

        reconcile(&mut requests, &marker, false, &sent);
        let removal = last_id(&sent);
        reconcile(&mut requests, &marker, true, &sent);
        let enable = last_id(&sent);

        settle(&mut requests, removal, Answer::Granted, &marker);
        assert!(marker.exists(), "a stale answer keeps the newer claim");

        settle(&mut requests, enable, Answer::Granted, &marker);
        reconcile(&mut requests, &marker, true, &sent);
        assert_eq!(sent.borrow().len(), 2, "the newer request still settled");
    }

    #[test]
    fn only_a_completed_uncontradicted_response_is_granted() {
        let results = |autostart: Option<bool>| {
            autostart
                .map(|value| ("autostart".to_owned(), OwnedValue::from(value)))
                .into_iter()
                .collect()
        };

        assert_eq!(answer_of(false, 0, &results(Some(false))), Answer::Granted);
        assert_eq!(answer_of(true, 0, &results(Some(true))), Answer::Granted);
        assert_eq!(answer_of(false, 0, &results(None)), Answer::Granted);
        assert_eq!(answer_of(false, 0, &results(Some(true))), Answer::Refused);
        assert_eq!(answer_of(true, 1, &results(Some(true))), Answer::Refused);
        assert_eq!(answer_of(false, 2, &results(None)), Answer::Refused);
    }
}
