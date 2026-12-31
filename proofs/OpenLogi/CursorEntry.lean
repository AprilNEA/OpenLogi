module

/-!
# Flow cursor entry point

Rust sources, in `crates/openlogi-agent-core/src/flow/`:

* `edge/geometry.rs`: `ExposedEdges`, the display edges that lead off the computer.
* `pointer.rs`: `entry_position`, where an arriving cursor lands.

The model assumes that displays do not overlap, as `edge.rs` states, and uses exact numbers instead
of `f64`.

Goals:

* the entry point lies on a display;
* the entry point is out of reach of every exposed edge, so an arrival cannot start a crossing.
-/
