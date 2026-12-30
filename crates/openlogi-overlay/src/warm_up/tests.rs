use gpui::TestAppContext;

use super::*;

#[test]
fn the_warm_up_window_is_never_shown() {
    let options = options();
    assert!(
        !options.show,
        "a warm-up window on screen would flash at start"
    );
    assert!(
        !options.focus,
        "a warm-up window must not take the keyboard"
    );
}

#[gpui::test]
async fn warm_up_keeps_one_parked_ring_window_for_reuse(cx: &mut TestAppContext) {
    let mut app = cx.to_async();
    warm_up(&mut app).await;
    let windows = cx.update(|cx| cx.windows());
    assert_eq!(
        windows.len(),
        1,
        "warm-up should keep exactly one reusable ring window"
    );
    let ring = windows[0]
        .downcast::<RingView>()
        .expect("the pre-created window must be a RingView");
    assert_eq!(
        ring.read_with(cx, |view, _| view.session_id()).unwrap(),
        None,
        "the warm-up ring window must finish parked with no active session"
    );

    // A second warm-up call must not allocate a duplicate window.
    warm_up(&mut app).await;
    assert_eq!(cx.update(|cx| cx.windows().len()), 1);
}
