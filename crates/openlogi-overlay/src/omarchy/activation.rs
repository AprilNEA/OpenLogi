//! Select the renderer once per overlay launch and remember an established
//! automatic choice in the current OpenLogi profile.

use std::ffi::OsStr;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use tokio::task;
use tokio::time::{self, Instant};
use tracing::warn;

use super::{PRESENT_TIMEOUT, Renderer};

const PREFERENCE_FILE: &str = "actions-ring-renderer";

#[derive(Clone, Copy)]
enum Preference {
    Bundled,
    Omarchy,
}

impl Preference {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Bundled => "bundled",
            Self::Omarchy => "omarchy",
        }
    }

    fn read(path: &Path) -> io::Result<Option<Self>> {
        match fs::read_to_string(path) {
            Ok(contents) => match contents.trim() {
                "bundled" => Ok(Some(Self::Bundled)),
                "omarchy" => Ok(Some(Self::Omarchy)),
                _ => Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unknown Actions Ring renderer",
                )),
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn remember(self, path: &Path) -> io::Result<()> {
        let directory = path
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "renderer preference needs a directory",
                )
            })?;
        fs::create_dir_all(directory)?;
        let mut entry = tempfile::NamedTempFile::new_in(directory)?;
        writeln!(entry, "{}", self.as_str())?;
        entry.as_file().sync_all()?;
        match entry.persist_noclobber(path) {
            Ok(_) => Ok(()),
            Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            Err(error) => Err(error.error),
        }
    }
}

pub(super) struct Selection {
    pub(super) renderer: Renderer,
    pub(super) pending: Option<PathBuf>,
}

impl Selection {
    fn ready(renderer: Renderer) -> Self {
        Self {
            renderer,
            pending: None,
        }
    }
}

pub(super) async fn select(
    override_value: Option<&OsStr>,
    session: impl FnOnce() -> Option<Renderer>,
) -> Option<Selection> {
    if let Some(value) = override_value {
        return (value == "1").then(session).flatten().map(Selection::ready);
    }

    match select_automatically(
        || {
            openlogi_core::paths::state_dir()
                .map(|dir| dir.join(PREFERENCE_FILE))
                .map_err(io::Error::other)
        },
        session,
        || {
            is_omarchy(
                Path::new("/etc/os-release"),
                Path::new("/usr/lib/os-release"),
            )
        },
    )
    .await
    {
        Ok(selection) => selection,
        Err(error) => {
            warn!(%error, "could not determine the automatic Actions Ring renderer");
            None
        }
    }
}

enum Discovery {
    Remembered(Preference),
    DetectedOmarchy,
    OtherLinux,
}

fn remember(preference: Preference, path: PathBuf) {
    // Persistence must not delay the ring or the other overlay IPC cells.
    drop(task::spawn_blocking(move || {
        if let Err(error) = preference.remember(&path) {
            warn!(%error, "could not remember the automatic Actions Ring renderer");
        }
    }));
}

pub(super) fn remember_omarchy(path: PathBuf) {
    remember(Preference::Omarchy, path);
}

async fn select_automatically(
    preference_path: impl FnOnce() -> io::Result<PathBuf> + Send + 'static,
    session: impl FnOnce() -> Option<Renderer>,
    is_omarchy: impl FnOnce() -> io::Result<bool> + Send + 'static,
) -> io::Result<Option<Selection>> {
    let deadline = Instant::now() + PRESENT_TIMEOUT;
    let discovery = task::spawn_blocking(move || -> io::Result<(PathBuf, Discovery)> {
        let path = preference_path()?;
        let detection = match Preference::read(&path)? {
            Some(saved) => Discovery::Remembered(saved),
            None if is_omarchy()? => Discovery::DetectedOmarchy,
            None => Discovery::OtherLinux,
        };
        Ok((path, detection))
    });
    // Subscribe to rings even if the preference or OS metadata lives on
    // stalled storage. A late read has no effects on this selection.
    let Ok(discovery) = time::timeout_at(deadline, discovery).await else {
        return Ok(None);
    };
    let (path, detection) = discovery.map_err(io::Error::other)??;
    match detection {
        Discovery::Remembered(Preference::Bundled) => return Ok(None),
        Discovery::Remembered(Preference::Omarchy) => {
            return Ok(session().map(Selection::ready));
        }
        Discovery::OtherLinux => {
            remember(Preference::Bundled, path);
            return Ok(None);
        }
        Discovery::DetectedOmarchy => {}
    }

    let Some(renderer) = session() else {
        return Ok(None);
    };
    if matches!(
        time::timeout_at(deadline, renderer.probe()).await,
        Ok(Ok(()))
    ) {
        remember_omarchy(path);
        return Ok(Some(Selection::ready(renderer)));
    }

    // Shell plugins can load after this process. Reuse the presentation
    // handshake on demand until one succeeds, so discovery needs no timer.
    Ok(Some(Selection {
        renderer,
        pending: Some(path),
    }))
}

