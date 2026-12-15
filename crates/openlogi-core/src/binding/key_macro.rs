//! Timed keyboard macros: the text syntax, its parser, the timeline a macro
//! compiles to, and the conversion from a recording back to text.
//!
//! A macro has exactly one representation: its source text. A hand-written
//! macro, a recorded one, the config file and the agent↔GUI wire all carry
//! that text, and [`KeyMacro`] is the proof that it parsed. `docs/MACROS.md`
//! is the user-facing reference for the syntax.
//!
//! This module is pure: it decides *when* each key edge happens
//! ([`MacroTimeline`]) and leaves posting the edges and waiting between them
//! to `openlogi-inject`.

use std::fmt::{self, Write as _};
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use thiserror::Error;

use super::key_combo::KeyCombo;
use super::modifiers::BareModifiers;

/// How long a `tap` holds its key when neither the step nor a `defaults`
/// line says.
pub const DEFAULT_HOLD: Duration = Duration::from_millis(40);

/// The pause between two key steps when neither the step nor a `defaults`
/// line says.
pub const DEFAULT_DELAY: Duration = Duration::from_millis(50);

/// The longest single hold, delay or wait a macro may name.
pub const MAX_STEP_DURATION: Duration = Duration::from_secs(60);

/// The longest a whole macro may run.
pub const MAX_MACRO_DURATION: Duration = Duration::from_secs(600);

/// The most times one `tap` line may repeat (`x<count>`).
pub const MAX_REPEAT: u32 = 100;

/// The most key edges one macro may post.
pub const MAX_EDGES: usize = 2000;

/// What one macro step presses: a key, with or without modifiers, or
/// modifiers alone.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum MacroKey {
    /// A key chord such as `Up`, `4` or `Ctrl+Shift+P`.
    Chord(KeyCombo),
    /// Modifiers with no ordinary key, such as `Shift`.
    Modifiers(BareModifiers),
}

/// The text is neither a key chord nor a set of modifiers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
#[error("not a key or modifier name")]
pub struct MacroKeyParseError;

impl FromStr for MacroKey {
    type Err = MacroKeyParseError;

    fn from_str(token: &str) -> Result<Self, Self::Err> {
        if let Ok(combo) = token.parse::<KeyCombo>() {
            return Ok(Self::Chord(combo));
        }
        token
            .parse::<BareModifiers>()
            .map(Self::Modifiers)
            .map_err(|_| MacroKeyParseError)
    }
}

impl MacroKey {
    /// Whether this key cannot be pressed while `held` is down: it is the
    /// same key, or a chord of the same ordinary key under other modifiers.
    /// That key is already down, so pressing it again would post nothing.
    /// Modifiers may overlap: `tap Ctrl+A` inside `down Ctrl` is fine.
    fn is_blocked_by(&self, held: &Self) -> bool {
        match (self, held) {
            (Self::Chord(new), Self::Chord(held)) => new.key() == held.key(),
            _ => self == held,
        }
    }
}

impl fmt::Display for MacroKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Chord(combo) => f.write_str(&combo.rendered_label()),
            Self::Modifiers(mods) => f.write_str(&mods.rendered_label()),
        }
    }
}

/// Which edge of a key a [`TimedEdge`] posts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum KeyEdge {
    /// The key goes down.
    Down,
    /// The key comes up.
    Up,
}

/// One key edge and when it happens, measured from the start of the macro.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TimedEdge {
    /// Offset from the start of the macro.
    pub at: Duration,
    /// The key the edge belongs to.
    pub key: MacroKey,
    /// Whether the key goes down or comes up.
    pub edge: KeyEdge,
}

/// Everything a macro does, as absolute offsets from its start.
///
/// The offsets are absolute rather than step-to-step gaps so a player can
/// sleep until each deadline: the time one edge takes to post then shortens
/// the wait before the next instead of pushing every later edge back.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct MacroTimeline {
    edges: Vec<TimedEdge>,
    duration: Duration,
}

impl MacroTimeline {
    /// The key edges in the order they are posted. Offsets never decrease.
    #[must_use]
    pub fn edges(&self) -> &[TimedEdge] {
        &self.edges
    }

    /// How long the macro runs, including a trailing `wait` or `delay=`.
    /// Never shorter than the last edge's offset.
    #[must_use]
    pub const fn duration(&self) -> Duration {
        self.duration
    }
}

/// A parsed, valid macro.
///
/// Compares, hashes and serializes as its source text. Deserializing parses
/// the text, so an invalid macro never becomes a value.
#[derive(Clone, Debug)]
pub struct KeyMacro {
    source: Arc<str>,
    timeline: Arc<MacroTimeline>,
    steps: usize,
}

impl KeyMacro {
    /// The text the macro was parsed from, exactly as written.
    #[must_use]
    pub fn source(&self) -> &str {
        &self.source
    }

    /// The key edges the macro posts and when.
    #[must_use]
    pub fn timeline(&self) -> &MacroTimeline {
        &self.timeline
    }

    /// How many steps the macro has, counting each repeat of a `tap`.
    #[must_use]
    pub const fn step_count(&self) -> usize {
        self.steps
    }

    /// The macro's name: the text of a comment on its first line, if it has
    /// one. `# Reload combo` names the macro "Reload combo".
    #[must_use]
    pub fn title(&self) -> Option<&str> {
        let first = self.source.lines().next()?.trim();
        let title = first.strip_prefix('#')?.trim();
        (!title.is_empty()).then_some(title)
    }

    /// The label a binding to this macro shows.
    #[must_use]
    pub fn label(&self) -> String {
        match self.title() {
            Some(title) => format!("Macro: {title}"),
            None => format!("Macro ({} steps)", self.steps),
        }
    }

