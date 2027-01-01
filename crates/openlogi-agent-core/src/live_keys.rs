//! Live keypad keys: the values they show, which one is active, and reading
//! their sources.
//!
//! [`LiveKeys`] is the state, decided without I/O: which keys are due for a
//! read, what they show, and what a press or a paging key does. The agent's
//! watcher reads the due sources through a [`LiveReader`] ([`LiveSources::read`]
//! off the async threads) and hands each value back as it arrives; the
//! orchestrator draws them into the key faces.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use openlogi_core::binding::{Action, ButtonId};
use openlogi_core::config::{ConfigKey, KeySymbol, LiveKey, LiveSource};
use openlogi_core::device::BatteryInfo;
use tokio::sync::{Semaphore, mpsc};
use tokio::task::AbortHandle;
use tracing::debug;

/// How long a source command may run before its value is given up.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(5);
/// The most output a source command's value is read from.
const MAX_OUTPUT: usize = 4096;
/// The most characters of a command's value a key shows, from a plain line
/// or a JSON `label` alike.
const MAX_VALUE_CHARS: usize = 24;

/// What a live key shows.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct LiveValue {
    /// The text on the key.
    pub label: String,
    /// A bar under the text, in percent.
    pub progress: Option<u8>,
    /// What the value is of, drawn above the text.
    pub glyph: Option<LiveGlyph>,
}

/// The picture that says what a value is of.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum LiveGlyph {
    /// A battery filled to its charge.
    Battery(BatteryGauge),
    /// Any other icon.
    Symbol(KeySymbol),
}

/// A battery as a key draws it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct BatteryGauge {
    /// How full it is, in percent.
    pub charge: u8,
    /// Taking a charge: marked with a bolt.
    pub charging: bool,
    /// Needs the user's attention: filled in the warning colour.
    pub low: bool,
}

impl BatteryGauge {
    fn of(battery: &BatteryInfo) -> Self {
        Self {
            charge: battery.drawn_charge().unwrap_or_default().min(100),
            charging: battery.status.is_charging(),
            low: battery.needs_attention(),
        }
    }
}

impl LiveValue {
    fn text(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            progress: None,
            glyph: None,
        }
    }

    /// What a key shows when its source could not be read.
    #[must_use]
    pub fn unavailable() -> Self {
        Self::text("—")
    }

    fn percent(percent: u8) -> Self {
        Self {
            label: format!("{percent}%"),
            progress: Some(percent.min(100)),
            glyph: None,
        }
    }

    /// A battery's charge. One that reports no percentage, or that is not
    /// known, still shows as a battery.
    fn battery(battery: Option<&BatteryInfo>) -> Self {
        let value = battery
            .and_then(|battery| battery.percentage)
            .map_or_else(Self::unavailable, Self::percent);
        Self {
            glyph: Some(LiveGlyph::Battery(
                battery.map(BatteryGauge::of).unwrap_or_default(),
            )),
            ..value
        }
    }

    /// The output volume, where 0 is also a muted output.
    fn volume(percent: Option<u8>) -> Self {
        let symbol = match percent {
            None | Some(0) => "volume-x",
            Some(1..=33) => "volume",
            Some(34..=66) => "volume-1",
            Some(_) => "volume-2",
        };
        Self {
            glyph: Some(LiveGlyph::Symbol(KeySymbol::Lucide(symbol.into()))),
            ..percent.map_or_else(Self::unavailable, Self::percent)
        }
    }
}

/// A key: its device's config key and its page-qualified grid key.
pub type LiveKeyId = (ConfigKey, ButtonId);

/// Which read of a key a value answers. Issued by [`LiveKeys::due`]; a value
/// is taken in only while its ticket is the key's read in flight, so a read
/// of a source the key no longer shows can never overwrite the new one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LiveReadTicket(u64);

/// One source to read now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveRead {
    /// The key it is for.
    pub id: LiveKeyId,
    /// Which read this is: hand it back with the value.
    pub ticket: LiveReadTicket,
    /// What to read.
    pub source: LiveSource,
    /// The battery a [`LiveSource::Battery`] names, as the agent knows it.
    pub battery: Option<BatteryInfo>,
}

impl LiveRead {
    /// Whether reading the source is instant: no command runs, so it never
    /// waits behind one.
    #[must_use]
    pub fn is_instant(&self) -> bool {
        matches!(self.source, LiveSource::Clock | LiveSource::Battery(_))
    }
}

/// A finished read: the value `ticket`'s read of `id` produced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveReadDone {
    /// The key it is for.
    pub id: LiveKeyId,
    /// The read it answers.
    pub ticket: LiveReadTicket,
    /// What the source read.
    pub value: LiveValue,
}

