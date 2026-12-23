//! Centurion headset 10-band playback EQ — pure data, no I/O.
//!
//! The device write that carries an [`EqBands`] set lives in
//! `openlogi_device::write::centurion`.
//!
//! Unlike every other headset control OpenLogi wires (sidetone, inactive
//! time, mic-mute status), the EQ's own device read never reflects what was
//! last written — confirmed by extensive hardware probing, see
//! `docs/HEADSET-CENTURION-FEATURES.md`. OpenLogi therefore treats the EQ as
//! config-authoritative, the same way keyboard RGB lighting is: the agent
//! pushes `config.toml`'s curve to the device on every reconnect and never
//! reads it back. `openlogi_core::config::DeviceConfig::eq` is the one
//! source of truth; nothing here is replaced by a device answer.

use nutype::nutype;

/// The number of bands the Centurion/G522 wire format carries.
pub const EQ_BAND_COUNT: usize = 10;

/// Center frequency, in Hz, of each of the 10 fixed Centurion EQ bands, in
/// wire order (band 0 first).
///
/// Fixed, not user-adjustable: this reverse-engineering session verified
/// that a gain change is audible and correctly directioned (a bass-boost
/// payload sounds bassier, a treble-boost payload sounds brighter) but
/// never varied an individual band's own frequency or Q, so only gain is
/// exposed as a user control — changing these would assert a mapping this
/// session did not confirm.
pub const EQ_BAND_FREQUENCIES_HZ: [u16; EQ_BAND_COUNT] =
    [20, 50, 125, 250, 500, 1_000, 2_500, 5_000, 10_000, 20_000];

/// Gain of one EQ band, in 0.05 dB steps from flat (`0`).
///
/// `-120..=120` covers the device's full ±6 dB range — the G522 sibling
/// driver's documented limits; this session verified gain changes
/// audibly but never probed whether the X3 firmware enforces a different
/// ceiling. The wire encoding offsets this by `+120` before sending it
/// (flat -> raw `120`) — a wire-only detail kept out of this domain type,
/// applied only at the encoding boundary in
/// `openlogi_device::write::centurion`.
#[nutype(
    const_fn,
    validate(greater_or_equal = -120, less_or_equal = 120),
    derive(
        Debug,
        Clone,
        Copy,
        PartialEq,
        Eq,
        PartialOrd,
        Ord,
        Hash,
        TryFrom,
        Into,
        Serialize,
        Deserialize
    )
)]
pub struct EqGainSteps(i8);

impl EqGainSteps {
    /// Flat: no boost or cut.
    pub const FLAT: Self = match Self::try_new(0) {
        Ok(value) => value,
        Err(_) => panic!("0 is a valid gain"),
    };
    /// The most a band can be cut.
    pub const MIN: Self = match Self::try_new(-120) {
        Ok(value) => value,
        Err(_) => panic!("-120 is a valid gain"),
    };
    /// The most a band can be boosted.
    pub const MAX: Self = match Self::try_new(120) {
        Ok(value) => value,
        Err(_) => panic!("120 is a valid gain"),
    };

    /// The gain in dB, for display only.
    #[must_use]
    pub fn db(self) -> f32 {
        f32::from(self.into_inner()) * 0.05
    }

    /// The step nearest to `raw`, clamped into range.
    #[must_use]
    pub fn from_rounded(raw: f32) -> Self {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "clamped into -120..=120 immediately above"
        )]
        let clamped = raw
            .clamp(
                f32::from(Self::MIN.into_inner()),
                f32::from(Self::MAX.into_inner()),
            )
            .round() as i8;
        let Ok(value) = Self::try_new(clamped) else {
            unreachable!("clamped into range");
        };
        value
    }
}

impl From<EqGainSteps> for f32 {
    fn from(gain: EqGainSteps) -> Self {
        Self::from(gain.into_inner())
    }
}

/// The ten band gains of a Centurion EQ curve, in wire order (20 Hz first,
/// 20 kHz last) — see [`EQ_BAND_FREQUENCIES_HZ`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct EqBands([EqGainSteps; EQ_BAND_COUNT]);

impl Default for EqBands {
    fn default() -> Self {
        Self::FLAT
    }
}

impl EqBands {
    /// Every band flat — the curve OpenLogi starts a headset on before the
    /// user has ever changed one.
    pub const FLAT: Self = Self([EqGainSteps::FLAT; EQ_BAND_COUNT]);

    /// The gain of each band, in wire order.
    #[must_use]
    pub fn bands(&self) -> [EqGainSteps; EQ_BAND_COUNT] {
        self.0
    }

