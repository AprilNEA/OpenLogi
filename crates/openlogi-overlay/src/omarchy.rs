//! Optional Omarchy Shell presentation for the existing Actions Ring session.
//! Each invocation uses a dedicated local socket. There is no listener, polling,
//! or extra process on the OpenLogi side, and GPUI remains available as fallback.

use std::borrow::Cow;
use std::env;
use std::future::Future;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use base64::Engine as _;
use openlogi_core::action_ring::DISPLAY_LIFETIME;
use openlogi_core::binding::ActionRingSlot;
use openlogi_ipc::ActionRingInvocation;
use openlogi_ui::action_icons::{RING_CANCEL_ICON, embedded_icon};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::sync::mpsc;
use tokio::time::{self, Instant};

use crate::ipc::OverlayCommand;
use crate::ring::{Geometry, LABEL_MAX_HEIGHT, LabelPlace, action_label};

mod activation;

const OPT_IN: &str = "OPENLOGI_OMARCHY_ACTIONS_RING";
/// Give the Shell at most a few display frames to take ownership of a ring.
/// An absent socket fails immediately; a stuck Shell cannot stall GPUI.
const PRESENT_TIMEOUT: Duration = Duration::from_millis(80);
const MAX_CURSOR_REPLY: u64 = 256;
const MAX_PRESENTATION_BYTES: usize = 32 * 1024;
const PROTOCOL_VERSION: u8 = 2;

// Each shell reply is one ASCII byte. The connection itself identifies the
// session so a queued byte can never control a later ring. See the plugin README.
const PROBE_ACK: u8 = b'p';
const READY: u8 = b'r';
const CANCEL: u8 = b'c';
const UNHOVER: u8 = b'n';
const HOVER_FIRST: u8 = b'0';
const ACTIVATE_FIRST: u8 = b'A';

pub(crate) async fn route(
    native: mpsc::UnboundedSender<Option<ActionRingInvocation>>,
    commands: mpsc::UnboundedSender<OverlayCommand>,
) -> (
    mpsc::UnboundedSender<Option<ActionRingInvocation>>,
    impl Future<Output = ()> + use<>,
) {
    let selection =
        activation::select(env::var_os(OPT_IN).as_deref(), Renderer::from_session).await;
    let (output, external) = match selection {
        Some(selection) => {
            let (output, input) = mpsc::unbounded_channel();
            (output, Some((selection, input, native, commands)))
        }
        None => (native, None),
    };
    (output, async move {
        if let Some((selection, input, native, commands)) = external {
            selection
                .renderer
                .run(input, native, commands, selection.pending)
                .await;
        }
    })
}

struct Renderer {
    hyprland: PathBuf,
    shell: PathBuf,
}

impl Renderer {
    fn from_session() -> Option<Self> {
        let runtime = PathBuf::from(env::var_os("XDG_RUNTIME_DIR")?);
        let signature = env::var_os("HYPRLAND_INSTANCE_SIGNATURE")?;
        let mut components = Path::new(&signature).components();
        if !runtime.is_absolute()
            || !matches!(components.next(), Some(Component::Normal(_)))
            || components.next().is_some()
        {
            return None;
        }
        let directory = runtime.join("hypr").join(signature);
        Some(Self {
            hyprland: directory.join(".socket.sock"),
            shell: directory.join("olog-ring.sock"),
        })
    }

