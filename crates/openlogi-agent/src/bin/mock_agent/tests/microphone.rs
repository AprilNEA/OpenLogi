//! The two microphones a visual demo shows: a Yeti X from its synthetic
//! profile, over HID++, and the Blue Yeti every mock session has, through the
//! computer's audio stack.

use std::path::PathBuf;

use openlogi_device::test_support::in_time;
use openlogi_fixture::fs::Fixture;

use super::super::control::{Command, MicControl};
use super::super::*;

const YETI_X: DeviceRoute = DeviceRoute::Direct {
    vendor_id: 0x046d,
    product_id: 0x0aaf,
};

fn yeti_x_agent() -> MockAgent {
    let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../openlogi-fixture/fixtures/devices/openlogi-yeti-x-synthetic-001");
    let fixture = Fixture::load(&directory).expect("the Yeti X profile passes strict verification");
    MockAgent::new(
        State::new(fixture.profile().clone(), MockClock::Test(Duration::ZERO))
            .expect("the Yeti X profile serves"),
    )
}

type Settings = (MicGain, bool, HeadphoneVolume, MicPattern, MicBlend);

async fn read(agent: &MockAgent) -> Settings {
    in_time("the microphone's settings", settings(agent)).await
}

async fn settings(agent: &MockAgent) -> Settings {
    let context = tarpc::context::current;
    (
        agent
            .clone()
            .read_mic_gain(context(), YETI_X)
            .await
            .expect("gain"),
        agent
            .clone()
            .read_mic_mute(context(), YETI_X)
            .await
            .expect("mute"),
        agent
            .clone()
            .read_headphone_volume(context(), YETI_X)
            .await
            .expect("headphone volume"),
        agent
            .clone()
            .read_mic_pattern(context(), YETI_X)
            .await
            .expect("polar pattern"),
        agent
            .clone()
            .read_mic_blend(context(), YETI_X)
            .await
            .expect("blend"),
    )
}

/// Turn `control` of the first device from the console.
async fn turn(agent: &MockAgent, control: MicControl) -> Result<String, String> {
    let command = Command::Microphone { device: 0, control };
    let settings = AppSettings::default();
    in_time("the console's answer", agent.apply(command, &settings)).await
}

#[tokio::test]
async fn the_yeti_x_profile_offers_only_the_two_microphones() {
    let agent = yeti_x_agent();

    let snapshot = in_time("the first state", agent.current()).await.snapshot;

    let devices: Vec<_> = snapshot
        .inventory
        .iter()
        .flat_map(|inventory| &inventory.paired)
        .map(|device| (device.codename.as_deref(), device.online))
        .collect();
    assert_eq!(devices, [(Some("Yeti X"), true)]);
    assert!(snapshot.standalone.is_empty());
    let microphones: Vec<_> = snapshot.microphones.iter().map(|mic| &mic.name).collect();
    assert_eq!(microphones, ["Yeti"]);
    read(&agent).await;
}

/// A knob turned on the microphone itself is what the next read finds, so a
/// demo can show the open Audio tab follow it.
#[tokio::test]
async fn the_console_turns_the_microphones_own_controls() {
    let agent = yeti_x_agent();
    let wanted: Settings = (
        MicGain::clamped(11),
        true,
        HeadphoneVolume::clamped(22),
        MicPattern::Bidirectional,
        MicBlend::clamped(33),
    );
    assert_ne!(read(&agent).await, wanted);

    for control in [
        MicControl::Gain(wanted.0),
        MicControl::Mute(wanted.1),
        MicControl::HeadphoneVolume(wanted.2),
        MicControl::Pattern(wanted.3),
        MicControl::Blend(wanted.4),
    ] {
        turn(&agent, control)
            .await
            .expect("the Yeti X has the control");
    }

    assert_eq!(read(&agent).await, wanted);
}

#[tokio::test]
async fn a_device_without_the_control_refuses_the_console() {
    let agent = MockAgent::new(super::test_state());

    let refused = turn(&agent, MicControl::Mute(true)).await;

    refused.expect_err("a mouse has no microphone mute");
}

#[tokio::test]
async fn a_level_outside_the_yetis_range_stops_at_its_end() {
    let agent = MockAgent::new(super::test_state());
    let before = yeti(&agent).await;
    let gain = before.controls.gain.expect("the Yeti has gain");
    let volume = before.controls.headphone_volume.expect("and a volume");

    let louder = set(&agent, MicrophoneChange::Gain(MilliDecibels::new(50_000))).await;
    let quieter = set(
        &agent,
        MicrophoneChange::HeadphoneVolume(MilliDecibels::new(-90_000)),
    )
    .await;

    let mut expected = before;
    expected.controls.gain = Some(GainStage {
        level: gain.max,
        ..gain
    });
    assert_eq!(louder.as_ref(), Ok(&expected));
    expected.controls.headphone_volume = Some(GainStage {
        level: volume.min,
        ..volume
    });
    assert_eq!(quieter.as_ref(), Ok(&expected));
    assert_eq!(yeti(&agent).await, expected);
}

#[tokio::test]
async fn a_change_to_a_control_the_yeti_lacks_is_refused() {
    let agent = MockAgent::new(super::test_state());
    {
        let controls = &mut agent.state.lock().await.microphone.controls;
        controls.monitoring = None;
        controls.monitoring_level = None;
    }
    let before = yeti(&agent).await;

    let switched = set(&agent, MicrophoneChange::Monitoring(true)).await;
    let leveled = set(
        &agent,
        MicrophoneChange::MonitoringLevel(MilliDecibels::new(0)),
    )
    .await;

    assert_eq!(switched, Err(MicrophoneError::NoSuchControl));
    assert_eq!(leveled, Err(MicrophoneError::NoSuchControl));
    assert_eq!(yeti(&agent).await, before);
}

/// Change a control of the Blue Yeti as a client does.
async fn set(agent: &MockAgent, change: MicrophoneChange) -> Result<Microphone, MicrophoneError> {
    let id = yeti(agent).await.id;
    let answer = agent
        .clone()
        .set_microphone(tarpc::context::current(), id, change);
    in_time("the Yeti's answer", answer).await
}

/// The Blue Yeti as the snapshot shows it to a client.
async fn yeti(agent: &MockAgent) -> Microphone {
    let snapshot = agent.clone().snapshot(tarpc::context::current());
    let snapshot = in_time("the snapshot", snapshot).await;
    snapshot
        .microphones
        .into_iter()
        .next()
        .expect("every mock session has the Yeti")
}
