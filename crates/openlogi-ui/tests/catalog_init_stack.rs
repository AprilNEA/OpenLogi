#![expect(
    clippy::tests_outside_test_module,
    reason = "integration tests are test targets by construction"
)]

//! The first `t!` builds the whole catalog, on whichever thread asks first.
//! rust-i18n up to 4.2.3 built it in one stack frame that grows with every
//! key and language (#2686). This target holds only this test, so its lookup
//! is the one that initializes the backend.

rust_i18n::i18n!("locales", fallback = "en");

/// Half of `std::thread`'s 2 MiB default, so the test fails while there is
/// still headroom on real threads. Pinned so `RUST_MIN_STACK` can't hide it.
const LOOKUP_STACK: usize = 1024 * 1024;

#[test]
fn the_first_lookup_fits_a_small_thread_stack() {
    const KEY: &str = "app.show_main_window";
    let translated = std::thread::Builder::new()
        .name("first-lookup".into())
        .stack_size(LOOKUP_STACK)
        .spawn(|| rust_i18n::t!(KEY).into_owned())
        .unwrap()
        .join()
        .unwrap();
    assert_ne!(translated, KEY);
}
