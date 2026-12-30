//! Parses the per-depot hotspot metadata shipped by the Logi Options+
//! installer (and re-hosted by assets.openlogi.org) — `core_metadata.json`
//! on newer depots, `metadata.json` on older ones. The caller picks the
//! filename and hands the path to [`Metadata::load_from`].
//!
//! The two generations *mostly* share a schema, but older `metadata.json`
//! files (e.g. the G513 keyboard depot) identify assignments by `slotId`
//! only — there is no `slotName` — so every observed-optional field must
//! stay soft: one missing field would otherwise fail the whole file and
//! drop the `origin` dimensions the renderer needs.
//!
//! Only the fields OpenLogi actually consumes are deserialized — every
//! other field is silently ignored. The schema below is observed-from-the-
//! wild, not derived from any Logitech specification.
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
    pub origin: Origin,
    #[serde(default)]
    pub assignments: Vec<Assignment>,
    /// Every key's shape on the render, in `origin` pixels. Light-up keyboard
    /// depots carry it on `device_image`, even with no assignments. A region
    /// this parser cannot read is dropped rather than failing the file.
    #[serde(
        rename = "inputRegions",
        default,
        deserialize_with = "readable_regions"
    )]
    pub input_regions: Vec<InputRegion>,
}

/// The regions of `inputRegions` that parse. Every light-up keyboard depot
/// carries the list, so one shape this parser does not know must not cost
/// that device the rest of its metadata.
fn readable_regions<'de, D>(deserializer: D) -> Result<Vec<InputRegion>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Region {
        Readable(InputRegion),
        Unreadable(serde::de::IgnoredAny),
    }
    let regions = Vec::<Region>::deserialize(deserializer)?;
    Ok(regions
        .into_iter()
        .filter_map(|region| match region {
            Region::Readable(region) => Some(region),
            Region::Unreadable(_) => None,
        })
        .collect())
}

/// One key's place on a keyboard render.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct InputRegion {
    #[serde(default)]
    renderings: Vec<RegionRendering>,
    #[serde(default)]
    inputs: Vec<RegionInput>,
}

impl InputRegion {
    /// The HID++ control ID of the key this region draws.
    #[must_use]
    pub fn control_id(&self) -> Option<u16> {
        self.inputs.iter().find_map(|input| input.cid)
    }

