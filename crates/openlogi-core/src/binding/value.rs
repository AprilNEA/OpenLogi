use std::collections::BTreeMap;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::action::Action;
use super::defaults::default_gesture_map;
use super::gesture::GestureDirection;

/// How long a button must stay down before its long action fires.
pub const LONG_PRESS_THRESHOLD: Duration = Duration::from_millis(500);

/// `short` fires only on an ordinary release before the threshold. `long`
/// fires once when the threshold elapses and suppresses `short` for that press.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LongPressBinding {
    short: Action,
    long: Action,
}

impl LongPressBinding {
    /// Pair the release-before-threshold action with the threshold action.
    #[must_use]
    pub const fn new(short: Action, long: Action) -> Self {
        Self { short, long }
    }

    /// Action fired by a normal release before the threshold.
    #[must_use]
    pub const fn short(&self) -> &Action {
        &self.short
    }

    /// Action fired once when the threshold is reached.
    #[must_use]
    pub const fn long(&self) -> &Action {
        &self.long
    }
}

/// Variant identifiers are TOML-stable: renames are migration events.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum HeldWheel {
    /// Turning the wheel away from the user scrolls left, toward the user
    /// scrolls right.
    HorizontalScroll,
}

/// Logi Options+ calls this the virtual thumbwheel. It needs the button to be
/// diverted with HID++ `0x1b04` raw-wheel reporting, which the firmware offers
/// only on some controls.
///
/// `click` fires on release, and only when the wheel did not move while the
/// button was down: a press that scrolled fires nothing else.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WheelHoldBinding {
    click: Action,
    wheel: HeldWheel,
}

impl WheelHoldBinding {
    /// Scroll horizontally while held, and run `click` on a plain click.
    #[must_use]
    pub const fn horizontal_scroll(click: Action) -> Self {
        Self {
            click,
            wheel: HeldWheel::HorizontalScroll,
        }
    }

    /// Action fired by a release when the wheel did not move during the press.
    #[must_use]
    pub const fn click(&self) -> &Action {
        &self.click
    }

    /// What the wheel does while the button is held.
    #[must_use]
    pub const fn wheel(&self) -> HeldWheel {
        self.wheel
    }
}

/// The trackpad gesture a [`DragHoldBinding`] button plays while it is held
/// and the mouse moves.
///
/// Variant identifiers are TOML-stable: renames are migration events.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum HeldDrag {
    /// Content scrolls with the hand, and a sideways drag swipes between pages
    /// where the app supports it.
    TwoFingerSwipe,
    /// Sideways moves between Spaces, up opens Mission Control, down opens App
    /// Exposé, each following the hand.
    ThreeFingerSwipe,
}

/// A button that plays a trackpad gesture while it is held and the mouse
/// moves, and runs `click` on release when the mouse did not drag. It needs the
/// button diverted with HID++ `0x1b04` raw-XY reporting, so the pointer stays
/// put while the hand moves.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DragHoldBinding {
    click: Action,
    drag: HeldDrag,
}

impl DragHoldBinding {
    /// Play `drag` while held, and run `click` on a plain click.
    #[must_use]
    pub const fn new(click: Action, drag: HeldDrag) -> Self {
        Self { click, drag }
    }

    /// Action fired by a release when the mouse did not drag during the press.
    #[must_use]
    pub const fn click(&self) -> &Action {
        &self.click
    }

    /// The gesture the drag plays.
    #[must_use]
    pub const fn drag(&self) -> HeldDrag {
        self.drag
    }
}

/// What a single rebindable [`ButtonId`](crate::binding::ButtonId) does.
///
/// # Serialization
///
/// `#[serde(untagged)]`: [`Single`](Binding::Single) serializes exactly as the
/// bare [`Action`] did before (a string `"BrowserBack"`, or a single-key table
/// for the payload variants), [`Gesture`](Binding::Gesture) serializes as a
/// table keyed by [`GestureDirection`] names (`Up`/`Down`/`Left`/`Right`/
/// `Click`), [`LongPress`](Binding::LongPress) as the structurally distinct
/// `{ short = ..., long = ... }` table, and [`WheelHold`](Binding::WheelHold)
/// as `{ click = ..., wheel = "HorizontalScroll" }`, and
/// [`DragHold`](Binding::DragHold) as `{ click = ..., drag = "TwoFingerSwipe" }`.
///
/// The arms are disambiguated structurally: action variant names and gesture
/// direction names have zero overlap, while a long press requires both
/// lowercase `short` and `long` fields, a wheel hold both lowercase `click`
/// and `wheel` fields, a drag hold both lowercase `click` and `drag` fields,
/// and each rejects unknown fields. The `binding_*` tests guard these routing
/// invariants.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Binding {
    /// One action, fired on press.
    Single(Action),
    /// Per-direction sub-bindings for a button in gesture mode.
    Gesture(BTreeMap<GestureDirection, Action>),
    /// Independent release-before-threshold and threshold actions.
    LongPress(LongPressBinding),
    /// The main wheel scrolls horizontally while the button is held.
    WheelHold(WheelHoldBinding),
    /// A trackpad gesture plays while the button is held and the mouse
    /// moves; a click without movement runs the click action.
    DragHold(DragHoldBinding),
}

