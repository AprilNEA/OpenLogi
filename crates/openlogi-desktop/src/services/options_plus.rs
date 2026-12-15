//! Reads the Smart Actions of an installed Logi Options+ and converts each
//! one's keyboard steps to macro text.
//!
//! Options+ keeps its Smart Action library in `macros.db`, a SQLite file
//! whose `data` table holds one JSON document. The format is undocumented
//! and was read from an installed copy (2026-12), so everything here is
//! lenient: both spellings of a field name are accepted, and a step of a
//! kind this module does not know is skipped and reported, never an error.
//!
//! The file may be open in a running Options+, so it is never opened where
//! it lives: it is copied, with its write-ahead log, into a temporary
//! directory and read there. The two files are read until they stop changing
//! between reads, so the copy is one state of the library and not halves of
//! two.

use std::path::{Path, PathBuf};
use std::time::Duration;

use openlogi_core::binding::{KeyMacro, KeyboardUsage, MacroWriter};
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;

/// The Smart Action library's file name inside the Options+ data directory.
const LIBRARY_FILE: &str = "macros.db";

/// How many times the library is read while waiting for two equal reads.
const SNAPSHOT_READS: usize = 20;

/// The pause before reading the library again after it changed.
const SNAPSHOT_PAUSE: Duration = Duration::from_millis(50);

/// First and last HID keyboard usages that are modifier keys (Left Control
/// to Right GUI).
const MODIFIER_USAGES: std::ops::RangeInclusive<u64> = 224..=231;

/// The HID keyboard usage of Right Alt, which is AltGr on many layouts.
const RIGHT_ALT: u64 = 230;

/// One Smart Action found in Options+.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SmartAction {
    /// The name Options+ shows for it.
    pub name: String,
    /// Its keyboard steps as a macro, or why it has none to import.
    pub outcome: Result<KeyMacro, Unusable>,
    /// Kinds of step a macro cannot hold, which the import leaves out.
    pub skipped: Vec<String>,
}

/// Why a Smart Action cannot be imported at all.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Unusable {
    /// It holds no keyboard step.
    NoKeys,
    /// A key it presses has no name in the macro syntax.
    UnknownKey(u64),
    /// Its steps do not form a valid macro; the parser's reason.
    Invalid(String),
}