    /// Write `edges`, a recording of real key presses, as macro text.
    ///
    /// A key pressed and released with nothing in between becomes one `tap`
    /// line; keys that overlap become separate `down` and `up` lines. Every
    /// line carries the timing that was recorded, so the text plays back what
    /// was pressed and can then be tidied by hand. The time before the first
    /// press is dropped, and a repeated press of a key already down (keyboard
    /// auto-repeat) is ignored. A key still down is released at `end`, when
    /// the recording stopped, on the same clock as the edges. A pause or hold
    /// longer than one step may name is split across `wait` lines.
    ///
    /// Returns an empty string for a recording with no usable press.
    #[must_use]
    pub fn text_from_recording(edges: &[RecordedEdge], end: Duration) -> String {
        recording::to_text(edges, Some(end))
    }

    /// [`Self::text_from_recording`] for a recording still running: a key
    /// that is still down stays a `down` line with no release.
    #[must_use]
    pub fn text_from_unfinished_recording(edges: &[RecordedEdge]) -> String {
        recording::to_text(edges, None)
    }
}

impl PartialEq for KeyMacro {
    fn eq(&self, other: &Self) -> bool {
        self.source == other.source
    }
}

impl Eq for KeyMacro {}

impl std::hash::Hash for KeyMacro {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.source.hash(state);
    }
}

impl Serialize for KeyMacro {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.source)
    }
}

impl<'de> Deserialize<'de> for KeyMacro {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        String::deserialize(deserializer)?
            .parse()
            .map_err(de::Error::custom)
    }
}

impl FromStr for KeyMacro {
    type Err = MacroParseError;

    fn from_str(source: &str) -> Result<Self, Self::Err> {
        let steps = parse::steps(source)?;
        let timeline = parse::timeline(&steps)?;
        Ok(Self {
            source: Arc::from(source),
            timeline: Arc::new(timeline),
            steps: steps.len(),
        })
    }
}

/// One key edge captured while recording.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedEdge {
    /// When the edge happened, on any clock that only moves forward.
    pub at: Duration,
    /// The key that moved.
    pub key: MacroKey,
    /// Whether it went down or came up.
    pub edge: KeyEdge,
}

/// Why macro text is not a macro, and where.
///
/// `line` and `column` are 1-based; `column` and `len` count characters, so
/// an editor can underline the offending text.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[error("line {line}, column {column}: {kind}")]
pub struct MacroParseError {
    /// 1-based line of the offending text.
    pub line: usize,
    /// 1-based character column where it starts.
    pub column: usize,
    /// How many characters it spans; at least 1.
    pub len: usize,
    /// What is wrong with it.
    pub kind: MacroErrorKind,
}