impl Binding {
    /// The plain-click action, [`Action::None`] for a gesture without a `Click`.
    /// Lets the click-dispatch path stay binding-shape-agnostic.
    #[must_use]
    pub fn click_action(&self) -> Action {
        match self {
            Binding::Single(action) => action.clone(),
            Binding::Gesture(map) => map
                .get(&GestureDirection::Click)
                .cloned()
                .unwrap_or(Action::None),
            Binding::LongPress(binding) => binding.short().clone(),
            Binding::WheelHold(binding) => binding.click().clone(),
            Binding::DragHold(binding) => binding.click().clone(),
        }
    }

    /// The action a key bound to this shows, or `None` when the key does nothing.
    ///
    /// A [`LongPress`](Binding::LongPress) does something whatever its arms hold;
    /// any other shape does nothing when its click is [`Action::None`], the
    /// "leave native" value.
    #[must_use]
    pub fn key_action(&self) -> Option<Action> {
        match self {
            Binding::LongPress(press) if *press.short() == Action::None => {
                Some(press.long().clone())
            }
            Binding::LongPress(press) => Some(press.short().clone()),
            _ => Some(self.click_action()).filter(|action| *action != Action::None),
        }
    }

    /// Whether this binding drives raw-XY swipe capture.
    #[must_use]
    pub fn is_gesture(&self) -> bool {
        matches!(self, Binding::Gesture(_))
    }

    /// Whether this binding needs the button diverted with raw-wheel reporting.
    #[must_use]
    pub fn is_wheel_hold(&self) -> bool {
        matches!(self, Binding::WheelHold(_))
    }

    /// Whether this binding needs the button diverted with raw-XY reporting to
    /// stream its drag.
    #[must_use]
    pub fn is_drag_hold(&self) -> bool {
        matches!(self, Binding::DragHold(_))
    }

    /// Whether the press decides on release whether its click runs, which only
    /// the shared button runtime can do.
    #[must_use]
    pub fn decides_on_release(&self) -> bool {
        matches!(
            self,
            Binding::LongPress(_) | Binding::WheelHold(_) | Binding::DragHold(_)
        )
    }

    /// Only a plain binding holds the G-Shift layer: the other shapes decide what
    /// the press was after it starts.
    #[must_use]
    pub fn is_gshift(&self) -> bool {
        matches!(self, Binding::Single(Action::GShift))
    }

    /// Promote to a [`Gesture`](Binding::Gesture), keeping the click action. A
    /// long action is discarded because gesture and threshold modes are mutually
    /// exclusive.
    pub fn upgrade_to_gesture(&mut self) {
        let click = match self {
            Binding::Single(action) => action.clone(),
            Binding::LongPress(binding) => binding.short().clone(),
            Binding::WheelHold(binding) => binding.click().clone(),
            Binding::DragHold(binding) => binding.click().clone(),
            Binding::Gesture(_) => return,
        };
        *self = Binding::Gesture(BTreeMap::from([(GestureDirection::Click, click)]));
    }

    /// Demote a gesture to a [`Single`](Binding::Single) of its click action.
    pub fn demote_to_single(&mut self, fallback: Action) {
        if let Binding::Gesture(map) = self {
            let click = map
                .get(&GestureDirection::Click)
                .cloned()
                .unwrap_or(fallback);
            *self = Binding::Single(click);
        }
    }

    /// This binding, its shape kept, with each action it runs replaced by
    /// `f` of it.
    #[must_use]
    pub fn map_actions(self, mut f: impl FnMut(Action) -> Action) -> Self {
        match self {
            Binding::Single(action) => Binding::Single(f(action)),
            Binding::Gesture(map) => Binding::Gesture(
                map.into_iter()
                    .map(|(direction, action)| (direction, f(action)))
                    .collect(),
            ),
            Binding::LongPress(LongPressBinding { short, long }) => {
                Binding::LongPress(LongPressBinding::new(f(short), f(long)))
            }
            Binding::WheelHold(WheelHoldBinding { click, wheel }) => {
                Binding::WheelHold(WheelHoldBinding {
                    click: f(click),
                    wheel,
                })
            }
            Binding::DragHold(DragHoldBinding { click, drag }) => {
                Binding::DragHold(DragHoldBinding::new(f(click), drag))
            }
        }
    }

    /// Gives a button promoted to the gesture role the full five-direction set,
    /// rather than leaving swipe arms the GUI renders as defaults but the runtime
    /// never dispatches.
    pub fn fill_gesture_defaults(&mut self) {
        if let Binding::Gesture(map) = self {
            for (direction, action) in default_gesture_map() {
                map.entry(direction).or_insert(action);
            }
        }
    }
}

impl From<Action> for Binding {
    fn from(action: Action) -> Self {
        Binding::Single(action)
    }
}
