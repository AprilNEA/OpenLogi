//! PNG/JPEG validation and normalization for keypad LCD tiles.
//!
//! This host-side module is feature-gated so the portable core stays free of
//! image codecs. The agent and community-profile importer share these limits
//! and transforms rather than implementing them independently.

use std::fs::File;
use std::io::{self, Cursor, Read as _};
use std::path::{Path, PathBuf};

use image::codecs::jpeg::JpegEncoder;
use image::metadata::Orientation;
use image::{DynamicImage, ExtendedColorType, ImageFormat, ImageReader, Limits, Rgba};
use image::{ImageDecoder, ImageEncoder as _};
use thiserror::Error;

/// Largest encoded PNG or JPEG accepted from config or a community package.
pub const MAX_IMAGE_BYTES: usize = 16 * 1024 * 1024;
/// Largest accepted image width or height.
pub const MAX_IMAGE_DIMENSION: u32 = 4096;
/// Largest accepted decoded pixel count.
pub const MAX_IMAGE_PIXELS: u64 = 16_000_000;
/// Largest square tile the renderer will allocate.
pub const MAX_TILE_SIZE: u16 = 512;
/// Maximum decoder allocation, four bytes per accepted pixel.
const MAX_DECODE_ALLOC: u64 = MAX_IMAGE_PIXELS * 4;
/// Baseline JPEG quality used for normalized keypad tiles.
const JPEG_QUALITY: u8 = 90;

/// Why an image could not be validated or normalized.
#[derive(Debug, Error)]
pub enum KeyImageError {
    /// The image file could not be read.
    #[error("could not read image `{path}`: {source}")]
    Io {
        /// File that could not be read.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: io::Error,
    },
    /// The image file exceeds the encoded-byte limit before decoding.
    #[error("image `{path}` is {size} bytes; limit is {limit}")]
    FileTooLarge {
        /// File that exceeded the limit.
        path: PathBuf,
        /// Actual or declared file size.
        size: u64,
        /// Encoded-byte limit.
        limit: u64,
    },
    /// The input contains no bytes.
    #[error("image is empty")]
    Empty,
    /// The encoded input exceeds [`MAX_IMAGE_BYTES`].
    #[error("image is {0} bytes; limit is {MAX_IMAGE_BYTES}")]
    TooLarge(usize),
    /// The format is not PNG or JPEG.
    #[error("unsupported image format {0:?}; expected PNG or JPEG")]
    UnsupportedFormat(ImageFormat),
    /// The decoded dimensions exceed the pixel budget or are empty.
    #[error("image dimensions {width}x{height} exceed the pixel budget")]
    Dimensions {
        /// Decoded width.
        width: u32,
        /// Decoded height.
        height: u32,
    },
    /// The input could not be decoded as its detected format.
    #[error("could not decode image: {0}")]
    Decode(String),
    /// The requested tile side is zero or exceeds [`MAX_TILE_SIZE`].
    #[error("invalid key tile size {0}")]
    TileSize(u16),
    /// The normalized tile could not be encoded as JPEG.
    #[error("could not encode key image: {0}")]
    Encode(String),
}

/// Read one image file without allocating beyond [`MAX_IMAGE_BYTES`].
/// Validation and decoding remain separate steps for the caller.
pub fn read_key_image(path: &Path) -> Result<Vec<u8>, KeyImageError> {
    let file = File::open(path).map_err(|source| KeyImageError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let size = file
        .metadata()
        .map_err(|source| KeyImageError::Io {
            path: path.to_path_buf(),
            source,
        })?
        .len();
    let limit = u64::try_from(MAX_IMAGE_BYTES).unwrap_or(u64::MAX);
    if size > limit {
        return Err(KeyImageError::FileTooLarge {
            path: path.to_path_buf(),
            size,
            limit,
        });
    }
    let mut bytes = Vec::new();
    file.take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|source| KeyImageError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err(KeyImageError::FileTooLarge {
            path: path.to_path_buf(),
            size: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
            limit,
        });
    }
    Ok(bytes)
}

/// Metadata returned after a successful decode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageInfo {
    width: u32,
    height: u32,
    format: ImageFormat,
}

impl ImageInfo {
    /// Decoded width in pixels.
    #[must_use]
    pub const fn width(self) -> u32 {
        self.width
    }

