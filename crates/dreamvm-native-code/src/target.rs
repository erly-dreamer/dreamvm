//! Target and ISA dimensions of a persistent artifact.

use std::collections::BTreeMap;
use std::fmt;

/// Object-file format selected for static linking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ObjectFormat {
    /// Executable and Linkable Format.
    Elf,
    /// Windows Common Object File Format.
    Coff,
    /// Apple Mach object format.
    MachO,
}

/// Byte order used by the target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Endianness {
    /// Least-significant byte first.
    Little,
    /// Most-significant byte first.
    Big,
}

/// CPU feature-selection policy used during code generation.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CpuProfile {
    /// Deterministic feature baseline defined by the target contract.
    Baseline,
    /// Explicit native CPU name. Its complete inferred flags still appear in
    /// [`TargetSpec::isa_flags`].
    Native {
        /// Compiler-reported CPU name.
        cpu_name: String,
    },
    /// Features detected by a named host detector that exposes no CPU model.
    ///
    /// The complete effective feature set remains in [`TargetSpec::isa_flags`].
    HostDetected {
        /// Detector implementation that produced the effective ISA flags.
        detector: String,
    },
}

/// Complete target dimensions that may affect emitted machine code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetSpec {
    /// Exact normalized target triple.
    pub triple: String,
    /// Static object format.
    pub object_format: ObjectFormat,
    /// Target byte order.
    pub endianness: Endianness,
    /// Target pointer width in bits.
    pub pointer_width: u8,
    /// CPU feature-selection policy.
    pub cpu_profile: CpuProfile,
    /// Complete ordered ISA flag/value inputs supplied to the backend.
    pub isa_flags: BTreeMap<String, String>,
}

impl TargetSpec {
    /// Construct the initial deterministic target profile.
    pub fn baseline_x86_64_linux() -> Self {
        Self {
            triple: "x86_64-unknown-linux-gnu".to_owned(),
            object_format: ObjectFormat::Elf,
            endianness: Endianness::Little,
            pointer_width: 64,
            cpu_profile: CpuProfile::Baseline,
            isa_flags: BTreeMap::new(),
        }
    }

    /// Insert or replace one explicit ISA flag.
    pub fn with_isa_flag(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.isa_flags.insert(name.into(), value.into());
        self
    }

    /// Classify this profile against the initial artifact target contract.
    ///
    /// Acceptance here does not imply that an object emitter or execution path
    /// is available yet.
    ///
    /// # Errors
    ///
    /// Returns [`UnsupportedTarget`] naming the first dimension (triple, object
    /// format, endianness, pointer width, CPU profile, or ISA flags) that
    /// differs from the supported baseline.
    pub fn support(&self) -> Result<SupportedTarget, UnsupportedTarget> {
        if self.triple != "x86_64-unknown-linux-gnu" {
            return Err(UnsupportedTarget::Triple(self.triple.clone()));
        }
        if self.object_format != ObjectFormat::Elf {
            return Err(UnsupportedTarget::ObjectFormat(self.object_format));
        }
        if self.endianness != Endianness::Little {
            return Err(UnsupportedTarget::Endianness(self.endianness));
        }
        if self.pointer_width != 64 {
            return Err(UnsupportedTarget::PointerWidth(self.pointer_width));
        }
        if self.cpu_profile != CpuProfile::Baseline {
            return Err(UnsupportedTarget::CpuProfile(self.cpu_profile.clone()));
        }
        if !self.isa_flags.is_empty() {
            return Err(UnsupportedTarget::IsaFlags(self.isa_flags.clone()));
        }
        Ok(SupportedTarget::X86_64LinuxElfBaseline)
    }
}

/// Target profiles admitted by the initial artifact contract.
///
/// This enum describes the target selected for the first object/link execution
/// program; it does not by itself claim that program is implemented.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SupportedTarget {
    /// Baseline x86_64 GNU/Linux ELF object intended for a 64-bit executable.
    X86_64LinuxElfBaseline,
}

/// Why a representable target profile is not currently supported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnsupportedTarget {
    /// Target triple is outside the supported matrix.
    Triple(String),
    /// Object format is not supported for the selected triple.
    ObjectFormat(ObjectFormat),
    /// Byte order is not supported for the selected triple.
    Endianness(Endianness),
    /// Pointer width is not supported for the selected triple.
    PointerWidth(u8),
    /// CPU profile has no compatibility and execution gate yet.
    CpuProfile(CpuProfile),
    /// Explicit ISA flags differ from the canonical no-override baseline.
    IsaFlags(BTreeMap<String, String>),
}

impl fmt::Display for UnsupportedTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Triple(triple) => write!(f, "AOT target triple `{triple}` is not supported"),
            Self::ObjectFormat(format) => {
                write!(f, "AOT object format {format:?} is not supported")
            }
            Self::Endianness(endianness) => {
                write!(f, "AOT endianness {endianness:?} is not supported")
            }
            Self::PointerWidth(width) => {
                write!(f, "AOT pointer width {width} is not supported")
            }
            Self::CpuProfile(profile) => {
                write!(f, "AOT CPU profile {profile:?} is not supported")
            }
            Self::IsaFlags(flags) => write!(
                f,
                "AOT explicit ISA flag set {flags:?} is not the supported baseline"
            ),
        }
    }
}

impl std::error::Error for UnsupportedTarget {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_deterministic_initial_target_is_supported() {
        let baseline = TargetSpec::baseline_x86_64_linux();
        assert_eq!(
            baseline.support(),
            Ok(SupportedTarget::X86_64LinuxElfBaseline)
        );

        let mut native = baseline.clone();
        native.cpu_profile = CpuProfile::Native {
            cpu_name: "znver4".to_owned(),
        };
        assert!(matches!(
            native.support(),
            Err(UnsupportedTarget::CpuProfile(_))
        ));

        let mut detected = baseline.clone();
        detected.cpu_profile = CpuProfile::HostDetected {
            detector: "cranelift-native".to_owned(),
        };
        assert!(matches!(
            detected.support(),
            Err(UnsupportedTarget::CpuProfile(_))
        ));

        let with_isa_override = baseline.clone().with_isa_flag("has_avx512f", "true");
        assert!(matches!(
            with_isa_override.support(),
            Err(UnsupportedTarget::IsaFlags(_))
        ));

        let mut other_triple = baseline.clone();
        other_triple.triple = "aarch64-unknown-linux-gnu".to_owned();
        assert_eq!(
            other_triple.support(),
            Err(UnsupportedTarget::Triple(
                "aarch64-unknown-linux-gnu".to_owned()
            ))
        );

        let mut big_endian = baseline.clone();
        big_endian.endianness = Endianness::Big;
        assert_eq!(
            big_endian.support(),
            Err(UnsupportedTarget::Endianness(Endianness::Big))
        );

        let mut narrow_pointer = baseline.clone();
        narrow_pointer.pointer_width = 32;
        assert_eq!(
            narrow_pointer.support(),
            Err(UnsupportedTarget::PointerWidth(32))
        );

        let mut mach_o = baseline;
        mach_o.object_format = ObjectFormat::MachO;
        assert_eq!(
            mach_o.support(),
            Err(UnsupportedTarget::ObjectFormat(ObjectFormat::MachO))
        );
    }
}