    /// The centre of the key in `origin` pixels. `None` for a shape with no
    /// simple centre, such as an ISO Enter's outline.
    #[must_use]
    pub fn center(&self) -> Option<Point> {
        self.renderings.iter().find_map(RegionRendering::center)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
struct RegionInput {
    #[serde(default)]
    cid: Option<u16>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
struct RegionRendering {
    #[serde(default)]
    rect: Option<RegionRect>,
    #[serde(default)]
    circle: Option<RegionCircle>,
}

impl RegionRendering {
    fn center(&self) -> Option<Point> {
        let from_rect = self.rect.map(|rect| Point {
            x: rect.x + rect.width / 2.0,
            y: rect.y + rect.height / 2.0,
        });
        from_rect.or_else(|| {
            self.circle.map(|circle| Point {
                x: circle.cx,
                y: circle.cy,
            })
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
struct RegionRect {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
struct RegionCircle {
    cx: f32,
    cy: f32,
}

#[derive(Debug, Deserialize, Clone, Copy, PartialEq, Eq)]
pub struct Origin {
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Assignment {
    /// Logi's per-depot slot identifier, e.g. `mx-keys-mini-2b369_c266`. On
    /// keyboard depots the `_c<decimal>` suffix is the key's HID++ `0x1b04`
    /// control ID — see [`Assignment::control_id`]. Empty on depots that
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
    /// The HID++ `0x1b04` control ID Logi's slot identifier encodes: the
    /// decimal after the trailing `_c`, as in `ergo-k860-6b359_c111` for the
    /// Lock key (`0x006f`). `None` for settings slots
    /// (`…_touchpad_settings`) and any depot that names slots differently.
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

    /// The keypad grid key Logi's slot identifier encodes: the row-major
    /// wire index after the trailing `_g`, as in `mx-keys-c354_g5` for the
    /// middle key of the 3×3 grid (1 = top-left). Grid keys report through
    /// the vendor report, not `0x1b04` controls, so no Logitech depot
    /// carries this suffix — only OpenLogi-authored depots do. Which
    /// indices exist is the keypad model's decision, so the decode returns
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

    /// Image dimensions (use the `device_image` entry — both entries
    /// always share the same origin in practice).
    #[must_use]
    pub fn origin(&self) -> Option<Origin> {
        self.images.first().map(|i| i.origin)
    }

    /// The image entry for `key`.
    #[must_use]
    pub fn image(&self, key: &str) -> Option<&ImageEntry> {
        self.images.iter().find(|i| i.key == key)
    }

    /// Raw assignment iterator over the `device_buttons_image` entry.
    /// Slot-name → application-button mapping is intentionally left to
    /// the consumer (the GUI owns the ButtonId enum).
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

    /// Older keyboard depots (G513) identify assignments by `slotId` only —
    /// no `slotName` — and add fields like `assignmentOffset`. Parsing must
    /// not fail wholesale: the renderer still needs `origin`, and unknown
    /// slot names already degrade to "no hotspot" in the consumer.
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

    /// The `_g<index>` suffix OpenLogi-authored depots use for keypad grid
    /// keys. The legacy G513 macro slot name also contains `_g` but never
    /// decodes: the suffix must end the slot ID, not sit in its middle.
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
        assert_eq!((origin.width, origin.height), (3598, 1315));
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

    /// Camera depots (StreamCam) list settings-slot assignments with no
    /// `marker` under their `device_camera_image` entry. Parsing must not
    /// fail wholesale, and `assignments()` must not surface them (it reads
    /// only the `device_buttons_image` entry).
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
        assert_eq!((origin.width, origin.height), (1280, 800));
        assert_eq!(meta.assignments().count(), 0);
    }

    #[test]
    fn input_regions_give_a_control_and_a_centre() {
        let image: super::ImageEntry = serde_json::from_str(
            r#"{"key":"device_image","origin":{"width":2048,"height":644},"inputRegions":[
                {"renderings":[{"type":"rect","rect":{"x":44,"y":225,"width":74,"height":74}}],
                 "inputs":[{"cid":399,"category":"KEYBOARD_KEY"}]},
                {"renderings":[{"type":"circle","circle":{"cx":328,"cy":59,"r":30}}],
                 "inputs":[{"cid":404}]},
                {"renderings":[{"type":"path","d":"M 1 2 Z"}],"inputs":[{"cid":341}]}
            ]}"#,
        )
        .expect("regions parse");
        let [rect, circle, path] = image.input_regions.as_slice() else {
            panic!("three regions");
        };
        assert_eq!(rect.control_id(), Some(399));
        assert_eq!(rect.center(), Some(super::Point { x: 81.0, y: 262.0 }));
        assert_eq!(circle.control_id(), Some(404));
        assert_eq!(circle.center(), Some(super::Point { x: 328.0, y: 59.0 }));
        assert_eq!(path.control_id(), Some(341));
        assert_eq!(path.center(), None);
    }

    /// A region this parser cannot read is dropped on its own: the rest of
    /// the file, which every other consumer reads, still loads.
    #[test]
    fn an_unreadable_region_does_not_fail_the_file() {
        let image: super::ImageEntry = serde_json::from_str(
            r#"{"key":"device_image","origin":{"width":2048,"height":644},"inputRegions":[
                {"renderings":[{"type":"rect","rect":{"x":"wide"}}],"inputs":[{"cid":399}]},
                {"renderings":[],"inputs":[{"cid":"400"}]},
                {"renderings":[{"type":"circle","circle":{"cx":328,"cy":59,"r":30}}],
                 "inputs":[{"cid":404}]}
            ]}"#,
        )
        .expect("the file still parses");
        let [circle] = image.input_regions.as_slice() else {
            panic!("only the readable region is kept");
        };
        assert_eq!(circle.control_id(), Some(404));
    }
}
