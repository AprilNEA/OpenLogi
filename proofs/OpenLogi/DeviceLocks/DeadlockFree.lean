module

public import OpenLogi.DeviceLocks.Model

/-!
# Device access locks: no deadlock

Goal: for any number of devices, settings, and requests, some waiting request can always proceed,
provided that every holder of a transport turn eventually releases the turn.
-/