/// The active key and until when.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Active {
    id: LiveKeyId,
    until: Instant,
}

/// What the paging keys do for a device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Paging {
    /// No live key of the device is active: turn the page.
    TurnPage,
    /// Run this action of the active key instead (`None`: it has none).
    Adjust(Option<Action>),
}

/// One configured key's source and where its reads stand.
#[derive(Debug)]
struct Tracked {
    /// The source the reads belong to. A different configured source starts
    /// the key over.
    source: LiveSource,
    read: ReadState,
}

impl Tracked {
    fn new(source: LiveSource) -> Self {
        Self {
            source,
            read: ReadState::Due { value: None },
        }
    }
}

/// Where one key's reads stand, each phase carrying only what it may. The
/// methods are the only writers: a key has at most one read in flight, so
/// its values arrive in the order they were read, and a value is taken only
/// from that read.
#[derive(Debug)]
enum ReadState {
    /// Due at once: never read, or a paging step changed the value. Shows
    /// `value`, the last one read, meanwhile.
    Due { value: Option<LiveValue> },
    /// A read in flight, still showing `value`.
    Reading {
        ticket: LiveReadTicket,
        value: Option<LiveValue>,
        next: NextRead,
    },
    /// `value` was read by the read issued at `read_at`.
    Ready { value: LiveValue, read_at: Instant },
}

/// When a key is read again once its read in flight answers.
#[derive(Clone, Copy, Debug)]
enum NextRead {
    /// Its refresh interval after the read was issued, at this instant.
    After(Instant),
    /// At once: a paging step changed the value while it was being read.
    AtOnce,
}

impl ReadState {
    /// The value the key shows.
    fn value(&self) -> Option<&LiveValue> {
        match self {
            Self::Due { value } | Self::Reading { value, .. } => value.as_ref(),
            Self::Ready { value, .. } => Some(value),
        }
    }

    /// Whether the key is due for a read at `now`, read every `refresh`.
    fn is_due(&self, now: Instant, refresh: Duration) -> bool {
        match self {
            Self::Due { .. } => true,
            Self::Reading { .. } => false,
            Self::Ready { read_at, .. } => now.saturating_duration_since(*read_at) >= refresh,
        }
    }

    /// The read numbered `ticket` was issued at `now`.
    fn start(&mut self, ticket: LiveReadTicket, now: Instant) {
        let value = self.take_value();
        *self = Self::Reading {
            ticket,
            value,
            next: NextRead::After(now),
        };
    }

    /// The read numbered `ticket` answered `value`. `None` when it is not
    /// the read in flight; else whether the value shown changed.
    fn answer(&mut self, ticket: LiveReadTicket, value: LiveValue) -> Option<bool> {
        let Self::Reading {
            ticket: reading,
            value: shown,
            next,
        } = self
        else {
            return None;
        };
        if *reading != ticket {
            return None;
        }
        let changed = shown.as_ref() != Some(&value);
        *self = match *next {
            NextRead::After(read_at) => Self::Ready { value, read_at },
            NextRead::AtOnce => Self::Due { value: Some(value) },
        };
        Some(changed)
    }

    /// Read the key again as soon as it has no read in flight.
    fn read_again(&mut self) {
        match self {
            Self::Due { .. } => {}
            Self::Reading { next, .. } => *next = NextRead::AtOnce,
            Self::Ready { .. } => {
                *self = Self::Due {
                    value: self.take_value(),
                };
            }
        }
    }

    fn take_value(&mut self) -> Option<LiveValue> {
        match std::mem::replace(self, Self::Due { value: None }) {
            Self::Due { value } | Self::Reading { value, .. } => value,
            Self::Ready { value, .. } => Some(value),
        }
    }
}

/// The live keys' state.
#[derive(Debug, Default)]
pub struct LiveKeys {
    keys: HashMap<LiveKeyId, Tracked>,
    next_ticket: u64,
    active: Option<Active>,
}

impl LiveKeys {
    /// The sources due for a read at `now` among `keys`, each with the
    /// ticket its value must come back with. Forgets the keys no longer
    /// configured, and starts over a key whose source changed: its old value
    /// and any read of the old source in flight no longer count, and the new
    /// source is read at once.
    pub fn due<'a>(
        &mut self,
        keys: impl IntoIterator<Item = (LiveKeyId, &'a LiveKey)>,
        now: Instant,
    ) -> Vec<(LiveKeyId, LiveSource, LiveReadTicket)> {
        let keys: Vec<(LiveKeyId, &LiveKey)> = keys.into_iter().collect();
        self.keys
            .retain(|id, _| keys.iter().any(|(configured, _)| configured == id));
        let mut due = Vec::new();
        for (id, key) in keys {
            let tracked = self
                .keys
                .entry(id.clone())
                .or_insert_with(|| Tracked::new(key.source.clone()));
            if tracked.source != key.source {
                *tracked = Tracked::new(key.source.clone());
            }
            if !tracked.read.is_due(now, key.refresh()) {
                continue;
            }
            let ticket = LiveReadTicket(self.next_ticket);
            self.next_ticket += 1;
            tracked.read.start(ticket, now);
            due.push((id, key.source.clone(), ticket));
        }
        due
    }

