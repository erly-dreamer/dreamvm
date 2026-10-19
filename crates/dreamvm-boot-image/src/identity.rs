use std::fmt;
use std::sync::Arc;

use sha2::{Digest, Sha256};

/// Role of an exact source archive in schema version 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SourceRole {
    /// The pinned Erlang/OTP runtime archive.
    OtpRuntime,
    /// The pinned Elixir runtime archive.
    ElixirRuntime,
}

impl SourceRole {
    pub(crate) const fn wire_tag(self) -> u32 {
        match self {
            Self::OtpRuntime => 1,
            Self::ElixirRuntime => 2,
        }
    }

    pub(crate) fn from_wire_tag(tag: u32) -> Option<Self> {
        match tag {
            1 => Some(Self::OtpRuntime),
            2 => Some(Self::ElixirRuntime),
            _ => None,
        }
    }
}

/// A canonical absolute virtual root used by an embedded source archive.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct VirtualRoot(Arc<str>);

impl VirtualRoot {
    /// Validate and own a normalized POSIX-style absolute virtual root.
    ///
    /// # Errors
    ///
    /// Returns [`LocatorError::UnsafeVirtualRoot`] when the value is empty,
    /// contains a backslash or `NUL`, is not absolute, equals `/`, or contains
    /// an empty, `.`, or `..` component.
    pub fn new(value: impl AsRef<str>) -> Result<Self, LocatorError> {
        let value = value.as_ref();
        if !is_normalized_path(value, true) || value == "/" {
            return Err(LocatorError::UnsafeVirtualRoot(value.to_owned()));
        }
        Ok(Self(Arc::from(value)))
    }

    /// Borrow the canonical root spelling.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A canonical relative archive entry path.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EntryPath(Arc<str>);

impl EntryPath {
    /// Validate and own a normalized archive entry path.
    ///
    /// # Errors
    ///
    /// Returns [`LocatorError::UnsafeEntryPath`] when the value is empty,
    /// contains a backslash or `NUL`, is absolute, ends with `/`, or contains
    /// an empty, `.`, or `..` component.
    pub fn new(value: impl AsRef<str>) -> Result<Self, LocatorError> {
        let value = value.as_ref();
        if !is_normalized_path(value, false) {
            return Err(LocatorError::UnsafeEntryPath(value.to_owned()));
        }
        Ok(Self(Arc::from(value)))
    }

    /// Borrow the canonical path spelling.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

fn is_normalized_path(value: &str, absolute: bool) -> bool {
    if value.is_empty()
        || value.contains('\\')
        || value.contains('\0')
        || value.ends_with('/')
        || value.starts_with('/') != absolute
    {
        return false;
    }
    let relative = if absolute { &value[1..] } else { value };
    !relative.is_empty()
        && !relative
            .split('/')
            .any(|component| component.is_empty() || component == "." || component == "..")
}

/// SHA-256 of the exact compressed source-archive bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ArchiveSha256([u8; 32]);

impl ArchiveSha256 {
    /// Construct an archive identity from canonical digest bytes.
    pub const fn new(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// Hash an exact compressed archive byte stream.
    pub fn digest(bytes: &[u8]) -> Self {
        Self(Sha256::digest(bytes).into())
    }

    /// Borrow the canonical digest bytes.
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Display for ArchiveSha256 {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(formatter, "{byte:02x}")?;
        }
        Ok(())
    }
}

/// Stable role and virtual-root coordinates of one source archive.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SourceLocator {
    role: SourceRole,
    virtual_root: VirtualRoot,
}

impl SourceLocator {
    /// Construct source coordinates from a typed role and canonical root.
    pub const fn new(role: SourceRole, virtual_root: VirtualRoot) -> Self {
        Self { role, virtual_root }
    }

    /// Source role.
    pub const fn role(&self) -> SourceRole {
        self.role
    }

    /// Canonical absolute virtual root.
    pub const fn virtual_root(&self) -> &VirtualRoot {
        &self.virtual_root
    }
}

/// Exact value identity of one compressed source archive.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SourceIdentity {
    locator: SourceLocator,
    archive_sha256: ArchiveSha256,
}

impl SourceIdentity {
    /// Bind source coordinates to exact compressed bytes.
    pub const fn new(locator: SourceLocator, archive_sha256: ArchiveSha256) -> Self {
        Self {
            locator,
            archive_sha256,
        }
    }

    /// Stable source coordinates.
    pub const fn locator(&self) -> &SourceLocator {
        &self.locator
    }

    /// Exact compressed-archive digest.
    pub const fn archive_sha256(&self) -> ArchiveSha256 {
        self.archive_sha256
    }
}

/// Stable source and entry coordinates for one module.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ModuleLocator {
    source: SourceLocator,
    entry: EntryPath,
}

impl ModuleLocator {
    /// Construct a locator under a canonical source root.
    pub const fn new(source: SourceLocator, entry: EntryPath) -> Self {
        Self { source, entry }
    }

    /// Source coordinates, excluding the exact archive digest.
    pub const fn source(&self) -> &SourceLocator {
        &self.source
    }

    /// Canonical archive entry path.
    pub const fn entry(&self) -> &EntryPath {
        &self.entry
    }
}

/// Rejection of a source or entry spelling that is not canonical and safe.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LocatorError {
    /// Virtual roots are absolute normalized POSIX-style paths below `/`.
    #[error("unsafe or non-canonical virtual root {0:?}")]
    UnsafeVirtualRoot(String),
    /// Entry paths are normalized relative POSIX-style file paths.
    #[error("unsafe or non-canonical archive entry path {0:?}")]
    UnsafeEntryPath(String),
}
