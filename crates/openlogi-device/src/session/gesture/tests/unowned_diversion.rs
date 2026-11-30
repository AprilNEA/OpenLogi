//! Arm-time release of stale diversions on controls this session leaves native.

use std::collections::BTreeSet;

use crate::reprog_controls::{self, CidFlags};

use super::arm::unowned_divertable_cids;

fn divertable(cid: u16) -> reprog_controls::CtrlIdInfo {
    reprog_controls::CtrlIdInfo {
        cid,
        task_id: 0,
        flags: CidFlags::DIVERTABLE.bits() | CidFlags::RAW_XY.bits(),
    }
}

#[test]
fn unowned_openlogi_managed_cids_are_candidates() {
    let controls = [divertable(0x0052), divertable(0x0053)];
    let owned = BTreeSet::from([0x0053]);

    assert_eq!(
        unowned_divertable_cids(&controls, &owned),
        vec![0x0052],
        "a managed control this session does not own is a release candidate"
    );
}

#[test]
fn foreign_managed_cids_stay_out_of_scope() {
    let controls = [divertable(0x00ff), divertable(0x0052)];
    let owned = BTreeSet::new();

    assert_eq!(
        unowned_divertable_cids(&controls, &owned),
        vec![0x0052],
        "only OpenLogi-managed CIDs are candidates for release"
    );
}

#[test]
fn non_divertable_controls_are_not_candidates() {
    let controls = [reprog_controls::CtrlIdInfo {
        cid: 0x0052,
        task_id: 0,
        flags: CidFlags::REPROGRAMMABLE.bits(),
    }];

    assert!(
        unowned_divertable_cids(&controls, &BTreeSet::new()).is_empty(),
        "a control the device will not divert is never a release candidate"
    );
}