    /// The reads whose values still count: each key's read in flight. Any
    /// other read was issued for a key since removed, or for a source the key
    /// no longer shows, and must not run ([`LiveReader::keep_only`]).
    #[must_use]
    pub fn reads_in_flight(&self) -> HashSet<LiveReadTicket> {
        self.keys
            .values()
            .filter_map(|tracked| match tracked.read {
                ReadState::Reading { ticket, .. } => Some(ticket),
                ReadState::Due { .. } | ReadState::Ready { .. } => None,
            })
            .collect()
    }

    /// Take in a finished read. A value whose ticket is not its key's read
    /// in flight — the key was removed, or its source changed since — is
    /// dropped. Answers whether anything shown changed.
    pub fn set_value(&mut self, done: LiveReadDone) -> bool {
        self.keys
            .get_mut(&done.id)
            .and_then(|tracked| tracked.read.answer(done.ticket, done.value))
            .unwrap_or(false)
    }

    /// End an active key whose time is up. Answers whether it ended.
    pub fn expire(&mut self, now: Instant) -> bool {
        self.active.take_if(|active| active.until <= now).is_some()
    }

    /// A press of the live key `id` at `now`: activate it, or end it when it
    /// is the active one. Answers the action to run (its `on_press`, on
    /// activation only). A key whose time is up is no longer active, so its
    /// press activates it again.
    pub fn press(&mut self, id: LiveKeyId, key: &LiveKey, now: Instant) -> Option<Action> {
        self.expire(now);
        if self.active.as_ref().is_some_and(|active| active.id == id) {
            self.active = None;
            return None;
        }
        self.active = Some(Active {
            id,
            until: now + key.timeout(),
        });
        key.effective_on_press()
    }

    /// A paging key of `device` at `now`: while one of its live keys is
    /// active, the key adjusts it (and the timeout restarts); otherwise —
    /// also once the active key's time is up — it turns the page.
    pub fn paging(
        &mut self,
        device: &ConfigKey,
        increment: bool,
        key_of: impl Fn(&ButtonId) -> Option<LiveKey>,
        now: Instant,
    ) -> Paging {
        self.expire(now);
        let Some(active) = self.active.as_mut().filter(|active| active.id.0 == *device) else {
            return Paging::TurnPage;
        };
        let Some(key) = key_of(&active.id.1) else {
            self.active = None;
            return Paging::TurnPage;
        };
        active.until = now + key.timeout();
        // A step changes the value: read it again as soon as the key has no
        // read in flight.
        if let Some(tracked) = self.keys.get_mut(&active.id) {
            tracked.read.read_again();
        }
        Paging::Adjust(if increment {
            key.effective_increment()
        } else {
            key.effective_decrement()
        })
    }

    /// What the key `id` shows, when read.
    #[must_use]
    pub fn value(&self, id: &LiveKeyId) -> Option<&LiveValue> {
        self.keys.get(id)?.read.value()
    }

    /// Whether `id` is the active key.
    #[must_use]
    pub fn is_active(&self, id: &LiveKeyId) -> bool {
        self.active.as_ref().is_some_and(|active| active.id == *id)
    }
}

/// How many source reads that run a command may run at once. Instant reads
/// ([`LiveRead::is_instant`]) never wait for one of these.
const MAX_COMMAND_READS: usize = 4;

/// Reads due sources off the async threads and hands back each value as soon
/// as it is read, without waiting for unrelated sources: a command at its
/// time limit delays no other key.
pub struct LiveReader<R> {
    read: Arc<R>,
    commands: Arc<Semaphore>,
    /// Every read started and not yet answered, to drop one whose value no
    /// longer counts ([`Self::keep_only`]).
    started: HashMap<LiveReadTicket, AbortHandle>,
    done_tx: mpsc::UnboundedSender<LiveReadDone>,
    done_rx: mpsc::UnboundedReceiver<LiveReadDone>,
}