/// What is wrong with a piece of macro text.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum MacroErrorKind {
    /// The text has no step at all.
    #[error("the macro is empty: add a step such as `tap A`")]
    Empty,
    /// A line starts with a word that is not a command.
    #[error("unknown command `{0}`: expected tap, down, up, wait or defaults")]
    UnknownCommand(String),
    /// `tap`, `down` or `up` with no key after it.
    #[error("`{0}` needs a key, such as `{0} A`")]
    MissingKey(&'static str),
    /// A key name the shortcut vocabulary does not know.
    #[error("unknown key `{0}`")]
    UnknownKey(String),
    /// `wait` with no duration after it.
    #[error("`wait` needs a duration, such as `wait 100`")]
    MissingDuration,
    /// A duration that is not a number with an optional `ms` or `s`.
    #[error("`{0}` is not a duration: write milliseconds such as `100`, or `100ms`, or `1.5s`")]
    InvalidDuration(String),
    /// A duration longer than `MAX_STEP_DURATION`.
    #[error("`{0}` is too long: one hold, delay or wait can be 60 s at most")]
    DurationTooLong(String),
    /// A word after the key that is not an option the command takes.
    #[error("`{option}` is not an option of `{command}`: {expected}")]
    UnknownOption {
        /// The offending word.
        option: String,
        /// The command it follows.
        command: &'static str,
        /// What that command accepts.
        expected: &'static str,
    },
    /// The same option twice on one line.
    #[error("`{0}` is set twice on this line")]
    DuplicateOption(&'static str),
    /// A repeat count that is not a whole number from 1 to `MAX_REPEAT`.
    #[error("`{0}` is not a repeat count: write `x2` to `x100`")]
    InvalidRepeat(String),
    /// `defaults` with nothing to set.
    #[error("`defaults` needs `hold=` or `delay=`, such as `defaults hold=40 delay=50`")]
    EmptyDefaults,
    /// More words than the command takes.
    #[error("unexpected `{0}` after the end of the step")]
    TrailingText(String),
    /// `down` or `tap` of a key an earlier `down` still holds.
    #[error("`{0}` is already held down: release it with `up {0}` first")]
    AlreadyHeld(String),
    /// `up` of a key no earlier `down` holds.
    #[error("`{0}` is not held down: `up` needs a matching `down {0}` before it")]
    NotHeld(String),
    /// The macro posts more than `MAX_EDGES` key edges.
    #[error("the macro presses too many keys: 1000 key presses at most")]
    TooManyEdges,
    /// The macro runs longer than `MAX_MACRO_DURATION`.
    #[error("the macro runs too long: 10 minutes at most")]
    TooLong,
}

mod parse {
    //! Text to steps, and steps to a timeline.

    use std::time::Duration;

    use super::{
        DEFAULT_DELAY, DEFAULT_HOLD, KeyEdge, MAX_EDGES, MAX_MACRO_DURATION, MAX_REPEAT,
        MAX_STEP_DURATION, MacroErrorKind, MacroKey, MacroParseError, MacroTimeline, TimedEdge,
    };

    /// A word of one line and where it starts.
    #[derive(Clone, Copy)]
    struct Token<'a> {
        text: &'a str,
        line: usize,
        column: usize,
    }

    impl Token<'_> {
        fn error(self, kind: MacroErrorKind) -> MacroParseError {
            MacroParseError {
                line: self.line,
                column: self.column,
                len: self.text.chars().count().max(1),
                kind,
            }
        }
    }

    /// One step with its own timing filled in from the defaults in effect on
    /// its line. `delay` stays `None` when the line did not set it: whether
    /// the default applies depends on the step that follows.
    pub(super) struct Step {
        kind: StepKind,
        delay: Option<Duration>,
        default_delay: Duration,
        at: (usize, usize, usize),
    }

    enum StepKind {
        Tap { key: MacroKey, hold: Duration },
        Down(MacroKey),
        Up(MacroKey),
        Wait(Duration),
    }

    /// The words of `line`, without its comment. A `#` starts a comment at
    /// the start of the line or after whitespace.
    fn tokens(line: &str, number: usize) -> Vec<Token<'_>> {
        let mut tokens = Vec::new();
        let mut start: Option<(usize, usize)> = None;
        let mut column = 0;
        for (offset, character) in line.char_indices() {
            column += 1;
            if character.is_whitespace() {
                if let Some((from, at)) = start.take() {
                    tokens.push(Token {
                        text: &line[from..offset],
                        line: number,
                        column: at,
                    });
                }
            } else if start.is_none() {
                if character == '#' {
                    return tokens;
                }
                start = Some((offset, column));
            }
        }
        if let Some((from, at)) = start {
            tokens.push(Token {
                text: &line[from..],
                line: number,
                column: at,
            });
        }
        tokens
    }

    /// A duration: whole milliseconds (`100`, `100ms`) or seconds with an
    /// optional fraction down to the millisecond (`2s`, `1.5s`).
    fn duration(token: Token<'_>, text: &str) -> Result<Duration, MacroParseError> {
        let invalid = || token.error(MacroErrorKind::InvalidDuration(text.to_string()));
        let lowercase = text.to_ascii_lowercase();
        let millis =
            if let Some(seconds) = lowercase.strip_suffix('s').filter(|s| !s.ends_with('m')) {
                let (whole, fraction) = seconds.split_once('.').unwrap_or((seconds, ""));
                if whole.is_empty()
                    || fraction.len() > 3
                    || !whole.bytes().all(|b| b.is_ascii_digit())
                    || !fraction.bytes().all(|b| b.is_ascii_digit())
                    || (seconds.contains('.') && fraction.is_empty())
                {
                    return Err(invalid());
                }
                let whole: u64 = whole.parse().map_err(|_| invalid())?;
                // Right-pad the fraction to milliseconds: `.5` is 500 ms.
                let fraction: u64 = format!("{fraction:0<3}").parse().map_err(|_| invalid())?;
                whole
                    .checked_mul(1000)
                    .and_then(|ms| ms.checked_add(fraction))
                    .ok_or_else(invalid)?
            } else {
                let digits = lowercase.strip_suffix("ms").unwrap_or(&lowercase);
                if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(invalid());
                }
                digits.parse().map_err(|_| invalid())?
            };
        let duration = Duration::from_millis(millis);
        if duration > MAX_STEP_DURATION {
            return Err(token.error(MacroErrorKind::DurationTooLong(text.to_string())));
        }
        Ok(duration)
    }

    /// The options that may follow a command's key.
    #[derive(Default)]
    struct Options {
        hold: Option<Duration>,
        delay: Option<Duration>,
        repeat: Option<u32>,
    }

    /// Which options a command takes, and how its error names them.
    #[derive(Clone, Copy)]
    struct Accepts {
        command: &'static str,
        hold: bool,
        repeat: bool,
        expected: &'static str,
    }

    const TAP: Accepts = Accepts {
        command: "tap",
        hold: true,
        repeat: true,
        expected: "expected hold=<time>, delay=<time> or x<count>",
    };
    const DOWN: Accepts = Accepts {
        command: "down",
        hold: false,
        repeat: false,
        expected: "expected delay=<time>",
    };
    const UP: Accepts = Accepts {
        command: "up",
        hold: false,
        repeat: false,
        expected: "expected delay=<time>",
    };
    const DEFAULTS: Accepts = Accepts {
        command: "defaults",
        hold: true,
        repeat: false,
        expected: "expected hold=<time> or delay=<time>",
    };

    fn options(tokens: &[Token<'_>], accepts: Accepts) -> Result<Options, MacroParseError> {
        let mut options = Options::default();
        for &token in tokens {
            let unknown = || {
                token.error(MacroErrorKind::UnknownOption {
                    option: token.text.to_string(),
                    command: accepts.command,
                    expected: accepts.expected,
                })
            };
            let lowercase = token.text.to_ascii_lowercase();
            if let Some((name, value)) = lowercase.split_once('=') {
                let (slot, name) = match name {
                    "hold" if accepts.hold => (&mut options.hold, "hold"),
                    "delay" => (&mut options.delay, "delay"),
                    _ => return Err(unknown()),
                };
                if slot.is_some() {
                    return Err(token.error(MacroErrorKind::DuplicateOption(name)));
                }
                *slot = Some(duration(token, value)?);
            } else if let Some(count) = lowercase.strip_prefix('x').filter(|_| accepts.repeat) {
                if options.repeat.is_some() {
                    return Err(token.error(MacroErrorKind::DuplicateOption("the repeat count")));
                }
                let count = count
                    .parse::<u32>()
                    .ok()
                    .filter(|count| (1..=MAX_REPEAT).contains(count))
                    .ok_or_else(|| {
                        token.error(MacroErrorKind::InvalidRepeat(token.text.to_string()))
                    })?;
                options.repeat = Some(count);
            } else {
                return Err(unknown());
            }
        }
        Ok(options)
    }

    /// The key a `tap`, `down` or `up` names, and the words after it.
    fn key<'a, 't>(
        command: Token<'a>,
        name: &'static str,
        rest: &'t [Token<'a>],
    ) -> Result<(Token<'a>, MacroKey, &'t [Token<'a>]), MacroParseError> {
        let Some((&token, rest)) = rest.split_first() else {
            return Err(command.error(MacroErrorKind::MissingKey(name)));
        };
        let key = token
            .text
            .parse::<MacroKey>()
            .map_err(|_| token.error(MacroErrorKind::UnknownKey(token.text.to_string())))?;
        Ok((token, key, rest))
    }

    /// How long a `wait` line waits: its one word, a duration.
    fn wait(command: Token<'_>, rest: &[Token<'_>]) -> Result<Duration, MacroParseError> {
        let Some((&token, rest)) = rest.split_first() else {
            return Err(command.error(MacroErrorKind::MissingDuration));
        };
        let wait = duration(token, token.text)?;
        if let Some(extra) = rest.first() {
            return Err(extra.error(MacroErrorKind::TrailingText(extra.text.to_string())));
        }
        Ok(wait)
    }

    /// Parse `source` into its steps, checking that every `up` has its
    /// `down` and no key is pressed while it is already held.
    pub(super) fn steps(source: &str) -> Result<Vec<Step>, MacroParseError> {
        let mut steps = Vec::new();
        let mut held: Vec<MacroKey> = Vec::new();
        let mut default_hold = DEFAULT_HOLD;
        let mut default_delay = DEFAULT_DELAY;
        // Key edges the steps so far post. Counted here, as each line is
        // read, so text far over the limit is refused at the line that
        // crosses it instead of being expanded in full first.
        let mut edges = 0usize;
        for (index, line) in source.lines().enumerate() {
            let tokens = tokens(line, index + 1);
            let Some((&command, rest)) = tokens.split_first() else {
                continue;
            };
            let mut count = |added: usize| {
                edges = edges.saturating_add(added);
                if edges > MAX_EDGES {
                    Err(command.error(MacroErrorKind::TooManyEdges))
                } else {
                    Ok(())
                }
            };
            let mut push = |kind, delay, token: Token<'_>| {
                steps.push(Step {
                    kind,
                    delay,
                    default_delay,
                    at: (token.line, token.column, token.text.chars().count().max(1)),
                });
            };
            match command.text.to_ascii_lowercase().as_str() {
                "tap" => {
                    let (token, key, rest) = key(command, "tap", rest)?;
                    let options = options(rest, TAP)?;
                    if let Some(held) = held.iter().find(|held| key.is_blocked_by(held)) {
                        return Err(token.error(MacroErrorKind::AlreadyHeld(held.to_string())));
                    }
                    let tap_hold = options.hold.unwrap_or(default_hold);
                    let repeat = options.repeat.unwrap_or(1);
                    count(2 * repeat as usize)?;
                    for _ in 0..repeat {
                        push(
                            StepKind::Tap {
                                key: key.clone(),
                                hold: tap_hold,
                            },
                            options.delay,
                            command,
                        );
                    }
                }
                "down" => {
                    let (token, key, rest) = key(command, "down", rest)?;
                    let options = options(rest, DOWN)?;
                    if let Some(held) = held.iter().find(|held| key.is_blocked_by(held)) {
                        return Err(token.error(MacroErrorKind::AlreadyHeld(held.to_string())));
                    }
                    count(1)?;
                    held.push(key.clone());
                    push(StepKind::Down(key), options.delay, command);
                }
                "up" => {
                    let (token, key, rest) = key(command, "up", rest)?;
                    let options = options(rest, UP)?;
                    let Some(position) = held.iter().position(|held| *held == key) else {
                        return Err(token.error(MacroErrorKind::NotHeld(key.to_string())));
                    };
                    count(1)?;
                    held.remove(position);
                    push(StepKind::Up(key), options.delay, command);
                }
                "wait" => push(StepKind::Wait(wait(command, rest)?), None, command),
                "defaults" => {
                    let options = options(rest, DEFAULTS)?;
                    if options.hold.is_none() && options.delay.is_none() {
                        return Err(command.error(MacroErrorKind::EmptyDefaults));
                    }
                    default_hold = options.hold.unwrap_or(default_hold);
                    default_delay = options.delay.unwrap_or(default_delay);
                }
                _ => {
                    return Err(
                        command.error(MacroErrorKind::UnknownCommand(command.text.to_string()))
                    );
                }
            }
        }
        if steps.is_empty() {
            return Err(MacroParseError {
                line: 1,
                column: 1,
                len: 1,
                kind: MacroErrorKind::Empty,
            });
        }
        Ok(steps)
    }

    /// Lay `steps` out on one clock.
    ///
    /// A key step is followed by its delay. A delay the line did not set is
    /// the default, and the default fills only a gap nothing else fills: it
    /// is left out before a `wait`, which names the gap itself, and after
    /// the last step, where nothing follows. Keys still held at the end are
    /// released there, last pressed first.
    pub(super) fn timeline(steps: &[Step]) -> Result<MacroTimeline, MacroParseError> {
        let mut edges = Vec::new();
        let mut held: Vec<MacroKey> = Vec::new();
        let mut now = Duration::ZERO;
        let last = steps.last().map_or((1, 1, 1), |step| step.at);
        let error = |(line, column, len), kind| MacroParseError {
            line,
            column,
            len,
            kind,
        };
        for (index, step) in steps.iter().enumerate() {
            let gap_is_named = matches!(
                steps.get(index + 1),
                None | Some(Step {
                    kind: StepKind::Wait(_),
                    ..
                })
            );
            let delay = step.delay.unwrap_or(if gap_is_named {
                Duration::ZERO
            } else {
                step.default_delay
            });
            let mut edge = |at, key: &MacroKey, edge| {
                edges.push(TimedEdge {
                    at,
                    key: key.clone(),
                    edge,
                });
            };
            match &step.kind {
                StepKind::Tap { key, hold } => {
                    edge(now, key, KeyEdge::Down);
                    now += *hold;
                    edge(now, key, KeyEdge::Up);
                    now += delay;
                }
                StepKind::Down(key) => {
                    edge(now, key, KeyEdge::Down);
                    held.push(key.clone());
                    now += delay;
                }
                StepKind::Up(key) => {
                    edge(now, key, KeyEdge::Up);
                    held.retain(|held| held != key);
                    now += delay;
                }
                StepKind::Wait(wait) => now += *wait,
            }
            if edges.len() > MAX_EDGES {
                return Err(error(step.at, MacroErrorKind::TooManyEdges));
            }
            if now > MAX_MACRO_DURATION {
                return Err(error(step.at, MacroErrorKind::TooLong));
            }
        }
        for key in held.into_iter().rev() {
            edges.push(TimedEdge {
                at: now,
                key,
                edge: KeyEdge::Up,
            });
        }
        if edges.len() > MAX_EDGES {
            return Err(error(last, MacroErrorKind::TooManyEdges));
        }
        Ok(MacroTimeline {
            edges,
            duration: now,
        })
    }
}

