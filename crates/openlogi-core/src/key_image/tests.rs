use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};

use super::*;

fn encode(image: &DynamicImage, format: ImageFormat) -> Vec<u8> {
    let mut bytes = Cursor::new(Vec::new());
    image
        .write_to(&mut bytes, format)
        .expect("encode test image");
    bytes.into_inner()
}

fn rgb(width: u32, height: u32) -> DynamicImage {
    DynamicImage::ImageRgba8(RgbaImage::from_pixel(
        width,
        height,
        Rgba([20, 40, 60, 255]),
    ))
}

#[test]
fn png_and_jpeg_are_validated() {
    for format in [ImageFormat::Png, ImageFormat::Jpeg] {
        let info = validate_image(&encode(&rgb(2, 3), format)).expect("valid image");
        assert_eq!(info.width(), 2);
        assert_eq!(info.height(), 3);
        assert_eq!(info.format(), format);
    }
}

#[test]
fn invalid_inputs_are_rejected() {
    assert!(matches!(validate_image(&[]), Err(KeyImageError::Empty)));
    assert!(matches!(
        validate_image(&vec![0; MAX_IMAGE_BYTES + 1]),
        Err(KeyImageError::TooLarge(_))
    ));
    validate_image(b"not an image").expect_err("invalid image must fail");

    let gif = encode(&rgb(1, 1), ImageFormat::Gif);
    assert!(matches!(
        validate_image(&gif),
        Err(KeyImageError::UnsupportedFormat(ImageFormat::Gif))
    ));

    let too_wide = encode(&rgb(MAX_IMAGE_DIMENSION + 1, 1), ImageFormat::Png);
    validate_image(&too_wide).expect_err("oversize dimensions must fail");
}

#[test]
fn rendering_center_crops_composites_alpha_and_encodes_a_square_jpeg() {
    let mut source = RgbaImage::new(3, 1);
    source.put_pixel(0, 0, Rgba([255, 0, 0, 255]));
    source.put_pixel(1, 0, Rgba([0, 255, 0, 128]));
    source.put_pixel(2, 0, Rgba([0, 0, 255, 255]));
    let png = encode(&DynamicImage::ImageRgba8(source), ImageFormat::Png);

    let jpeg = render_key_image(&png, 118).expect("render tile");
    let tile = image::load_from_memory_with_format(&jpeg, ImageFormat::Jpeg)
        .expect("decode rendered JPEG")
        .to_rgb8();
    assert_eq!(tile.dimensions(), (118, 118));
    let pixel = tile.get_pixel(59, 59).0;
    assert!(pixel[0] < 40 && pixel[2] < 40, "unexpected crop: {pixel:?}");
    assert!(
        (90..=170).contains(&pixel[1]),
        "alpha was not composited over black: {pixel:?}"
    );
}

#[test]
fn resizing_never_bleeds_hidden_png_colors_into_the_icon() {
    let source = RgbaImage::from_fn(32, 32, |x, y| {
        if (x + y) % 2 == 0 {
            Rgba([255, 0, 0, 255])
        } else {
            Rgba([0, 255, 0, 0])
        }
    });
    let png = encode(&DynamicImage::ImageRgba8(source), ImageFormat::Png);
    for size in [8, 118] {
        let jpeg = render_key_image(&png, size).unwrap();
        let tile = image::load_from_memory(&jpeg).unwrap().into_rgb8();
        let center = u32::from(size) / 2;
        let [red, green, blue] = tile.get_pixel(center, center).0;
        assert!(red > 90, "the opaque red subject was dimmed: {red}");
        assert!(green < 20 && blue < 20, "color fringe: {green}, {blue}");
    }
}

#[test]
fn rendering_applies_jpeg_exif_rotation_and_mirroring() {
    let source = image::GrayImage::from_fn(48, 32, |x, y| {
        image::Luma([match (x < 24, y < 16) {
            (true, true) => 0,
            (false, true) => 80,
            (true, false) => 160,
            (false, false) => 240,
        }])
    });
    for (orientation, expected) in [
        (6, [160, 0, 240, 80]), // 90 degrees clockwise
        (5, [0, 160, 80, 240]), // 90 degrees clockwise, then mirror horizontally
    ] {
        let mut jpeg = Vec::new();
        let mut encoder = JpegEncoder::new(&mut jpeg);
        // Little-endian TIFF header with one SHORT entry: Orientation (0x0112).
        encoder
            .set_exif_metadata(vec![
                b'I',
                b'I',
                42,
                0,
                8,
                0,
                0,
                0,
                1,
                0,
                0x12,
                1,
                3,
                0,
                1,
                0,
                0,
                0,
                orientation,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
            ])
            .expect("set EXIF orientation");
        encoder.encode_image(&source).expect("encode JPEG");

        let rendered = render_key_image(&jpeg, 16).expect("render tile");
        let tile = image::load_from_memory(&rendered)
            .expect("decode tile")
            .into_luma8();
        for ((x, y), shade) in [(4, 4), (12, 4), (4, 12), (12, 12)]
            .into_iter()
            .zip(expected)
        {
            let actual = tile.get_pixel(x, y)[0];
            assert!(
                actual.abs_diff(shade) < 10,
                "orientation {orientation} at ({x}, {y}): expected {shade}, got {actual}"
            );
        }
    }
}

#[test]
fn file_reads_are_bounded_before_decoding() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("huge.png");
    let file = File::create(&path).expect("create sparse file");
    file.set_len(
        u64::try_from(MAX_IMAGE_BYTES)
            .unwrap_or(u64::MAX)
            .saturating_add(1),
    )
    .expect("set oversized length");
    assert!(matches!(
        read_key_image(&path),
        Err(KeyImageError::FileTooLarge { .. })
    ));
}

#[test]
fn rendering_rejects_invalid_tile_sizes() {
    let png = encode(&rgb(1, 1), ImageFormat::Png);
    for size in [0, MAX_TILE_SIZE + 1] {
        assert!(matches!(
            render_key_image(&png, size),
            Err(KeyImageError::TileSize(invalid)) if invalid == size
        ));
    }
}