impl<R> LiveReader<R>
where
    R: Fn(&LiveRead) -> LiveValue + Send + Sync + 'static,
{
    /// A reader that reads each source with `read` (blocking).
    pub fn new(read: R) -> Self {
        let (done_tx, done_rx) = mpsc::unbounded_channel();
        Self {
            read: Arc::new(read),
            commands: Arc::new(Semaphore::new(MAX_COMMAND_READS)),
            started: HashMap::new(),
            done_tx,
            done_rx,
        }
    }

    /// Start every read in `reads`. Each one's value arrives through
    /// [`Self::next`]; a read that panics answers as unavailable, so its key
    /// is never left waiting.
    pub fn start(&mut self, reads: Vec<LiveRead>) {
        for read in reads {
            let commands = (!read.is_instant()).then(|| Arc::clone(&self.commands));
            let reader = Arc::clone(&self.read);
            let done = self.done_tx.clone();
            let ticket = read.ticket;
            let task = tokio::spawn(async move {
                let permit = match commands {
                    Some(commands) => commands.acquire_owned().await.ok(),
                    None => None,
                };
                let id = read.id.clone();
                // The command holds its slot until it exits, even when its
                // read is dropped meanwhile: a dropped read frees no slot
                // early, so no more than the limit ever run.
                let value = tokio::task::spawn_blocking(move || {
                    let _permit = permit;
                    reader(&read)
                })
                .await
                .unwrap_or_else(|_| LiveValue::unavailable());
                // The receiver lives in the reader: a failed send means the
                // reader was dropped, and the watcher with it.
                if done.send(LiveReadDone { id, ticket, value }).is_err() {
                    debug!("live-key reader gone — read value dropped");
                }
            });
            self.started.insert(ticket, task.abort_handle());
        }
    }

    /// Drop every started read not in `current` ([`LiveKeys::reads_in_flight`]):
    /// one still waiting for a command slot never runs its command, and one
    /// already running is not answered.
    pub fn keep_only(&mut self, current: &HashSet<LiveReadTicket>) {
        self.started.retain(|ticket, task| {
            let keep = current.contains(ticket);
            if !keep {
                task.abort();
            }
            keep
        });
    }

    /// The next finished read. Never ends: the reader holds a sender itself.
    pub async fn next(&mut self) -> Option<LiveReadDone> {
        let done = self.done_rx.recv().await;
        if let Some(done) = &done {
            self.started.remove(&done.ticket);
        }
        done
    }
}

/// A source command's output as a value: a JSON object
/// `{"label": …, "progress": …}`, else its first non-empty line.
#[must_use]
pub fn parse_output(output: &str) -> LiveValue {
    let trimmed = output.trim();
    if trimmed.starts_with('{')
        && let Ok(json) = serde_json::from_str::<serde_json::Value>(trimmed)
    {
        let label = json
            .get("label")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .chars()
            .take(MAX_VALUE_CHARS)
            .collect();
        let progress = json
            .get("progress")
            .and_then(serde_json::Value::as_u64)
            .map(|progress| u8::try_from(progress.min(100)).unwrap_or(100));
        return LiveValue {
            label,
            progress,
            glyph: None,
        };
    }
    LiveValue::text(
        trimmed
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or_default()
            .chars()
            .take(MAX_VALUE_CHARS)
            .collect::<String>(),
    )
}

/// Asks WirePlumber for the output volume, and PulseAudio's own tool, which
/// PipeWire answers too, where `wpctl` is missing or finds no server.
#[cfg(target_os = "linux")]
const LINUX_VOLUME: &str = "wpctl get-volume @DEFAULT_AUDIO_SINK@ 2>/dev/null || { \
     export LC_ALL=C; \
     pactl get-sink-volume @DEFAULT_SINK@ && pactl get-sink-mute @DEFAULT_SINK@; }";

/// The percentage in what [`LINUX_VOLUME`] printed; a muted output is at 0.
/// `wpctl` prints `Volume: 0.45 [MUTED]`; `pactl` prints
/// `Volume: front-left: 29491 /  45% / -20.81 dB, …` and `Mute: yes`.
#[cfg(target_os = "linux")]
fn parse_linux_volume(out: &str) -> Option<u8> {
    let mut words = out.split_whitespace();
    let percent = match words.clone().find_map(|word| word.strip_suffix('%')) {
        Some(percent) => percent.parse().ok()?,
        None => words.nth(1)?.parse::<f64>().ok()? * 100.0,
    };
    if out.contains("[MUTED]") || out.contains("Mute: yes") {
        return Some(0);
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a level clamped to 0–100 before the cast"
    )]
    let percent = percent.round().clamp(0.0, 100.0) as u8;
    Some(percent)
}

/// Reads live sources and owns the commands that takes. Clones share that
/// ownership, so the agent can [`stop`](Self::stop) the commands its watcher
/// started.
#[derive(Clone, Debug, Default)]
pub struct LiveSources {
    commands: openlogi_inject::ShellCommands,
}

