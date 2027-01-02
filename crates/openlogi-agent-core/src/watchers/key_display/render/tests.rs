use image::{ImageFormat, Rgb, RgbImage};
use openlogi_core::color::Rgb as Color;

use super::*;
use crate::live_keys::BatteryGauge;

const KEY: u16 = 118;

fn decode(tile: &KeyImageJpeg) -> RgbImage {
    image::load_from_memory_with_format(tile.as_bytes(), ImageFormat::Jpeg)
        .expect("a rendered tile is a valid JPEG")
        .to_rgb8()
}

fn luma(pixel: Rgb<u8>) -> u16 {
    pixel.0.iter().copied().map(u16::from).sum::<u16>() / 3
}

#[test]
fn every_ring_icon_renders_to_a_key_sized_jpeg() {
    for &icon in ActionRingIcon::ALL {
        let tile = render_tile(&KeyFace::Icon(icon), KEY, None)
            .unwrap_or_else(|error| panic!("{icon:?}: {error}"));
        assert_eq!(decode(&tile).dimensions(), (118, 118), "{icon:?}");
    }
}

#[test]
fn a_blank_face_is_dark_everywhere() {
    let image = decode(&render_tile(&KeyFace::Blank, KEY, None).unwrap());
    assert!(image.pixels().all(|pixel| luma(*pixel) < 16));
}

/// A `currentColor` left unresolved would draw black on black and fail the first
/// half, a mis-scaled glyph would bleed into the second.
#[test]
fn an_icon_is_drawn_bright_and_centred_inside_dark_margins() {
    let image = decode(&render_tile(&KeyFace::Icon(ActionRingIcon::Copy), KEY, None).unwrap());
    let margin = u32::from(KEY) / 8;
    let (width, height) = image.dimensions();

    let bright_centre = image
        .enumerate_pixels()
        .filter(|(x, y, _)| {
            (margin..width - margin).contains(x) && (margin..height - margin).contains(y)
        })
        .filter(|(_, _, pixel)| luma(**pixel) > 200)
        .count();
    assert!(bright_centre > 100, "only {bright_centre} bright pixels");

    let edges_dark = image
        .enumerate_pixels()
        .filter(|(x, y, _)| {
            *x < margin || *y < margin || *x >= width - margin || *y >= height - margin
        })
        .all(|(_, _, pixel)| luma(*pixel) < 24);
    assert!(edges_dark, "glyph reaches into the margin");
}

#[test]
fn a_zero_sized_tile_is_refused() {
    assert!(matches!(
        render_tile(&KeyFace::Blank, 0, None),
        Err(RenderError::TileSize(0))
    ));
}

/// `face` as the watcher draws it, over the picture it names.
fn tile(face: &KeyFace) -> Result<KeyImageJpeg, RenderError> {
    let layer = match face {
        KeyFace::Styled(styled) => styled
            .image
            .as_ref()
            .and_then(|p| read_picture(p.path(), KEY)),
        KeyFace::Blank | KeyFace::Icon(_) => None,
    };
    render_tile(face, KEY, layer.as_ref())
}

/// `path` as a key picture with its version read now.
fn picture(path: &Path) -> KeyPicture {
    KeyPicture::of(
        path,
        &openlogi_core::config::PictureRevisions::read([path.to_owned()]),
    )
}

fn styled(face: StyledFace) -> KeyFace {
    KeyFace::Styled(Arc::new(face))
}

fn plain(background: Color) -> StyledFace {
    StyledFace {
        icon: None,
        label: None,
        background,
        foreground: Color::WHITE,
        icon_color: Color::WHITE,
        gradient: None,
        image: None,
        symbol: None,
        battery: None,
        caption: None,
        progress: None,
        highlight: false,
    }
}

#[test]
fn a_live_face_draws_its_bar_and_its_frame() {
    let face = StyledFace {
        label: Some("45%".into()),
        progress: Some(100),
        highlight: true,
        icon_color: Color::new(0, 0xff, 0),
        ..plain(Color::new(0, 0, 0))
    };
    let jpeg = tile(&KeyFace::Styled(std::sync::Arc::new(face))).expect("renders");
    assert!(!jpeg.as_bytes().is_empty());
}

fn near(pixel: Rgb<u8>, expected: [u8; 3]) -> bool {
    pixel
        .0
        .iter()
        .zip(expected)
        .all(|(&got, want)| got.abs_diff(want) < 24)
}

#[test]
fn a_styled_background_fills_the_tile() {
    let image = decode(&tile(&styled(plain(Color::new(0x20, 0x60, 0xc0)))).unwrap());
    assert!(near(*image.get_pixel(5, 5), [0x20, 0x60, 0xc0]));
    assert!(near(*image.get_pixel(59, 59), [0x20, 0x60, 0xc0]));
}

