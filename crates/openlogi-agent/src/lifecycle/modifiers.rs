//! Invocation-scoped modifier sampling for the Actions Ring.

use std::sync::Arc;

use openlogi_hook::{KeyModifiers, MODIFIER_QUERY_TIMEOUT, ModifierSource};
use tokio::sync::{Mutex, oneshot};

pub(super) async fn sample<S: ModifierSource + Send + 'static>(
    source: &Arc<Mutex<S>>,
) -> KeyModifiers {
    // A stuck desktop may retain one worker. Later invocations fall back immediately.
    let Ok(source) = Arc::clone(source).try_lock_owned() else {
        return KeyModifiers::default();
    };
    let (tx, rx) = oneshot::channel();
    // Tokio waits for its blocking pool at shutdown, even after a task times out.
    let worker = std::thread::Builder::new()
        .name("ring-modifiers".into())
        .spawn(move || {
            let held = source.held_modifiers();
            drop(source);
            let _ = tx.send(held);
        });
    if worker.is_err() {
        return KeyModifiers::default();
    }
    tokio::time::timeout(MODIFIER_QUERY_TIMEOUT, rx)
        .await
        .ok()
        .and_then(Result::ok)
        .flatten()
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use openlogi_core::app::AppAliases;
    use openlogi_core::binding::{ActionRingConfig, ActionRingSlot, RingModifier};

    use super::*;
    use crate::shutdown::{self, ShutdownRequest};

    struct Fixed(Option<KeyModifiers>);

    impl ModifierSource for Fixed {
        fn held_modifiers(&self) -> Option<KeyModifiers> {
            self.0
        }
    }

    #[tokio::test]
    async fn modifier_source_selects_layout_or_falls_back() {
        let mut ring = ActionRingConfig::default();
        let mut shift = ring.default.clone();
        shift.set_action(ActionRingSlot::Top, None);
        ring.modifiers.insert(RingModifier::Shift, shift.clone());
        let mut editor = ring.default.clone();
        editor.set_action(ActionRingSlot::Right, None);
        ring.per_app.insert("editor".into(), editor.clone());

        for (reading, app, expected) in [
            (
                Some(KeyModifiers {
                    shift: true,
                    ..Default::default()
                }),
                Some("editor"),
                &shift,
            ),
            (None, Some("editor"), &editor),
            (None, None, &ring.default),
        ] {
            let held = sample(&Arc::new(Mutex::new(Fixed(reading)))).await;
            assert_eq!(
                ring.invocation_layout(&AppAliases::default(), app, held),
                *expected
            );
        }
    }

    struct Stalled(mpsc::Receiver<()>);

    impl ModifierSource for Stalled {
        fn held_modifiers(&self) -> Option<KeyModifiers> {
            let _ = self.0.recv();
            None
        }
    }

    #[tokio::test(start_paused = true)]
    async fn modifier_query_timeout_keeps_shutdown_live() {
        let (release, stalled) = mpsc::channel();
        let source = Arc::new(Mutex::new(Stalled(stalled)));
        let (tx, mut requests) = shutdown::request_channel();
        tx.send(ShutdownRequest::Uninstalled).unwrap();
        let start = tokio::time::Instant::now();
        tokio::time::timeout(MODIFIER_QUERY_TIMEOUT * 2, async {
            assert_eq!(sample(&source).await, KeyModifiers::default());
            assert!(start.elapsed() >= MODIFIER_QUERY_TIMEOUT);
            let retry = tokio::time::Instant::now();
            assert_eq!(sample(&source).await, KeyModifiers::default());
            assert_eq!(retry, tokio::time::Instant::now());
            assert!(matches!(
                requests.recv().await,
                Some(ShutdownRequest::Uninstalled)
            ));
        })
        .await
        .unwrap();
        drop(release);
    }
}