    async fn run(
        &self,
        mut updates: mpsc::UnboundedReceiver<Option<ActionRingInvocation>>,
        native: mpsc::UnboundedSender<Option<ActionRingInvocation>>,
        commands: mpsc::UnboundedSender<OverlayCommand>,
        mut pending: Option<PathBuf>,
    ) {
        let mut update = updates.recv().await;
        while let Some(current) = update {
            let Some(invocation) = current else {
                if native.send(None).is_err() {
                    return;
                }
                update = updates.recv().await;
                continue;
            };
            // Retire a previous GPUI ring before asking the Shell to map one.
            if native.send(None).is_err() {
                return;
            }
            let deadline = Instant::now() + DISPLAY_LIFETIME;
            let socket = tokio::select! {
                biased;
                newer = updates.recv() => {
                    update = newer;
                    continue;
                }
                result = time::timeout(PRESENT_TIMEOUT, self.present(&invocation)) => result,
            };
            let Ok(Ok(mut socket)) = socket else {
                if native.send(Some(invocation)).is_err() {
                    return;
                }
                update = updates.recv().await;
                continue;
            };
            if let Some(path) = pending.take() {
                // Presentation has already been acknowledged. The first
                // action can proceed while the preference is written.
                drop(activation::remember_omarchy(path));
            }
            tokio::select! {
                biased;
                newer = updates.recv() => update = newer,
                () = time::sleep_until(deadline) => {
                    drop(socket);
                    let _ = commands.send(OverlayCommand::Cancel { session_id: invocation.session_id });
                    update = updates.recv().await;
                }
                finished = interact(&mut socket, &invocation, &commands) => {
                    drop(socket);
                    if finished.is_err() {
                        let _ = commands.send(OverlayCommand::Cancel { session_id: invocation.session_id });
                    }
                    update = updates.recv().await;
                }
            }
        }
    }

    async fn probe(&self) -> io::Result<()> {
        let mut socket = UnixStream::connect(&self.shell).await?;
        let request = format!("{{\"version\":{PROTOCOL_VERSION},\"probe\":true}}\n");
        socket.write_all(request.as_bytes()).await?;
        if socket.read_u8().await? != PROBE_ACK {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(())
    }

    async fn present(&self, invocation: &ActionRingInvocation) -> io::Result<UnixStream> {
        let mut shell = UnixStream::connect(&self.shell).await?;
        let cursor = cursor_position(&self.hyprland).await?;
        let mut payload = serde_json::to_vec(&presentation(invocation, cursor)?)?;
        if payload.len() >= MAX_PRESENTATION_BYTES {
            return Err(io::ErrorKind::InvalidData.into());
        }
        payload.push(b'\n');
        shell.write_all(&payload).await?;
        if shell.read_u8().await? != READY {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(shell)
    }
}

#[derive(Deserialize, Serialize)]
struct Point {
    x: f64,
    y: f64,
}

async fn cursor_position(path: &Path) -> io::Result<Point> {
    let mut socket = UnixStream::connect(path).await?;
    socket.write_all(b"j/cursorpos").await?;
    let mut reply = Vec::new();
    socket
        .take(MAX_CURSOR_REPLY)
        .read_to_end(&mut reply)
        .await?;
    Ok(serde_json::from_slice(&reply)?)
}

#[derive(Serialize)]
struct Presentation<'a> {
    version: u8,
    cursor: Point,
    diameter: f32,
    preview_height: f32,
    radius: f32,
    slot_size: f32,
    selected_slot_size: f32,
    glyph_size: f32,
    selected_glyph_size: f32,
    dead_zone: f32,
    cancel_glyph_size: f32,
    cancel_icon: String,
    slots: Vec<Slot<'a>>,
}

#[derive(Serialize)]
struct Slot<'a> {
    index: usize,
    x: f32,
    y: f32,
    label: Cow<'a, str>,
    icon: String,
    preview: LabelPlace,
}

fn presentation(invocation: &ActionRingInvocation, cursor: Point) -> io::Result<Presentation<'_>> {
    let geometry = Geometry::of(invocation.size);
    let locale = openlogi_core::locale::resolve(invocation.language.as_deref());
    let slots = ActionRingSlot::ALL
        .into_iter()
        .enumerate()
        .filter_map(|(index, slot)| {
            let entry = invocation.slots.get(&slot)?;
            Some((index, slot, entry))
        })
        .map(|(index, slot, entry)| {
            let (x, y) = slot.unit_offset();
            Ok(Slot {
                index,
                x,
                y,
                label: action_label(entry, locale),
                icon: icon_url(entry.icon.asset_path())?,
                preview: LabelPlace::of(slot, geometry),
            })
        })
        .collect::<io::Result<_>>()?;
    Ok(Presentation {
        version: PROTOCOL_VERSION,
        cursor,
        diameter: geometry.window,
        preview_height: LABEL_MAX_HEIGHT,
        radius: geometry.radius,
        slot_size: geometry.slot,
        selected_slot_size: geometry.selected_slot,
        glyph_size: geometry.glyph,
        selected_glyph_size: geometry.selected_glyph,
        dead_zone: geometry.dead_zone(),
        cancel_glyph_size: geometry.cancel_glyph,
        cancel_icon: icon_url(RING_CANCEL_ICON)?,
        slots,
    })
}