/// The longest duration the syntax accepts in one place.
const MAX_STEP_MILLIS: u128 = MAX_STEP_DURATION.as_millis();

/// Whole milliseconds, rounded to nearest.
fn millis(duration: Duration) -> u128 {
    (duration.as_micros() + 500) / 1000
}

/// Writes macro text line by line, for a macro that comes from timings rather
/// than from a keyboard: a recording, or an import.
///
/// It owns how a pause is written. One line can name 60 seconds at most, so a
/// longer pause goes on in `wait` lines of its own.
#[derive(Debug, Default)]
pub struct MacroWriter {
    text: String,
}

impl MacroWriter {
    /// Write the key step `step`, such as `tap Ctrl+C hold=40`, and the
    /// `pause` after it. `None` writes no delay, which is right only for the
    /// last step: anywhere else the syntax's default delay would apply.
    pub fn key(&mut self, step: &str, pause: Option<Duration>) {
        self.text.push_str(step);
        let mut rest = 0;
        if let Some(pause) = pause {
            let pause = bounded(pause);
            let delay = pause.min(MAX_STEP_MILLIS);
            // Writing to a `String` cannot fail.
            let _ = write!(self.text, " delay={delay}");
            rest = pause - delay;
        }
        self.text.push('\n');
        self.waits(rest);
    }

