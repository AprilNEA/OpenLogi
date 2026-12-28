//! User-supplied Actions Ring glyphs, and the one rule deciding what counts as
//! one.
//!
//! A custom icon is drawn exactly like a built-in glyph: GPUI renders an SVG as
//! an alpha mask tinted with the slot's text colour, in the settings preview
//! and in the overlay alike. The format rule therefore asks for what the
//! built-in lucide set already is: a monochrome SVG on a 24×24 canvas made of
//! plain shapes. Everything that could reach outside the file (scripts,
//! external references, embedded images) or that the tint would silently
//! flatten (colours, gradients) is refused with a named reason, so the import
//! dialog can tell the user what to fix.
//!
//! [`CustomIconSvg::validate`] is the only place that decision is made. Every
//! constructor — the folder scan, the GUI import, and deserialization off the
//! IPC wire — goes through it.

use std::fmt::{self, Write as _};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

/// Largest accepted custom icon file, in bytes.
pub const MAX_CUSTOM_ICON_BYTES: usize = 16 * 1024;

/// Longest accepted [`CustomIconName`], in characters.
pub const MAX_CUSTOM_ICON_NAME_LEN: usize = 64;

/// Extension every custom icon file carries on disk.
pub const CUSTOM_ICON_EXTENSION: &str = "svg";

/// GPUI asset-path prefix under which validated custom icons are served.
pub const CUSTOM_ICON_ASSET_PREFIX: &str = "custom-icons/";

const SVG_NAMESPACE: &str = "http://www.w3.org/2000/svg";

/// The canvas every ring glyph is drawn on: `viewBox="0 0 24 24"`.
const CANVAS: [f64; 4] = [0.0, 0.0, 24.0, 24.0];

/// Elements that draw something.
const SHAPES: &[&str] = &[
    "path", "circle", "ellipse", "line", "polyline", "polygon", "rect",
];

/// Elements that may appear without drawing: the root, grouping, and
/// accessibility text.
const STRUCTURE: &[&str] = &["svg", "g", "title", "desc"];

/// Presentation attributes whose value must keep the glyph monochrome.
const PAINT_ATTRIBUTES: &[&str] = &["fill", "stroke", "color", "stop-color"];

/// Why a file is not an acceptable custom Actions Ring icon.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum IconFormatError {
    /// The file exceeds [`MAX_CUSTOM_ICON_BYTES`].
    #[error("the icon is at least {size} bytes; the limit is {MAX_CUSTOM_ICON_BYTES} bytes")]
    TooLarge {
        /// Size of the rejected file in bytes, or — when reading stopped at
        /// the cap — how much was read before it, a lower bound.
        size: usize,
    },
    /// The file is not UTF-8 text.
    #[error("the icon is not UTF-8 text")]
    NotUtf8,
    /// The file is not well-formed XML.
    #[error("the icon is not well-formed XML: {0}")]
    Malformed(String),
    /// The root element is not an SVG `<svg>` element.
    #[error("the root element must be <svg> in the SVG namespace")]
    NotSvg,
    /// The root element's `viewBox` is missing or not `0 0 24 24`.
    #[error("the <svg> element must declare viewBox=\"0 0 24 24\"")]
    WrongViewBox,
    /// The root element declares a `width` or `height` other than 24.
    #[error("the <svg> element's width and height, when present, must be 24")]
    WrongSize,
    /// An element outside the allowed set appears in the file.
    #[error("the <{0}> element is not allowed; use only plain shapes")]
    ForbiddenElement(String),
    /// An attribute that could run code, load something external, or restyle
    /// the glyph appears in the file.
    #[error("the {0} attribute is not allowed")]
    ForbiddenAttribute(String),
    /// A paint attribute names a colour instead of `currentColor` or `none`.
    #[error("{attribute}=\"{value}\" is not allowed; use \"currentColor\" or \"none\"")]
    NotMonochrome {
        /// The paint attribute (`fill`, `stroke`, …).
        attribute: String,
        /// The rejected value.
        value: String,
    },
    /// The file draws nothing.
    #[error("the icon contains no shapes")]
    NoShapes,
}