    /// `self` with band `index`'s gain replaced. `index` is always in range
    /// for a caller iterating [`EQ_BAND_FREQUENCIES_HZ`]'s indices; out of
    /// range is a no-op rather than a panic, since a slider's index can
    /// never itself be malformed but defending the call site is cheap.
    #[must_use]
    pub fn with_band(mut self, index: usize, gain: EqGainSteps) -> Self {
        if let Some(slot) = self.0.get_mut(index) {
            *slot = gain;
        }
        self
    }

    /// The gain of band `index`, or flat when `index` is out of range.
    #[must_use]
    pub fn band(&self, index: usize) -> EqGainSteps {
        self.0.get(index).copied().unwrap_or(EqGainSteps::FLAT)
    }
}

/// Curves from common audio-engineering practice, offered next to a user's
/// own saved curves.
///
/// Not device-measured: the Centurion protocol has no stored hardware
/// presets to read back (see the module docs), so each curve here is this
/// family's conventional shape — boost/cut direction and rough band ranges —
/// translated onto OpenLogi's 10 fixed bands. Treat the `dB` figures in
/// [`Self::bands`] as an approximation of that shape, not a measured
/// reference curve.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuiltinEqPreset {
    /// No boost or cut — reference/studio-monitoring playback.
    Flat,
    /// Boosted bass and treble, scooped mids — the classic "smiley" curve.
    VShape,
    /// Heavy sub-bass incline, with a slight pullback through the mids and
    /// highs to keep headroom.
    BassBoost,
    /// Cuts low rumble, boosts speech clarity, tames sibilance — an inverted-U
    /// mid hump.
    VocalPodcast,
    /// Steep low-cut (explosions, footstep rumble) with a high-mid peak for
    /// footstep and reload detail.
    FpsGaming,
    /// Gentle low-mid warmth and a touch of high-end air; the mids stay
    /// untouched.
    AcousticClassical,
    /// Cuts muddy low-mids, boosts presence and air.
    TrebleClarity,
}

impl BuiltinEqPreset {
    /// Every curated preset, in the order a picker lists them.
    pub const ALL: [Self; 7] = [
        Self::Flat,
        Self::VShape,
        Self::BassBoost,
        Self::VocalPodcast,
        Self::FpsGaming,
        Self::AcousticClassical,
        Self::TrebleClarity,
    ];

    /// This preset's curve, in [`EQ_BAND_FREQUENCIES_HZ`] order.
    #[must_use]
    pub fn bands(self) -> EqBands {
        // Each row is one preset's dB curve, read alongside its variant doc above.
        let db: [f32; EQ_BAND_COUNT] = match self {
            Self::Flat => [0.0; EQ_BAND_COUNT],
            Self::VShape => [4.0, 5.0, 4.0, 2.0, -3.0, -4.0, -2.0, 3.0, 5.0, 3.0],
            Self::BassBoost => [6.0, 6.0, 5.0, 1.0, 0.0, -1.0, -1.0, -2.0, -2.0, -1.0],
            Self::VocalPodcast => [-6.0, -5.0, -2.0, 0.0, 1.0, 4.0, 5.0, -3.0, -1.0, 0.0],
            Self::FpsGaming => [-6.0, -6.0, -4.0, -1.0, 0.0, 2.0, 6.0, 6.0, 3.0, 1.0],
            Self::AcousticClassical => [0.0, 1.0, 2.0, 2.0, 0.0, 0.0, 0.0, 1.0, 2.0, 1.0],
            Self::TrebleClarity => [0.0, 0.0, -1.0, -3.0, -1.0, 0.0, 2.0, 4.0, 5.0, 3.0],
        };
        let mut gains = [EqGainSteps::FLAT; EQ_BAND_COUNT];
        for (slot, db) in gains.iter_mut().zip(db) {
            // One step is 0.05 dB (see `EqGainSteps`'s own docs).
            *slot = EqGainSteps::from_rounded(db * 20.0);
        }
        EqBands(gains)
    }
}

#[cfg(test)]
mod tests {
    use super::{BuiltinEqPreset, EQ_BAND_COUNT, EqBands, EqGainSteps};

    #[test]
    fn only_the_device_range_parses() {
        assert_eq!(EqGainSteps::try_new(-120), Ok(EqGainSteps::MIN));
        assert_eq!(EqGainSteps::try_new(120), Ok(EqGainSteps::MAX));
        assert!(EqGainSteps::try_new(-121).is_err(), "-121 is below range");
        assert!(EqGainSteps::try_new(121).is_err(), "121 is above range");
    }