    /// Decoded height in pixels.
    #[must_use]
    pub const fn height(self) -> u32 {
        self.height
    }

    /// Detected input format.
    #[must_use]
    pub const fn format(self) -> ImageFormat {
        self.format
    }
}

/// Decode and validate one PNG or JPEG without retaining the pixel buffer.
pub fn validate_image(bytes: &[u8]) -> Result<ImageInfo, KeyImageError> {
    let (decoder, info) = image_decoder(bytes)?;
    DynamicImage::from_decoder(decoder)
        .map_err(|error| KeyImageError::Decode(error.to_string()))?;
    Ok(info)
}

/// Decode an image, apply JPEG EXIF orientation, center-crop to a square,
/// composite alpha over black, and encode a baseline JPEG tile of `size` pixels per side.
pub fn render_key_image(bytes: &[u8], size: u16) -> Result<Vec<u8>, KeyImageError> {
    if size == 0 || size > MAX_TILE_SIZE {
        return Err(KeyImageError::TileSize(size));
    }
    let (mut decoder, info) = image_decoder(bytes)?;
    let orientation = if info.format == ImageFormat::Jpeg {
        decoder
            .orientation()
            .map_err(|error| KeyImageError::Decode(error.to_string()))?
    } else {
        Orientation::NoTransforms
    };
    let mut image = DynamicImage::from_decoder(decoder)
        .map_err(|error| KeyImageError::Decode(error.to_string()))?;
    image.apply_orientation(orientation);
    let crop_side = image.width().min(image.height());
    let x = (image.width() - crop_side) / 2;
    let y = (image.height() - crop_side) / 2;
    let mut square = if image.width() == image.height() {
        image
    } else {
        image.crop_imm(x, y, crop_side, crop_side)
    };
    // Filter the visible colors, not the hidden RGB of transparent PNG pixels.
    if square.color().has_alpha() {
        let mut rgba = square.into_rgba8();
        for pixel in rgba.pixels_mut() {
            if pixel[3] != 255 {
                let mut black = Rgba([0, 0, 0, 255]);
                image::Pixel::blend(&mut black, pixel);
                *pixel = black;
            }
        }
        square = DynamicImage::ImageRgba8(rgba);
    }
    let rgb = square
        .resize_exact(
            u32::from(size),
            u32::from(size),
            image::imageops::FilterType::Lanczos3,
        )
        .into_rgb8();
    let mut output = Cursor::new(Vec::new());
    JpegEncoder::new_with_quality(&mut output, JPEG_QUALITY)
        .write_image(
            rgb.as_raw(),
            u32::from(size),
            u32::from(size),
            ExtendedColorType::Rgb8,
        )
        .map_err(|error| KeyImageError::Encode(error.to_string()))?;
    Ok(output.into_inner())
}

fn image_decoder(bytes: &[u8]) -> Result<(impl ImageDecoder + '_, ImageInfo), KeyImageError> {
    if bytes.is_empty() {
        return Err(KeyImageError::Empty);
    }
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err(KeyImageError::TooLarge(bytes.len()));
    }
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|error| KeyImageError::Decode(error.to_string()))?;
    let format = reader
        .format()
        .ok_or_else(|| KeyImageError::Decode("unknown image format".to_string()))?;
    if !matches!(format, ImageFormat::Png | ImageFormat::Jpeg) {
        return Err(KeyImageError::UnsupportedFormat(format));
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_DIMENSION);
    limits.max_image_height = Some(MAX_IMAGE_DIMENSION);
    limits.max_alloc = Some(MAX_DECODE_ALLOC);
    reader.limits(limits.clone());
    let decode_error = |error: image::ImageError| KeyImageError::Decode(error.to_string());
    let mut decoder = reader.into_decoder().map_err(decode_error)?;
    let (width, height) = decoder.dimensions();
    if width == 0
        || height == 0
        || u64::from(width).saturating_mul(u64::from(height)) > MAX_IMAGE_PIXELS
    {
        return Err(KeyImageError::Dimensions { width, height });
    }
    // Unlike ImageReader::decode, into_decoder does not budget the output buffer.
    limits
        .reserve(decoder.total_bytes())
        .map_err(decode_error)?;
    decoder.set_limits(limits).map_err(decode_error)?;
    Ok((
        decoder,
        ImageInfo {
            width,
            height,
            format,
        },
    ))
}

#[cfg(test)]
mod tests;
