//! `openlogi://` links on Linux, where GPUI never calls `on_open_urls`.
//!
//! The desktop entry runs `openlogi-desktop %u`, so a link arrives as a
//! command-line argument. The first instance takes the links it was started
//! with and listens on a socket in the user's runtime directory; a later
//! launch, which loses the single-instance lock, hands its links to that
//! socket and exits.

use std::io::{self, BufRead as _, BufReader, Read as _, Write as _};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;

use openlogi_core::brand::DeeplinkCommand;
use tokio::sync::mpsc::UnboundedSender;
use tracing::{info, warn};

/// The most one launch may send: a handful of links, never a stream.
const MAX_HANDOFF_BYTES: u64 = 16 * 1024;

/// The `openlogi://` links among a launch's arguments.
pub fn links_in(args: impl IntoIterator<Item = String>) -> Vec<String> {
    let prefix = format!("{}://", DeeplinkCommand::SCHEME);
    args.into_iter()
        .filter(|arg| arg.starts_with(&prefix))
        .collect()
}

/// Hand `links` to the running instance.
pub fn forward(links: &[String]) -> io::Result<()> {
    let mut stream = UnixStream::connect(socket_path()?)?;
    for link in links {
        writeln!(stream, "{link}")?;
    }
    Ok(())
}

/// Send `links` to the app, then accept links later launches forward.
///
/// Call only while holding the GUI's single-instance lock: a socket file
/// left at the path is then a dead instance's, and is replaced.
pub fn listen(links: &[String], deeplinks: UnboundedSender<DeeplinkCommand>) {
    for link in links {
        dispatch(link, &deeplinks);
    }
    let listener = match socket_path().and_then(|path| {
        // Only the lock holder gets here, so the file is a leftover.
        let _ = std::fs::remove_file(&path);
        UnixListener::bind(path)
    }) {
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
    use super::*;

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
}