    #[test]
    fn db_converts_steps_at_one_twentieth_of_a_db() {
        assert!((EqGainSteps::FLAT.db() - 0.0).abs() < f32::EPSILON);
        assert!((EqGainSteps::MAX.db() - 6.0).abs() < 0.001);
        assert!((EqGainSteps::MIN.db() - -6.0).abs() < 0.001);
    }

    #[test]
    fn from_rounded_clamps_into_range() {
        assert_eq!(EqGainSteps::from_rounded(1_000.0), EqGainSteps::MAX);
        assert_eq!(EqGainSteps::from_rounded(-1_000.0), EqGainSteps::MIN);
        assert_eq!(
            EqGainSteps::from_rounded(3.6),
            EqGainSteps::try_new(4).expect("in range")
        );
    }

    #[test]
    fn bands_default_to_flat_and_replace_one_at_a_time() {
        let flat = EqBands::default();
        assert_eq!(flat, EqBands::FLAT);
        assert!(flat.bands().iter().all(|&gain| gain == EqGainSteps::FLAT));

        let boosted = flat.with_band(5, EqGainSteps::MAX);
        assert_eq!(boosted.band(5), EqGainSteps::MAX);
        assert_eq!(boosted.band(4), EqGainSteps::FLAT);

        // Out of range is a no-op, not a panic.
        let unchanged = flat.with_band(42, EqGainSteps::MAX);
        assert_eq!(unchanged, flat);
        assert_eq!(unchanged.band(42), EqGainSteps::FLAT);
    }

    #[test]
    fn flat_preset_is_the_zero_curve() {
        assert_eq!(BuiltinEqPreset::Flat.bands(), EqBands::FLAT);
    }

    /// Every preset's curve matches its documented shape: which bands boost,
    /// which cut, and which stay flat. Band indices: 0=20Hz 1=50Hz 2=125Hz
    /// 3=250Hz 4=500Hz 5=1kHz 6=2.5kHz 7=5kHz 8=10kHz 9=20kHz.
    #[test]
    fn every_preset_boosts_and_cuts_where_its_name_says() {
        fn gain(preset: BuiltinEqPreset, band: usize) -> i8 {
            preset.bands().band(band).into_inner()
        }

        // V-Shape: bass and treble up, mids down.
        assert!(gain(BuiltinEqPreset::VShape, 1) > 0, "bass boosted");
        assert!(gain(BuiltinEqPreset::VShape, 5) < 0, "mids scooped");
        assert!(gain(BuiltinEqPreset::VShape, 8) > 0, "treble boosted");

        // Bass Boost: heavy low end, no boost above the mids.
        assert_eq!(
            gain(BuiltinEqPreset::BassBoost, 0),
            EqGainSteps::MAX.into_inner(),
            "sub-bass maxed"
        );
        assert!(
            gain(BuiltinEqPreset::BassBoost, 8) <= 0,
            "highs not boosted"
        );

        // Vocal/Podcast: low rumble cut, 1-4 kHz boosted.
        assert!(gain(BuiltinEqPreset::VocalPodcast, 0) < 0, "rumble cut");
        assert!(
            gain(BuiltinEqPreset::VocalPodcast, 5) > 0,
            "speech clarity boosted"
        );

        // FPS/Gaming: sub-bass cut, 2-8 kHz peak.
        assert!(gain(BuiltinEqPreset::FpsGaming, 0) < 0, "sub-bass cut");
        assert!(
            gain(BuiltinEqPreset::FpsGaming, 6) > 0,
            "footstep range boosted"
        );

        // Acoustic/Classical: untouched mids, mild warmth and air elsewhere.
        assert_eq!(
            gain(BuiltinEqPreset::AcousticClassical, 5),
            0,
            "mids untouched"
        );
        assert!(
            gain(BuiltinEqPreset::AcousticClassical, 2) > 0,
            "low-mid warmth"
        );
        assert!(
            gain(BuiltinEqPreset::AcousticClassical, 8) > 0,
            "high-end air"
        );

        // Treble/Clarity: low-mids cut, presence/air boosted.
        assert!(
            gain(BuiltinEqPreset::TrebleClarity, 3) < 0,
            "muddy low-mids cut"
        );
        assert!(
            gain(BuiltinEqPreset::TrebleClarity, 8) > 0,
            "presence boosted"
        );
    }

    #[test]
    fn every_preset_stays_inside_the_device_range() {
        for preset in BuiltinEqPreset::ALL {
            for band in 0..EQ_BAND_COUNT {
                let gain = preset.bands().band(band);
                assert!(
                    gain >= EqGainSteps::MIN && gain <= EqGainSteps::MAX,
                    "{preset:?} band {band} out of range: {gain:?}"
                );
            }
        }
    }
}
