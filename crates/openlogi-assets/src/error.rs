use std::path::PathBuf;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum AssetError {
    /// Raised only after the retry policy for transient failures was exhausted.
    #[error("GET {url}")]
    Http {
        url: String,
        #[source]
        source: ureq::Error,
    },
    #[error("parse {what}")]
    ParseJson {
        /// A local path or a description of a just-fetched document.
        what: String,
        #[source]
        source: serde_json::Error,
    },
    #[error("read {}", path.display())]
    ReadFile {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("write {}", path.display())]
    WriteFile {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    /// The download was discarded before reaching the cache.
    #[error("downloaded asset checksum mismatch for {name}: expected {expected}, got {actual}")]
    ChecksumMismatch {
        name: String,
        expected: String,
        actual: String,
    },
    #[error("{label} must be a single safe path component, got {component:?}")]
    UnsafeComponent {
        /// E.g. `"asset file name"`.
        label: String,
        component: String,
    },
    #[error(
        "all asset sources are unavailable (assets.openlogi.org: {production}; Pages: {pages}; jsDelivr: {jsdelivr})"
    )]
    SourcesUnavailable {
        production: Box<AssetError>,
        pages: Box<AssetError>,
        jsdelivr: Box<AssetError>,
    },
    #[error("asset source probe workers stopped before reporting all results")]
    SourceProbeInterrupted,
    #[error("unsupported npm route schema {found}; expected {expected}")]
    UnsupportedNpmRoutesSchema { expected: u32, found: u32 },
    #[error("npm route version {found} is not in asset release line {expected}")]
    NpmRoutesVersionMismatch {
        /// Such as `0.1.x`.
        expected: String,
        found: String,
    },
    #[error("npm routes contain no package for asset depot {depot}")]
    MissingNpmRoute { depot: String },
    #[error("npm routes contain no package for asset path {asset_path}")]
    MissingNpmAssetPath { asset_path: String },
}