impl IconFormatError {
    /// Stable catalog key describing this rejection to the user.
    #[must_use]
    pub const fn translation_key(&self) -> &'static str {
        match self {
            Self::TooLarge { .. } => "action_ring.icon_error_too_large",
            Self::NotUtf8 | Self::Malformed(_) => "action_ring.icon_error_malformed",
            Self::NotSvg => "action_ring.icon_error_not_svg",
            Self::WrongViewBox | Self::WrongSize => "action_ring.icon_error_canvas",
            Self::ForbiddenElement(_) => "action_ring.icon_error_element",
            Self::ForbiddenAttribute(_) => "action_ring.icon_error_attribute",
            Self::NotMonochrome { .. } => "action_ring.icon_error_color",
            Self::NoShapes => "action_ring.icon_error_empty",
        }
    }
}

/// Name of a custom icon: the file stem of `<name>.svg` in the icons folder,
/// and the value written in `config.toml`.
///
/// One to [`MAX_CUSTOM_ICON_NAME_LEN`] ASCII letters, digits, `-` or `_`, so a
/// name can never escape the icons folder or collide with a hidden file.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct CustomIconName(String);

/// Why a string is not a [`CustomIconName`].
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum CustomIconNameError {
    /// The name is empty.
    #[error("an icon name cannot be empty")]
    Empty,
    /// The name exceeds [`MAX_CUSTOM_ICON_NAME_LEN`].
    #[error("an icon name is at most {MAX_CUSTOM_ICON_NAME_LEN} characters")]
    TooLong,
    /// The name contains a character outside `[A-Za-z0-9_-]`.
    #[error("an icon name may only contain letters, digits, '-' and '_'")]
    InvalidCharacter,
}

impl CustomIconName {
    /// Validate a name.
    ///
    /// # Errors
    /// Returns [`CustomIconNameError`] when the name is empty, too long, or
    /// contains a character outside `[A-Za-z0-9_-]`.
    pub fn new(name: impl Into<String>) -> Result<Self, CustomIconNameError> {
        let name = name.into();
        if name.is_empty() {
            return Err(CustomIconNameError::Empty);
        }
        if name.len() > MAX_CUSTOM_ICON_NAME_LEN {
            return Err(CustomIconNameError::TooLong);
        }
        if !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
        {
            return Err(CustomIconNameError::InvalidCharacter);
        }
        Ok(Self(name))
    }

    /// Derive a valid name from an arbitrary file stem: every disallowed
    /// character becomes `-`, and the result is truncated to the length limit.
    /// Returns `None` when nothing usable remains.
    #[must_use]
    pub fn sanitized(stem: &str) -> Option<Self> {
        let cleaned: String = stem
            .chars()
            .map(|ch| {
                if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                    ch
                } else {
                    '-'
                }
            })
            .take(MAX_CUSTOM_ICON_NAME_LEN)
            .collect();
        Self::new(cleaned.trim_matches('-')).ok()
    }

    /// The name as written in `config.toml`.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The icon's file name inside the icons folder.
    #[must_use]
    pub fn file_name(&self) -> String {
        format!("{}.{CUSTOM_ICON_EXTENSION}", self.0)
    }
}

impl TryFrom<String> for CustomIconName {
    type Error = CustomIconNameError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<CustomIconName> for String {
    fn from(name: CustomIconName) -> Self {
        name.0
    }
}

impl fmt::Display for CustomIconName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The bytes of an SVG that passed [`CustomIconSvg::validate`].
///
/// Holding one is proof the bytes meet the format rule; deserializing one
/// (off the IPC wire) runs the rule again, so a peer cannot hand a frontend
/// anything the folder scan would have refused.
#[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "Vec<u8>", into = "Vec<u8>")]
pub struct CustomIconSvg {
    bytes: Arc<[u8]>,
    asset_path: Arc<str>,
}

impl CustomIconSvg {
    /// Check `bytes` against the custom icon format rule.
    ///
    /// # Errors
    /// Returns the first [`IconFormatError`] the file violates.
    pub fn validate(bytes: &[u8]) -> Result<Self, IconFormatError> {
        check_format(bytes)?;
        let digest = Sha256::digest(bytes);
        let hex = digest[..8].iter().fold(String::new(), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        });
        Ok(Self {
            bytes: Arc::from(bytes),
            asset_path: Arc::from(format!("{CUSTOM_ICON_ASSET_PREFIX}{hex}.svg")),
        })
    }

    /// The validated SVG source.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// The validated SVG source, shared without copying.
    #[must_use]
    pub fn shared_bytes(&self) -> Arc<[u8]> {
        Arc::clone(&self.bytes)
    }