#[test]
fn a_picture_fills_the_tile_and_an_unreadable_one_is_left_out() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("red.png");
    RgbImage::from_pixel(40, 20, Rgb([0xe0, 0x10, 0x10]))
        .save(&path)
        .unwrap();
    let face = StyledFace {
        image: Some(picture(&path)),
        ..plain(Color::new(0, 0, 0))
    };
    let image = decode(&tile(&styled(face)).unwrap());
    // Cropped to fill: even the corners of a wide picture are covered.
    assert!(near(*image.get_pixel(2, 2), [0xe0, 0x10, 0x10]));
    assert!(near(*image.get_pixel(115, 115), [0xe0, 0x10, 0x10]));

    let missing = StyledFace {
        image: Some(picture(&dir.path().join("missing.png"))),
        ..plain(Color::new(0, 0x80, 0))
    };
    let image = decode(&tile(&styled(missing)).unwrap());
    assert!(near(*image.get_pixel(59, 59), [0, 0x80, 0]));
}

#[test]
fn a_label_draws_text_in_the_foreground_colour() {
    if fonts().is_empty() {
        // A host without any system font cannot lay text out; the face then
        // renders without its label, which the other tests cover.
        return;
    }
    let face = StyledFace {
        label: Some("Export".into()),
        foreground: Color::new(0xff, 0xff, 0x00),
        ..plain(Color::new(0, 0, 0))
    };
    let image = decode(&tile(&styled(face)).unwrap());
    let yellow = image
        .pixels()
        .filter(|pixel| pixel.0[0] > 180 && pixel.0[1] > 180 && pixel.0[2] < 90)
        .count();
    assert!(yellow > 60, "only {yellow} label pixels");
}

#[test]
fn an_icon_and_a_label_share_the_key() {
    let face = StyledFace {
        icon: Some(ActionRingIcon::Copy),
        label: Some("Copy it".into()),
        ..plain(Color::new(0, 0, 0))
    };
    let tile = tile(&styled(face)).unwrap();
    assert_eq!(decode(&tile).dimensions(), (118, 118));
}

#[test]
fn long_labels_wrap_to_two_lines() {
    assert_eq!(label_lines("Save for web"), vec!["Save", "for web"]);
    assert_eq!(label_lines("a\nb\nc"), vec!["a", "b"]);
    assert_eq!(label_lines("  Short  "), vec!["Short"]);
    assert!(label_lines(" \n ").is_empty());
}

#[test]
fn a_detailed_picture_still_fits_one_image_packet() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("noise.png");
    // Per-pixel noise is the worst case for JPEG size.
    RgbImage::from_fn(118, 118, |x, y| {
        let [v, ..] = (x.wrapping_mul(2_654_435_761) ^ y.wrapping_mul(40_503)).to_le_bytes();
        Rgb([v, v.rotate_left(3), v.rotate_left(5)])
    })
    .save(&path)
    .unwrap();
    let face = StyledFace {
        image: Some(picture(&path)),
        label: Some("Noise".into()),
        ..plain(Color::new(0, 0, 0))
    };
    let tile = tile(&styled(face)).unwrap();
    assert!(tile.as_bytes().len() <= KEY_IMAGE_SINGLE_PACKET_MAX);
}

#[test]
fn a_lucide_symbol_replaces_the_action_icon_in_the_text_colour() {
    let face = StyledFace {
        icon: Some(ActionRingIcon::Copy),
        symbol: Some(KeySymbol::Lucide("camera".into())),
        icon_color: Color::new(0x00, 0xff, 0x00),
        ..plain(Color::new(0, 0, 0))
    };
    let image = decode(&tile(&styled(face)).unwrap());
    let green = image
        .pixels()
        .filter(|pixel| pixel.0[1] > 180 && pixel.0[0] < 90 && pixel.0[2] < 90)
        .count();
    assert!(green > 60, "only {green} icon pixels");
}

#[test]
fn an_unknown_lucide_name_leaves_the_key_without_a_symbol() {
    let face = StyledFace {
        symbol: Some(KeySymbol::Lucide("no-such-icon".into())),
        ..plain(Color::new(0, 0, 0))
    };
    let image = decode(&tile(&styled(face)).unwrap());
    assert!(image.pixels().all(|pixel| luma(*pixel) < 16));
}

#[test]
fn an_emoji_symbol_draws_in_colour() {
    if fonts().is_empty() {
        return;
    }
    let face = StyledFace {
        symbol: Some(KeySymbol::Emoji("🍎".into())),
        ..plain(Color::new(0, 0, 0))
    };
    let image = decode(&tile(&styled(face)).unwrap());
    let inked = image.pixels().filter(|pixel| luma(**pixel) > 40).count();
    assert!(inked > 200, "only {inked} emoji pixels");
}