impl LiveSources {
    /// End every running source command and start no other until
    /// [`Self::resume`]. Blocking, for about a second at most.
    pub fn stop(&self) {
        self.commands.stop();
    }

    /// Run source commands again, for an agent that stays after all.
    pub fn resume(&self) {
        self.commands.resume();
    }

    /// Read one source. Blocking: run it off the async threads.
    #[must_use]
    pub fn read(&self, read: &LiveRead) -> LiveValue {
        match &read.source {
            LiveSource::Command(command) => self
                .run_shell(command)
                .map_or_else(LiveValue::unavailable, |out| parse_output(&out)),
            LiveSource::Volume => LiveValue::volume(self.volume()),
            LiveSource::Battery(_) => LiveValue::battery(read.battery.as_ref()),
            LiveSource::Clock => {
                let now = chrono::Local::now();
                LiveValue::text(now.format("%H:%M").to_string())
            }
        }
    }

    /// Run `command` through the platform shell, bounded by
    /// [`COMMAND_TIMEOUT`], and answer its standard output. The shell is the
    /// one a bound [`Action::RunShellCommand`] runs in
    /// ([`openlogi_inject::ShellCommands`]).
    fn run_shell(&self, command: &str) -> Option<String> {
        self.commands.output(command, COMMAND_TIMEOUT, MAX_OUTPUT)
    }