fn is_omarchy(etc_release: &Path, vendor_release: &Path) -> io::Result<bool> {
    let release = match fs::read_to_string(etc_release) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => fs::read_to_string(vendor_release),
        result => result,
    }?;
    let id = release
        .lines()
        .rev()
        .find_map(|line| line.trim().strip_prefix("ID="))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "os-release has no ID"))?;
    Ok(matches!(id, "omarchy" | "\"omarchy\"" | "'omarchy'"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::omarchy::{PROBE_ACK, PROTOCOL_VERSION};
    use std::time::Duration;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::UnixListener;

    const TEST_DEADLINE: Duration = Duration::from_secs(2);

    fn session(dir: &Path) -> Renderer {
        Renderer {
            hyprland: dir.join(".socket.sock"),
            shell: dir.join("shell.sock"),
        }
    }

    async fn select_from_path(
        path: &Path,
        session: impl FnOnce() -> Option<Renderer>,
        is_omarchy: impl FnOnce() -> io::Result<bool> + Send + 'static,
    ) -> io::Result<Option<Selection>> {
        let path = path.to_owned();
        select_automatically(move || Ok(path), session, is_omarchy).await
    }

    async fn expect_remembered(path: &Path, value: &str) {
        time::timeout(TEST_DEADLINE, async {
            let mut writes = time::interval(Duration::from_millis(5));
            while !path.exists() {
                writes.tick().await;
            }
        })
        .await
        .expect("the background preference write must publish a complete file");
        assert_eq!(fs::read_to_string(path).unwrap().trim(), value);
    }

    #[test]
    fn reads_the_distro_id_from_the_first_os_release_file() {
        let directory = tempfile::tempdir().unwrap();
        let etc = directory.path().join("etc-release");
        let vendor = directory.path().join("vendor-release");
        fs::write(&vendor, "ID='omarchy'\n").unwrap();
        assert!(is_omarchy(&etc, &vendor).unwrap());

        fs::write(&etc, "NAME=Omarchy\nID=arch\nID_LIKE=omarchy\n").unwrap();
        assert!(!is_omarchy(&etc, &vendor).unwrap());
        fs::write(&etc, "ID=\"omarchy\"\nID_LIKE=arch\n").unwrap();
        assert!(is_omarchy(&etc, &vendor).unwrap());
        fs::write(&etc, "NAME=Omarchy\n").unwrap();
        assert_eq!(
            is_omarchy(&etc, &vendor).unwrap_err().kind(),
            io::ErrorKind::InvalidData,
        );
    }

    #[test]
    fn an_existing_choice_wins_when_two_processes_save() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(PREFERENCE_FILE);
        Preference::Omarchy.remember(&path).unwrap();
        Preference::Bundled.remember(&path).unwrap();
        assert_eq!(fs::read_to_string(path).unwrap(), "omarchy\n");
    }

    #[tokio::test]
    async fn omarchy_automatic_choice_requires_a_probe_and_survives_a_new_session() {
        let directory = tempfile::tempdir().unwrap();
        let renderer = session(directory.path());
        let shell = UnixListener::bind(&renderer.shell).unwrap();
        let state = directory.path().join(PREFERENCE_FILE);
        let reply = async {
            let (mut stream, _) = shell.accept().await.unwrap();
            let frame = format!("{{\"version\":{PROTOCOL_VERSION},\"probe\":true}}\n");
            let mut request = vec![0; frame.len()];
            stream.read_exact(&mut request).await.unwrap();
            assert_eq!(request, frame.as_bytes());
            stream.write_u8(PROBE_ACK).await.unwrap();
        };
        let (selection, ()) = time::timeout(TEST_DEADLINE, async {
            tokio::join!(
                select_from_path(&state, || Some(renderer), || Ok(true)),
                reply
            )
        })
        .await
        .expect("the first selection must probe the actual Shell socket");
        assert_eq!(
            selection.unwrap().unwrap().renderer.shell,
            directory.path().join("shell.sock")
        );
        expect_remembered(&state, "omarchy").await;

        let restarted = session(&directory.path().join("new-hyprland-session"));
        let expected = restarted.shell.clone();
        let loaded = select_from_path(
            &state,
            || Some(restarted),
            || {
                panic!("a remembered choice must not re-read os-release");
            },
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(loaded.renderer.shell, expected);
        assert!(loaded.pending.is_none());
        let missing = select_from_path(
            &state,
            || None,
            || {
                panic!("a missing runtime session must not reclassify the system");
            },
        )
        .await
        .unwrap();
        assert!(missing.is_none());
        assert_eq!(fs::read_to_string(&state).unwrap(), "omarchy\n");
    }

    #[tokio::test]
    async fn unavailable_shell_leaves_detection_pending() {
        let directory = tempfile::tempdir().unwrap();
        let state = directory.path().join(PREFERENCE_FILE);

        assert!(
            select_from_path(&state, || None, || Ok(true))
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            select_from_path(&state, || Some(session(directory.path())), || Ok(true))
                .await
                .unwrap()
                .unwrap()
                .pending
                .is_some()
        );

        let renderer = session(directory.path());
        let shell = UnixListener::bind(&renderer.shell).unwrap();
        let (selection, ()) = time::timeout(TEST_DEADLINE, async {
            tokio::join!(
                select_from_path(&state, || Some(renderer), || Ok(true)),
                async {
                    let (mut stream, _) = shell.accept().await.unwrap();
                    // A silent listener must be released by the timeout.
                    let mut frame = Vec::new();
                    stream.read_to_end(&mut frame).await.unwrap();
                    assert_eq!(frame.last(), Some(&b'\n'));
                },
            )
        })
        .await
        .expect("a stalled startup probe must be bounded");
        assert!(selection.unwrap().unwrap().pending.is_some());
        assert!(!state.exists());
    }

    #[tokio::test]
    async fn other_distributions_stick_to_the_bundled_renderer_without_opening_a_socket() {
        let directory = tempfile::tempdir().unwrap();
        let state = directory.path().join(PREFERENCE_FILE);
        let unexpected_session = || panic!("built-in selection must not inspect the Shell session");
        assert!(
            select_from_path(&state, unexpected_session, || Ok(false))
                .await
                .unwrap()
                .is_none()
        );
        expect_remembered(&state, "bundled").await;
        assert!(
            select_from_path(&state, unexpected_session, || {
                panic!("a remembered decision must not re-read os-release");
            })
            .await
            .unwrap()
            .is_none()
        );
    }

    #[tokio::test]
    async fn omarchy_stalled_state_io_falls_back() {
        let directory = tempfile::tempdir().unwrap();
        let state = directory.path().join(PREFERENCE_FILE);
        let (release, stalled) = std::sync::mpsc::channel::<()>();
        let chosen = time::timeout(
            PRESENT_TIMEOUT * 4,
            select_from_path(
                &state,
                || panic!("a stalled disk must not select a Shell route"),
                move || {
                    // Stand in for a stalled read of the first-run os-release file.
                    let _ = stalled.recv();
                    Ok(true)
                },
            ),
        )
        .await;
        // Release the blocking worker before checking the verdict.
        drop(release);
        assert!(
            matches!(chosen, Ok(Ok(None))),
            "renderer selection must choose the bundled route before the stalled read returns",
        );
        assert!(!state.exists());
    }

    #[tokio::test]
    async fn explicit_override_does_not_require_automatic_discovery() {
        let directory = tempfile::tempdir().unwrap();
        assert!(
            select(Some(OsStr::new("1")), || Some(session(directory.path())))
                .await
                .is_some()
        );
        assert!(
            select(Some(OsStr::new("0")), || panic!(
                "disabled override must not inspect the session"
            ))
            .await
            .is_none()
        );
    }
}