// Send only the icons used by the displayed ring. The QML image cache keys
// the stable URL by the embedded asset's content, independent of the session.
fn icon_url(path: &str) -> io::Result<String> {
    let bytes = embedded_icon(path).ok_or(io::ErrorKind::InvalidData)?;
    let mut url = String::from("data:image/svg+xml;base64,");
    base64::engine::general_purpose::STANDARD.encode_string(bytes, &mut url);
    Ok(url)
}

async fn interact(
    socket: &mut UnixStream,
    invocation: &ActionRingInvocation,
    commands: &mpsc::UnboundedSender<OverlayCommand>,
) -> io::Result<()> {
    let session_id = invocation.session_id;
    let mut hovered = None;
    loop {
        let event = socket.read_u8().await?;
        if event == CANCEL {
            let _ = commands.send(OverlayCommand::Cancel { session_id });
            return Ok(());
        }
        if let Some(slot) = event_slot(event, ACTIVATE_FIRST, invocation) {
            let _ = commands.send(OverlayCommand::Activate { session_id, slot });
            return Ok(());
        }
        let slot = event_slot(event, HOVER_FIRST, invocation);
        if (event == UNHOVER || slot.is_some()) && slot != hovered {
            hovered = slot;
            let _ = commands.send(OverlayCommand::Hover { session_id, slot });
        }
    }
}

fn event_slot(event: u8, first: u8, invocation: &ActionRingInvocation) -> Option<ActionRingSlot> {
    let index = usize::from(event.checked_sub(first)?);
    ActionRingSlot::ALL
        .get(index)
        .copied()
        .filter(|slot| invocation.slots.contains_key(slot))
}

#[cfg(test)]
mod tests {
    use super::*;
    use openlogi_core::binding::{ActionRingIcon, ActionRingSize};
    use openlogi_ipc::ActionRingPresentation;
    use tokio::net::UnixListener;

    const TEST_DEADLINE: Duration = Duration::from_secs(2);

    fn invocation(session_id: u64) -> ActionRingInvocation {
        ActionRingInvocation {
            session_id,
            slots: [(
                ActionRingSlot::Top,
                ActionRingPresentation {
                    label: "Literal label".into(),
                    literal: true,
                    icon: ActionRingIcon::Copy,
                },
            )]
            .into_iter()
            .collect(),
            language: Some("en".into()),
            size: ActionRingSize::Medium,
        }
    }

    #[test]
    fn shell_uses_the_native_icons_and_hover_previews() {
        let mut sample = invocation(51);
        sample.language = Some("fr".into());
        sample.slots.insert(
            ActionRingSlot::Right,
            ActionRingPresentation {
                label: "Copy".into(),
                literal: false,
                icon: ActionRingIcon::Copy,
            },
        );
        let payload =
            serde_json::to_value(presentation(&sample, Point { x: 0.0, y: 0.0 }).unwrap()).unwrap();
        let right = &payload["slots"][1];
        assert_eq!(right["label"], "Copier");
        assert!(
            right["icon"]
                .as_str()
                .is_some_and(|url| url.starts_with("data:image/svg+xml;base64,"))
        );
        assert_eq!(right["preview"]["horizontal"], "after");
        assert_eq!(right["preview"]["vertical"], "before");
        assert_eq!(payload["slots"][0]["label"], "Literal label");
    }

