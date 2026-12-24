//! Read-only NTFS metadata access. No SQLite or UI dependencies.
pub mod journal;
pub mod mft;

/// A single read-only handle for a complete approved scan or monitoring session.
/// Journal boundaries and MFT reads must refer to the very same mounted volume.
#[cfg(windows)]
pub use mft::native::VolumeHandle as Session;
