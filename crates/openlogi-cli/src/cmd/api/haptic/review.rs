//! PermissionRequest runs before Codex routes an approval. The hook's
//! permission_mode describes sandbox policy, not who reviews the request.
//! Only a matching, locally recorded user-review turn warrants two pulses.

use std::fs::File;
use std::io::{self, Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::Event;

// A bounded, one-shot lookup. Never follow the session or keep data on disk.
const BLOCK: usize = 64 * 1024;
const BLOCKS: usize = 128;

pub(super) fn codex_home() -> Option<PathBuf> {
    std::env::var_os("CODEX_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            openlogi_core::paths::home_dir()
                .ok()
                .map(|dir| dir.join(".codex"))
        })
}

// Local Windows sessions may use a verbatim disk path in the event and a
// conventional path in CODEX_HOME or vice versa.
fn local_path(raw: &str) -> &Path {
    Path::new(raw.strip_prefix(r"\\?\").unwrap_or(raw))
}

pub(super) fn matches_turn(event: &Event, home: &Path) -> Option<bool> {
    let session = event.session_id.as_deref()?;
    let turn = event.turn_id.as_deref()?;
    let path = local_path(event.transcript_path.as_deref()?);
    let name = path.file_name()?.to_str()?;
    if session.len() != 36
        || !session.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
        || turn.is_empty()
        || !name.starts_with("rollout-")
        || !name.ends_with(&format!("-{session}.jsonl"))
        || name.contains(':')
    {
        return None;
    }
    // Only look under the configured Codex sessions directory. Reject other
    // paths, including a symlink that resolves outside the session tree.
    let sessions = local_path(home.to_str()?).join("sessions");
    let relative = path.strip_prefix(&sessions).ok()?;
    let mut parts = relative.iter();
    for width in [4, 2, 2] {
        let date = parts.next()?.to_str()?;
        if date.len() != width || !date.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
    }
    if parts.next()? != name || parts.next().is_some() {
        return None;
    }
    let root = sessions.canonicalize().ok()?;
    let file = sessions.join(relative).canonicalize().ok()?;
    if !file.starts_with(root) || !file.is_file() {
        return None;
    }
    let mut input = File::open(file).ok()?;
    read_turn(&mut input, turn).ok()
}

#[derive(Deserialize)]
struct Record<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    #[serde(borrow)]
    payload: Turn<'a>,
}

#[derive(Deserialize)]
struct Turn<'a> {
    turn_id: Option<&'a str>,
    approvals_reviewer: Option<&'a str>,
}

