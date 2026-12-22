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

use serde::{Deserialize, Deserializer};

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
    /// RGB lighting zones (`ZONE_PRIMARY`, `ZONE_BRANDING`, `PERKEY_KEYBOARD`,
    /// `PERKEY_BRANDING`, `PERKEY_GKEY`, …) authored by G HUB depots.
    #[serde(default)]
    pub zones: Vec<Zone>,
}

/// One lighting zone entry from a G HUB depot's `metadata.json`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Zone {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub components: Vec<ZoneComponent>,
}

/// One component (for example a single keycap or logo) inside a [`Zone`].
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ZoneComponent {
    #[serde(default)]
    pub id: Option<u32>,
    #[serde(default)]
    pub renderings: Vec<ZoneRendering>,
}

/// One drawable shape inside a [`ZoneComponent`].
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ZoneRendering {
    #[serde(rename = "type", default)]
    pub kind: String,
    #[serde(default)]
    pub rect: Option<ZoneRect>,
}

/// Axis-aligned rectangle in `origin` pixel coordinates.
///
/// Older G-series depots serialize these coordinates as quoted JSON strings
/// (`"405"` in `g502_wireless`) while newer ones use numbers (`84` in `g915`).
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub struct ZoneRect {
    #[serde(deserialize_with = "de_f32_or_string")]
    pub x: f32,
    #[serde(deserialize_with = "de_f32_or_string")]
    pub y: f32,
    #[serde(deserialize_with = "de_f32_or_string")]
    pub width: f32,
    #[serde(deserialize_with = "de_f32_or_string")]
    pub height: f32,
}

fn de_f32_or_string<'de, D>(deserializer: D) -> Result<f32, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum NumOrStr {
        Num(f32),
        Str(String),
    }

    match NumOrStr::deserialize(deserializer)? {
        NumOrStr::Num(v) => Ok(v),
        NumOrStr::Str(s) => s.trim().parse::<f32>().map_err(serde::de::Error::custom),
    }
}

/// Which configurable RGB zone a metadata rectangle belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LightingZoneRole {
    /// Primary lighting zone (`ZONE_PRIMARY`, `PERKEY_KEYBOARD`, `PERKEY_GKEY`,
    /// `PERKEY_CONSUMER`, `PERKEY_INDICATOR`).
    Primary,
    /// Logo / branding zone (`ZONE_BRANDING`, `PERKEY_BRANDING`).
    Branding,
}

/// A lighting zone rectangle normalized to `[0.0, 1.0]` of the image origin.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LightingZoneRect {
    pub role: LightingZoneRole,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl ImageEntry {
    /// Normalized `[0..1]` lighting zone rectangles for this image entry.
    ///
    /// Returns an empty list when the entry carries no `zones` or has a zero
    /// origin dimension.
    #[must_use]
    pub fn lighting_zone_rects(&self) -> Vec<LightingZoneRect> {
        if self.origin.width == 0 || self.origin.height == 0 {
            return Vec::new();
        }
        #[expect(
            clippy::cast_precision_loss,
            reason = "depot image dimensions are a few thousand pixels at most"
        )]
        let (ow, oh) = (self.origin.width as f32, self.origin.height as f32);
        let mut out = Vec::new();
        for zone in &self.zones {
            let role = if zone.id.contains("BRANDING") || zone.id.contains("LOGO") {
                LightingZoneRole::Branding
            } else if zone.id.contains("PRIMARY")
                || zone.id.contains("KEYBOARD")
                || zone.id.contains("GKEY")
                || zone.id.contains("CONSUMER")
                || zone.id.contains("INDICATOR")
            {
                LightingZoneRole::Primary
            } else {
                continue;
            };
            for component in &zone.components {
                for rendering in &component.renderings {
                    if rendering.kind == "rect"
                        && let Some(rect) = rendering.rect
                        && rect.width > 0.0
                        && rect.height > 0.0
                    {
                        out.push(LightingZoneRect {
                            role,
                            x: (rect.x / ow).clamp(0.0, 1.0),
                            y: (rect.y / oh).clamp(0.0, 1.0),
                            w: (rect.width / ow).clamp(0.0, 1.0),
                            h: (rect.height / oh).clamp(0.0, 1.0),
                        });
                    }
                }
            }
        }
        out
    }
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

    /// Normalized lighting zone rectangles from the `device_image` entry.
    #[must_use]
    pub fn lighting_zone_rects(&self) -> Vec<LightingZoneRect> {
        self.image("device_image")
            .map_or_else(Vec::new, ImageEntry::lighting_zone_rects)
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
    fn zones_parse_numeric_and_quoted_string_rects() {
        let json = r#"{
          "images": [
            {
              "key": "device_image",
              "origin": { "width": 1000, "height": 2000 },
              "zones": [
                {
                  "id": "ZONE_BRANDING",
                  "components": [
                    { "renderings": [{ "type": "rect", "rect": { "x": "250", "y": "500", "width": "100", "height": "200" } }] }
                  ]
                },
                {
                  "id": "PERKEY_KEYBOARD",
                  "components": [
                    { "id": 41, "renderings": [{ "type": "rect", "rect": { "x": 100, "y": 200, "width": 50, "height": 100 } }] }
                  ]
                }
              ]
            }
          ]
        }"#;
        let meta: Metadata = serde_json::from_str(json).expect("zones schema parses");
        let rects = meta.lighting_zone_rects();
        assert_eq!(rects.len(), 2);
        assert_eq!(rects[0].role, super::LightingZoneRole::Branding);
        assert!((rects[0].x - 0.25).abs() < 1e-4);
        assert!((rects[0].y - 0.25).abs() < 1e-4);
        assert!((rects[0].w - 0.1).abs() < 1e-4);
        assert!((rects[0].h - 0.1).abs() < 1e-4);
        assert_eq!(rects[1].role, super::LightingZoneRole::Primary);
        assert!((rects[1].x - 0.1).abs() < 1e-4);
    }
}
