//! No filesystem layout opinions live here — both consumers, the CLI's
//! packaging-time sync and the desktop app's runtime sync, decide where files
//! end up.

mod error;
pub mod http;
pub mod index;
pub mod manifest;
pub mod metadata;
mod source;

pub use error::AssetError;
pub use http::{AssetClient, FetchOutcome, cached_matches, read_bytes, sha256_hex, sha256_of_file};
pub use index::{
    BUTTONS_RENDER_FILES, DeviceEntry, FRONT_RENDER_FILES, FileEntry, INDEX_NAME, Index,
    METADATA_FILES,
};
pub use manifest::{DepotManifest, ManifestDevice, ManifestResource, variant_model_id};
pub use metadata::{Assignment, ImageEntry, Metadata, Origin, Point};
pub use source::{AssetRegistry, AssetSource};
