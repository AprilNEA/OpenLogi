//! Thumb-wheel binding state for one captured session's input dispatcher.
//!
//! Each physical rotation direction owns an independent state machine. Within
//! one direction, continuous scrolling and discrete actions are mutually
//! exclusive states; suppressed input clears either. Changing the effective
//! binding or sensitivity discards progress and cooldown from the previous
//! configuration.

use std::time::{Duration, Instant};

use openlogi_core::binding::{Action, ButtonId};
use openlogi_core::config::ThumbwheelSensitivity;
use openlogi_core::scroll::ScrollDelta;
use openlogi_hid::thumbwheel::WheelResolution;

/// Idle gap after which a partly accumulated discrete action or scroll dead
/// zone is forgotten, so slow intermittent nudges do not eventually cross it.
const ACTION_DECAY: Duration = Duration::from_millis(300);

/// Increments a scroll roll must reach before it moves anything. Resting a
/// thumb on the wheel reports a stray increment or two (MX Master 4, 120 per
/// revolution), which must not scroll.
const SCROLL_DEAD_ZONE: i32 = 3;

/// Pause the wheel must make after a discrete action fires before it can fire
/// again, so one flick triggers once however long it spins.
const ACTION_COOLDOWN: Duration = Duration::from_millis(200);

/// Bound synchronous action dispatch for one captured event.
const MAX_REPEATS_PER_EVENT: i32 = 20;

/// Reversing the physical wheel must not cancel progress already earned in the
/// other direction.
#[derive(Default)]
pub(super) struct WheelAccumulators {
    up: WheelDirection,
    down: WheelDirection,
}

