//! The virtual gamepads the orchestrator asks the agent to keep.

use openlogi_core::binding::VIRTUAL_GAMEPAD_SUPPORTED;

use super::*;

fn haptic(mut device: AgentDevice) -> AgentDevice {
    device.capabilities = Some(Capabilities {
        haptic_feedback: true,
        ..Capabilities::presumed_from_kind(DeviceKind::Mouse)
    });
    device
}

/// A pad stands for every mouse that switches one on, and rumbles that
/// mouse only while it is online with a haptic motor and its rumble is on.
#[test]
fn each_switched_on_mouse_gets_a_pad_that_rumbles_it() {
    let mut config = Config::default();
    for key in ["mx4", "asleep", "silent", "motorless"] {
        config.set_virtual_gamepad(key, true);
    }
    config.set_gamepad_rumble("silent", false);
    config.set_gamepad_button("off", ButtonId::Back, None);
    let mut orch = orchestrator(config);
    orch.devices = vec![
        haptic(dev("mx4", 1, true)),
        haptic(dev("asleep", 2, false)),
        haptic(dev("silent", 3, true)),
        dev("motorless", 4, true),
        haptic(dev("off", 5, true)),
    ];

    let plans = orch.gamepad_plans();

    if !VIRTUAL_GAMEPAD_SUPPORTED {
        assert!(plans.is_empty(), "{plans:?}");
        return;
    }
    let rumble = |key: &str| {
        plans
            .iter()
            .find(|plan| plan.device_key == key)
            .map(|plan| plan.rumble.clone())
    };
    assert_eq!(plans.len(), 4, "{plans:?}");
    assert_eq!(rumble("mx4"), Some(dev("mx4", 1, true).route));
    assert_eq!(rumble("asleep"), Some(None));
    assert_eq!(rumble("silent"), Some(None));
    assert_eq!(rumble("motorless"), Some(None));
    assert_eq!(rumble("off"), None, "a mouse that never switched one on");
}