    #[tokio::test(start_paused = true)]
    async fn missing_shell_falls_back_to_native() {
        let directory = tempfile::tempdir().unwrap();
        let renderer = Renderer {
            hyprland: directory.path().join("hyprland.sock"),
            shell: directory.path().join("shell.sock"),
        };
        let (output, mut native) = mpsc::unbounded_channel();
        let (updates, input) = mpsc::unbounded_channel();
        let (commands, _command_rx) = mpsc::unbounded_channel();
        updates.send(Some(invocation(17))).unwrap();
        let started = Instant::now();
        let check = async move {
            assert_eq!(native.recv().await, Some(None));
            assert_eq!(native.recv().await, Some(Some(invocation(17))));
            assert_eq!(started.elapsed(), Duration::ZERO);
            drop(updates);
        };
        time::timeout(TEST_DEADLINE, async {
            tokio::join!(renderer.run(input, output, commands, None), check);
        })
        .await
        .expect("a missing renderer must deliver the native invocation and stop");
    }

    #[tokio::test]
    async fn omarchy_presentation_peer_stall() {
        let directory = tempfile::tempdir().unwrap();
        let renderer = Renderer {
            hyprland: directory.path().join("hyprland.sock"),
            shell: directory.path().join("shell.sock"),
        };
        let hyprland = UnixListener::bind(&renderer.hyprland).unwrap();
        let shell = UnixListener::bind(&renderer.shell).unwrap();
        let (output, mut native) = mpsc::unbounded_channel();
        let (updates, input) = mpsc::unbounded_channel();
        let (commands, _command_rx) = mpsc::unbounded_channel();
        updates.send(Some(invocation(17))).unwrap();
        let cursor_reply = async {
            let (mut stream, _) = hyprland.accept().await.unwrap();
            let mut command = [0; 11];
            stream.read_exact(&mut command).await.unwrap();
            stream.write_all(br#"{"x":0,"y":0}"#).await.unwrap();
        };
        let silent_peer = async {
            let (mut stream, _) = shell.accept().await.unwrap();
            let mut payload = Vec::new();
            // The renderer writes a frame but receives no acknowledgement.
            // EOF after the timeout tells the plugin to dismiss a late show.
            stream.read_to_end(&mut payload).await.unwrap();
            assert_eq!(payload.last(), Some(&b'\n'));
        };
        let check = async {
            assert_eq!(native.recv().await, Some(None));
            assert_eq!(native.recv().await, Some(Some(invocation(17))));
            drop(updates);
        };
        time::timeout(TEST_DEADLINE, async {
            tokio::join!(
                renderer.run(input, output, commands, None),
                cursor_reply,
                silent_peer,
                check
            );
        })
        .await
        .expect("a silent renderer must not stall the native overlay");
    }

    #[tokio::test]
    async fn omarchy_first_success_after_late_shell_start_is_remembered() {
        let directory = tempfile::tempdir().unwrap();
        let renderer = Renderer {
            hyprland: directory.path().join("hyprland.sock"),
            shell: directory.path().join("shell.sock"),
        };
        let state = directory.path().join("actions-ring-renderer");
        let (output, mut native) = mpsc::unbounded_channel();
        let (updates, input) = mpsc::unbounded_channel();
        let (commands, _command_rx) = mpsc::unbounded_channel();
        let check = async {
            updates.send(Some(invocation(25))).unwrap();
            assert_eq!(native.recv().await, Some(None));
            assert_eq!(native.recv().await, Some(Some(invocation(25))));
            assert!(!state.exists());

            let hyprland = UnixListener::bind(&renderer.hyprland).unwrap();
            let shell = UnixListener::bind(&renderer.shell).unwrap();
            updates.send(Some(invocation(26))).unwrap();
            let cursor_reply = async {
                let (mut stream, _) = hyprland.accept().await.unwrap();
                let mut command = [0; 11];
                stream.read_exact(&mut command).await.unwrap();
                assert_eq!(&command, b"j/cursorpos");
                stream.write_all(br#"{"x":0,"y":0}"#).await.unwrap();
            };
            let confirm = async {
                let (mut stream, _) = shell.accept().await.unwrap();
                let mut frame = Vec::new();
                tokio::io::AsyncBufReadExt::read_until(
                    &mut tokio::io::BufReader::new(&mut stream),
                    b'\n',
                    &mut frame,
                )
                .await
                .unwrap();
                let sent: serde_json::Value = serde_json::from_slice(&frame).unwrap();
                assert_eq!(sent["version"], PROTOCOL_VERSION);
                assert!(sent.get("probe").is_none());
                stream.write_u8(READY).await.unwrap();
                assert_eq!(native.recv().await, Some(None));

                let mut writes = time::interval(Duration::from_millis(5));
                while !state.exists() {
                    writes.tick().await;
                }
                assert_eq!(std::fs::read_to_string(&state).unwrap(), "omarchy\n");
                assert!(
                    native.try_recv().is_err(),
                    "the late Shell now owns the ring"
                );
                drop(updates);
            };
            tokio::join!(cursor_reply, confirm);
        };
        time::timeout(TEST_DEADLINE, async {
            tokio::join!(
                renderer.run(input, output, commands, Some(state.clone())),
                check,
            );
        })
        .await
        .expect("a delayed Shell must own the next invocation and persist the choice");
    }

    #[tokio::test]
    async fn session_filters_slots_deduplicates_hover_and_stops_on_activation() {
        let (mut shell, mut client) = UnixStream::pair().unwrap();
        let (commands, mut received) = mpsc::unbounded_channel();
        // Top, duplicate top, unknown slot, unhover, activate empty slot,
        // activate top, then a byte that must not produce a second action.
        time::timeout(TEST_DEADLINE, async {
            shell.write_all(b"001nBAc").await.unwrap();
            interact(&mut client, &invocation(51), &commands).await
        })
        .await
        .expect("the terminal event must end the renderer interaction")
        .unwrap();
        assert_eq!(
            received.try_recv().unwrap(),
            OverlayCommand::Hover {
                session_id: 51,
                slot: Some(ActionRingSlot::Top),
            },
        );
        assert_eq!(
            received.try_recv().unwrap(),
            OverlayCommand::Hover {
                session_id: 51,
                slot: None,
            },
        );
        assert_eq!(
            received.try_recv().unwrap(),
            OverlayCommand::Activate {
                session_id: 51,
                slot: ActionRingSlot::Top,
            },
        );
        assert_eq!(received.try_recv(), Err(mpsc::error::TryRecvError::Empty));
    }

    #[tokio::test]
    async fn shell_receives_pointer_and_presentation_only() {
        let directory = tempfile::tempdir().unwrap();
        let renderer = Renderer {
            hyprland: directory.path().join("hyprland.sock"),
            shell: directory.path().join("shell.sock"),
        };
        let hyprland = UnixListener::bind(&renderer.hyprland).unwrap();
        let shell = UnixListener::bind(&renderer.shell).unwrap();
        let cursor_reply = async {
            let (mut socket, _) = hyprland.accept().await.unwrap();
            let mut command = [0; 11];
            socket.read_exact(&mut command).await.unwrap();
            assert_eq!(&command, b"j/cursorpos");
            socket.write_all(br#"{"x":-8,"y":26}"#).await.unwrap();
        };
        let shell_reply = async {
            let (mut socket, _) = shell.accept().await.unwrap();
            let mut line = Vec::new();
            tokio::io::AsyncBufReadExt::read_until(
                &mut tokio::io::BufReader::new(&mut socket),
                b'\n',
                &mut line,
            )
            .await
            .unwrap();
            assert_eq!(line.last(), Some(&b'\n'));
            let payload: serde_json::Value = serde_json::from_slice(&line).unwrap();
            assert_eq!(payload["cursor"]["x"].as_f64(), Some(-8.0));
            assert_eq!(payload["slots"][0]["label"], "Literal label");
            assert_eq!(payload["slots"][0]["index"], 0);
            assert!(!payload.as_object().unwrap().contains_key("session_id"));
            assert!(
                !payload["slots"][0]
                    .as_object()
                    .unwrap()
                    .contains_key("action")
            );
            socket.write_all(b"r").await.unwrap();
        };
        let sample = invocation(51);
        let (opened, (), ()) = time::timeout(TEST_DEADLINE, async {
            tokio::join!(renderer.present(&sample), cursor_reply, shell_reply)
        })
        .await
        .expect("the presentation must reach the peer before its acknowledgement");
        drop(opened.expect("an acknowledged renderer accepts the ring"));
    }
}