impl WheelAccumulators {
    pub(super) fn advance(
        &mut self,
        rotation: WheelRotation,
        action: &Action,
        scale: ScrollScale,
        now: Instant,
    ) -> WheelOutput {
        let direction = match rotation.direction {
            PhysicalDirection::Up => &mut self.up,
            PhysicalDirection::Down => &mut self.down,
        };
        direction.advance(action, rotation.magnitude, scale, now)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct WheelRotation {
    direction: PhysicalDirection,
    magnitude: i32,
}

impl WheelRotation {
    pub(super) fn from_increments(increments: i16) -> Option<Self> {
        let direction = match increments.cmp(&0) {
            std::cmp::Ordering::Greater => PhysicalDirection::Up,
            std::cmp::Ordering::Less => PhysicalDirection::Down,
            std::cmp::Ordering::Equal => return None,
        };
        Some(Self {
            direction,
            // Convert before `abs` so i16::MIN remains representable.
            magnitude: i32::from(increments).abs(),
        })
    }

    pub(super) const fn button(self) -> ButtonId {
        match self.direction {
            PhysicalDirection::Up => ButtonId::ThumbwheelScrollUp,
            PhysicalDirection::Down => ButtonId::ThumbwheelScrollDown,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PhysicalDirection {
    Up,
    Down,
}

#[derive(Default)]
struct WheelDirection {
    state: WheelState,
}

impl WheelDirection {
    fn advance(
        &mut self,
        action: &Action,
        magnitude: i32,
        scale: ScrollScale,
        now: Instant,
    ) -> WheelOutput {
        if matches!(action, Action::None) {
            self.state = WheelState::Idle;
            return WheelOutput::Idle;
        }
        if let Some(binding) = ScrollBinding::from_action(action) {
            return self.advance_scroll(binding, magnitude, scale, now);
        }
        if let Some(binding) = ZoomBinding::from_action(action) {
            return self.advance_zoom(binding, magnitude, scale);
        }
        self.advance_action(action, magnitude, scale.sensitivity, now)
    }

    fn advance_scroll(
        &mut self,
        binding: ScrollBinding,
        magnitude: i32,
        scale: ScrollScale,
        now: Instant,
    ) -> WheelOutput {
        let context = ScrollContext { binding, scale };
        let held = match &self.state {
            WheelState::Scroll {
                context: previous,
                held,
                last_event,
            } if *previous == context
                && now.saturating_duration_since(*last_event) <= ACTION_DECAY =>
            {
                *held
            }
            _ => 0,
        };
        let rolled = held.saturating_add(magnitude);
        self.state = WheelState::Scroll {
            context,
            held: rolled.min(SCROLL_DEAD_ZONE),
            last_event: now,
        };
        if rolled < SCROLL_DEAD_ZONE {
            return WheelOutput::Idle;
        }
        // The crossing report also releases what the dead zone held back, so
        // a real roll scrolls its full distance.
        let increments = if held < SCROLL_DEAD_ZONE {
            rolled
        } else {
            magnitude
        };
        let distance = f64::from(increments) * scale.per_increment();
        if distance == 0.0 {
            WheelOutput::Idle
        } else {
            binding.output(distance)
        }
    }

    /// Zoom does not take the discrete path: its cooldown would turn a smooth
    /// spin into a few jumps.
    fn advance_zoom(
        &mut self,
        binding: ZoomBinding,
        magnitude: i32,
        scale: ScrollScale,
    ) -> WheelOutput {
        let context = ZoomContext { binding, scale };
        if !matches!(&self.state, WheelState::Zoom(previous) if *previous == context) {
            self.state = WheelState::Zoom(context);
        }
        let ticks = f64::from(magnitude) * scale.zoom_per_increment();
        if ticks == 0.0 {
            WheelOutput::Idle
        } else {
            WheelOutput::Zoom(binding.magnification(ticks))
        }
    }

    /// Progress, decay, and cooldown all belong to the exact action and
    /// sensitivity that earned them.
    fn advance_action(
        &mut self,
        action: &Action,
        magnitude: i32,
        sensitivity: ThumbwheelSensitivity,
        now: Instant,
    ) -> WheelOutput {
        let next_binding = DiscreteBinding {
            action: action.clone(),
            sensitivity,
        };
        let threshold = next_binding.sensitivity.action_threshold();
        let (output, progress) = if is_repeatable(action) {
            let (mut increments, last_event) = match std::mem::take(&mut self.state) {
                WheelState::Action {
                    binding,
                    progress:
                        DiscreteProgress::Repeatable {
                            increments,
                            last_event,
                        },
                } if binding == next_binding => (increments, last_event),
                _ => (0, now),
            };
            if now.saturating_duration_since(last_event) > ACTION_DECAY {
                increments = 0;
            }
            increments += magnitude;
            let repeats = (increments / threshold).min(MAX_REPEATS_PER_EVENT);
            increments %= threshold;
            let output = if repeats > 0 {
                WheelOutput::FireAction(repeats.cast_unsigned())
            } else {
                WheelOutput::Idle
            };
            (
                output,
                DiscreteProgress::Repeatable {
                    increments,
                    last_event: now,
                },
            )
        } else {
            let phase = match std::mem::take(&mut self.state) {
                WheelState::Action {
                    binding,
                    progress: DiscreteProgress::NonRepeatable(phase),
                } if binding == next_binding => phase,
                _ => NonRepeatablePhase::Accumulating {
                    increments: 0,
                    last_event: now,
                },
            };
            let (output, phase) = advance_non_repeatable(phase, magnitude, threshold, now);
            (output, DiscreteProgress::NonRepeatable(phase))
        };
        self.state = WheelState::Action {
            binding: next_binding,
            progress,
        };
        output
    }
}

fn advance_non_repeatable(
    phase: NonRepeatablePhase,
    magnitude: i32,
    threshold: i32,
    now: Instant,
) -> (WheelOutput, NonRepeatablePhase) {
    let phase = match phase {
        NonRepeatablePhase::CoolingDown { last_event } => {
            if now.saturating_duration_since(last_event) < ACTION_COOLDOWN {
                return (
                    WheelOutput::Idle,
                    NonRepeatablePhase::CoolingDown { last_event: now },
                );
            }
            NonRepeatablePhase::Accumulating {
                increments: 0,
                last_event,
            }
        }
        accumulating @ NonRepeatablePhase::Accumulating { .. } => accumulating,
    };

    let NonRepeatablePhase::Accumulating {
        increments,
        last_event,
    } = phase
    else {
        unreachable!("cooldown either holds or re-arms into accumulation");
    };

    let mut increments = if now.saturating_duration_since(last_event) > ACTION_DECAY {
        0
    } else {
        increments
    };
    increments += magnitude;
    if increments >= threshold {
        (
            WheelOutput::FireAction(1),
            NonRepeatablePhase::CoolingDown { last_event: now },
        )
    } else {
        (
            WheelOutput::Idle,
            NonRepeatablePhase::Accumulating {
                increments,
                last_event: now,
            },
        )
    }
}

fn is_repeatable(action: &Action) -> bool {
    matches!(action, Action::VolumeUp | Action::VolumeDown)
}

#[derive(Default)]
enum WheelState {
    #[default]
    Idle,
    /// `held` counts the current roll up to [`SCROLL_DEAD_ZONE`].
    Scroll {
        context: ScrollContext,
        held: i32,
        last_event: Instant,
    },
    Zoom(ZoomContext),
    Action {
        binding: DiscreteBinding,
        progress: DiscreteProgress,
    },
}

enum DiscreteProgress {
    Repeatable {
        increments: i32,
        last_event: Instant,
    },
    NonRepeatable(NonRepeatablePhase),
}

enum NonRepeatablePhase {
    Accumulating {
        increments: i32,
        last_event: Instant,
    },
    CoolingDown {
        last_event: Instant,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ScrollContext {
    binding: ScrollBinding,
    scale: ScrollScale,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ZoomContext {
    binding: ZoomBinding,
    scale: ScrollScale,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ZoomBinding {
    In,
    Out,
}

impl ZoomBinding {
    /// Fraction of the current zoom one full wheel tick applies at 1× sensitivity.
    const PER_TICK: f64 = 0.15;

    const fn from_action(action: &Action) -> Option<Self> {
        match action {
            Action::ZoomIn => Some(Self::In),
            Action::ZoomOut => Some(Self::Out),
            _ => None,
        }
    }

    fn magnification(self, ticks: f64) -> f64 {
        let amount = ticks * Self::PER_TICK;
        match self {
            Self::In => amount,
            Self::Out => -amount,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct DiscreteBinding {
    action: Action,
    sensitivity: ThumbwheelSensitivity,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ScrollBinding {
    Up,
    Down,
    Right,
    Left,
}

impl ScrollBinding {
    fn from_action(action: &Action) -> Option<Self> {
        match action {
            Action::ScrollUp => Some(Self::Up),
            Action::ScrollDown => Some(Self::Down),
            Action::HorizontalScrollRight => Some(Self::Right),
            Action::HorizontalScrollLeft => Some(Self::Left),
            _ => None,
        }
    }

    fn output(self, distance: f64) -> WheelOutput {
        let delta = match self {
            Self::Up => ScrollDelta::wheel_ticks(0.0, distance),
            Self::Down => ScrollDelta::wheel_ticks(0.0, -distance),
            Self::Right => ScrollDelta::wheel_ticks(distance, 0.0),
            Self::Left => ScrollDelta::wheel_ticks(-distance, 0.0),
        };
        WheelOutput::Scroll(delta)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum WheelOutput {
    Idle,
    Scroll(ScrollDelta),
    /// Signed fraction of the current zoom.
    Zoom(f64),
    /// How many times to fire the bound action.
    FireAction(u32),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ScrollScale {
    resolution: WheelResolution,
    sensitivity: ThumbwheelSensitivity,
    /// Separate multiplier for a wheel bound to zoom.
    zoom_sensitivity: ThumbwheelSensitivity,
}

impl ScrollScale {
    pub(super) const fn new(
        resolution: WheelResolution,
        sensitivity: ThumbwheelSensitivity,
        zoom_sensitivity: ThumbwheelSensitivity,
    ) -> Self {
        Self {
            resolution,
            sensitivity,
            zoom_sensitivity,
        }
    }

    /// In native scroll ticks.
    fn per_increment(self) -> f64 {
        self.resolution.native_per_increment() * self.sensitivity.scroll_multiplier()
    }

    /// Rotation one diverted increment contributes for zoom, in the same tick
    /// unit as [`Self::per_increment`] but under the zoom setting.
    ///
    /// Zoom deliberately does not read the scroll multiplier: a user who wants
    /// unhurried horizontal scrolling and fast zoom (or the reverse) cannot
    /// express that through one slider, and binding the wheel to zoom does not
    /// change how its scroll speed should feel if it is rebound later.
    fn zoom_per_increment(self) -> f64 {
        self.resolution.native_per_increment() * self.zoom_sensitivity.scroll_multiplier()
    }
}

#[cfg(test)]
mod tests;