/// Why the Options+ library could not be read.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ReadError {
    /// Options+ keeps no data on this platform, or none was found.
    #[error("no Options+ Smart Action library was found")]
    NotFound,
    #[error("could not copy the Options+ library: {0}")]
    Copy(#[from] std::io::Error),
    /// Options+ wrote to it during every attempt to copy it.
    #[error("Options+ is changing its library; try again in a moment")]
    Busy,
    #[error("could not read the Options+ library: {0}")]
    Database(#[from] rusqlite::Error),
    #[error("the Options+ library is not in a format this version reads: {0}")]
    Format(String),
}

/// Where this platform's Options+ keeps its Smart Action library.
fn library_path() -> Option<PathBuf> {
    let data = if cfg!(target_os = "windows") {
        PathBuf::from(std::env::var_os("LOCALAPPDATA")?)
    } else if cfg!(target_os = "macos") {
        PathBuf::from(std::env::var_os("HOME")?)
            .join("Library")
            .join("Application Support")
    } else {
        return None;
    };
    Some(data.join("LogiOptionsPlus").join(LIBRARY_FILE))
}

/// The Smart Actions of the Options+ installed for this user.
///
/// # Errors
///
/// Options+ has no library here, or it could not be copied or read.
pub(crate) fn installed_smart_actions() -> Result<Vec<SmartAction>, ReadError> {
    let path = library_path()
        .filter(|path| path.exists())
        .ok_or(ReadError::NotFound)?;
    smart_actions_in(&path)
}

/// The Smart Actions in the library at `path`, read from a private copy.
fn smart_actions_in(path: &Path) -> Result<Vec<SmartAction>, ReadError> {
    let scratch = tempfile::tempdir()?;
    let copy = scratch.path().join(LIBRARY_FILE);
    let snapshot = settled(|| Snapshot::read(path), SNAPSHOT_PAUSE)?;
    std::fs::write(&copy, &snapshot.database)?;
    if let Some(log) = &snapshot.log {
        std::fs::write(write_ahead_log(&copy), log)?;
    }
    let connection = Connection::open_with_flags(
        &copy,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let document: Vec<u8> = connection.query_row(
        "SELECT file FROM data ORDER BY _id DESC LIMIT 1",
        [],
        |row| row.get(0),
    )?;
    let document = String::from_utf8(document)
        .map_err(|_| ReadError::Format("the stored document is not text".into()))?;
    smart_actions_from_json(&document)
}

/// The library's bytes: the database and the write-ahead log beside it,
/// where recent writes may still sit. The `-shm` file is left out: it is only
/// an index into the log, which SQLite rebuilds.
#[derive(PartialEq, Eq)]
struct Snapshot {
    database: Vec<u8>,
    log: Option<Vec<u8>>,
}

impl Snapshot {
    fn read(path: &Path) -> std::io::Result<Self> {
        let database = std::fs::read(path)?;
        let log = match std::fs::read(write_ahead_log(path)) {
            Ok(log) => Some(log),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        Ok(Self { database, log })
    }
}

/// The write-ahead log SQLite keeps beside the database at `path`.
fn write_ahead_log(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push("-wal");
    PathBuf::from(name)
}

/// What `read` returns once two reads in a row agree.
///
/// Options+ can move its log into the database between the reads of the two
/// files, which would pair an old database with an emptied log and lose the
/// newest Smart Actions. A log that is the same before and after the database
/// was read still covers everything moved meanwhile, so that pair is whole.
fn settled<T: PartialEq>(
    mut read: impl FnMut() -> std::io::Result<T>,
    pause: Duration,
) -> Result<T, ReadError> {
    let mut last = read()?;
    for _ in 1..SNAPSHOT_READS {
        let next = read()?;
        if next == last {
            return Ok(next);
        }
        last = next;
        std::thread::sleep(pause);
    }
    Err(ReadError::Busy)
}

/// The Smart Actions in the library document `json`.
fn smart_actions_from_json(json: &str) -> Result<Vec<SmartAction>, ReadError> {
    let document: Value =
        serde_json::from_str(json).map_err(|error| ReadError::Format(error.to_string()))?;
    let infos = field(&document, &["macro_infos", "macroInfos"])
        .and_then(|library| field(library, &["macroInfos", "macro_infos"]))
        .and_then(Value::as_array)
        .ok_or_else(|| ReadError::Format("it lists no Smart Actions".into()))?;
    Ok(infos.iter().map(smart_action).collect())
}

/// `object`'s first present field among `names`: Options+ writes some fields
/// in camel case, some in snake case, and a few both ways.
fn field<'a>(object: &'a Value, names: &[&str]) -> Option<&'a Value> {
    names.iter().find_map(|name| object.get(name))
}

/// What a Smart Action does, flattened across its cards.
enum Step {
    Key {
        usage: u64,
        down: bool,
    },
    /// A whole shortcut: modifiers and a key, pressed and released.
    Shortcut {
        key: u64,
        modifiers: Vec<u64>,
    },
    Delay(u64),
}

fn smart_action(info: &Value) -> SmartAction {
    let name = info
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    let mut steps = Vec::new();
    let mut skipped = Vec::new();
    let cards = info.get("cards").and_then(Value::as_array);
    for card in cards.into_iter().flatten() {
        let Some(step) = card.get("macro") else {
            continue;
        };
        let kind = step.get("type").and_then(Value::as_str).unwrap_or_default();
        match kind {
            "INPUT_SEQUENCE" => input_sequence(step, &mut steps, &mut skipped),
            "KEYSTROKE" => match shortcut(step) {
                Some(shortcut) => steps.push(shortcut),
                None => skip(&mut skipped, kind),
            },
            "DELAY" => steps.push(Step::Delay(duration(step.get("delay")))),
            _ => skip(&mut skipped, kind),
        }
    }
    SmartAction {
        name,
        outcome: macro_from(&steps),
        skipped,
    }
}

fn skip(skipped: &mut Vec<String>, kind: &str) {
    let kind = if kind.is_empty() { "UNKNOWN" } else { kind };
    if !skipped.iter().any(|seen| seen == kind) {
        skipped.push(kind.to_string());
    }
}

fn duration(delay: Option<&Value>) -> u64 {
    delay
        .and_then(|delay| field(delay, &["durationMs", "duration_ms"]))
        .and_then(Value::as_u64)
        .unwrap_or(0)
}

/// The key edges and delays of a recorded sequence. A release is a keyboard
/// component without `isDown`: the format omits false fields.
///
/// The delays ahead of the sequence's first key are how long the user took to
/// start pressing after Record, not a pause they asked for, and are left out.
/// A `DELAY` card is asked for wherever it stands.
fn input_sequence(step: &Value, steps: &mut Vec<Step>, skipped: &mut Vec<String>) {
    let lists = field(step, &["inputSequence", "input_sequence"])
        .and_then(|sequence| field(sequence, &["componentLists", "component_lists"]))
        .and_then(Value::as_array);
    let before = steps.len();
    for list in lists.into_iter().flatten() {
        let components = list.get("components").and_then(Value::as_array);
        for component in components.into_iter().flatten() {
            if let Some(delay) = component.get("delay") {
                if steps.len() == before {
                    continue;
                }
                steps.push(Step::Delay(duration(Some(delay))));
            } else if let Some(key) = component.get("keyboard") {
                match field(key, &["hidUsage", "hid_usage"]).and_then(Value::as_u64) {
                    Some(usage) => steps.push(Step::Key {
                        usage,
                        down: field(key, &["isDown", "is_down"])
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                    }),
                    None => skip(skipped, "KEY_WITHOUT_CODE"),
                }
            } else if component.get("mouse").is_some() {
                skip(skipped, "MOUSE");
            } else {
                skip(skipped, "UNKNOWN");
            }
        }
    }
}

fn shortcut(step: &Value) -> Option<Step> {
    let keystroke = step.get("keystroke")?;
    Some(Step::Shortcut {
        key: keystroke.get("code").and_then(Value::as_u64)?,
        modifiers: keystroke
            .get("modifiers")
            .and_then(Value::as_array)
            .map_or_default(|modifiers| modifiers.iter().filter_map(Value::as_u64).collect()),
    })
}

/// The macro syntax's name for the HID keyboard usage `usage`.
fn key_name(usage: u64) -> Result<String, Unusable> {
    // `Alt` plays back as Left Alt. On a Mac the two do the same, but
    // elsewhere Right Alt may be AltGr, which types other characters.
    if usage == RIGHT_ALT && !cfg!(target_os = "macos") {
        return Err(Unusable::UnknownKey(usage));
    }
    if MODIFIER_USAGES.contains(&usage) {
        // Left and right share a name: the syntax has one of each modifier,
        // and the other three do the same on either side.
        return Ok(match (usage - 224) % 4 {
            0 => "Ctrl",
            1 => "Shift",
            2 => "Alt",
            _ if cfg!(target_os = "macos") => "Cmd",
            _ => "Super",
        }
        .to_string());
    }
    u8::try_from(usage)
        .ok()
        .and_then(|code| KeyboardUsage::try_new(code).ok())
        .map(KeyboardUsage::label)
        .ok_or(Unusable::UnknownKey(usage))
}

/// One line of macro text, before its trailing delay is known.
enum Line {
    Key(String),
    Wait(u64),
}

/// Write `steps` as macro text and parse it.
///
/// Options+ stores the pause before each key and no hold time, so every
/// key line carries the pause that follows it as an explicit `delay=`, and
/// taps keep the macro syntax's default hold. A pause before the first key
/// has no line to go on and becomes a `wait` of its own.
fn macro_from(steps: &[Step]) -> Result<KeyMacro, Unusable> {
    let mut lines: Vec<Line> = Vec::new();
    let mut index = 0;
    while let Some(step) = steps.get(index) {
        index += 1;
        match step {
            Step::Delay(millis) => lines.push(Line::Wait(*millis)),
            Step::Shortcut { key, modifiers } => {
                let mut chord = modifiers
                    .iter()
                    .map(|modifier| key_name(*modifier))
                    .collect::<Result<Vec<_>, _>>()?;
                chord.dedup();
                chord.push(key_name(*key)?);
                lines.push(Line::Key(format!("tap {}", chord.join("+"))));
            }
            Step::Key { usage, down } => {
                let name = key_name(*usage)?;
                let released_at_once = *down
                    && matches!(
                        steps.get(index),
                        Some(Step::Key { usage: next, down: false }) if next == usage
                    );
                if released_at_once {
                    index += 1;
                    lines.push(Line::Key(format!("tap {name}")));
                } else if *down {
                    lines.push(Line::Key(format!("down {name}")));
                } else {
                    lines.push(Line::Key(format!("up {name}")));
                }
            }
        }
    }

    if !lines.iter().any(|line| matches!(line, Line::Key(_))) {
        return Err(Unusable::NoKeys);
    }
    let mut text = MacroWriter::default();
    let mut lines = lines.into_iter().peekable();
    while let Some(line) = lines.next() {
        let key = match line {
            Line::Key(key) => key,
            // Every later pause is taken by the key line before it.
            Line::Wait(millis) => {
                text.wait(Duration::from_millis(millis));
                continue;
            }
        };
        let mut pause = 0u64;
        while let Some(Line::Wait(millis)) = lines.peek() {
            pause = pause.saturating_add(*millis);
            lines.next();
        }
        // Every line but the last says its own delay, so the syntax's
        // default delay never adds to what Options+ recorded. The last says
        // one only for a pause recorded after it, which the macro must still
        // run out before it can be triggered again.
        let pause = (lines.peek().is_some() || pause > 0).then(|| Duration::from_millis(pause));
        text.key(&key, pause);
    }
    text.into_text()
        .trim_end()
        .parse()
        .map_err(|error: openlogi_core::binding::MacroParseError| {
            Unusable::Invalid(error.kind.to_string())
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A library document in the shape Options+ writes: one recorded
    /// sequence, one multi-card action with steps a macro cannot hold, and
    /// one with no keyboard step.
    const LIBRARY: &str = r#"{
      "macros_settings_transferred": true,
      "macro_infos": { "macroInfos": [
        { "id": "a", "name": " Slot four ", "platform": "WIN",
          "cards": [ { "attribute": "MACRO_PLAYBACK", "macro": {
            "type": "INPUT_SEQUENCE", "inputSequence": {
              "defaultDelay": 25, "useDefaultDelay": true,
              "componentLists": [
                { "components": [
                  { "delay": { "durationMs": 21 } },
                  { "keyboard": { "displayName": "4", "hidUsage": 33, "isDown": true } },
                  { "keyboard": { "displayName": "4", "hidUsage": 33 } } ] },
                { "components": [
                  { "delay": { "durationMs": 100 } },
                  { "keyboard": { "hidUsage": 82, "isDown": true } },
                  { "keyboard": { "hidUsage": 82 } } ] },
                { "components": [
                  { "delay": { "durationMs": 50 } },
                  { "keyboard": { "hidUsage": 79, "isDown": true } },
                  { "keyboard": { "hidUsage": 79 } } ] } ] } } } ] },
        { "id": "b", "name": "Mixed",
          "cards": [
            { "macro": { "type": "KEYSTROKE", "keystroke": { "code": 23, "modifiers": [224, 225] } } },
            { "macro": { "type": "DELAY", "delay": { "durationMs": 300 } } },
            { "macro": { "type": "TEXT_BLOCK", "text_block": { "text": "hello" } } },
            { "macro": { "type": "INPUT_SEQUENCE", "input_sequence": { "component_lists": [
              { "components": [
                { "keyboard": { "hid_usage": 225, "is_down": true } },
                { "keyboard": { "hid_usage": 4, "is_down": true } },
                { "keyboard": { "hid_usage": 4 } },
                { "keyboard": { "hid_usage": 225 } },
                { "mouse": { "action": "BUTTON" } } ] } ] } } } ] },
        { "id": "c", "name": "Launcher",
          "cards": [ { "macro": { "type": "OPEN_WEB_PAGE", "open_web_page": { "url": "https://example.com" } } } ] },
        { "id": "d", "name": "Odd key",
          "cards": [ { "macro": { "type": "INPUT_SEQUENCE", "inputSequence": { "componentLists": [
            { "components": [
              { "keyboard": { "hidUsage": 1000, "isDown": true } },
              { "keyboard": { "hidUsage": 1000 } } ] } ] } } } ] }
      ] } }"#;

    fn text(action: &SmartAction) -> &str {
        action.outcome.as_ref().expect("importable").source()
    }

    #[test]
    fn a_recorded_sequence_becomes_taps_with_its_pauses() {
        let actions = smart_actions_from_json(LIBRARY).unwrap();
        let slot = &actions[0];
        assert_eq!(slot.name, "Slot four");
        // The time before the first recorded key is dropped; each later pause
        // is the delay of the key before it.
        assert_eq!(text(slot), "tap 4 delay=100\ntap Up delay=50\ntap Right");
        assert!(slot.skipped.is_empty());
        // 40 ms default hold per tap, plus the two pauses.
        assert_eq!(
            slot.outcome.as_ref().unwrap().timeline().duration(),
            std::time::Duration::from_millis(40 + 100 + 40 + 50 + 40)
        );
    }

    #[test]
    fn import_preserves_trailing_delay() {
        let actions = smart_actions_from_json(
            r#"{ "macro_infos": { "macroInfos": [
              { "id": "a", "name": "Paste then settle", "cards": [
                { "macro": { "type": "KEYSTROKE", "keystroke": { "code": 25, "modifiers": [224] } } },
                { "macro": { "type": "DELAY", "delay": { "durationMs": 200 } } },
                { "macro": { "type": "DELAY", "delay": { "durationMs": 300 } } } ] }
            ] } }"#,
        )
        .unwrap();
        let action = &actions[0];
        assert_eq!(text(action), "tap Ctrl+V delay=500");
        // 40 ms default hold, then the pause Options+ ends the action with.
        assert_eq!(
            action.outcome.as_ref().unwrap().timeline().duration(),
            std::time::Duration::from_millis(40 + 500)
        );
    }

    #[test]
    fn a_delay_card_before_the_first_key_is_kept() {
        let actions = smart_actions_from_json(
            r#"{ "macro_infos": { "macroInfos": [
              { "id": "a", "name": "Wait then paste", "cards": [
                { "macro": { "type": "DELAY", "delay": { "durationMs": 1000 } } },
                { "macro": { "type": "INPUT_SEQUENCE", "inputSequence": { "componentLists": [
                  { "components": [
                    { "delay": { "durationMs": 21 } },
                    { "keyboard": { "hidUsage": 25, "isDown": true } },
                    { "keyboard": { "hidUsage": 25 } } ] } ] } } } ] },
              { "id": "b", "name": "Only a pause", "cards": [
                { "macro": { "type": "DELAY", "delay": { "durationMs": 1000 } } } ] }
            ] } }"#,
        )
        .unwrap();
        // The card's wait stays; the recording's own 21 ms start does not.
        assert_eq!(text(&actions[0]), "wait 1000\ntap V");
        assert_eq!(actions[1].outcome, Err(Unusable::NoKeys));
    }

    /// Each recording starts at its first key, also after other cards.
    #[test]
    fn a_later_recording_leaves_out_its_own_start_too() {
        let recording = r#"{ "macro": { "type": "INPUT_SEQUENCE", "inputSequence": {
            "componentLists": [ { "components": [
              { "delay": { "durationMs": 900 } },
              { "keyboard": { "hidUsage": 4, "isDown": true } },
              { "keyboard": { "hidUsage": 4 } },
              { "delay": { "durationMs": 70 } },
              { "keyboard": { "hidUsage": 5, "isDown": true } },
              { "keyboard": { "hidUsage": 5 } } ] } ] } } }"#;
        let wait = r#"{ "macro": { "type": "DELAY", "delay": { "durationMs": 300 } } }"#;
        let library = format!(
            r#"{{ "macro_infos": {{ "macroInfos": [ {{ "id": "a", "name": "Twice",
               "cards": [ {recording}, {wait}, {recording} ] }} ] }} }}"#
        );
        let actions = smart_actions_from_json(&library).unwrap();
        assert_eq!(
            text(&actions[0]),
            "tap A delay=70\ntap B delay=300\ntap A delay=70\ntap B"
        );
    }

    /// Delay cards may add up to more than one line can say.
    #[test]
    fn long_pauses_are_split_across_lines() {
        let wait = r#"{ "macro": { "type": "DELAY", "delay": { "durationMs": 40000 } } }"#;
        let paste = r#"{ "macro": { "type": "KEYSTROKE",
            "keystroke": { "code": 25, "modifiers": [224] } } }"#;
        let library = format!(
            r#"{{ "macro_infos": {{ "macroInfos": [ {{ "id": "a", "name": "Slow",
               "cards": [ {paste}, {wait}, {wait}, {paste} ] }} ] }} }}"#
        );
        let actions = smart_actions_from_json(&library).unwrap();
        assert_eq!(
            text(&actions[0]),
            "tap Ctrl+V delay=60000\nwait 20000\ntap Ctrl+V"
        );
    }

    /// AltGr is not Alt; the other right-hand modifiers do what the left do.
    #[test]
    fn right_alt_is_not_imported_as_alt() {
        assert_eq!(key_name(229).as_deref(), Ok("Shift"));
        assert_eq!(key_name(226).as_deref(), Ok("Alt"));
        if cfg!(target_os = "macos") {
            assert_eq!(key_name(RIGHT_ALT).as_deref(), Ok("Alt"));
        } else {
            assert_eq!(key_name(RIGHT_ALT), Err(Unusable::UnknownKey(RIGHT_ALT)));
        }
    }

    /// Two reads that differ are halves of different states; only a pair of
    /// equal ones is used, and a library that never settles is an error.
    #[test]
    fn a_library_is_read_until_it_stops_changing() {
        let mut reads = [1, 2, 3, 3, 4].into_iter();
        let read = settled(|| Ok(reads.next().unwrap()), Duration::ZERO);
        assert_eq!(read.unwrap(), 3);

        let mut count = 0;
        let never = settled(
            || {
                count += 1;
                Ok(count)
            },
            Duration::ZERO,
        );
        assert!(matches!(never, Err(ReadError::Busy)));
    }

    /// A write Options+ has not moved out of its log yet is still found.
    #[test]
    fn a_write_still_in_the_log_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(LIBRARY_FILE);
        let connection = Connection::open(&path).unwrap();
        connection
            .execute_batch(
                "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
                 CREATE TABLE data(_id INTEGER PRIMARY KEY, _date_created, file BLOB NOT NULL);",
            )
            .unwrap();
        connection
            .execute("INSERT INTO data(file) VALUES (?1)", [LIBRARY.as_bytes()])
            .unwrap();
        assert!(write_ahead_log(&path).exists());
        // Still open, as it is in a running Options+.
        assert_eq!(smart_actions_in(&path).unwrap().len(), 4);
    }

    #[test]
    fn keyboard_steps_are_kept_and_the_rest_reported() {
        let actions = smart_actions_from_json(LIBRARY).unwrap();
        let mixed = &actions[1];
        assert_eq!(
            text(mixed),
            "tap Ctrl+Shift+T delay=300\ndown Shift delay=0\ntap A delay=0\nup Shift"
        );
        assert_eq!(mixed.skipped, ["TEXT_BLOCK", "MOUSE"]);
    }

    #[test]
    fn an_action_without_usable_keys_is_listed_with_the_reason() {
        let actions = smart_actions_from_json(LIBRARY).unwrap();
        assert_eq!(actions[2].outcome, Err(Unusable::NoKeys));
        assert_eq!(actions[2].skipped, ["OPEN_WEB_PAGE"]);
        assert_eq!(actions[3].outcome, Err(Unusable::UnknownKey(1000)));
    }

    #[test]
    fn a_document_without_a_library_is_a_format_error() {
        assert!(matches!(
            smart_actions_from_json("{}"),
            Err(ReadError::Format(_))
        ));
        assert!(matches!(
            smart_actions_from_json("not json"),
            Err(ReadError::Format(_))
        ));
    }

    /// The library is read through SQLite from a copy, and the original is
    /// left byte-for-byte as it was.
    #[test]
    fn the_library_is_read_from_a_copy_of_the_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(LIBRARY_FILE);
        {
            let connection = Connection::open(&path).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE data(_id INTEGER PRIMARY KEY, _date_created, file BLOB NOT NULL);",
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO data(file) VALUES (?1), (?2)",
                    (b"{}".as_slice(), LIBRARY.as_bytes()),
                )
                .unwrap();
        }
        let before = std::fs::read(&path).unwrap();

        let actions = smart_actions_in(&path).unwrap();
        assert_eq!(actions.len(), 4, "the newest row is the library");
        assert_eq!(actions[0].name, "Slot four");
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    #[test]
    fn a_file_that_is_not_a_library_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(LIBRARY_FILE);
        std::fs::write(&path, b"not a database").unwrap();
        assert!(matches!(
            smart_actions_in(&path),
            Err(ReadError::Database(_))
        ));
        assert!(matches!(
            smart_actions_in(&dir.path().join("missing.db")),
            Err(ReadError::Copy(_))
        ));
    }
}
