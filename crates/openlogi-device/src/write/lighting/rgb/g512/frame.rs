//! One volatile frame. Clear the complete base before applying overrides,
//! including keys that disappeared since the previous frame.

use std::{collections::BTreeMap, sync::Arc};

use hidpp::feature::per_key_lighting::{
    CONSECUTIVE_ZONES, FramePersistence, IndividualZoneEcho, MAX_INDIVIDUAL_ZONES,
    MAX_SINGLE_VALUE_ZONES, PerKeyLightingFeature, Rgb, RgbZone, RgbZoneRange,
};
use openlogi_core::{
    color,
    config::{Lighting, lighting::Position},
};

use super::super::super::{PerKeyV2Target, retry_busy};
use super::{WriteError, WriteScope};

pub(super) struct Frame {
    feature: Arc<PerKeyLightingFeature>,
    base: [(u8, u8, color::Rgb); 2],
    overrides: BTreeMap<u8, color::Rgb>,
}

fn color(value: color::Rgb, brightness: u8) -> Rgb {
    let (red, green, blue) = value.at_brightness(brightness).components();
    Rgb { red, green, blue }
}

impl Frame {
    pub(super) fn new(target: PerKeyV2Target, lighting: &Lighting) -> Result<Self, WriteError> {
        let mut overrides = BTreeMap::new();
        for (key, value) in &lighting.keys {
            let zone = match key.position() {
                Position::Key(usage @ 0xe0..) => usage - 0x78,
                Position::Key(usage) => usage - 3,
                Position::Bar(led) => 0x9f + led,
            };
            overrides.insert(zone, *value);
        }
        let bar = lighting
            .bar
            .and_then(|zone| zone.color)
            .unwrap_or(lighting.color);
        let base = [(1, 0x6f, lighting.color), (0xa0, 0xc0, bar)];
        if base
            .iter()
            .any(|&(first, last, _)| (first..=last).any(|id| !target.zones.contains(&id)))
        {
            return Err(WriteError::LightUnsupported {
                control: "incomplete G512 X 75 zone map".into(),
            });
        }
        Ok(Self {
            feature: target.feature,
            base,
            overrides,
        })
    }

    pub(super) async fn send(
        &self,
        brightness: u8,
        scope: &WriteScope<impl Fn() -> bool, impl Fn() -> bool>,
    ) -> Result<(), WriteError> {
        let feature = &self.feature;
        let ranges = self
            .base
            .map(|(first_zone_id, last_zone_id, c)| RgbZoneRange {
                first_zone_id,
                last_zone_id,
                color: color(c, brightness),
            });
        scope.check()?;
        retry_busy(scope, async || feature.set_range_rgb_zones(&ranges).await).await?;

        let mut remaining = Vec::new();
        let mut by_color = BTreeMap::<u32, Vec<u8>>::new();
        for (&id, c) in &self.overrides {
            by_color.entry(c.packed()).or_default().push(id);
        }
        for ids in by_color.values() {
            if ids.len() > MAX_INDIVIDUAL_ZONES {
                let c = color(self.overrides[&ids[0]], brightness);
                for chunk in ids.chunks(MAX_SINGLE_VALUE_ZONES) {
                    scope.check()?;
                    retry_busy(scope, async || {
                        feature.set_rgb_zones_single_value(c, chunk).await
                    })
                    .await?;
                }
            } else {
                remaining.extend(ids.iter().map(|&zone_id| RgbZone {
                    zone_id,
                    color: color(self.overrides[&zone_id], brightness),
                }));
            }
        }
        remaining.sort_by_key(|zone| zone.zone_id);
        let mut rest = &remaining[..];
        let mut singles = Vec::new();
        while let Some(first) = rest.first() {
            if let Some(run) = rest.first_chunk::<CONSECUTIVE_ZONES>()
                && run
                    .windows(2)
                    .all(|pair| pair[0].zone_id + 1 == pair[1].zone_id)
            {
                scope.check()?;
                retry_busy(scope, async || {
                    feature
                        .set_consecutive_rgb_zones(first.zone_id, run.map(|z| z.color))
                        .await
                })
                .await?;
                rest = &rest[CONSECUTIVE_ZONES..];
            } else {
                singles.push(*first);
                rest = &rest[1..];
            }
        }
        for chunk in singles.chunks(MAX_INDIVIDUAL_ZONES) {
            scope.check()?;
            // The G512 X 75 echoes these zones back to back.
            retry_busy(scope, async || {
                feature
                    .set_individual_rgb_zones_echoed(chunk, IndividualZoneEcho::Compact)
                    .await
            })
            .await?;
        }
        scope.check()?;
        retry_busy(scope, async || {
            feature.frame_end(FramePersistence::Volatile, 0, 0).await
        })
        .await
    }
}
