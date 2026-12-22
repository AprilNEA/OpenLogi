//! Headset hardware microphone noise reduction (`0x8310` functions 4/5) card
//! mirrored on the Device tab.

use gpui::{Context, IntoElement};
use gpui_kit::component::{Disableable as _, Icon, Selectable as _};

use crate::app::AppView;
use crate::features::audio::AUDIO_ICON;
use crate::state::{AppState, DeviceRecord, Load};
use crate::ui::components::{PanelCard, Toggle, toggle_row};
use crate::ui::theme::Palette;

/// Headset hardware microphone noise reduction (`0x8310` functions 4/5),
/// mirrored on the Device tab just like G HUB's PRO X settings page.
pub(super) fn headset_noise_reduction_card(
    pal: Palette,
    cx: &mut Context<AppView>,
) -> Option<impl IntoElement> {
    let state = AppState::try_read(cx)?;
    if !state.current_equalizer_supported() {
        return None;
    }
    let online = state.current_record().is_some_and(DeviceRecord::is_online);
    let Load::Ready(eq) = state.current_equalizer_load() else {
        return None;
    };
    let enabled = eq.mic_noise_reduction?;
    Some(PanelCard::new(
        tr!("audio.mic_noise_reduction"),
        Icon::empty().path(AUDIO_ICON),
        toggle_row(
            "device-mic-noise-reduction-row",
            pal,
            tr!("audio.mic_noise_reduction_toggle"),
            tr!("audio.mic_noise_reduction_description"),
            Toggle::new("device-mic-noise-reduction-toggle")
                .selected(enabled)
                .disabled(!online)
                .on_change(|next, _window, cx| {
                    let val = *next;
                    AppState::apply_with_cx(cx, |state, cx| {
                        state.commit_mic_noise_reduction(val, cx)
                    });
                }),
        ),
    ))
}
