//! Build, encode, and validate the deterministic boot-image envelope for DREAM.
//!
//! This crate owns the synchronous, sans-I/O artifact boundary shared by
//! build-time producers and runtime admission over `dreamvm-core-code`. A
//! [`CoreBootImage`] is a versioned, checksummed envelope of validated BEAM
//! modules paired with their exact embedded runtime source archives.
//!
//! # Quick start
//!
//! [`CoreBootImage::build`] canonicalizes value-owned inputs into bytes, and
//! [`CoreBootImage::decode`] reads them back without eagerly materializing all
//! module payloads:
//!
//! ```no_run
//! use dreamvm_boot_image::{
//!     ArchiveSha256, CoreBootHeader, CoreBootImage, CoreBootLimits, CoreBootModuleInput,
//!     EntryPath, SourceIdentity, SourceLocator, SourceRole, VirtualRoot,
//! };
//!
//! # fn run(beam_bytes: Vec<u8>) -> Result<(), Box<dyn std::error::Error>> {
//! let source = SourceIdentity::new(
//!     SourceLocator::new(SourceRole::OtpRuntime, VirtualRoot::new("/otp")?),
//!     ArchiveSha256::new([0x11; 32]),
//! );
//! let module = CoreBootModuleInput::from_beam_bytes(
//!     source.clone(),
//!     EntryPath::new("lib/stdlib/ebin/lists.beam")?,
//!     beam_bytes,
//! )?;
//! let header = CoreBootHeader::current("29.0.5");
//! let image = CoreBootImage::build(header, vec![source], vec![module], CoreBootLimits::default())?;
//! let decoded = CoreBootImage::decode(image.canonical_bytes().to_vec(), CoreBootLimits::default())?;
//! assert_eq!(decoded.modules().len(), 1);
//! # Ok(())
//! # }
//! ```
//!
//! # Main entry points
//!
//! - [`CoreBootImage::build`] and [`encode_core_boot_image`] canonically encode
//!   validated module inputs and verify whole-body integrity.
//! - [`CoreBootImage::decode`] and [`decode_core_boot_image`] validate bounded
//!   structural metadata and body SHA-256 without eagerly materializing every
//!   module.
//! - [`CoreBootImage::lookup`] selects one module by [`ModuleLocator`] and
//!   verifies its individual payload checksum.
//! - [`CoreBootImage::select_source_module`] runs applicability and exact
//!   source-digest admission checks before materializing a `CodeModule`.
//!
//! # Runtime stance
//!
//! Synchronous, deterministic, bounded, and sans-I/O. Performs no filesystem
//! reads, global state mutation, process work, or async scheduling.

#![forbid(unsafe_code)]

pub mod core_boot_image;
pub mod identity;

pub use core_boot_image::*;
pub use identity::*;
