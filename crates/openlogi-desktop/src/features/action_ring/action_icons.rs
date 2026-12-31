use openlogi_core::binding::{Action, ActionRingIcon};

pub(crate) fn action_icon_path(action: &Action) -> &'static str {
    ActionRingIcon::for_action(action).asset_path()
}
