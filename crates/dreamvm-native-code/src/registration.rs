//! Passive descriptors for entries retained by static linking.

use crate::{ArtifactKeyDigest, NativeEntry};

/// Stable ordinal of one entry within an artifact manifest.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ArtifactEntryOrdinal(u32);

impl ArtifactEntryOrdinal {
    /// Construct an ordinal assigned by the artifact emitter.
    pub const fn new(raw: u32) -> Self {
        Self(raw)
    }

    /// Return the stable integer representation.
    pub const fn get(self) -> u32 {
        self.0
    }
}

/// One statically linked native entry and its manifest ordinal.
///
/// The descriptor carries no `CodeCtx`: runtime binding constructs that
/// generation-specific context only after the matching BEAM generation has
/// committed.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct StaticEntryDescriptor {
    /// Function retained in the executable's text.
    pub entry: NativeEntry,
    /// Entry ordinal in the versioned artifact manifest.
    pub ordinal: ArtifactEntryOrdinal,
}

/// Inert catalog record for one linked artifact.
///
/// This type does not submit itself to a registry. Generated build glue will
/// eventually retain and enumerate these values explicitly.
#[derive(Debug, Clone, Copy)]
pub struct StaticArtifactRegistration {
    /// Digest of the complete persistent artifact key.
    pub artifact: ArtifactKeyDigest,
    /// Statically retained entries described by the artifact manifest.
    pub entries: &'static [StaticEntryDescriptor],
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CodeCtx, NativeFrame};

    extern "C" fn inert_entry(_frame: *mut NativeFrame, _code: *const CodeCtx) -> u64 {
        0
    }

    static ENTRIES: &[StaticEntryDescriptor] = &[StaticEntryDescriptor {
        entry: inert_entry,
        ordinal: ArtifactEntryOrdinal::new(7),
    }];
    static REGISTRATION: StaticArtifactRegistration = StaticArtifactRegistration {
        artifact: ArtifactKeyDigest::new([0x55; 32]),
        entries: ENTRIES,
    };

    #[test]
    fn descriptors_are_passive_values() {
        assert_eq!(REGISTRATION.artifact.as_bytes(), &[0x55; 32]);
        assert_eq!(REGISTRATION.entries.len(), 1);
        assert_eq!(REGISTRATION.entries[0].ordinal.get(), 7);
        assert_eq!(core::mem::size_of::<ArtifactEntryOrdinal>(), 4);
        assert_eq!(core::mem::offset_of!(StaticEntryDescriptor, entry), 0);
    }
}