    /// The GPUI asset path this icon is served under. Derived from the content,
    /// so replacing a file's glyph yields a new path and GPUI's per-path render
    /// cache cannot keep drawing the old one.
    #[must_use]
    pub fn asset_path(&self) -> &str {
        &self.asset_path
    }
}

impl fmt::Debug for CustomIconSvg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CustomIconSvg")
            .field("asset_path", &self.asset_path)
            .field("len", &self.bytes.len())
            .finish()
    }
}

impl TryFrom<Vec<u8>> for CustomIconSvg {
    type Error = IconFormatError;

    fn try_from(bytes: Vec<u8>) -> Result<Self, Self::Error> {
        Self::validate(&bytes)
    }
}

impl From<CustomIconSvg> for Vec<u8> {
    fn from(icon: CustomIconSvg) -> Self {
        icon.bytes.to_vec()
    }
}

fn check_format(bytes: &[u8]) -> Result<(), IconFormatError> {
    if bytes.len() > MAX_CUSTOM_ICON_BYTES {
        return Err(IconFormatError::TooLarge { size: bytes.len() });
    }
    let text = std::str::from_utf8(bytes).map_err(|_| IconFormatError::NotUtf8)?;
    // roxmltree refuses DTDs by default, which also rules out entity expansion.
    let document =
        roxmltree::Document::parse(text).map_err(|e| IconFormatError::Malformed(e.to_string()))?;
    let root = document.root_element();
    if !is_svg_element(root, "svg") {
        return Err(IconFormatError::NotSvg);
    }
    check_canvas(root)?;

    let mut shapes = 0_usize;
    for element in root.descendants().filter(roxmltree::Node::is_element) {
        let name = element.tag_name().name();
        let in_svg = element.tag_name().namespace() == Some(SVG_NAMESPACE);
        if in_svg && SHAPES.contains(&name) {
            shapes += 1;
        } else if !(in_svg && STRUCTURE.contains(&name)) {
            return Err(IconFormatError::ForbiddenElement(name.to_string()));
        }
        for attribute in element.attributes() {
            check_attribute(attribute)?;
        }
    }
    if shapes == 0 {
        return Err(IconFormatError::NoShapes);
    }
    Ok(())
}

fn is_svg_element(node: roxmltree::Node<'_, '_>, name: &str) -> bool {
    node.tag_name().name() == name && node.tag_name().namespace() == Some(SVG_NAMESPACE)
}

fn check_canvas(root: roxmltree::Node<'_, '_>) -> Result<(), IconFormatError> {
    let view_box = root
        .attribute("viewBox")
        .ok_or(IconFormatError::WrongViewBox)?;
    let numbers: Option<Vec<f64>> = view_box
        .split(|ch: char| ch.is_ascii_whitespace() || ch == ',')
        .filter(|part| !part.is_empty())
        .map(|part| part.parse::<f64>().ok())
        .collect();
    if numbers.as_deref() != Some(CANVAS.as_slice()) {
        return Err(IconFormatError::WrongViewBox);
    }
    for dimension in ["width", "height"] {
        if let Some(value) = root.attribute(dimension) {
            let value = value.trim();
            let number = value.strip_suffix("px").unwrap_or(value);
            #[expect(
                clippy::float_cmp,
                reason = "24 is exactly representable; any other parsed value is a mismatch"
            )]
            let is_canvas = number.parse::<f64>().is_ok_and(|n| n == 24.0);
            if !is_canvas {
                return Err(IconFormatError::WrongSize);
            }
        }
    }
    Ok(())
}