    /// The output volume in percent, from the platform's own tool.
    #[cfg_attr(
        not(any(target_os = "linux", target_os = "macos")),
        expect(clippy::unused_self, reason = "no volume reader on this platform")
    )]
    fn volume(&self) -> Option<u8> {
        #[cfg(target_os = "linux")]
        {
            parse_linux_volume(&self.run_shell(LINUX_VOLUME)?)
        }
        #[cfg(target_os = "macos")]
        {
            self.run_shell("/usr/bin/osascript -e 'output volume of (get volume settings)'")?
                .trim()
                .parse()
                .ok()
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use openlogi_core::binding::{GridKey, GridSlot, KeypadPage};

    use super::*;

    /// The app offers the volume source where `LiveSource::is_readable_here`
    /// says it reads, so that answer must match the platforms [`LiveSources::volume`] has
    /// a reader for — the cfg arms above. A new backend changes both.
    #[test]
    fn the_volume_is_readable_exactly_where_it_has_a_reader() {
        let has_reader = cfg!(any(target_os = "linux", target_os = "macos"));
        assert_eq!(LiveSource::Volume.is_readable_here(), has_reader);
    }

    /// What the volume source reads where only `tools` are installed, each a
    /// command name and the shell script it runs.
    #[cfg(target_os = "linux")]
    fn volume_with(tools: &[(&str, &str)]) -> Option<u8> {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().expect("temp dir");
        for (name, script) in tools {
            let path = dir.path().join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).expect("tool written");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
                .expect("tool is executable");
        }
        let only_these = format!("PATH='{}'; {LINUX_VOLUME}", dir.path().display());
        parse_linux_volume(&LiveSources::default().run_shell(&only_these)?)
    }

    /// A desktop without WirePlumber's `wpctl`, or where it reaches no server,
    /// still shows the volume, read with `pactl`.
    #[cfg(target_os = "linux")]
    #[test]
    fn live_volume_without_wpctl() {
        let pactl = |mute: &str| {
            format!(
                "[ \"$LC_ALL\" = C ] || exit 1\n\
                 case $1 in\n\
                 get-sink-volume) echo 'Volume: front-left: 29491 /  45% / -20.81 dB,   \
                 front-right: 29491 /  45% / -20.81 dB'; echo '        balance 0.00';;\n\
                 get-sink-mute) echo 'Mute: {mute}';;\n\
                 esac"
            )
        };
        let (on, muted) = (pactl("no"), pactl("yes"));
        assert_eq!(volume_with(&[("pactl", &on)]), Some(45));
        assert_eq!(volume_with(&[("pactl", &muted)]), Some(0));
        assert_eq!(
            volume_with(&[("wpctl", "echo 'no server' >&2; exit 1"), ("pactl", &on)]),
            Some(45)
        );
        assert_eq!(volume_with(&[]), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_volume_is_read_with_wpctl_first() {
        let pactl = ("pactl", "echo 'Volume: mono: 1 / 99% / 0 dB'");
        for (printed, percent) in [
            ("Volume: 0.45", 45),
            ("Volume: 1.20", 100),
            ("Volume: 0.45 [MUTED]", 0),
        ] {
            let wpctl = format!("echo '{printed}'");
            assert_eq!(volume_with(&[("wpctl", &wpctl), pactl]), Some(percent));
        }
    }

    fn id(key: GridKey) -> LiveKeyId {
        (
            ConfigKey::legacy_model("pad"),
            ButtonId::Grid(GridSlot {
                page: KeypadPage::FIRST,
                key,
            }),
        )
    }

    /// A percentage says what it is of: a battery shows its charge, and a
    /// battery without a percentage or a reading still shows as one.
    #[test]
    fn a_battery_value_carries_its_gauge() {
        use openlogi_core::device::{BatteryLevel, BatteryStatus};
        let battery = |percentage, level, status| BatteryInfo {
            percentage,
            level,
            status,
        };
        let gauge = |charge, charging, low| {
            Some(LiveGlyph::Battery(BatteryGauge {
                charge,
                charging,
                low,
            }))
        };

        let charging = LiveValue::battery(Some(&battery(
            Some(15),
            BatteryLevel::Low,
            BatteryStatus::Charging,
        )));
        assert_eq!(charging.label, "15%");
        assert_eq!(charging.glyph, gauge(15, true, false));
        let low = battery(Some(15), BatteryLevel::Low, BatteryStatus::Discharging);
        assert_eq!(LiveValue::battery(Some(&low)).glyph, gauge(15, false, true));
        let coarse = LiveValue::battery(Some(&battery(
            None,
            BatteryLevel::Full,
            BatteryStatus::Discharging,
        )));
        assert_eq!(coarse.label, LiveValue::unavailable().label);
        assert_eq!(coarse.glyph, gauge(100, false, false));
        assert_eq!(LiveValue::battery(None).glyph, gauge(0, false, false));
    }

    #[test]
    fn a_volume_value_carries_a_speaker_for_its_level() {
        let speaker = |percent| match LiveValue::volume(percent).glyph {
            Some(LiveGlyph::Symbol(KeySymbol::Lucide(name))) => name,
            other => panic!("a volume shows a speaker, got {other:?}"),
        };
        for (percent, name) in [
            (None, "volume-x"),
            (Some(0), "volume-x"),
            (Some(1), "volume"),
            (Some(50), "volume-1"),
            (Some(100), "volume-2"),
        ] {
            assert_eq!(speaker(percent), name, "{percent:?}");
            assert!(openlogi_ui::lucide::svg(name).is_some(), "{name}");
        }
    }

    #[test]
    fn output_is_a_first_line_or_a_json_object() {
        assert_eq!(parse_output("\n  42 °C \nmore"), LiveValue::text("42 °C"));
        assert_eq!(
            parse_output(r#"{"label":"CPU","progress":130}"#),
            LiveValue {
                label: "CPU".into(),
                progress: Some(100),
                glyph: None,
            }
        );
        assert_eq!(parse_output(""), LiveValue::text(""));
        let long = format!(r#"{{"label":"{}"}}"#, "x".repeat(4000));
        assert_eq!(parse_output(&long).label.chars().count(), MAX_VALUE_CHARS);
    }

    /// The one read `due` issued for `key`, answered with `label`.
    fn answer(due: &[(LiveKeyId, LiveSource, LiveReadTicket)], label: &str) -> LiveReadDone {
        let [(id, _, ticket)] = due else {
            panic!("expected exactly one due read, got {due:?}");
        };
        LiveReadDone {
            id: id.clone(),
            ticket: *ticket,
            value: LiveValue::text(label),
        }
    }

    #[test]
    fn keys_are_read_when_due_and_forgotten_when_removed() {
        let mut keys = LiveKeys::default();
        let clock = LiveKey::new(LiveSource::Clock);
        let t = Instant::now();
        let first = keys.due([(id(GridKey::Middle), &clock)], t);
        assert_eq!(first.len(), 1);
        assert!(keys.set_value(answer(&first, "09:00")));
        assert!(
            keys.due([(id(GridKey::Middle), &clock)], t).is_empty(),
            "not yet"
        );
        let second = keys.due([(id(GridKey::Middle), &clock)], t + clock.refresh());
        assert!(
            !keys.set_value(answer(&second, "09:00")),
            "the same value changes nothing shown"
        );
        keys.due(std::iter::empty(), t);
        assert_eq!(keys.value(&id(GridKey::Middle)), None);
    }

    /// A key is never read twice at once: a slow read that outlasts the
    /// refresh interval is not overtaken by a newer one.
    #[test]
    fn a_key_with_a_read_in_flight_is_not_read_again() {
        let mut keys = LiveKeys::default();
        let clock = LiveKey::new(LiveSource::Clock);
        let t = Instant::now();
        let first = keys.due([(id(GridKey::Middle), &clock)], t);
        assert!(
            keys.due([(id(GridKey::Middle), &clock)], t + clock.refresh() * 3)
                .is_empty(),
            "the first read has not answered"
        );
        keys.set_value(answer(&first, "09:00"));
        assert_eq!(
            keys.due([(id(GridKey::Middle), &clock)], t + clock.refresh() * 3)
                .len(),
            1
        );
    }

    /// A read of the source a key showed before its configuration changed
    /// must not land on the key, and the new source is read at once rather
    /// than after the old source's last read plus the new interval.
    #[test]
    fn live_value_rejects_previous_source() {
        let mut keys = LiveKeys::default();
        let key = id(GridKey::Middle);
        let old = LiveKey::new(LiveSource::Command("echo old".into()));
        let mut new = LiveKey::new(LiveSource::Command("echo new".into()));
        new.refresh_secs = 3600;
        let t = Instant::now();

        let old_read = keys.due([(key.clone(), &old)], t);
        // The command changes while the old read is still running.
        let new_read = keys.due([(key.clone(), &new)], t + Duration::from_secs(1));
        assert_eq!(new_read.len(), 1, "the new source is read at once");
        assert!(
            !keys.set_value(answer(&old_read, "old")),
            "the previous source's value is dropped"
        );
        assert_eq!(keys.value(&key), None);
        assert!(keys.set_value(answer(&new_read, "new")));
        assert_eq!(keys.value(&key), Some(&LiveValue::text("new")));
        // A value read before the change does not come back afterwards
        // either.
        assert!(!keys.set_value(answer(&old_read, "old")));
        assert_eq!(keys.value(&key), Some(&LiveValue::text("new")));
    }

    /// A paging step while the key is being read does not start a second
    /// read; the key is read again as soon as the first one answers, not a
    /// refresh interval later.
    #[test]
    fn a_step_during_a_read_reads_again_once_it_answers() {
        let mut keys = LiveKeys::default();
        let mut volume = LiveKey::new(LiveSource::Volume);
        volume.refresh_secs = 3600;
        let lookup = |_: &ButtonId| Some(LiveKey::new(LiveSource::Volume));
        let key = id(GridKey::Middle);
        let t = Instant::now();
        let first = keys.due([(key.clone(), &volume)], t);
        keys.press(key.clone(), &volume, t);

        assert!(matches!(
            keys.paging(&ConfigKey::legacy_model("pad"), true, lookup, t),
            Paging::Adjust(_)
        ));
        assert!(
            keys.due([(key.clone(), &volume)], t).is_empty(),
            "no second read while the first is in flight"
        );
        assert!(keys.set_value(answer(&first, "40%")));
        assert_eq!(
            keys.due([(key.clone(), &volume)], t).len(),
            1,
            "read again at once, not an hour later"
        );
        assert_eq!(keys.value(&key), Some(&LiveValue::text("40%")));
    }

    /// Once its time is up, an active key no longer takes the paging keys —
    /// however late the watcher's own expiry runs — and they turn the page
    /// instead of renewing it.
    #[test]
    fn expired_live_key_does_not_capture_paging() {
        let mut keys = LiveKeys::default();
        let volume = LiveKey::new(LiveSource::Volume);
        let lookup = |_: &ButtonId| Some(LiveKey::new(LiveSource::Volume));
        let t = Instant::now();
        let key = id(GridKey::Middle);
        keys.press(key.clone(), &volume, t);

        let late = t + volume.timeout() + Duration::from_secs(1);
        assert_eq!(
            keys.paging(&ConfigKey::legacy_model("pad"), true, lookup, late),
            Paging::TurnPage
        );
        assert!(!keys.is_active(&key), "the paging key did not renew it");
        assert_eq!(
            keys.press(key.clone(), &volume, late + volume.timeout() * 2),
            None,
            "a press after its time is up activates it again"
        );
        assert!(keys.is_active(&key));
    }

    /// A command at its time limit delays no other key: the clock's value
    /// arrives while every command slot is still busy. The commands only
    /// sleep, so a broken reader fails the deadline instead of hanging.
    #[tokio::test]
    async fn slow_live_source_does_not_delay_clock() {
        const SLOW: Duration = Duration::from_millis(1500);
        let mut reader = LiveReader::new(|read: &LiveRead| match read.source {
            LiveSource::Command(_) => {
                std::thread::sleep(SLOW);
                LiveValue::text("slow")
            }
            _ => LiveValue::text("09:00"),
        });
        let read = |key, source, ticket| LiveRead {
            id: id(key),
            ticket: LiveReadTicket(ticket),
            source,
            battery: None,
        };
        let mut reads: Vec<LiveRead> = GridKey::ALL
            .into_iter()
            .take(MAX_COMMAND_READS + 1)
            .zip(0..)
            .map(|(key, ticket)| read(key, LiveSource::Command("sleep".into()), ticket))
            .collect();
        reads.push(read(
            GridKey::ALL[MAX_COMMAND_READS + 1],
            LiveSource::Clock,
            99,
        ));
        reader.start(reads);

        let first = tokio::time::timeout(SLOW / 3, reader.next())
            .await
            .expect("the clock waited for the commands")
            .expect("the reader never ends");
        assert_eq!(first.ticket, LiveReadTicket(99));
        assert_eq!(first.value, LiveValue::text("09:00"));
    }

    /// A key disabled while its read waits for a command slot never runs
    /// its command: the first four commands hold every slot until the fifth
    /// key is gone, and once they free them nothing else starts. Every wait
    /// is bounded, so a reader that never answers fails instead of hanging.
    #[tokio::test]
    async fn disabled_live_key_never_starts_queued_command() {
        use std::sync::{Condvar, Mutex};

        const WAIT: Duration = Duration::from_secs(5);
        let started = Arc::new(Mutex::new(Vec::new()));
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let mut reader = {
            let (started, gate) = (Arc::clone(&started), Arc::clone(&gate));
            LiveReader::new(move |read: &LiveRead| {
                started.lock().unwrap().push(read.id.clone());
                let (open, opened) = &*gate;
                let open = open.lock().unwrap();
                let _open = opened
                    .wait_timeout_while(open, WAIT, |open| !*open)
                    .unwrap();
                LiveValue::text("done")
            })
        };
        let configured: Vec<(LiveKeyId, LiveKey)> = GridKey::ALL
            .into_iter()
            .take(MAX_COMMAND_READS + 1)
            .map(|key| (id(key), LiveKey::new(LiveSource::Command("wait".into()))))
            .collect();
        let mut keys = LiveKeys::default();
        let now = Instant::now();
        let reads = keys
            .due(configured.iter().map(|(id, key)| (id.clone(), key)), now)
            .into_iter()
            .map(|(id, source, ticket)| LiveRead {
                id,
                ticket,
                source,
                battery: None,
            })
            .collect();
        reader.start(reads);
        tokio::time::timeout(WAIT, async {
            while started.lock().unwrap().len() < MAX_COMMAND_READS {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the first commands never started");

        let (waiting, _) = configured
            .iter()
            .find(|(id, _)| !started.lock().unwrap().contains(id))
            .expect("one key waits for a slot");
        let enabled = configured.iter().filter(|(id, _)| id != waiting);
        assert!(
            keys.due(enabled.map(|(id, key)| (id.clone(), key)), now)
                .is_empty()
        );
        reader.keep_only(&keys.reads_in_flight());

        *gate.0.lock().unwrap() = true;
        gate.1.notify_all();
        for _ in 0..MAX_COMMAND_READS {
            let done = tokio::time::timeout(WAIT, reader.next())
                .await
                .expect("a running command never answered")
                .expect("the reader never ends");
            assert_ne!(&done.id, waiting);
        }
        // Freed slots would start a queued command at once; give it the time.
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(
            !started.lock().unwrap().contains(waiting),
            "the disabled key's command started after it was disabled"
        );
    }

    #[test]
    fn a_press_activates_paging_adjusts_and_time_or_a_second_press_ends() {
        let mut keys = LiveKeys::default();
        let mut volume = LiveKey::new(LiveSource::Volume);
        volume.on_press = Some(Action::MuteVolume);
        let t = Instant::now();
        let key = id(GridKey::Middle);
        let lookup = |_: &ButtonId| Some(LiveKey::new(LiveSource::Volume));

        assert_eq!(
            keys.paging(&ConfigKey::legacy_model("pad"), true, lookup, t),
            Paging::TurnPage
        );
        assert_eq!(
            keys.press(key.clone(), &volume, t),
            Some(Action::MuteVolume)
        );
        assert!(keys.is_active(&key));
        assert_eq!(
            keys.paging(&ConfigKey::legacy_model("pad"), true, lookup, t),
            Paging::Adjust(Some(Action::VolumeUp))
        );
        assert_eq!(
            keys.paging(&ConfigKey::legacy_model("other"), false, lookup, t),
            Paging::TurnPage,
            "another device turns its page"
        );
        assert!(!keys.expire(t + Duration::from_secs(1)));
        assert!(keys.expire(t + volume.timeout() + Duration::from_secs(1)));
        assert_eq!(
            keys.paging(&ConfigKey::legacy_model("pad"), true, lookup, t),
            Paging::TurnPage
        );

        keys.press(key.clone(), &volume, t);
        assert_eq!(
            keys.press(key.clone(), &volume, t),
            None,
            "second press ends it"
        );
        assert!(!keys.is_active(&key));
    }
}
