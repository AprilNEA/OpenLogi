//! Receivers settings page: every pairing slot of each connected receiver —
//! which device sits in it, whether it is connected, and which slots are
//! empty or hold a leftover pairing that can be removed on its own.

use gpui::App;
use openlogi_core::hid::ReceiverBrand;

use super::assets::action_button;
use super::{
    AppState, Icon, ParentElement, SettingField, SettingGroup, SettingItem, SettingPage,
    SharedString, Styled, div, h_flex,
};
use crate::state::{ReceiverSlot, ReceiverSlots, RemovalOrigin, SlotOccupant};
use crate::ui::theme::{Palette, Typography as _};

/// The Receivers page for the receivers `AppState` currently lists.
pub(super) fn receivers_page(receivers: &[ReceiverSlots]) -> SettingPage {
    let page = SettingPage::new(tr!("receivers.receivers"))
        .icon(Icon::empty().path("action-icons/bolt.svg"))
        .description(tr!("receivers.receivers_description"))
        .resettable(false);
    if receivers.is_empty() {
        return page.group(
            SettingGroup::new().item(
                SettingItem::new(
                    tr!("receivers.no_receiver"),
                    SettingField::render(|_, _, _| div()),
                )
                .description(tr!("receivers.no_receiver_description")),
            ),
        );
    }
    page.groups(
        receivers
            .iter()
            .enumerate()
            .map(|(index, receiver)| receiver_group(index, receiver)),
    )
}

fn receiver_group(index: usize, receiver: &ReceiverSlots) -> SettingGroup {
    let used = receiver.used().to_string();
    let usage = match receiver.capacity {
        Some(total) => {
            tr!("receivers.slots_used", used => used, total => total.to_string())
        }
        None => tr!("receivers.slots_occupied", used => used),
    };
    SettingGroup::new()
        .title(receiver_title(receiver))
        .description(usage)
        .items(
            receiver
                .slots
                .iter()
                .map(|slot| slot_item(index, slot.clone())),
        )
}

/// The receiver's family name, or what the agent called it when the family
/// has no name of its own here.
fn receiver_title(receiver: &ReceiverSlots) -> SharedString {
    match receiver.brand {
        Some(ReceiverBrand::Bolt) => tr!("device.bolt_receiver"),
        Some(ReceiverBrand::Unifying) => tr!("device.unifying_receiver"),
        Some(ReceiverBrand::Nano | ReceiverBrand::Lightspeed) | None => {
            receiver.name.clone().into()
        }
    }
}

fn slot_item(receiver_index: usize, slot: ReceiverSlot) -> SettingItem {
    let title = tr!("device.receiver_slot_number", number => slot.slot.to_string());
    SettingItem::new(
        title,
        SettingField::render(move |_, _, cx| {
            let pal = crate::ui::theme::palette(cx);
            let name = slot_name(cx, &slot.occupant);
            occupant_field(receiver_index, slot.slot, &slot.occupant, &name, pal)
        }),
    )
}

/// The name the device's card currently shows, so a rename reaches this page
/// without waiting for another inventory snapshot.
fn slot_name(cx: &App, occupant: &SlotOccupant) -> SharedString {
    AppState::try_read(cx).map_or_else(
        || occupant.reported_name().into(),
        |state| occupant.display_name(state.devices()).into(),
    )
}

