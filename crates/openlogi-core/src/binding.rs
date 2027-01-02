//! Logical mouse button identifiers and the action vocabulary each one can bind
//! to. Lives in `openlogi-core` because the [`config`](crate::config) schema
//! serializes these directly.
//!
//! When [`Action`] gains new variants, keep the existing variant names stable:
//! the TOML config keys/values use the enum variant identifiers verbatim, so
//! renames are migration events.
//!
//! Modules are split by domain so concurrent feature work (new buttons, new
//! actions, defaults, gesture maps) rarely edits the same file.

mod action;
mod action_ring;
mod application_target;
mod button;
mod category;
mod control;
mod defaults;
mod effect;
pub mod flash;
mod g_keys;
mod gaming;
mod gesture;
mod key_combo;
mod modifiers;
mod swipe;
mod value;

#[cfg(test)]
mod tests;

pub use action::{Action, HeldKeys, WorkflowStep};
pub use action_ring::{
    ActionRingConfig, ActionRingEntry, ActionRingIcon, ActionRingLayout, ActionRingSize,
    ActionRingSlot, RingAction, RingActionError,
};
pub use application_target::{ApplicationTarget, ApplicationTargetError};
pub use button::{ButtonId, GridKey, GridSlot, KeypadPage, ParseButtonIdError};
pub use category::Category;
pub use control::{Cid, KNOWN_CONTROLS, KnownControl, UNKNOWN_CONTROL_TRANSLATION_KEY};
#[cfg(feature = "fs")]
pub(crate) use defaults::default_gesture_map;
pub use defaults::{
    default_binding, default_binding_for, default_binding_on, default_gesture_binding,
};
pub use effect::{Effect, MediaKey, MouseButton, NativeAction, Script, ScrollDirection, Shortcut};
pub use flash::{
    AgentButton, AgentButtonHook, FlashBinding, FlashBindingsState, FlashFunction, FlashHost,
    FlashPlan, FlashSync, FlashWrite, MouseButtonNumber, MouseButtonNumberError, ProfileRequest,
    RefusedSlot, SlotIntent,
};
pub use g_keys::{GKey, GKeyProfile, GKeySlot, ModeKey};
pub use gaming::{
    G502_LIGHTSPEED, G700, G903_LIGHTSPEED, GamingButtons, GamingLayout, STANDARD_BUTTONS, Slot,
};
pub use gesture::GestureDirection;
pub use key_combo::{
    KeyCombo, KeyComboParseError, KeyboardUsage, KeyboardUsageError, ModifierHost,
};
pub use modifiers::{BareModifiers, BareModifiersParseError, Modifiers};
pub use swipe::{
    GESTURE_HOLD_FOR_SWIPE, GESTURE_REARM_PAUSE, GESTURE_REPEAT_DISTANCE, GESTURE_SWIPE_DEADZONE,
    GESTURE_SWIPE_THRESHOLD, SwipeAccumulator, detect_swipe,
};
pub use value::{
    Binding, DragHoldBinding, HeldDrag, HeldWheel, LONG_PRESS_THRESHOLD, LongPressBinding,
    WheelHoldBinding,
};
