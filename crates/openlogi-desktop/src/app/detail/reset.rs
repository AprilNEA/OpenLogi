//! Confirmation and result presentation for resetting one device.

use gpui::{App, SharedString, Window};
use gpui_kit::component::{
    WindowExt as _,
    button::{Button, ButtonVariant, ButtonVariants as _},
    dialog::DialogButtonProps,
};
use openlogi_core::config::DeviceResetField;

use crate::state::{AppState, DeviceKey};
use crate::ui::components::control_button;

pub(super) fn button(cx: &App) -> Option<Button> {
    let (key, name) = AppState::try_read(cx)?.device_reset_target()?;
    Some(
        control_button("reset-device-settings")
            .danger()
            .label(tr!("device.reset_to_defaults"))
            .on_click(move |_, window, cx| confirm(&key, &name, window, cx)),
    )
}

fn confirm(key: &DeviceKey, name: &str, window: &mut Window, cx: &mut App) {
    let key = key.clone();
    let name = name.to_owned();
    window.open_alert_dialog(cx, move |alert, _, _| {
        let key = key.clone();
        let name = name.clone();
        alert
            .title(tr!("device.reset_named_question", name => name.clone()))
            .description(tr!("device.reset_description"))
            .button_props(
                DialogButtonProps::default()
                    .ok_text(tr!("device.reset_to_defaults"))
                    .ok_variant(ButtonVariant::Danger)
                    .cancel_text(tr!("common.cancel"))
                    .show_cancel(true),
            )
            .on_ok(move |_, window, cx| {
                let result = AppState::update(cx, |state, cx| {
                    let (events, result) = state.reset_device_settings(&key);
                    events.emit(cx);
                    result
                });
                if let Some(result) = result {
                    let window = window.window_handle();
                    let key = key.clone();
                    let name = name.clone();
                    cx.spawn(async move |cx| {
                        let outcome = result.await.ok().flatten();
                        cx.update(|cx| {
                            AppState::apply(cx, |state| state.device_defaults_applied(&key));
                            AppState::load_current_device_reads(cx);
                            let _ = window.update(cx, |_, window, cx| {
                                show_result(&name, outcome.as_deref(), window, cx);
                            });
                        });
                    })
                    .detach();
                }
                true
            })
    });
}

fn show_result(
    name: &str,
    outcome: Option<&[DeviceResetField]>,
    window: &mut Window,
    cx: &mut App,
) {
    let title = tr!("device.reset_result_title", name => name.to_owned());
    let description = match outcome {
        Some([]) => tr!("device.reset_result_applied"),
        Some(fields) => {
            let fields = fields
                .iter()
                .copied()
                .map(|field| field_label(field).to_string())
                .collect::<Vec<_>>()
                .join(", ");
            tr!("device.reset_result_partial", fields => fields)
        }
        None => tr!("device.reset_result_unconfirmed"),
    };
    window.open_alert_dialog(cx, move |alert, _, _| {
        alert.title(title.clone()).description(description.clone())
    });
}

fn field_label(field: DeviceResetField) -> SharedString {
    match field {
        DeviceResetField::Dpi => tr!("pointer.dpi"),
        DeviceResetField::SmartShift => tr!("pointer.smartshift"),
        DeviceResetField::ScrollWheel => tr!("device.reset_field_scroll_wheel"),
        DeviceResetField::ScrollInversion => tr!("device.reset_field_scroll_inversion"),
        DeviceResetField::PointerSpeed => tr!("pointer.pointer_speed"),
        DeviceResetField::FnLock => tr!("device.fn_lock"),
        DeviceResetField::Lighting => tr!("device.lighting"),
        DeviceResetField::ReportRate => tr!("pointer.report_rate"),
        DeviceResetField::ForceSensing => tr!("device.reset_field_force_sensing"),
        DeviceResetField::DisabledKeys => tr!("device.reset_field_disabled_keys"),
        DeviceResetField::OnboardMemory => tr!("pointer.onboard_memory"),
    }
}