fn occupant_field(
    receiver_index: usize,
    slot: u8,
    occupant: &SlotOccupant,
    name: &str,
    pal: Palette,
) -> gpui::Div {
    let row = h_flex().items_center().gap_2().text_body();
    match occupant {
        SlotOccupant::Empty => row
            .text_color(pal.text_muted)
            .child(tr!("receivers.empty_slot")),
        SlotOccupant::Device { online, .. } => row
            .child(div().text_color(pal.text_primary).child(name.to_string()))
            .child(
                div()
                    .text_caption()
                    .text_color(pal.text_muted)
                    .child(if *online {
                        tr!("device.connected")
                    } else {
                        tr!("device.offline")
                    }),
            ),
        SlotOccupant::OldPairing { route, .. } => {
            let occupant = occupant.clone();
            let route = route.clone();
            row.child(
                div()
                    .text_color(pal.text_muted)
                    .child(tr!("receivers.old_pairing_of", name => name.to_string())),
            )
            .child(action_button(
                SharedString::from(format!("receiver-{receiver_index}-unpair-{slot}")),
                tr!("receivers.unpair"),
                pal,
                move |cx| {
                    let name = slot_name(cx, &occupant);
                    AppState::apply(cx, |state| {
                        state.remove_stale_pairing(route.clone(), &name, RemovalOrigin::Settings)
                    });
                },
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use gpui::{AppContext as _, Modifiers, TestAppContext, VisualTestContext, px, size};
    use openlogi_core::config::{Config, UiScale};
    use openlogi_core::device::{
        Capabilities, DeviceInventory, DeviceKind, DeviceModelInfo, DeviceTransports, PairedDevice,
        ReceiverInfo,
    };
    use openlogi_core::hid::DeviceRoute;

    use super::*;
    use crate::services::assets::AssetResolver;
    use crate::services::i18n::LOCALE_LOCK;
    use crate::services::ipc::{Command, UnpairDevice, UnpairIntent};
    use crate::state::{DeviceRecord, Sources};
    use crate::ui::theme;

    struct Harness {
        occupant: SlotOccupant,
        slot: u8,
    }

    impl gpui::Render for Harness {
        fn render(
            &mut self,
            _: &mut gpui::Window,
            cx: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
            let pal = theme::palette(cx);
            let name = slot_name(cx, &self.occupant);
            occupant_field(0, self.slot, &self.occupant, &name, pal)
        }
    }

    fn bolt_keyboard_leftovers_inventory() -> DeviceInventory {
        DeviceInventory {
            receiver: ReceiverInfo {
                name: "Bolt Receiver".to_string(),
                vendor_id: 0x046d,
                product_id: 0xc548,
                unique_id: Some("OL-BOLT-UID-0002".to_string()),
            },
            paired: [2u8, 3, 4]
                .into_iter()
                .map(|slot| PairedDevice {
                    slot,
                    codename: Some("MX MCHNCL".to_string()),
                    wpid: Some(0xb366),
                    kind: DeviceKind::Keyboard,
                    online: slot == 4,
                    battery: None,
                    model_info: Some(DeviceModelInfo {
                        entity_count: 1,
                        serial_number: Some("OLKB00000001".to_string()),
                        unit_id: [0x4f, 0x4c, 0x4b, 0x01],
                        transports: DeviceTransports::default(),
                        model_ids: [0xb366, 0, 0],
                        extended_model_id: 0,
                    }),
                    capabilities: Some(Capabilities::presumed_from_kind(DeviceKind::Keyboard)),
                    settings_revision: 0,
                    hidpp10: false,
                })
                .collect(),
        }
    }

    /// The Unpair control on the Receivers page sends one slot's route to the
    /// agent when clicked.
    #[gpui::test]
    fn receiver_slot_unpair_from_settings(cx: &mut TestAppContext) {
        let _locale = LOCALE_LOCK.lock().unwrap();
        rust_i18n::set_locale("en");
        let inventory = bolt_keyboard_leftovers_inventory();
        let (commands, mut ipc) = tokio::sync::mpsc::unbounded_channel();
        cx.update(|cx| {
            gpui_kit::init(cx);
            theme::register_builtin_themes(cx);
            let mut config = Config::ephemeral();
            config.app_settings.ui_scale = UiScale::ExtraLarge;
            let state = cx.new(|_| {
                AppState::new(Sources {
                    inventories: std::slice::from_ref(&inventory),
                    ..Sources::in_memory(config, &AssetResolver::new(), commands)
                })
            });
            AppState::set_global(state, cx);
        });
        let route = DeviceRoute::Bolt {
            receiver_uid: "OL-BOLT-UID-0002".to_string(),
            slot: 3,
        };
        let occupant = cx.update(|cx| {
            let record_key = AppState::try_read(cx)
                .and_then(|state| state.devices().first().map(DeviceRecord::record_key))
                .expect("leftover inventory builds one card");
            SlotOccupant::OldPairing {
                record_key,
                reported_name: "MX MCHNCL".to_string(),
                route: route.clone(),
            }
        });
        let handle = cx.open_window(size(px(480.), px(120.)), |window, cx| {
            let harness = cx.new(|_| Harness { occupant, slot: 3 });
            gpui_kit::component::Root::new(harness, window, cx)
        });
        let mut visual = VisualTestContext::from_window(handle.into(), cx);
        visual.update(|window, cx| {
            theme::apply_scale(window, UiScale::ExtraLarge);
            window.draw(cx).clear(cx);
        });
        let button = visual
            .debug_bounds("receiver-0-unpair-3")
            .expect("slot 3's Unpair button renders");
        visual.simulate_click(button.center(), Modifiers::default());
        visual.update(|window, cx| window.draw(cx).clear(cx));

        let name = visual.update(|_, cx| {
            AppState::try_read(cx)
                .unwrap()
                .devices()
                .first()
                .map_or_else(|| "MX MCHNCL".to_string(), |card| card.display_name.clone())
        });
        let command = ipc.try_recv().expect("Unpair was sent to the agent");
        let Command::UnpairDevice(UnpairDevice {
            route: sent_route,
            intent: sent_intent,
        }) = command
        else {
            panic!("expected UnpairDevice, got another command");
        };
        assert_eq!(sent_route, route);
        assert_eq!(
            sent_intent,
            UnpairIntent::StalePairing {
                name,
                origin: RemovalOrigin::Settings,
            }
        );
        assert!(ipc.try_recv().is_err(), "only the clicked slot is unpaired");
    }
}