    /// Write a pause that follows no key step. A pause of zero writes nothing.
    pub fn wait(&mut self, pause: Duration) {
        self.waits(bounded(pause));
    }

    /// The text written so far, one step on each line.
    #[must_use]
    pub fn into_text(self) -> String {
        self.text
    }

    fn waits(&mut self, mut rest: u128) {
        while rest > 0 {
            let wait = rest.min(MAX_STEP_MILLIS);
            let _ = writeln!(self.text, "wait {wait}");
            rest -= wait;
        }
    }
}

/// `pause` in milliseconds, held to just over what a whole macro may last: a
/// longer one is refused by the parser all the same, without first being
/// written out as any number of lines.
fn bounded(pause: Duration) -> u128 {
    millis(pause).min(MAX_MACRO_DURATION.as_millis() + 1)
}

mod recording {
    //! A recording of key edges to macro text.

    use std::time::Duration;

    use super::{KeyEdge, MAX_STEP_MILLIS, MacroKey, MacroWriter, RecordedEdge, millis};

    /// `edges` in time order with the edges a macro cannot express removed:
    /// a press of a key already down, a release of a key that is not down.
    /// Keys still down get a release at `end`, or none while there is no end.
    fn balanced(edges: &[RecordedEdge], end: Option<Duration>) -> Vec<RecordedEdge> {
        let mut ordered: Vec<&RecordedEdge> = edges.iter().collect();
        ordered.sort_by_key(|edge| edge.at);
        let mut held: Vec<MacroKey> = Vec::new();
        let mut kept = Vec::with_capacity(ordered.len());
        for edge in ordered {
            let position = held.iter().position(|key| *key == edge.key);
            match (edge.edge, position) {
                (KeyEdge::Down, None) => held.push(edge.key.clone()),
                (KeyEdge::Up, Some(position)) => {
                    held.remove(position);
                }
                (KeyEdge::Down, Some(_)) | (KeyEdge::Up, None) => continue,
            }
            kept.push(edge.clone());
        }
        if let (Some(end), Some(last)) = (end, kept.last().map(|edge| edge.at)) {
            let end = end.max(last);
            for key in held.into_iter().rev() {
                kept.push(RecordedEdge {
                    at: end,
                    key,
                    edge: KeyEdge::Up,
                });
            }
        }
        kept
    }