fn read_turn(input: &mut File, turn: &str) -> io::Result<bool> {
    let mut end = input.metadata()?.len();
    let mut buf = vec![0_u8; BLOCK * 2];
    // Keep the partial first record for the next block. Bound the carry
    // even when a message is much larger than a turn context.
    let mut carry = 0;
    for _ in 0..BLOCKS {
        if end == 0 {
            break;
        }
        let size = usize::try_from(end.min(BLOCK as u64)).unwrap_or(BLOCK);
        end -= size as u64;
        input.seek(SeekFrom::Start(end))?;
        input.read_exact(&mut buf[BLOCK - size..BLOCK])?;
        let chunk = &buf[BLOCK - size..BLOCK + carry];
        let start = if end == 0 {
            0
        } else {
            chunk
                .iter()
                .position(|&b| b == b'\n')
                .map_or(chunk.len(), |n| n + 1)
        };
        // Skip all non-context records without deserializing message content.
        for line in chunk[start..].rsplit(|&b| b == b'\n') {
            let header = &line[..line.len().min(160)];
            if !header
                .windows(b"\"turn_context\"".len())
                .any(|w| w == b"\"turn_context\"")
            {
                continue;
            }
            // A concurrent append can leave the latest context incomplete.
            // Never fall back to an older decision for the same turn.
            let Ok(record) = serde_json::from_slice::<Record<'_>>(line) else {
                return Ok(false);
            };
            if record.kind == "turn_context" {
                return Ok(record.payload.turn_id == Some(turn)
                    && record.payload.approvals_reviewer == Some("user"));
            }
        }
        carry = start.min(BLOCK);
        buf.copy_within(BLOCK - size..BLOCK - size + carry, BLOCK);
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::Write as _;

    const ID: &str = "01234567-89ab-4cde-8123-123456789abc";

    fn context(turn: &str, reviewer: &str) -> String {
        format!(
            r#"{{"timestamp":"ignored","ordinal":4,"type":"turn_context","payload":{{"turn_id":"{turn}","approval_policy":"on-request","approvals_reviewer":"{reviewer}"}}}}"#
        )
    }

    #[test]
    fn only_a_matching_user_review_turn_can_request_a_pair() {
        use super::super::event_count;
        use openlogi_ipc::HapticPattern;
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("sessions/2026/12/14");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("rollout-2026-12-14T09-30-00-{ID}.jsonl"));
        let check = |event: &serde_json::Value| {
            event_count(event.to_string().as_bytes(), Some(temp.path()))
        };
        let mut ev = serde_json::json!({
            "hook_event_name":"PermissionRequest","permission_mode":"default",
            "session_id":ID,"turn_id":"now","transcript_path":path,
        });
        assert_eq!(check(&ev), None);
        for (reviewer, expected) in [
            ("user", Some(HapticPattern::Double)),
            ("auto_review", None),
            ("guardian_subagent", None),
            ("unknown", None),
        ] {
            fs::write(&path, context("now", reviewer)).unwrap();
            assert_eq!(check(&ev), expected);
        }
        fs::write(&path, context("now", "user")).unwrap();
        let plain = path.to_str().unwrap();
        ev["transcript_path"] = format!(r"\\?\{plain}").into();
        assert_eq!(check(&ev), Some(HapticPattern::Double));
        ev["turn_id"] = "past".into();
        assert_eq!(check(&ev), None);
        ev["turn_id"] = "now".into();
        let outside = temp.path().join(path.file_name().unwrap());
        fs::copy(&path, &outside).unwrap();
        ev["transcript_path"] = serde_json::json!(outside);
        assert_eq!(check(&ev), None);
        ev["transcript_path"] = plain.into();
        ev["session_id"] = "11111111-1111-1111-1111-111111111111".into();
        assert_eq!(check(&ev), None);
        ev["hook_event_name"] = "Stop".into();
        assert_eq!(check(&ev), Some(HapticPattern::Single));
    }

    #[test]
    fn a_partial_new_context_never_revives_an_older_manual_setting() {
        let mut file = tempfile::tempfile().unwrap();
        writeln!(file, "{}", context("now", "user")).unwrap();
        write!(
            file,
            r#"{{"type":"turn_context","payload":{{"turn_id":"now","#
        )
        .unwrap();
        assert!(!read_turn(&mut file, "now").unwrap());
    }

    #[test]
    fn stale_context_outside_the_lookup_budget_is_ignored() {
        let mut file = tempfile::tempfile().unwrap();
        writeln!(file, "{}", context("now", "user")).unwrap();
        file.set_len(((BLOCKS + 1) * BLOCK) as u64).unwrap();
        assert!(!read_turn(&mut file, "now").unwrap());
    }

    #[test]
    fn newest_context_wins_even_across_a_block_boundary() {
        let mut file = tempfile::tempfile().unwrap();
        writeln!(file, "{}", context("now", "user")).unwrap();
        writeln!(file, "{}", context("now", "auto_review")).unwrap();
        file.write_all(&vec![b' '; BLOCK - 25]).unwrap();
        assert!(!read_turn(&mut file, "now").unwrap());
        file.seek(SeekFrom::End(0)).unwrap();
        writeln!(file, "\n{}", context("next", "user")).unwrap();
        writeln!(file, r#"{{"type":"event_msg","payload":{{"type":"turn_context","turn_id":"next","approvals_reviewer":"auto_review"}}}}"#).unwrap();
        file.write_all(&vec![b'x'; 2 * BLOCK - 150]).unwrap();
        assert!(read_turn(&mut file, "next").unwrap());
        assert!(!read_turn(&mut file, "now").unwrap());
    }
}
