//! Versioned native-entry vocabulary.

use core::fmt;

/// Magic prefix on every concrete native ABI layout.
pub const ABI_MAGIC: [u8; 8] = *b"DREAMABI";

/// Current native ABI version.
///
/// Version 1.2 adds the validated runtime-helper table to the size-negotiated
/// `RuntimeCtx` prefix. A newer provider can satisfy an older prefix consumer;
/// an older provider cannot satisfy code requiring the larger layout.
pub const NATIVE_ABI_VERSION: AbiVersion = AbiVersion::new(1, 2);

/// Identifies which opaque layout follows an [`AbiHeader`].
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AbiKind(u32);

impl AbiKind {
    /// Runtime-services context shared by generation bindings.
    pub const RUNTIME_CTX: Self = Self(1);
    /// Immutable context for one exact module generation.
    pub const CODE_CTX: Self = Self(2);
    /// Mutable state for one native call.
    pub const NATIVE_FRAME: Self = Self(3);

    /// Construct an ABI kind reserved by a later ABI version.
    pub const fn new(raw: u32) -> Self {
        Self(raw)
    }

    /// Return the stable integer representation.
    pub const fn get(self) -> u32 {
        self.0
    }
}

/// Major/minor version of one native ABI layout.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AbiVersion {
    major: u16,
    minor: u16,
}

impl AbiVersion {
    /// Construct a version.
    pub const fn new(major: u16, minor: u16) -> Self {
        Self { major, minor }
    }

    /// Return the compatibility-breaking component.
    pub const fn major(self) -> u16 {
        self.major
    }

    /// Return the backward-compatible extension component.
    pub const fn minor(self) -> u16 {
        self.minor
    }

    /// Whether this provided version can satisfy `required`.
    pub const fn supports(self, required: Self) -> bool {
        self.major == required.major && self.minor >= required.minor
    }
}

/// Size and alignment of a concrete ABI layout.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AbiLayout {
    size: u32,
    align: u32,
}

impl AbiLayout {
    /// Construct a layout description.
    pub const fn new(size: u32, align: u32) -> Self {
        Self { size, align }
    }

    /// Describe a Rust type whose layout is part of the native ABI.
    pub const fn of<T>() -> Self {
        Self::new(
            core::mem::size_of::<T>() as u32,
            core::mem::align_of::<T>() as u32,
        )
    }

    /// Return the total byte size.
    pub const fn size(self) -> u32 {
        self.size
    }

    /// Return the required byte alignment.
    pub const fn align(self) -> u32 {
        self.align
    }
}

/// Common prefix of every concrete native frame or context layout.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AbiHeader {
    magic: [u8; 8],
    kind: AbiKind,
    version: AbiVersion,
    layout: AbiLayout,
}

impl AbiHeader {
    /// Construct a header for a concrete provided layout.
    pub const fn new(kind: AbiKind, version: AbiVersion, layout: AbiLayout) -> Self {
        Self {
            magic: ABI_MAGIC,
            kind,
            version,
            layout,
        }
    }

    /// Return the raw magic prefix.
    pub const fn magic(&self) -> &[u8; 8] {
        &self.magic
    }

    /// Return which opaque layout this header describes.
    pub const fn kind(&self) -> AbiKind {
        self.kind
    }

    /// Return the provided layout version.
    pub const fn version(&self) -> AbiVersion {
        self.version
    }

    /// Return the provided size and alignment.
    pub const fn layout(&self) -> AbiLayout {
        self.layout
    }

