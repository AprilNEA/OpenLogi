module

/-!
# Momentum glide curve

Rust source: `GlideCurve` in `crates/openlogi-core/src/scroll.rs`. The model uses real numbers
instead of `f64`.

Goals:

* the speed is the derivative of the position;
* the glide covers `start_speed * length` for every shape;
* the distance summed over frames does not depend on the frame times.
-/
