module

/-!
# Mouse label leaders: model

Where the label cards on one side of the mouse go, and the polyline from each control to its card.

Rust sources, in `crates/openlogi-desktop/src/`:

* `ui/callouts.rs`: `spread_at_offsets` places the cards, `routes_cross` defines a crossing.
* `features/mouse/leader_lines.rs`: `route` draws one leader.
* `features/mouse/geometry.rs`: `labels_from_hotspots` chooses the card order.

The model uses exact numbers instead of `f32`.
-/
