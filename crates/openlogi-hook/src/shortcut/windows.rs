//! Win32 key transitions for a single shortcut recording.

use openlogi_core::binding::{
    KeyCombo, KeyboardUsage,
    shortcut_recording::{KeyEdge, PhysicalKey, RecordingError, ShortcutRecording},
};

#[cfg(target_os = "windows")]
mod listener;
#[cfg(target_os = "windows")]
pub(super) use listener::record;

#[derive(Clone, Copy)]
struct KeyEvent {
    scan: u32,
    extended: bool,
    vk: u32,
    time: u32,
}

#[derive(Default)]
struct WindowsRecording {
    recording: ShortcutRecording,
    pending_ctrl: Option<KeyEvent>,
    skip_ctrl_release: bool,
    altgr_down: bool,
}

impl WindowsRecording {
    fn handle(
        &mut self,
        event: KeyEvent,
        down: bool,
        resolve: impl Fn(KeyboardUsage, u32) -> Option<KeyboardUsage>,
    ) -> Option<Result<KeyCombo, RecordingError>> {
        self.translate(event, down)
            .into_iter()
            .flatten()
            .find_map(|(key, edge)| {
                self.recording.handle_with_layout(key, edge, |usage, _| {
                    // A chord stores only generic Alt. Standalone right Alt keeps its usage.
                    if self.altgr_down {
                        None
                    } else {
                        resolve(usage, event.vk)
                    }
                })
            })
    }

    fn translate(&mut self, data: KeyEvent, down: bool) -> [Option<(PhysicalKey, KeyEdge)>; 2] {
        // Windows can flag the synthetic left Ctrl of AltGr with bit 9. Other
        // drivers deliver Ctrl and extended right Alt at the same timestamp.
        const MARKED_CTRL: u32 = 0x21d;
        let mut edges = [None; 2];
        let right_alt = data.extended && data.scan == 0x38;
        if let Some(ctrl) = self.pending_ctrl.take() {
            let marked = ctrl.scan == MARKED_CTRL;
            if down && right_alt && (marked || ctrl.time == data.time) {
                self.altgr_down = true;
                self.skip_ctrl_release = !marked;
            } else if !marked {
                edges[0] = Some((physical(ctrl.scan, ctrl.extended, ctrl.vk), KeyEdge::Down));
            }
        }
        if data.scan == MARKED_CTRL || (!data.extended && data.scan == 0x1d) {
            if down {
                self.pending_ctrl = Some(data);
                return edges;
            }
            if data.scan == MARKED_CTRL || std::mem::take(&mut self.skip_ctrl_release) {
                return edges;
            }
        }
        if right_alt && !down {
            self.altgr_down = false;
        }
        edges[1] = Some((
            physical(data.scan, data.extended, data.vk),
            if down { KeyEdge::Down } else { KeyEdge::Up },
        ));
        edges
    }
}