    /// Check this provided header against a consumer requirement.
    ///
    /// # Errors
    ///
    /// Returns [`AbiCompatibilityError`] when the magic prefix, opaque-layout
    /// kind, version, or prefix layout does not satisfy `required`.
    pub fn check(&self, required: AbiRequirement) -> Result<(), AbiCompatibilityError> {
        if self.magic != ABI_MAGIC {
            return Err(AbiCompatibilityError::Magic { actual: self.magic });
        }
        if self.kind != required.kind {
            return Err(AbiCompatibilityError::Kind {
                required: required.kind,
                actual: self.kind,
            });
        }
        if !self.version.supports(required.minimum_version) {
            return Err(AbiCompatibilityError::Version {
                required: required.minimum_version,
                actual: self.version,
            });
        }
        if self.layout.size < required.minimum_layout.size
            || self.layout.align < required.minimum_layout.align
            || !self.layout.align.is_power_of_two()
        {
            return Err(AbiCompatibilityError::Layout {
                required: required.minimum_layout,
                actual: self.layout,
            });
        }
        Ok(())
    }

    #[cfg(test)]
    fn with_magic(mut self, magic: [u8; 8]) -> Self {
        self.magic = magic;
        self
    }
}

/// Minimum ABI contract required by an artifact or runtime consumer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AbiRequirement {
    /// Required opaque-layout kind.
    pub kind: AbiKind,
    /// Oldest compatible version.
    pub minimum_version: AbiVersion,
    /// Prefix size and alignment the consumer reads.
    pub minimum_layout: AbiLayout,
}

/// Why a provided native layout cannot satisfy a consumer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AbiCompatibilityError {
    /// The common magic prefix does not match.
    Magic {
        /// Prefix supplied by the provider.
        actual: [u8; 8],
    },
    /// The provider described a different opaque context.
    Kind {
        /// Context kind requested by the consumer.
        required: AbiKind,
        /// Context kind supplied by the provider.
        actual: AbiKind,
    },
    /// Major versions differ or the provider's minor version is too old.
    Version {
        /// Oldest version accepted by the consumer.
        required: AbiVersion,
        /// Version supplied by the provider.
        actual: AbiVersion,
    },
    /// The provided prefix is too small, too weakly aligned, or invalid.
    Layout {
        /// Minimum layout read by the consumer.
        required: AbiLayout,
        /// Layout supplied by the provider.
        actual: AbiLayout,
    },
}

impl fmt::Display for AbiCompatibilityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Magic { .. } => f.write_str("native ABI magic does not match"),
            Self::Kind { required, actual } => write!(
                f,
                "native ABI kind {} does not satisfy required kind {}",
                actual.get(),
                required.get()
            ),
            Self::Version { required, actual } => write!(
                f,
                "native ABI version {}.{} does not satisfy {}.{}",
                actual.major(),
                actual.minor(),
                required.major(),
                required.minor()
            ),
            Self::Layout { required, actual } => write!(
                f,
                "native ABI layout size/alignment {}/{} does not satisfy {}/{}",
                actual.size(),
                actual.align(),
                required.size(),
                required.align()
            ),
        }
    }
}

impl std::error::Error for AbiCompatibilityError {}

/// Opaque mutable state for one native invocation.
#[repr(C)]
pub struct NativeFrame {
    _private: [u8; 0],
}

/// Opaque VM/scheduler-hook services shared by native generation bindings.
#[repr(C)]
pub struct RuntimeCtx {
    _private: [u8; 0],
}

/// Opaque immutable binding for one exact module generation.
#[repr(C)]
pub struct CodeCtx {
    _private: [u8; 0],
}

/// Generated native entry point.
///
/// # Safety
///
/// The frame and code pointers must refer to compatible, live layouts whose
/// headers satisfy the artifact's requirements. The caller must also uphold
/// the generated function's process-thread and module-generation invariants.
pub type NativeEntry = unsafe extern "C" fn(*mut NativeFrame, *const CodeCtx) -> u64;

/// Immutable entry plus the exact generation-specific context it requires.
///
/// Runtime publication treats a pointer to this whole descriptor as the
/// atomic unit. Entry and context must never be updated independently.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct NativeTarget {
    /// Generated entry point.
    pub entry: NativeEntry,
    /// Immutable context for the entry's exact module generation.
    pub code_ctx: *const CodeCtx,
}

/// Stable ordinal of one runtime helper operation.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct HelperOrdinal(u32);

impl HelperOrdinal {
    /// Construct an ordinal assigned by the helper ABI catalog.
    pub const fn new(raw: u32) -> Self {
        Self(raw)
    }

