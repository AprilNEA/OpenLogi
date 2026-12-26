use super::*;
use openlogi_core::config::PanTuning;

#[test]
fn a_committed_pan_tuning_is_clamped_and_reloads_the_agent_once() {
    let resolver = AssetResolver::new();
    let (commands, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut state = AppState::new(Sources::in_memory(Config::ephemeral(), &resolver, commands));
    let wild = PanTuning {
        follow_percent: u16::MAX,
        ..PanTuning::default()
    };

    assert_eq!(state.commit_pan_tuning(wild), [StateEvent::SettingsChanged]);
    assert_eq!(state.pan_tuning().follow_percent, PanTuning::RANGES[0].1);
    assert!(matches!(
        receiver.try_recv(),
        Ok(crate::services::ipc::Command::ReloadConfig(_))
    ));

    let _ = state.commit_pan_tuning(wild);
    assert!(
        receiver.try_recv().is_err(),
        "an unchanged value must not reload"
    );
}
