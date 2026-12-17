# GPUI Apple renderer backport

Source [gpui-pre-apple 0.3.10](https://crates.io/crates/gpui-pre-apple/0.3.10),
SHA-256 `e97cd068d8134b4e073321b946491760aa1e4511e486084a92e73b9174bff78a`.
The package records Zed revision `08cbb88a152c3751a43e853425a70e9f631a5918`
and Apache-2.0 licensing. See LICENSE-APACHE. The import scopes a build lint,
removes a Windows lint attribute from the shader binding input, and normalizes
shader indentation.

The backport adapts the Metal retirement in [Zed's atlas fix](https://github.com/zed-industries/zed/commit/bedb37f6da7ee27b6d3021137eeecbb0b4a59748)
to the pinned Metal renderer. The atlas removes retired keys immediately and
reclaims their rectangle and page slot after all frames that could sample
them complete. Unique tile IDs let cached scenes skip retired sprites even
after the rectangle is reused.

Remove this source override when OpenLogi adopts a compatible GPUI stack
with the Metal retirement fix and passes the artwork regressions.

Run the renderer regressions on an Apple GPU in a macOS graphical login session.

```sh
cargo test --locked --offline -p gpui-pre-apple -- artwork_ --nocapture
```