/// Set-1 scan positions to USB Keyboard/Keypad usages. E0 distinguishes the
/// editing cluster from the keypad even when Num Lock changes the virtual key.
fn physical(scan: u32, extended: bool, vk: u32) -> PhysicalKey {
    let code = match (extended, scan) {
        (false, 0x01) => 0x29,
        (false, 0x02..=0x0b) => 0x1e + (scan - 2),
        (false, 0x0c..=0x0f) => [0x2d, 0x2e, 0x2a, 0x2b][(scan - 0x0c) as usize],
        (false, 0x10..=0x1b) => [
            0x14, 0x1a, 0x08, 0x15, 0x17, 0x1c, 0x18, 0x0c, 0x12, 0x13, 0x2f, 0x30,
        ][(scan - 0x10) as usize],
        (false, 0x1c) => 0x28,
        (true, 0x1c) => 0x58,
        (false, 0x1d) => 0xe0,
        (true, 0x1d) => 0xe4,
        (false, 0x1e..=0x29) => [
            0x04, 0x16, 0x07, 0x09, 0x0a, 0x0b, 0x0d, 0x0e, 0x0f, 0x33, 0x34, 0x35,
        ][(scan - 0x1e) as usize],
        (false, 0x2a) => 0xe1,
        (false, 0x2b) => 0x31,
        (false, 0x2c..=0x35) => {
            [0x1d, 0x1b, 0x06, 0x19, 0x05, 0x11, 0x10, 0x36, 0x37, 0x38][(scan - 0x2c) as usize]
        }
        (true, 0x35) => 0x54,
        (false, 0x36) => 0xe5,
        (false, 0x37) => 0x55,
        (true, 0x37) => 0x46,
        (false, 0x38) => 0xe2,
        (true, 0x38) => 0xe6,
        (false, 0x39) => 0x2c,
        (false, 0x3b..=0x44) => 0x3a + (scan - 0x3b),
        (false, 0x47..=0x53) => [
            0x5f, 0x60, 0x61, 0x56, 0x5c, 0x5d, 0x5e, 0x57, 0x59, 0x5a, 0x5b, 0x62, 0x63,
        ][(scan - 0x47) as usize],
        (true, 0x47..=0x53) => [
            0x4a, 0x52, 0x4b, 0, 0x50, 0, 0x4f, 0, 0x4d, 0x51, 0x4e, 0x49, 0x4c,
        ][(scan - 0x47) as usize],
        (false, 0x57..=0x58) => 0x44 + (scan - 0x57),
        (true, 0x5b) => 0xe3,
        (true, 0x5c) => 0xe7,
        _ if (0x7c..=0x83).contains(&vk) => 0x68 + (vk - 0x7c),
        _ if vk == 0x92 => 0x67,
        _ => 0,
    };
    u8::try_from(code)
        .ok()
        .and_then(|id| KeyboardUsage::try_new(id).ok())
        .map_or_else(
            || PhysicalKey::Unknown(scan | (u32::from(extended) << 16)),
            PhysicalKey::Usage,
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    const CTRL: KeyEvent = KeyEvent {
        scan: 0x1d,
        extended: false,
        vk: 0xa2,
        time: 10,
    };
    const MARKED_CTRL: KeyEvent = KeyEvent {
        scan: 0x21d,
        time: 9,
        ..CTRL
    };
    const RIGHT_ALT: KeyEvent = KeyEvent {
        scan: 0x38,
        extended: true,
        vk: 0xa5,
        time: 10,
    };
    const LEFT_ALT: KeyEvent = KeyEvent {
        extended: false,
        vk: 0xa4,
        ..RIGHT_ALT
    };
    const E: KeyEvent = KeyEvent {
        scan: 0x12,
        extended: false,
        vk: 0x45,
        time: 12,
    };

    fn record(events: &[(KeyEvent, bool)]) -> Vec<Result<KeyCombo, RecordingError>> {
        let mut recording = WindowsRecording::default();
        events
            .iter()
            .filter_map(|&(event, down)| recording.handle(event, down, |key, _| Some(key)))
            .collect()
    }

    #[test]
    fn releasing_left_ctrl_records_it_without_a_second_key() {
        let mut recording = WindowsRecording::default();
        let mut feed = |down| recording.handle(CTRL, down, |key, _| Some(key));
        assert_eq!(feed(true), None);
        assert_eq!(feed(false), Some(Ok("left_ctrl".parse().unwrap())));
    }

    #[test]
    fn starting_with_ctrl_down_saves_only_the_next_complete_chord() {
        let f5 = KeyEvent {
            scan: 0x3f,
            vk: 0x74,
            ..E
        };
        let keys_down = std::cell::Cell::new(true);
        let mut batches = [
            (true, vec![(f5, true), (f5, false)]),
            (false, vec![(CTRL, false)]),
            // A completed tap can still be queued when the OS first reports neutral.
            (false, vec![(f5, true), (f5, false)]),
            (false, vec![]),
            (
                false,
                vec![(CTRL, true), (f5, true), (f5, false), (CTRL, false)],
            ),
        ]
        .into_iter();
        let mut recording: WindowsRecording = crate::shortcut::fresh_recording(
            || true,
            || keys_down.get(),
            |_| {
                let (down, events) = batches.next().expect("recording should arm at idle");
                keys_down.set(down);
                Ok(!events.is_empty())
            },
        )
        .unwrap();
        let saved = batches
            .flat_map(|(_, events)| events)
            .find_map(|(event, down)| recording.handle(event, down, |key, _| Some(key)));
        assert_eq!(saved, Some(Ok("Ctrl+F5".parse().unwrap())));
    }

    #[test]
    fn altgr_drops_only_the_synthetic_control_pair() {
        let ctrl = PhysicalKey::Usage(KeyboardUsage::try_new(0xe0).unwrap());
        let alt = PhysicalKey::Usage(KeyboardUsage::try_new(0xe6).unwrap());
        for (alt_time, synthetic) in [(10, true), (11, false)] {
            let right_alt = KeyEvent {
                time: alt_time,
                ..RIGHT_ALT
            };
            let mut recording = WindowsRecording::default();
            let edges: Vec<_> = [
                (CTRL, true),
                (right_alt, true),
                (right_alt, false),
                (CTRL, false),
            ]
            .into_iter()
            .flat_map(|(event, down)| recording.translate(event, down))
            .flatten()
            .collect();
            if synthetic {
                assert_eq!(edges, [(alt, KeyEdge::Down), (alt, KeyEdge::Up)]);
            } else {
                assert_eq!(
                    edges,
                    [
                        (ctrl, KeyEdge::Down),
                        (alt, KeyEdge::Down),
                        (alt, KeyEdge::Up),
                        (ctrl, KeyEdge::Up)
                    ]
                );
            }
        }
    }

    #[test]
    fn standalone_altgr_and_separately_pressed_ctrl_alt_remain_recordable() {
        for ctrl in [CTRL, MARKED_CTRL] {
            assert_eq!(
                record(&[
                    (ctrl, true),
                    (RIGHT_ALT, true),
                    (RIGHT_ALT, false),
                    (ctrl, false)
                ]),
                [Ok("right_option".parse().unwrap())]
            );
        }
        let later_alt = KeyEvent {
            time: 11,
            ..RIGHT_ALT
        };
        assert_eq!(
            record(&[
                (CTRL, true),
                (later_alt, true),
                (E, true),
                (E, false),
                (later_alt, false),
                (CTRL, false)
            ]),
            [Ok("Ctrl+Alt+E".parse().unwrap())]
        );
    }

    #[test]
    fn altgr_chords_cannot_be_saved_as_plain_alt() {
        for ctrl in [CTRL, MARKED_CTRL] {
            let results = record(&[
                (ctrl, true),
                (RIGHT_ALT, true),
                (E, true),
                (RIGHT_ALT, false),
                (ctrl, false),
                (E, false),
            ]);
            assert_eq!(results, [Err(RecordingError::Unsupported)]);
        }
        for alt in [LEFT_ALT, RIGHT_ALT] {
            assert_eq!(
                record(&[(alt, true), (E, true), (E, false), (alt, false)]),
                [Ok("Alt+E".parse().unwrap())]
            );
        }
    }
}
