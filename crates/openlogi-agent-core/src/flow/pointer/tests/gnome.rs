//! Exercises the production GJS and zbus endpoints on a disposable session bus.

use std::process::{Child, Command};
use std::sync::Arc;
use std::time::Duration;

use openlogi_core::config::FlowEdge;
use openlogi_hook::{DesktopPoint, PointerProbe, Sighting, connect_pointer_probe};
use tokio::sync::watch;

use super::{GEOMETRY_REFRESH, PointerLoop, PointerThread, entry, ms, proto, right_edge};

struct Shell(Child);

impl Drop for Shell {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn fixture_call(method: &str, args: &[&str]) -> std::process::Output {
    Command::new("gdbus")
        .args([
            "call",
            "--session",
            "--dest",
            "org.openlogi.Frontmost",
            "--object-path",
            "/org/openlogi/Test",
            "--method",
            &format!("org.openlogi.Test.{method}"),
            "--",
        ])
        .args(args)
        .output()
        .unwrap()
}

fn call(method: &str, args: &[&str]) -> String {
    let result = fixture_call(method, args);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8(result.stdout).unwrap()
}

fn read_count() -> u32 {
    let stats = call("Stats", &[]);
    stats
        .trim_start_matches("(uint32 ")
        .split(',')
        .next()
        .unwrap()
        .parse()
        .unwrap()
}

#[test]
#[ignore = "requires GJS, gdbus and dbus-run-session"]
fn gnome_wayland_round_trip() {
    if std::env::var_os("OPENLOGI_TEST_GNOME_PRIVATE_BUS").is_none() {
        let status = Command::new("dbus-run-session")
            .arg("--")
            .arg(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "flow::pointer::tests::gnome::gnome_wayland_round_trip",
                "--nocapture",
            ])
            .env("OPENLOGI_TEST_GNOME_PRIVATE_BUS", "1")
            .env("GIO_USE_VFS", "local")
            .env("XDG_SESSION_TYPE", "wayland")
            .env("XDG_CURRENT_DESKTOP", "GNOME")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    check_private_bus();
}

fn assert_no_layout(probe: &mut dyn PointerProbe) {
    assert!(probe.observe().is_none());
    assert!(probe.warp(DesktopPoint { x: 1.0, y: 1.0 }).is_err());
}

fn check_private_bus() {
    let script = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../openlogi-hook/gnome-shell-extension/tests/flow-fixture.js"
    );
    let _shell = Shell(Command::new("gjs").args(["-m", script]).spawn().unwrap());
    assert!(
        Command::new("gdbus")
            .args([
                "wait",
                "--session",
                "--timeout",
                "5",
                "org.openlogi.Frontmost"
            ])
            .status()
            .unwrap()
            .success()
    );
    check_crossings();
    check_placement();
    measure_motion();
}

fn check_crossings() {
    let mut probe = connect_pointer_probe(Arc::new(|| {}))
        .expect("GNOME Wayland needs a compositor pointer probe");
    assert_no_layout(probe.as_mut());
    let mut state = PointerLoop::new(probe, Duration::ZERO);
    assert_no_layout(state.probe.as_mut());
    assert!(!state.sees_edges, "agent starts before extension");
    call("Mode", &["enable"]);
    state.refresh(GEOMETRY_REFRESH);
    assert!(state.sees_edges);
    assert_other_caller_denied();
    state.configure(right_edge(true));

    call("Move", &["-1", "300", "true"]);
    assert!(state.sample(ms(0)).is_none());
    assert!(state.sample(ms(300)).is_none(), "internal monitor seam");
    call("Move", &["1919", "300", "false"]);
    assert!(state.sample(ms(310)).is_none(), "Control released");
    call("Move", &["1900", "300", "true"]);
    assert!(state.sample(ms(320)).is_none());
    call("Move", &["1919", "300", "true"]);
    assert!(state.sample(ms(330)).is_some(), "fast deliberate crossing");

    call("Mode", &["lock"]);
    assert!(state.sample(ms(400)).is_none());
    state.refresh(GEOMETRY_REFRESH * 2);
    assert!(!state.sees_edges);
    assert_no_layout(state.probe.as_mut());
    call("Mode", &["unlock"]);
    state.refresh(GEOMETRY_REFRESH * 3);
    assert!(state.sample(ms(800)).is_none());
    call("Mode", &["disable"]);
    call("Mode", &["enable"]);
    state.refresh(GEOMETRY_REFRESH * 4);
    assert!(state.sample(ms(1100)).is_none());
    assert!(
        state.sample(ms(1400)).is_none(),
        "the cursor stayed on the edge it crossed, through the lock and the reload"
    );
    call("Move", &["1900", "300", "true"]);
    assert!(state.sample(ms(1410)).is_none());
    call("Move", &["1919", "300", "true"]);
    assert!(state.sample(ms(1600)).is_none());
    call("Mode", &["lock"]);
    assert!(state.sample(ms(1700)).is_none());
    call("Mode", &["unlock"]);
    state.refresh(GEOMETRY_REFRESH * 5);
    assert!(state.sample(ms(1900)).is_none(), "the lock ended the dwell");
    assert!(state.sample(ms(2150)).is_some(), "it dwelt again");
}

