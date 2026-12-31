//! Hotspot metadata ships as `core_metadata.json` on newer depots and
//! `metadata.json` on older ones. The two generations *mostly* share a schema,
//! but older `metadata.json` files (e.g. the G513 keyboard depot) identify
//! assignments by `slotId` only — there is no `slotName` — so every
//! observed-optional field must stay soft: one missing field would otherwise
//! fail the whole file and drop the `origin` dimensions the renderer needs.
//!
//! The schema below is observed-from-the-wild, not derived from any Logitech
//! specification.
//!
//! ```json
//! {
//!   "images": [
//!     {
//!       "key": "device_image",
//!       "origin": { "width": 687, "height": 1024 }
//!     },
//!     {
//!       "key": "device_buttons_image",
//!       "origin": { "width": 687, "height": 1024 },
//!       "assignments": [
//!         { "slotId": "...", "slotName": "SLOT_NAME_MIDDLE_BUTTON",
//!           "marker": { "x": 73, "y": 18 } }
//!       ]
//!     }
//!   ]
//! }
//! ```
//!
//! `marker.{x,y}` is a percentage 0..100 of the device image's origin
//! dimensions (G-series depots: pixels). Assignments also carry a `label`,
//! which is not read: Options+ depots put a −1/0/+1 direction code there,
//! G HUB depots a pixel position that can be fractional.

use std::path::Path;

use serde::Deserialize;