fn check_attribute(attribute: roxmltree::Attribute<'_, '_>) -> Result<(), IconFormatError> {
    let name = attribute.name();
    let lower = name.to_ascii_lowercase();
    let value = attribute.value().trim();
    if lower.starts_with("on") || lower == "href" || lower == "style" {
        return Err(IconFormatError::ForbiddenAttribute(name.to_string()));
    }
    // `url(#…)` points at gradients, masks, filters or markers — none of
    // which the element allowlist admits — or, worse, at another file.
    if value.to_ascii_lowercase().contains("url(") {
        return Err(IconFormatError::ForbiddenAttribute(name.to_string()));
    }
    if PAINT_ATTRIBUTES.contains(&lower.as_str())
        && !value.eq_ignore_ascii_case("none")
        && !value.eq_ignore_ascii_case("currentColor")
    {
        return Err(IconFormatError::NotMonochrome {
            attribute: name.to_string(),
            value: value.to_string(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALID: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" class="lucide"><title>Zoom</title><g><path d="M4 4h16v16H4z"/><circle cx="12" cy="12" r="3" fill="currentColor"/></g></svg>"#;

    fn svg(body: &str) -> String {
        format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" stroke="currentColor">{body}</svg>"#
        )
    }

    fn reject(source: &str) -> IconFormatError {
        match CustomIconSvg::validate(source.as_bytes()) {
            Ok(icon) => panic!("expected a rejection, got {icon:?} for {source}"),
            Err(error) => error,
        }
    }

    #[derive(Serialize)]
    struct RawBytes {
        icon: Vec<u8>,
    }

    #[derive(Serialize, Deserialize)]
    struct Wrapped {
        icon: CustomIconSvg,
    }

    #[test]
    fn a_lucide_style_glyph_is_accepted() {
        let icon = CustomIconSvg::validate(VALID.as_bytes()).expect("valid glyph");
        assert_eq!(icon.bytes(), VALID.as_bytes());
        assert!(icon.asset_path().starts_with(CUSTOM_ICON_ASSET_PREFIX));
        assert_eq!(
            std::path::Path::new(icon.asset_path()).extension(),
            Some(CUSTOM_ICON_EXTENSION.as_ref())
        );
    }

    #[test]
    fn comma_separated_view_box_and_px_sizes_are_accepted() {
        let source = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0,0,24,24" width="24px" height="24"><rect width="4" height="4"/></svg>"#;
        CustomIconSvg::validate(source.as_bytes()).expect("equivalent canvas");
    }

    #[test]
    fn the_asset_path_follows_the_content() {
        let a = CustomIconSvg::validate(svg("<path d=\"M1 1h2\"/>").as_bytes()).expect("valid");
        let b = CustomIconSvg::validate(svg("<path d=\"M1 1h3\"/>").as_bytes()).expect("valid");
        let a_again =
            CustomIconSvg::validate(svg("<path d=\"M1 1h2\"/>").as_bytes()).expect("valid");
        assert_ne!(a.asset_path(), b.asset_path());
        assert_eq!(a.asset_path(), a_again.asset_path());
    }

    #[test]
    fn oversized_files_are_rejected_before_parsing() {
        let padding = " ".repeat(MAX_CUSTOM_ICON_BYTES);
        let source = svg(&format!("<path d=\"M1 1\"/>{padding}"));
        assert!(matches!(reject(&source), IconFormatError::TooLarge { .. }));
    }

    #[test]
    fn non_utf8_and_malformed_files_are_rejected() {
        assert_eq!(
            CustomIconSvg::validate(&[0xff, 0xfe, 0x00]).expect_err("binary"),
            IconFormatError::NotUtf8
        );
        assert!(matches!(
            reject("<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 24 24\"><path>"),
            IconFormatError::Malformed(_)
        ));
    }

    #[test]
    fn doctypes_are_rejected() {
        let source = format!(
            "<!DOCTYPE svg [<!ENTITY a \"aaaa\">]>{}",
            svg("<path d=\"&a;\"/>")
        );
        assert!(matches!(reject(&source), IconFormatError::Malformed(_)));
    }

    #[test]
    fn the_root_must_be_an_svg_element_in_the_svg_namespace() {
        assert_eq!(
            reject("<html><path d=\"M1 1\"/></html>"),
            IconFormatError::NotSvg
        );
        assert_eq!(
            reject("<svg viewBox=\"0 0 24 24\"><path d=\"M1 1\"/></svg>"),
            IconFormatError::NotSvg
        );
    }

    #[test]
    fn the_canvas_must_be_24_by_24() {
        for source in [
            r#"<svg xmlns="http://www.w3.org/2000/svg"><path d="M1 1"/></svg>"#,
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 48 48"><path d="M1 1"/></svg>"#,
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24"><path d="M1 1"/></svg>"#,
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="a b c d"><path d="M1 1"/></svg>"#,
        ] {
            assert_eq!(reject(source), IconFormatError::WrongViewBox, "{source}");
        }
        let sized = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="48"><path d="M1 1"/></svg>"#;
        assert_eq!(reject(sized), IconFormatError::WrongSize);
    }

    #[test]
    fn non_shape_elements_are_rejected() {
        for element in [
            "<script>alert(1)</script>",
            "<image width=\"24\" height=\"24\"/>",
            "<use x=\"0\"/>",
            "<style>path{fill:red}</style>",
            "<foreignObject/>",
            "<linearGradient id=\"g\"/>",
            "<filter id=\"f\"/>",
            "<text>hi</text>",
        ] {
            let source = svg(&format!("<path d=\"M1 1\"/>{element}"));
            assert!(
                matches!(reject(&source), IconFormatError::ForbiddenElement(_)),
                "{element}"
            );
        }
    }

    #[test]
    fn foreign_namespace_elements_are_rejected() {
        let source = r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:x="urn:x" viewBox="0 0 24 24"><path d="M1 1"/><x:path/></svg>"#;
        assert!(matches!(
            reject(source),
            IconFormatError::ForbiddenElement(_)
        ));
    }

    #[test]
    fn scriptable_and_external_attributes_are_rejected() {
        for attribute in [
            "onload=\"alert(1)\"",
            "onClick=\"x\"",
            "style=\"fill:red\"",
            "href=\"https://example.invalid/x.svg\"",
            "mask=\"url(#m)\"",
            "clip-path=\"url(other.svg#c)\"",
        ] {
            let source = svg(&format!("<path d=\"M1 1\" {attribute}/>"));
            assert!(
                matches!(reject(&source), IconFormatError::ForbiddenAttribute(_)),
                "{attribute}"
            );
        }
        let xlink = r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" viewBox="0 0 24 24"><path d="M1 1" xlink:href="#a"/></svg>"##;
        assert!(matches!(
            reject(xlink),
            IconFormatError::ForbiddenAttribute(_)
        ));
    }

    #[test]
    fn colours_are_rejected() {
        for attribute in [
            "fill=\"#f00\"",
            "stroke=\"red\"",
            "color=\"rgb(0,0,0)\"",
            "fill=\"black\"",
        ] {
            let source = svg(&format!("<path d=\"M1 1\" {attribute}/>"));
            assert!(
                matches!(reject(&source), IconFormatError::NotMonochrome { .. }),
                "{attribute}"
            );
        }
    }

    #[test]
    fn an_icon_must_draw_something() {
        assert_eq!(
            reject(&svg("<g><title>nothing</title></g>")),
            IconFormatError::NoShapes
        );
    }

    #[test]
    fn deserializing_revalidates() {
        let bad = RawBytes {
            icon: svg("<script/>").into_bytes(),
        };
        let encoded = toml::to_string(&bad).expect("encode bytes");
        assert!(toml::from_str::<Wrapped>(&encoded).is_err());

        let good = CustomIconSvg::validate(VALID.as_bytes()).expect("valid");
        let encoded = toml::to_string(&Wrapped { icon: good.clone() }).expect("encode icon");
        let decoded: Wrapped = toml::from_str(&encoded).expect("decode icon");
        assert_eq!(decoded.icon, good);
    }

    #[test]
    fn names_are_restricted_to_a_safe_alphabet() {
        assert_eq!(
            CustomIconName::new("zoom-mute_2")
                .expect("valid")
                .file_name(),
            "zoom-mute_2.svg"
        );
        assert_eq!(CustomIconName::new(""), Err(CustomIconNameError::Empty));
        assert_eq!(
            CustomIconName::new("a".repeat(MAX_CUSTOM_ICON_NAME_LEN + 1)),
            Err(CustomIconNameError::TooLong)
        );
        for bad in ["../x", "a/b", ".hidden", "with space", "ümlaut", "a.svg"] {
            assert_eq!(
                CustomIconName::new(bad),
                Err(CustomIconNameError::InvalidCharacter),
                "{bad}"
            );
        }
    }

    #[test]
    fn sanitizing_a_stem_yields_a_valid_name_or_nothing() {
        assert_eq!(
            CustomIconName::sanitized("My Icon (v2)").map(|n| n.to_string()),
            Some("My-Icon--v2".to_string())
        );
        assert_eq!(CustomIconName::sanitized("..."), None);
        assert_eq!(CustomIconName::sanitized(""), None);
        let long = CustomIconName::sanitized(&"x".repeat(200)).expect("truncated");
        assert_eq!(long.as_str().len(), MAX_CUSTOM_ICON_NAME_LEN);
    }
}