fn check_placement() {
    let probe = connect_pointer_probe(Arc::new(|| {})).unwrap();
    let mut state = PointerLoop::new(probe, Duration::ZERO);
    call("Move", &["-1280", "360", "false"]);
    call("Mode", &["delayed"]);
    let invalid = fixture_call("Mode", &["unknown-mode"]);
    assert!(!invalid.status.success(), "unknown mode must be refused");
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("InvalidArgs"));
    // The rejected mode must leave the previous delayed warp operational.
    state.place(&entry(proto::Side::Left, 1.0 / 3.0));
    assert_eq!(
        position(state.probe.as_mut()),
        DesktopPoint {
            x: -1278.0,
            y: 360.0
        }
    );
    assert_queued_placement_expires(state.probe.as_mut());
    // Arrival motion and a later dwell sample cannot send the mouse back.
    state.configure(super::PointerSettings {
        sides: super::ArmedSides::from_sides([FlowEdge::Left]),
        require_modifier: false,
    });
    assert!(state.sample(ms(0)).is_none());
    assert!(state.sample(ms(300)).is_none());
    call("Move", &["-1280", "360", "false"]);
    for mode in ["confined", "interrupt"] {
        call("Mode", &[mode]);
        state.refresh(state.next_refresh());
        assert!(
            state
                .probe
                .warp(DesktopPoint {
                    x: -1278.0,
                    y: 360.0
                })
                .is_err(),
            "a pointer two pixels away must not confirm"
        );
        assert!(
            call("Stats", &[]).trim().ends_with(", 0, false)"),
            "tracker and listener released"
        );
    }
    assert_outdated_layout_is_refused(&mut state);
}

fn assert_outdated_layout_is_refused(state: &mut PointerLoop) {
    state.refresh(state.next_refresh());
    call("Mode", &["delayed"]);
    let before = call("Stats", &[]);
    // The layout changes after the thread read it.
    call("Mode", &["lock"]);
    call("Mode", &["unlock"]);
    let target = DesktopPoint { x: 80.0, y: 90.0 };
    assert!(state.probe.warp(target).is_err());
    assert_eq!(call("Stats", &[]), before, "the seat was not asked");
    assert!(
        state.probe.observe().is_none(),
        "until the layout is read again"
    );
    state.place(&entry(proto::Side::Right, 0.5));
    assert_eq!(
        position(state.probe.as_mut()),
        DesktopPoint {
            x: 1918.0,
            y: 540.0
        },
        "an arrival reads the layout first"
    );
}

fn position(probe: &mut dyn PointerProbe) -> DesktopPoint {
    match probe.observe() {
        Some(Sighting::At(state)) => state.position,
        other => panic!("GNOME shows the cursor everywhere, got {other:?}"),
    }
}

fn assert_queued_placement_expires(pointer: &mut dyn PointerProbe) {
    call("SimulateLateDelivery", &["true"]);
    let before = call("Stats", &[]);
    assert!(
        pointer.warp(DesktopPoint { x: 80.0, y: 90.0 }).is_err(),
        "a queued placement must expire even if the wall clock moves backwards"
    );
    assert_eq!(call("Stats", &[]), before, "expired call reached the seat");
    call("SimulateLateDelivery", &["false"]);
}

fn assert_other_caller_denied() {
    let denied = Command::new("gdbus")
        .args([
            "call",
            "--session",
            "--dest",
            "org.openlogi.Frontmost",
            "--object-path",
            "/org/openlogi/FlowPointer",
            "--method",
            "org.openlogi.FlowPointer.GetLayout",
        ])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&denied.stderr).contains("AccessDenied"));
}

fn measure_motion() {
    // Run a real worker and count the pointer reads caused by a burst of hook notifications.
    call("Mode", &["disable"]);
    let (crossings, _) = tokio::sync::mpsc::channel(1);
    let (sees_edges, mut seen) = watch::channel(false);
    let thread = PointerThread::start(true, crossings, sees_edges).unwrap();
    let runtime = openlogi_core::worker::runtime().unwrap();
    let mut next = || {
        runtime.block_on(async {
            tokio::time::timeout(Duration::from_secs(5), seen.changed())
                .await
                .expect("the thread tells in time")
                .unwrap();
            *seen.borrow_and_update()
        })
    };
    assert!(!next(), "companion unavailable");
    call("Mode", &["enable"]);
    assert!(next(), "layout becomes available");
    call("Mode", &["lock"]);
    assert!(!next(), "layout revoked on lock");
    call("Mode", &["unlock"]);
    assert!(next(), "layout restored on unlock");
    thread.configure(right_edge(false));
    let waker = thread.waker();
    let start = std::time::Instant::now();
    let baseline = read_count();
    while read_count() == baseline {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "worker did not acquire its layout"
        );
        waker.moved();
    }
    let before = read_count();
    for _ in 0..2000 {
        waker.moved();
    }
    let reads = read_count() - before;
    eprintln!("2000 hook notifications produced {reads} pointer reads");
    assert!(reads < 2000, "motion must coalesce");

    let before = read_count();
    let start = std::time::Instant::now();
    for _ in 0..250 {
        waker.moved();
        std::thread::sleep(Duration::from_millis(4));
    }
    let elapsed = start.elapsed();
    let reads = read_count() - before;
    eprintln!("250 paced motion wakes in {elapsed:?} produced {reads} pointer reads");
    assert!(reads > 0);
    thread.stop();
}