    /// Return the stable integer representation.
    pub const fn get(self) -> u32 {
        self.0
    }
}

/// Stable identifier for a helper's complete calling signature.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct HelperSignatureId(u32);

impl HelperSignatureId {
    /// Construct an identifier assigned by the helper ABI catalog.
    pub const fn new(raw: u32) -> Self {
        Self(raw)
    }

    /// Return the stable integer representation.
    pub const fn get(self) -> u32 {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn abi_layouts_are_pinned() {
        assert_eq!(core::mem::size_of::<AbiKind>(), 4);
        assert_eq!(core::mem::size_of::<AbiVersion>(), 4);
        assert_eq!(core::mem::size_of::<AbiLayout>(), 8);
        assert_eq!(core::mem::size_of::<AbiHeader>(), 24);
        assert_eq!(core::mem::align_of::<AbiHeader>(), 4);
        assert_eq!(core::mem::offset_of!(AbiHeader, magic), 0);
        assert_eq!(core::mem::offset_of!(AbiHeader, kind), 8);
        assert_eq!(core::mem::offset_of!(AbiHeader, version), 12);
        assert_eq!(core::mem::offset_of!(AbiHeader, layout), 16);

        assert_eq!(core::mem::size_of::<HelperOrdinal>(), 4);
        assert_eq!(core::mem::size_of::<HelperSignatureId>(), 4);
        assert_eq!(core::mem::offset_of!(NativeTarget, entry), 0);
        assert_eq!(
            core::mem::offset_of!(NativeTarget, code_ctx),
            core::mem::size_of::<NativeEntry>()
        );
        assert_eq!(
            core::mem::size_of::<NativeTarget>(),
            core::mem::size_of::<usize>() * 2
        );
    }

    #[test]
    fn version_negotiation_accepts_newer_minor_and_larger_prefix() {
        let required = AbiRequirement {
            kind: AbiKind::CODE_CTX,
            minimum_version: AbiVersion::new(1, 2),
            minimum_layout: AbiLayout::new(48, 8),
        };
        let provided = AbiHeader::new(
            AbiKind::CODE_CTX,
            AbiVersion::new(1, 4),
            AbiLayout::new(64, 16),
        );
        assert_eq!(provided.check(required), Ok(()));
    }

    #[test]
    fn version_negotiation_rejects_each_incompatible_axis() {
        let required = AbiRequirement {
            kind: AbiKind::CODE_CTX,
            minimum_version: AbiVersion::new(1, 2),
            minimum_layout: AbiLayout::new(48, 8),
        };
        let valid = AbiHeader::new(
            AbiKind::CODE_CTX,
            AbiVersion::new(1, 2),
            AbiLayout::new(48, 8),
        );

        assert!(matches!(
            valid.with_magic(*b"NOTDREAM").check(required),
            Err(AbiCompatibilityError::Magic { .. })
        ));
        assert!(matches!(
            AbiHeader::new(
                AbiKind::RUNTIME_CTX,
                AbiVersion::new(1, 2),
                AbiLayout::new(48, 8)
            )
            .check(required),
            Err(AbiCompatibilityError::Kind { .. })
        ));
        assert!(matches!(
            AbiHeader::new(
                AbiKind::CODE_CTX,
                AbiVersion::new(2, 0),
                AbiLayout::new(48, 8)
            )
            .check(required),
            Err(AbiCompatibilityError::Version { .. })
        ));
        assert!(matches!(
            AbiHeader::new(
                AbiKind::CODE_CTX,
                AbiVersion::new(1, 2),
                AbiLayout::new(47, 8)
            )
            .check(required),
            Err(AbiCompatibilityError::Layout { .. })
        ));
        assert!(matches!(
            AbiHeader::new(
                AbiKind::CODE_CTX,
                AbiVersion::new(1, 2),
                AbiLayout::new(48, 3)
            )
            .check(required),
            Err(AbiCompatibilityError::Layout { .. })
        ));
    }
}
