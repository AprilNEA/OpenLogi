module

public import OpenLogi.LabelLeaders.Model

/-!
# Mouse label leaders: no crossing

Goal: no two leaders on one side cross.

The goal is false for the current Rust code, which orders cards by control height. Controls at
`(200, 5)` and `(100, 10)` on a model 560 high get cards at heights 28 and 96, and their leaders
cross. Fix the card order in `labels_from_hotspots` before proving the goal.
-/
