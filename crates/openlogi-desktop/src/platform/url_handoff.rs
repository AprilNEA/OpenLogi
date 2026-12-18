//! `openlogi://` links on Linux, where GPUI never calls `on_open_urls`.
//!
//! The desktop entry runs `openlogi-desktop %u`, so a link arrives as a
//! command-line argument. The first instance takes the links it was started
//! with and listens on a socket in the user's runtime directory; a later
//! launch, which loses the single-instance lock, hands its links to that
//! socket and exits.

use std::io::{self, BufRead as _, BufReader, Read as _, Write as _};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use openlogi_core::brand::DeeplinkCommand;
use tokio::sync::mpsc::UnboundedSender;
use tracing::{info, warn};

/// The most one launch may send: a handful of links, never a stream.
const MAX_HANDOFF_BYTES: u64 = 16 * 1024;

/// How long the listener waits on one launch's links. A launch writes them at
/// once, so a client still silent after this is stuck, and must not hold up
/// the launches behind it.
const READ_TIMEOUT: Duration = Duration::from_secs(1);

/// How long a later launch keeps trying the socket. The instance holding the
/// lock binds it right after taking the lock, so this only covers a launch
/// that lands in that gap, or an instance still starting on a slow disk.
const CONNECT_PATIENCE: Duration = Duration::from_secs(5);

/// The `openlogi://` links among a launch's arguments.
pub fn links_in(args: impl IntoIterator<Item = String>) -> Vec<String> {
    let prefix = format!("{}://", DeeplinkCommand::SCHEME);
    args.into_iter()
        .filter(|arg| arg.starts_with(&prefix))
        .collect()
}

/// Hand `links` to the running instance.
pub fn forward(links: &[String]) -> io::Result<()> {
    forward_to(&socket_path()?, links, CONNECT_PATIENCE)
}

/// Send `links` to the app, then accept links later launches forward.
///
/// Call only while holding the GUI's single-instance lock: a socket file
/// left at the path is then a dead instance's, and is replaced.
pub fn listen(links: &[String], deeplinks: UnboundedSender<DeeplinkCommand>) {
    match socket_path() {
        Ok(path) => listen_at(&path, links, deeplinks),
        Err(error) => {
            warn!(%error, "cannot listen for openlogi:// links from later launches");
            dispatch_all(links, &deeplinks);
        }
    }
}

fn forward_to(path: &Path, links: &[String], patience: Duration) -> io::Result<()> {
    let deadline = Instant::now() + patience;
    let mut stream = loop {
        match UnixStream::connect(path) {
            Ok(stream) => break stream,
            // No socket yet, or not accepting yet: the instance is starting.
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                ) && Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(error) => return Err(error),
        }
    };
    for link in links {
        writeln!(stream, "{link}")?;
    }
    Ok(())
}

fn listen_at(path: &Path, links: &[String], deeplinks: UnboundedSender<DeeplinkCommand>) {
    dispatch_all(links, &deeplinks);
    // Only the lock holder gets here, so a file already there is a leftover.
    let _ = std::fs::remove_file(path);
    let listener = match UnixListener::bind(path) {
        Ok(listener) => listener,
        Err(error) => {
            warn!(%error, "cannot listen for openlogi:// links from later launches");
            return;
        }
    };
    let spawned = std::thread::Builder::new()
        .name("openlogi-links".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                if let Err(error) = stream.set_read_timeout(Some(READ_TIMEOUT)) {
                    warn!(%error, "dropping an openlogi:// link connection");
                    continue;
                }
                for link in BufReader::new(stream.take(MAX_HANDOFF_BYTES))
                    .lines()
                    .map_while(Result::ok)
                {
                    dispatch(&link, &deeplinks);
                }
            }
        });
    if let Err(error) = spawned {
        warn!(%error, "cannot start the openlogi:// link listener");
    }
}

fn dispatch_all(links: &[String], deeplinks: &UnboundedSender<DeeplinkCommand>) {
    for link in links {
        dispatch(link, deeplinks);
    }
}

fn dispatch(link: &str, deeplinks: &UnboundedSender<DeeplinkCommand>) {
    if let Some(command) = DeeplinkCommand::parse_url(link) {
        info!(link, "openlogi:// link");
        let _ = deeplinks.send(command);
    } else {
        warn!(link, "unknown openlogi:// command — ignoring");
    }
}

fn socket_path() -> io::Result<PathBuf> {
    let dir = openlogi_core::paths::runtime_dir().map_err(io::Error::other)?;
    std::fs::create_dir_all(&dir)?;
    Ok(dir.join("desktop-links.sock"))
}

#[cfg(test)]
mod tests {
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

    use super::*;

    const WAIT: Duration = Duration::from_secs(5);

    fn next(commands: &mut UnboundedReceiver<DeeplinkCommand>) -> DeeplinkCommand {
        let deadline = Instant::now() + WAIT;
        loop {
            if let Ok(command) = commands.try_recv() {
                return command;
            }
            assert!(Instant::now() < deadline, "no command arrived");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn links(links: &[&str]) -> Vec<String> {
        links.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn only_openlogi_links_are_taken_from_the_arguments() {
        let args = [
            "--verbose",
            "openlogi://show",
            "https://x",
            "openlogi://open-settings",
        ];
        assert_eq!(
            links_in(args.map(String::from)),
            ["openlogi://show", "openlogi://open-settings"]
        );
    }

    #[test]
    fn the_first_instance_runs_the_links_it_starts_with() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (sender, mut commands) = unbounded_channel();
        listen_at(
            &dir.path().join("links.sock"),
            &links(&["openlogi://open-settings"]),
            sender,
        );
        assert_eq!(next(&mut commands), DeeplinkCommand::OpenSettings);
    }

    #[test]
    fn a_later_launch_hands_its_links_to_the_first() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("links.sock");
        let (sender, mut commands) = unbounded_channel();
        listen_at(&path, &[], sender);
        forward_to(&path, &links(&["openlogi://show", "openlogi://quit"]), WAIT).expect("forward");
        assert_eq!(next(&mut commands), DeeplinkCommand::Show);
        assert_eq!(next(&mut commands), DeeplinkCommand::Quit);
    }

    #[test]
    fn a_launch_during_startup_waits_for_the_listener() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("links.sock");
        let (sender, mut commands) = unbounded_channel();
        let starting = {
            let path = path.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(300));
                listen_at(&path, &[], sender);
            })
        };
        forward_to(&path, &links(&["openlogi://show"]), WAIT).expect("forward");
        starting.join().expect("listener thread");
        assert_eq!(next(&mut commands), DeeplinkCommand::Show);
    }

    #[test]
    fn a_stalled_client_does_not_block_later_links() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("links.sock");
        let (sender, mut commands) = unbounded_channel();
        listen_at(&path, &[], sender);
        let _stalled = UnixStream::connect(&path).expect("connect");
        forward_to(&path, &links(&["openlogi://show"]), WAIT).expect("forward");
        assert_eq!(next(&mut commands), DeeplinkCommand::Show);
    }
}