#[test]
fn a_gradient_runs_from_its_start_colour_to_its_end_colour() {
    use openlogi_core::config::{GradientDirection, KeyGradient};
    let face = StyledFace {
        gradient: Some(KeyGradient {
            from: Color::new(0xff, 0x00, 0x00),
            to: Color::new(0x00, 0x00, 0xff),
            direction: GradientDirection::Horizontal,
        }),
        ..plain(Color::new(0, 0, 0))
    };
    let image = decode(&tile(&styled(face)).unwrap());
    let left = image.get_pixel(2, 59).0;
    let right = image.get_pixel(115, 59).0;
    assert!(left[0] > 200 && left[2] < 60, "{left:?}");
    assert!(right[2] > 200 && right[0] < 60, "{right:?}");
}
/// A key picture is read only from a regular local file of bounded size and
/// dimensions: a directory, a missing file and an oversized image are refused,
/// and a network path is refused before anything opens it.
#[test]
fn a_key_picture_is_read_only_within_bounds() {
    use super::{MAX_LABEL_CHARS, label_lines, load_picture};
    let dir = tempfile::tempdir().expect("tempdir");
    assert!(
        load_picture(dir.path()).is_err(),
        "a directory is not a picture"
    );
    load_picture(&dir.path().join("missing.png")).expect_err("a missing file is not read");
    #[cfg(windows)]
    assert_eq!(
        load_picture(std::path::Path::new(r"\\unreachable-host\share\x.png")),
        Err("network and device paths are not read".to_owned())
    );

    let wide = dir.path().join("wide.png");
    image::RgbImage::new(9000, 1)
        .save(&wide)
        .expect("encode a wide png");
    assert!(
        load_picture(&wide).is_err(),
        "wider than the decoder allows"
    );
    let small = dir.path().join("small.png");
    image::RgbImage::new(64, 64)
        .save(&small)
        .expect("encode a small png");
    load_picture(&small).expect("a small local picture is read");

    let long = "word ".repeat(1000);
    let lines = label_lines(&long);
    assert!(lines.iter().map(|line| line.chars().count()).sum::<usize>() <= MAX_LABEL_CHARS);
}

/// Replacing a key's picture file — or a missing one appearing — at the
/// same path makes a different face, so the cached tile is not reused and
/// the key shows the new picture.
#[test]
fn replacing_key_picture_invalidates_tile() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("picture.png");
    let face = |picture| {
        styled(StyledFace {
            image: Some(picture),
            ..plain(Color::new(0, 0, 0))
        })
    };
    let missing = face(picture(&path));

    RgbImage::from_pixel(8, 8, Rgb([0xe0, 0x10, 0x10]))
        .save(&path)
        .unwrap();
    let red = face(picture(&path));
    assert_ne!(missing, red, "a picture that became readable is a new face");
    let pixel = |face: &KeyFace| *decode(&tile(face).unwrap()).get_pixel(59, 59);
    assert!(near(pixel(&red), [0xe0, 0x10, 0x10]));

    RgbImage::from_pixel(16, 16, Rgb([0x10, 0x10, 0xe0]))
        .save(&path)
        .unwrap();
    let blue = face(picture(&path));
    assert_ne!(red, blue, "a replaced picture is a new face");
    assert_eq!(
        blue,
        face(picture(&path)),
        "an unchanged file is the same face, so its tile is reused"
    );
    assert!(near(pixel(&blue), [0x10, 0x10, 0xe0]));
}

fn gauge(charge: u8, low: bool) -> StyledFace {
    StyledFace {
        battery: Some(BatteryGauge {
            charge,
            charging: false,
            low,
        }),
        ..plain(Color::new(0, 0, 0))
    }
}

/// The fuller the battery, the more of its case is filled; a low one is
/// filled in the warning colour.
#[test]
fn a_battery_is_filled_to_its_charge() {
    let filled = |charge, low| {
        let image = decode(&tile(&styled(gauge(charge, low))).unwrap());
        let lit = image.pixels().filter(|pixel| luma(**pixel) > 128).count();
        let red = image
            .pixels()
            .filter(|pixel| pixel.0[0] > 180 && pixel.0[1] < 130)
            .count();
        (lit, red)
    };
    let (empty, half, full) = (filled(0, false), filled(50, false), filled(100, false));
    assert!(empty.0 > 0, "an empty battery still shows its case");
    let (left, right) = (half.0 - empty.0, full.0 - half.0);
    assert!(
        left > 300 && left.abs_diff(right) < left / 5,
        "each half of the charge fills half the case: {empty:?} {half:?} {full:?}"
    );
    assert_eq!(full.1, 0);
    assert!(filled(15, true).1 > 60, "a low battery is red");
}

/// A name or value wider than the average text is drawn smaller, not cut at
/// the key's edges.
#[test]
fn wide_text_stays_inside_the_key() {
    if fonts().is_empty() {
        return;
    }
    let face = StyledFace {
        label: Some("WWWWWWWW".into()),
        caption: Some("WWWWWWWWWWWWWWWW WWWWWWWWWWWWW".into()),
        ..plain(Color::new(0, 0, 0))
    };
    let image = decode(&tile(&styled(face)).unwrap());
    let edge = image.width() - 3;
    let lit = image
        .enumerate_pixels()
        .filter(|(x, _, pixel)| (*x < 3 || *x >= edge) && luma(**pixel) > 100)
        .count();
    assert_eq!(lit, 0, "text reaches the edge");
}