    pub(super) fn to_text(edges: &[RecordedEdge], end: Option<Duration>) -> String {
        let edges = balanced(edges, end);
        let mut text = MacroWriter::default();
        let mut index = 0;
        while let Some(edge) = edges.get(index) {
            // A press whose own release is the very next edge is a tap, unless
            // the hold is longer than one `hold=` can say.
            let tap = edges
                .get(index + 1)
                .filter(|next| edge.edge == KeyEdge::Down && next.key == edge.key)
                .map(|release| (release, millis(release.at.saturating_sub(edge.at)).max(1)))
                .filter(|(_, hold)| *hold <= MAX_STEP_MILLIS);
            let (line, end, consumed) = if let Some((release, hold)) = tap {
                (format!("tap {} hold={hold}", edge.key), release.at, 2)
            } else {
                let command = match edge.edge {
                    KeyEdge::Down => "down",
                    KeyEdge::Up => "up",
                };
                (format!("{command} {}", edge.key), edge.at, 1)
            };
            index += consumed;
            // The gap to the next step is always written, zero included: an
            // unwritten delay would play back as the default instead.
            let gap = edges.get(index).map(|next| next.at.saturating_sub(end));
            text.key(&line, gap);
        }
        text.into_text()
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use super::*;

    fn parse(source: &str) -> KeyMacro {
        source
            .parse()
            .unwrap_or_else(|error| panic!("{source:?} should parse: {error}"))
    }

    fn error(source: &str) -> MacroParseError {
        source
            .parse::<KeyMacro>()
            .expect_err("the macro should be rejected")
    }

    fn key(name: &str) -> MacroKey {
        name.parse().expect("a valid key")
    }

    /// The timeline as `(offset in ms, key, edge)` rows.
    fn rows(source: &str) -> Vec<(u64, String, KeyEdge)> {
        parse(source)
            .timeline()
            .edges()
            .iter()
            .map(|edge| {
                (
                    u64::try_from(edge.at.as_millis()).expect("fits"),
                    edge.key.to_string(),
                    edge.edge,
                )
            })
            .collect()
    }

    fn down(at: u64, key: &str) -> (u64, String, KeyEdge) {
        (at, key.to_string(), KeyEdge::Down)
    }

    fn up(at: u64, key: &str) -> (u64, String, KeyEdge) {
        (at, key.to_string(), KeyEdge::Up)
    }

    /// The text of a recording that stopped at its last edge.
    fn text_of(edges: &[RecordedEdge]) -> String {
        KeyMacro::text_from_recording(edges, Duration::ZERO)
    }

    fn duration_ms(source: &str) -> u128 {
        parse(source).timeline().duration().as_millis()
    }

    #[test]
    fn a_tap_holds_for_the_default_and_the_default_delay_separates_taps() {
        assert_eq!(
            rows("tap 4\ntap Up"),
            [down(0, "4"), up(40, "4"), down(90, "Up"), up(130, "Up")]
        );
    }

    #[test]
    fn a_step_overrides_hold_and_delay() {
        assert_eq!(
            rows("tap A hold=100 delay=7\ntap B hold=1"),
            [down(0, "A"), up(100, "A"), down(107, "B"), up(108, "B")]
        );
    }

    #[test]
    fn defaults_apply_from_their_line_on_and_keep_what_they_do_not_set() {
        assert_eq!(
            rows("tap A\ndefaults hold=10\ntap B\ndefaults delay=5\ntap C\ntap D"),
            [
                down(0, "A"),
                up(40, "A"),
                down(90, "B"),
                up(100, "B"),
                // B was parsed under the 50 ms default delay.
                down(150, "C"),
                up(160, "C"),
                down(165, "D"),
                up(175, "D"),
            ]
        );
    }

    #[test]
    fn a_wait_names_the_gap_so_the_default_delay_is_left_out_before_it() {
        assert_eq!(
            rows("tap 4\nwait 100\ntap Up"),
            [down(0, "4"), up(40, "4"), down(140, "Up"), up(180, "Up")]
        );
    }

    #[test]
    fn a_delay_written_on_the_step_adds_to_a_following_wait() {
        assert_eq!(
            rows("tap 4 delay=25\nwait 100\ntap Up"),
            [down(0, "4"), up(40, "4"), down(165, "Up"), up(205, "Up")]
        );
    }

    #[test]
    fn nothing_follows_the_last_step_unless_it_is_written() {
        assert_eq!(duration_ms("tap A"), 40);
        assert_eq!(duration_ms("tap A delay=300"), 340);
        assert_eq!(duration_ms("tap A\nwait 1s"), 1040);
    }

    #[test]
    fn a_repeat_count_taps_again_with_the_delay_between() {
        assert_eq!(
            rows("tap Down x3 hold=10 delay=20"),
            [
                down(0, "Down"),
                up(10, "Down"),
                down(30, "Down"),
                up(40, "Down"),
                down(60, "Down"),
                up(70, "Down"),
            ]
        );
        assert_eq!(parse("tap Down x3").step_count(), 3);
    }

    #[test]
    fn down_and_up_hold_a_key_across_other_steps() {
        assert_eq!(
            rows("down Shift delay=10\ntap A hold=20 delay=10\nup Shift"),
            [
                down(0, "Shift"),
                down(10, "A"),
                up(30, "A"),
                up(40, "Shift"),
            ]
        );
    }

    #[test]
    fn keys_left_down_are_released_at_the_end_last_pressed_first() {
        assert_eq!(
            rows("down Ctrl delay=0\ndown A\nwait 30"),
            [down(0, "Ctrl"), down(0, "A"), up(30, "A"), up(30, "Ctrl")]
        );
    }

    #[test]
    fn durations_take_milliseconds_or_seconds() {
        assert_eq!(duration_ms("wait 250\ntap A hold=1"), 251);
        assert_eq!(duration_ms("wait 250ms\ntap A hold=1"), 251);
        assert_eq!(duration_ms("wait 2s\ntap A hold=1"), 2001);
        assert_eq!(duration_ms("wait 1.5s\ntap A hold=1"), 1501);
        assert_eq!(duration_ms("wait 0.025S\ntap A hold=1"), 26);
        assert_eq!(duration_ms("wait 60s\ntap A hold=1"), 60_001);
    }

    #[test]
    fn commands_and_options_ignore_case_and_comments_and_blank_lines_are_skipped() {
        assert_eq!(
            rows("# Reload\n\n  TAP a HOLD=10   # first\n\tTap ctrl+shift+p"),
            [
                down(0, "A"),
                up(10, "A"),
                down(60, "Ctrl+Shift+P"),
                up(100, "Ctrl+Shift+P"),
            ]
        );
    }

    #[test]
    fn a_comment_on_the_first_line_names_the_macro() {
        let named = parse("#  Reload combo \ntap R");
        assert_eq!(named.title(), Some("Reload combo"));
        assert_eq!(named.label(), "Macro: Reload combo");
        let unnamed = parse("tap R\n# not a title\ntap T");
        assert_eq!(unnamed.title(), None);
        assert_eq!(unnamed.label(), "Macro (2 steps)");
    }

    #[test]
    fn errors_name_the_line_and_column_of_the_offending_word() {
        let unknown_key = error("tap A\n  tap Bogus hold=10");
        assert_eq!(
            (unknown_key.line, unknown_key.column, unknown_key.len),
            (2, 7, 5)
        );
        assert_eq!(unknown_key.kind, MacroErrorKind::UnknownKey("Bogus".into()));
        assert_eq!(
            unknown_key.to_string(),
            "line 2, column 7: unknown key `Bogus`"
        );

        let option = error("tap A hold=10 hold=20");
        assert_eq!((option.line, option.column, option.len), (1, 15, 7));
        assert_eq!(option.kind, MacroErrorKind::DuplicateOption("hold"));
    }

    #[test]
    fn columns_count_characters_not_bytes() {
        let after_wide = error("tap A # ü\ntäp B");
        assert_eq!(
            (after_wide.line, after_wide.column, after_wide.len),
            (2, 1, 3)
        );
        let tabbed = error("\ttap A x0");
        assert_eq!((tabbed.column, tabbed.len), (8, 2));
    }

    #[test]
    fn every_malformed_line_is_rejected_with_its_reason() {
        use MacroErrorKind as Kind;
        assert_eq!(error("").kind, Kind::Empty);
        assert_eq!(
            error("# only a comment\n\ndefaults hold=5").kind,
            Kind::Empty
        );
        assert_eq!(error("press A").kind, Kind::UnknownCommand("press".into()));
        assert_eq!(error("tap").kind, Kind::MissingKey("tap"));
        assert_eq!(error("down").kind, Kind::MissingKey("down"));
        assert_eq!(error("up").kind, Kind::MissingKey("up"));
        assert_eq!(
            error("tap A B").kind.to_string(),
            "`B` is not an option of `tap`: expected hold=<time>, delay=<time> or x<count>"
        );
        assert_matches!(
            error("down A hold=5").kind,
            Kind::UnknownOption {
                command: "down",
                ..
            }
        );
        assert_matches!(
            error("down A x2").kind,
            Kind::UnknownOption {
                command: "down",
                ..
            }
        );
        assert_matches!(
            error("defaults x2").kind,
            Kind::UnknownOption {
                command: "defaults",
                ..
            }
        );
        assert_eq!(error("defaults").kind, Kind::EmptyDefaults);
        assert_eq!(error("wait").kind, Kind::MissingDuration);
        assert_eq!(error("wait 10 20").kind, Kind::TrailingText("20".into()));
        assert_eq!(error("tap A x0").kind, Kind::InvalidRepeat("x0".into()));
        assert_eq!(error("tap A x101").kind, Kind::InvalidRepeat("x101".into()));
        assert_eq!(
            error("tap A x2 x3").kind,
            Kind::DuplicateOption("the repeat count")
        );
        for bad in [
            "abc", "-5", "1.5", "1.5ms", "1.2345s", ".5s", "1.s", "s", "ms", "5m",
        ] {
            assert_eq!(
                error(&format!("wait {bad}")).kind,
                Kind::InvalidDuration(bad.into()),
                "{bad}"
            );
        }
        assert_eq!(
            error("wait 60001").kind,
            Kind::DurationTooLong("60001".into())
        );
        assert_eq!(
            error("tap A hold=61s").kind,
            Kind::DurationTooLong("61s".into())
        );
    }

    #[test]
    fn held_keys_are_checked_while_parsing() {
        use MacroErrorKind as Kind;
        assert_eq!(error("up Shift").kind, Kind::NotHeld("Shift".into()));
        assert_eq!(error("down A\nup A\nup A").kind, Kind::NotHeld("A".into()));
        let twice = error("down A\ndown a");
        assert_eq!(twice.kind, Kind::AlreadyHeld("A".into()));
        assert_eq!((twice.line, twice.column), (2, 6));
        assert_eq!(error("down A\ntap A").kind, Kind::AlreadyHeld("A".into()));
        // A modifier held alone does not stop a chord that uses it.
        parse("down Shift\ntap Shift+A\nup Shift");
    }

    #[test]
    fn a_macro_that_is_too_long_or_presses_too_much_is_rejected() {
        let long = "wait 60s\n".repeat(10) + "wait 1\ntap A";
        assert_eq!(error(&long).kind, MacroErrorKind::TooLong);
        let many = "tap A x100 hold=1 delay=0\n".repeat(11);
        let rejected = error(&many);
        assert_eq!(rejected.kind, MacroErrorKind::TooManyEdges);
        assert_eq!(rejected.line, 11);
        parse(&"tap A x100 hold=1 delay=0\n".repeat(10));
    }

    /// The limit is enforced as lines are read: the line that crosses it is
    /// the error, and nothing after it is expanded or even looked at.
    #[test]
    fn the_edge_limit_stops_parsing_at_the_line_that_crosses_it() {
        let flood = "tap A x100\n".repeat(10_000) + "not a command";
        let rejected = error(&flood);
        assert_eq!(rejected.kind, MacroErrorKind::TooManyEdges);
        assert_eq!((rejected.line, rejected.column), (11, 1));
        // Held keys count as they go down, before their releases are known.
        let held = "tap A x100\n".repeat(10) + "down B";
        assert_eq!(error(&held).kind, MacroErrorKind::TooManyEdges);
    }

    /// A TOML document needs a table at its root.
    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct Stored {
        key_macro: KeyMacro,
    }

    #[test]
    fn a_macro_is_stored_as_its_source_text() {
        let source = "# Reload
tap 4
wait 100
tap Up x4
";
        let parsed = parse(source);
        assert_eq!(parsed.source(), source);
        let stored = toml::to_string(&Stored {
            key_macro: parsed.clone(),
        })
        .expect("serializes");
        let table: toml::Table = toml::from_str(&stored).expect("valid TOML");
        assert_eq!(table["key_macro"].as_str(), Some(source));
        let back: Stored = toml::from_str(&stored).expect("deserializes");
        assert_eq!(back.key_macro, parsed);
        assert_eq!(back.key_macro.timeline(), parsed.timeline());
    }

    #[test]
    fn deserializing_invalid_text_fails_with_the_position() {
        let failure = toml::from_str::<Stored>(r#"key_macro = "tap A\nhop B""#)
            .expect_err("invalid macro text must not deserialize");
        assert!(
            failure
                .to_string()
                .contains("line 2, column 1: unknown command `hop`"),
            "{failure}"
        );
    }

    fn recorded(at_micros: u64, name: &str, edge: KeyEdge) -> RecordedEdge {
        RecordedEdge {
            at: Duration::from_micros(at_micros),
            key: key(name),
            edge,
        }
    }

    #[test]
    fn a_recording_of_separate_presses_becomes_taps_with_their_timings() {
        use KeyEdge::{Down, Up};
        let text = text_of(&[
            // The clock's starting point is arbitrary: only gaps are kept.
            recorded(5_000_000, "4", Down),
            recorded(5_041_400, "4", Up),
            recorded(5_145_600, "Up", Down),
            recorded(5_180_000, "Up", Up),
            recorded(5_230_499, "Up", Down),
            recorded(5_265_000, "Up", Up),
        ]);
        assert_eq!(
            text,
            "tap 4 hold=41 delay=104\ntap Up hold=34 delay=50\ntap Up hold=35\n"
        );
    }

    #[test]
    fn overlapping_keys_are_recorded_as_down_and_up() {
        use KeyEdge::{Down, Up};
        let text = text_of(&[
            recorded(0, "Shift", Down),
            recorded(20_000, "A", Down),
            recorded(60_000, "A", Up),
            recorded(60_000, "B", Down),
            recorded(90_000, "Shift", Up),
            recorded(120_000, "B", Up),
        ]);
        assert_eq!(
            text,
            "down Shift delay=20\ntap A hold=40 delay=0\ndown B delay=30\nup Shift delay=30\nup B\n"
        );
    }

    #[test]
    fn a_recording_drops_auto_repeat_and_stray_releases_and_releases_what_is_left() {
        use KeyEdge::{Down, Up};
        let text = text_of(&[
            recorded(0, "B", Up),
            recorded(10_000, "A", Down),
            recorded(510_000, "A", Down),
            recorded(540_000, "A", Down),
            recorded(600_000, "A", Up),
            recorded(700_000, "Ctrl", Down),
        ]);
        assert_eq!(text, "tap A hold=590 delay=100\ntap Ctrl hold=1\n");
        assert_eq!(text_of(&[]), "");
        assert_eq!(text_of(&[recorded(0, "A", Up)]), "");
    }

    #[test]
    fn a_key_still_down_is_released_when_the_recording_stops_and_not_before() {
        let edges = [recorded(1_000_000, "A", KeyEdge::Down)];
        assert_eq!(KeyMacro::text_from_unfinished_recording(&edges), "down A\n");
        assert_eq!(
            KeyMacro::text_from_recording(&edges, Duration::from_secs(3)),
            "tap A hold=2000\n"
        );
    }

    #[test]
    fn a_recording_is_sorted_and_long_gaps_and_holds_are_split() {
        use KeyEdge::{Down, Up};
        let text = text_of(&[
            recorded(150_000_000, "B", Down),
            recorded(30_000, "A", Up),
            recorded(0, "A", Down),
            recorded(220_000_000, "B", Up),
        ]);
        assert_eq!(
            text,
            "tap A hold=30 delay=60000\nwait 60000\nwait 29970\n\
             down B delay=60000\nwait 10000\nup B\n"
        );
        assert_eq!(
            rows(&text),
            [
                down(0, "A"),
                up(30, "A"),
                down(150_000, "B"),
                up(220_000, "B")
            ]
        );
    }

    #[test]
    fn an_absurd_pause_is_refused_without_being_written_out() {
        let mut text = MacroWriter::default();
        text.wait(Duration::ZERO);
        text.key("tap A", Some(Duration::from_millis(u64::MAX)));
        let text = text.into_text();
        assert!(
            text.starts_with("tap A delay=60000\nwait 60000\n"),
            "{text}"
        );
        assert!(text.lines().count() < 20);
        assert_eq!(error(&text).kind, MacroErrorKind::TooLong);
    }

    #[test]
    fn a_key_already_down_cannot_be_pressed_again_under_other_modifiers() {
        for source in [
            "down A\ntap Ctrl+A",
            "down A\ndown Ctrl+A",
            "down Ctrl+A\ntap A",
        ] {
            assert_matches!(
                error(source).kind,
                MacroErrorKind::AlreadyHeld(_),
                "{source}"
            );
        }
        // Sharing a modifier is what `down Ctrl` is for.
        parse("down Ctrl\ntap Ctrl+A\ntap A");
        parse("down Ctrl+A\ntap Ctrl+B");
        parse("down A\nup A\ntap Ctrl+A");
    }

    /// The property that makes "one format" true: text written from a
    /// recording parses, and plays back the edges that were recorded.
    #[test]
    fn recorded_text_parses_back_to_the_recorded_timeline() {
        use KeyEdge::{Down, Up};
        let recording = [
            recorded(1_000_000, "4", Down),
            recorded(1_040_000, "4", Up),
            recorded(1_140_000, "Shift", Down),
            recorded(1_150_000, "Up", Down),
            recorded(1_190_000, "Up", Up),
            recorded(1_190_000, "Left", Down),
            recorded(1_230_000, "Shift", Up),
            recorded(1_260_000, "Left", Up),
        ];
        let text = text_of(&recording);
        let timeline: Vec<_> = parse(&text)
            .timeline()
            .edges()
            .iter()
            .map(|edge| (edge.at, edge.key.clone(), edge.edge))
            .collect();
        let expected: Vec<_> = recording
            .iter()
            .map(|edge| {
                (
                    edge.at.saturating_sub(Duration::from_secs(1)),
                    edge.key.clone(),
                    edge.edge,
                )
            })
            .collect();
        assert_eq!(timeline, expected);
    }

    /// The examples in `docs/MACROS.md` are macros, with the timing the
    /// document promises.
    #[test]
    fn documented_examples_parse() {
        let slot: KeyMacro = "# Open slot 4, then step right four times
tap 4
wait 100
TAP Right x4 Delay=50"
            .parse()
            .expect("the introductory example");
        assert_eq!(
            slot.title(),
            Some("Open slot 4, then step right four times")
        );
        // 40 hold + 100 wait + four 40 ms taps, each followed by the 50 ms
        // delay the line asks for.
        assert_eq!(slot.timeline().duration(), Duration::from_millis(500));

        let held: KeyMacro = "down Shift
tap Left x3
up Shift delay=100
tap Ctrl+C"
            .parse()
            .expect("the held-key example");
        assert_eq!(held.timeline().edges().len(), 10);

        let recorded: KeyMacro = "tap 4 hold=62 delay=118
tap Right hold=48 delay=71
tap Right hold=51"
            .parse()
            .expect("the recording example");
        assert_eq!(recorded.timeline().duration(), Duration::from_millis(350));
    }
}