use crate::error::AssetError;
use crate::http;

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct Metadata {
    pub images: Vec<ImageEntry>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ImageEntry {
    pub key: String,
    /// The canvas the markers were authored on. The K400 Plus and other
    /// touchpad devices leave it out of their gesture views.
    pub origin: Option<Origin>,
    #[serde(default)]
    pub assignments: Vec<Assignment>,
}

/// In pixels, and fractional where Logi scaled the canvas: the G915 TKL's is
/// 2226.25 × 901.5.
#[derive(Debug, Deserialize, Clone, Copy, PartialEq)]
pub struct Origin {
    pub width: f32,
    pub height: f32,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Assignment {
    /// E.g. `mx-keys-mini-2b369_c266`. On keyboard depots the `_c<decimal>`
    /// suffix is the key's HID++ `0x1b04` control ID. Empty on depots that
    /// predate the field.
    #[serde(rename = "slotId", default)]
    pub slot_id: String,
    /// Empty on older keyboard depots whose assignments carry only `slotId`;
    /// `map_slot_name`-style consumers treat unknown names as "no hotspot".
    #[serde(rename = "slotName", default)]
    pub slot_name: String,
    /// Camera depots ship marker-less settings-slot assignments (under the
    /// `device_camera_image` entry, which no hotspot consumer reads); a
    /// missing marker defaults to the origin rather than failing the file.
    #[serde(default)]
    pub marker: Point,
}

impl Assignment {
    /// The decimal after the trailing `_c`, as in `ergo-k860-6b359_c111` for the
    /// Lock key (`0x006f`). `None` for settings slots (`…_touchpad_settings`)
    /// and any depot that names slots differently.
    #[must_use]
    pub fn control_id(&self) -> Option<u16> {
        let (_, cid) = self.slot_id.rsplit_once("_c")?;
        cid.parse().ok()
    }

    /// The G-number in a G-series slot id (`g502wireless_g7_m1` → 7). These
    /// depots place markers in pixels, not percent.
    #[must_use]
    pub fn g_number(&self) -> Option<u8> {
        let (rest, mode) = self.slot_id.rsplit_once('_')?;
        mode.strip_prefix('m')?.parse::<u8>().ok()?;
        rest.rsplit_once("_g")?.1.parse().ok()
    }

    /// The row-major wire index after the trailing `_g`, as in
    /// `mx-keys-c354_g5` for the middle key of the 3×3 grid (1 = top-left). Grid
    /// keys report through the vendor report, not `0x1b04` controls, so no
    /// Logitech depot carries this suffix — only OpenLogi-authored depots do.
    /// Which indices exist is the keypad model's decision, so the decode returns
    /// the raw number and the consumer validates it.
    #[must_use]
    pub fn grid_index(&self) -> Option<u8> {
        let (_, index) = self.slot_id.rsplit_once("_g")?;
        index.parse().ok()
    }
}

#[derive(Debug, Deserialize, Clone, Copy, Default, PartialEq)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

impl Metadata {
    /// Load and parse a metadata JSON file from disk.
    pub fn load_from(path: &Path) -> Result<Self, AssetError> {
        http::load_json(path)
    }

    /// Both image entries always share the same origin in practice.
    #[must_use]
    pub fn origin(&self) -> Option<Origin> {
        self.images.first().and_then(|i| i.origin)
    }

    /// The image entry for `key`.
    #[must_use]
    pub fn image(&self, key: &str) -> Option<&ImageEntry> {
        self.images.iter().find(|i| i.key == key)
    }

    /// Slot-name → application-button mapping is intentionally left to the
    /// consumer: `openlogi-core`, not this crate, owns `ButtonId`.
    pub fn assignments(&self) -> impl Iterator<Item = &Assignment> + '_ {
        self.images
            .iter()
            .find(|i| i.key == "device_buttons_image")
            .into_iter()
            .flat_map(|img| img.assignments.iter())
    }
}

#[cfg(test)]
mod tests {
    use super::Metadata;

    #[test]
    fn gaming_slot_ids_decode_their_g_number() {
        let slot = |id: &str| super::Assignment {
            slot_id: id.into(),
            slot_name: String::new(),
            marker: super::Point::default(),
        };
        assert_eq!(slot("g502wireless_g7_m1").g_number(), Some(7));
        assert_eq!(slot("g502wireless_g11_m1").g_number(), Some(11));
        assert_eq!(slot("g513_g1_m1").g_number(), Some(1));
        assert_eq!(slot("mx-keys-mini-2b369_c266").g_number(), None);
        assert_eq!(slot("g502wireless_g7").g_number(), None);
    }

    #[test]
    fn slot_ids_decode_their_control_id() {
        let json = r#"{
          "images": [
            {
              "key": "device_keys_image",
              "origin": { "width": 1872, "height": 728 },
              "assignments": [
                { "slotId": "mx-keys-mini-2b369_c266", "slotName": "SLOT_NAME_SCREEN_CAPTURE",
                  "marker": { "x": 53.5, "y": 13.8 } },
                { "slotId": "k400-4404d_touchpad_settings", "slotName": "SLOT_NAME_ZOOM_GESTURE",
                  "marker": { "x": 79, "y": 48 } },
                { "slotId": "g513_g1_m1", "marker": { "x": 370, "y": 300 } }
              ]
            }
          ]
        }"#;
        let meta: Metadata = serde_json::from_str(json).expect("parses");
        let cids: Vec<Option<u16>> = meta.images[0]
            .assignments
            .iter()
            .map(super::Assignment::control_id)
            .collect();
        assert_eq!(cids, vec![Some(0x010a), None, None]);
    }

    /// The legacy G513 macro slot name also contains `_g` but never decodes: the
    /// suffix must end the slot ID, not sit in its middle.
    #[test]
    fn slot_ids_decode_their_grid_index() {
        let json = r#"{
          "images": [
            {
              "key": "device_keys_image",
              "origin": { "width": 935, "height": 1105 },
              "assignments": [
                { "slotId": "mx-creative-keypad-c354_g1", "marker": { "x": 24.87, "y": 20.77 } },
                { "slotId": "mx-creative-keypad-c354_g9", "marker": { "x": 75.73, "y": 63.84 } },
                { "slotId": "mx-creative-keypad-c354_c417", "marker": { "x": 25.2, "y": 82.0 } },
                { "slotId": "g513_g1_m1", "marker": { "x": 370, "y": 300 } }
              ]
            }
          ]
        }"#;
        let meta: Metadata = serde_json::from_str(json).expect("parses");
        let indices: Vec<Option<u8>> = meta.images[0]
            .assignments
            .iter()
            .map(super::Assignment::grid_index)
            .collect();
        assert_eq!(indices, vec![Some(1), Some(9), None, None]);
    }

    /// Older keyboard depots (G513) identify assignments by `slotId` only —
    /// no `slotName` — and add fields like `assignmentOffset`. Parsing must
    /// not fail wholesale: the renderer still needs `origin`, and unknown
    /// slot names already degrade to "no hotspot" in the consumer.
    #[test]
    fn old_slot_id_only_metadata_parses() {
        let json = r#"{
          "images": [
            {
              "key": "device_image",
              "origin": { "width": 3598, "height": 1315 },
              "assignmentOffset": { "x": 800, "y": 0 },
              "assignments": [
                { "slotId": "g513_g1_m1",
                  "marker": { "x": 370, "y": 300 },
                  "label":  { "x": -1200, "y": 300 } }
              ]
            }
          ]
        }"#;
        let meta: Metadata = serde_json::from_str(json).expect("old schema must parse");
        let origin = meta.origin().expect("origin survives");
        assert_eq!((origin.width, origin.height), (3598., 1315.));
        assert_eq!(meta.images[0].assignments[0].slot_name, "");
    }

    /// G HUB depots put a pixel position in `label`, not a direction code,
    /// and the G203 LIGHTSYNC's is fractional. A field nothing reads must not
    /// fail the whole file and drop every marker with it.
    #[test]
    fn fractional_label_positions_parse() {
        let json = r#"{
          "images": [
            {
              "key": "device_image",
              "origin": { "width": 1440, "height": 2791 },
              "assignments": [
                { "slotId": "g102g203_g1_m1",
                  "marker": { "x": 374, "y": 816.5 },
                  "label":  { "x": -1400, "y": 816.5 } }
              ]
            }
          ]
        }"#;
        let meta: Metadata = serde_json::from_str(json).expect("G HUB label positions must parse");
        let slot = &meta.images[0].assignments[0];
        assert_eq!(slot.g_number(), Some(1));
        assert_eq!(slot.marker, super::Point { x: 374.0, y: 816.5 });
    }

    /// The G915 TKL's canvas is fractional.
    #[test]
    fn a_fractional_origin_parses() {
        let json = r#"{
          "images": [
            {
              "key": "device_image",
              "origin": { "width": 2226.25, "height": 901.5 },
              "assignments": [
                { "slotId": "g915tkl_g1_m1", "marker": { "x": 292, "y": 218 } }
              ]
            }
          ]
        }"#;
        let meta: Metadata = serde_json::from_str(json).expect("fractional canvas must parse");
        let origin = meta.origin().expect("origin survives");
        assert_eq!((origin.width, origin.height), (2226.25, 901.5));
        assert_eq!(meta.images[0].assignments.len(), 1);
    }

    /// The K400 Plus depot: the gesture view has no `origin`, and must not
    /// take the key markers down with it.
    #[test]
    fn a_view_without_an_origin_keeps_the_other_views_markers() {
        let json = r#"{
          "images": [
            { "key": "device_image", "origin": { "width": 1872, "height": 728 } },
            {
              "key": "device_keys_image",
              "origin": { "width": 1872, "height": 728 },
              "assignments": [
                { "slotId": "k400-4404d_c84", "marker": { "x": 6.8, "y": 22 } }
              ]
            },
            {
              "key": "device_gesture_image",
              "assignments": [
                { "slotId": "k400-4404d_touchpad_settings", "marker": { "x": 79, "y": 48 } }
              ]
            }
          ]
        }"#;
        let meta: Metadata = serde_json::from_str(json).expect("a view without origin must parse");
        let keys = meta.image("device_keys_image").expect("keys view");
        assert_eq!(keys.assignments[0].control_id(), Some(84));
        assert_eq!(
            meta.image("device_gesture_image").expect("view").origin,
            None
        );
    }

    /// Camera depots (StreamCam) list settings-slot assignments with no
    /// `marker` under their `device_camera_image` entry.
    #[test]
    fn camera_metadata_without_markers_parses() {
        let json = r#"{
          "images": [
            { "key": "device_image", "origin": { "width": 1280, "height": 800 } },
            {
              "key": "device_camera_image",
              "origin": { "width": 396, "height": 396 },
              "assignments": [
                { "slotId": "streamcam-0893_webcam_camera_settings",
                  "slotName": "SLOT_NAME_WEBCAM_CAMERA_SETTINGS",
                  "disableAssignmentClick": true }
              ]
            }
          ]
        }"#;
        let meta: Metadata = serde_json::from_str(json).expect("camera schema must parse");
        let origin = meta.origin().expect("origin survives");
        assert_eq!((origin.width, origin.height), (1280., 800.));
        assert_eq!(meta.assignments().count(), 0);
    }
}
