//! Deterministic identities for functions in one native artifact.

use crate::ArtifactKeyDigest;

/// Version of the portable native-function symbol encoding.
pub const ARTIFACT_SYMBOL_ENCODING_VERSION: u8 = 1;

/// The code-generation role of one BEAM function definition.
///
/// A source function can need more than one native definition in an artifact:
/// for example, a tail-recursive SCC has an ordinary entry wrapper and a
/// tail-calling body. These discriminants are persistent manifest vocabulary;
/// never reorder or reuse one without incrementing the symbol schema.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NativeFunctionRole {
    /// Ordinary callable entry or non-tail recursion body.
    Entry = 0,
    /// Tail-calling SCC body reached from its ordinary entry wrapper.
    TailBody = 1,
    /// Ordinary entry wrapper for a tail-calling SCC body.
    TailEntry = 2,
    /// Direct body for a fused non-tail SCC.
    FusedCall = 3,
    /// Shared body for a multi-entry fused non-tail SCC.
    FusedBody = 4,
    /// Entry wrapper selecting one member of a shared fused body.
    FusedEntry = 5,
    /// Direct body for a fused tail SCC.
    FusedTail = 6,
    /// Three-context entry of the selected execution-word integer product.
    ExecutionWordIntegerEntry = 7,
    /// Closed ten-word body reached only from its selected integer entry.
    ExecutionWordIntegerBody = 8,
    /// Three-context entry of the scoped term-control product.
    ScopedTermControlEntry = 9,
    /// Source-bound clause body using the canonical scoped lender.
    ScopedTermControlBody = 10,
    /// Sole local thunk calling the runtime-installed operation pointer.
    ScopedTermControlOperationThunk = 11,
    /// Three-context entry of the scoped transaction product.
    ScopedTransactionEntry = 24,
    /// Source-bound transaction body.
    ScopedTransactionBody = 25,
    /// Sole transaction operation thunk.
    ScopedTransactionOperationThunk = 26,
    /// Source-bound canonical run entry, with its control in the same function.
    CanonicalRunEntry = 27,
}

impl NativeFunctionRole {
    /// Return the stable symbol/manifest discriminant.
    pub const fn code(self) -> u8 {
        self as u8
    }

    /// Decode a stable discriminant; `None` for a code no role owns.
    pub const fn from_code(code: u8) -> Option<Self> {
        Some(match code {
            0 => Self::Entry,
            1 => Self::TailBody,
            2 => Self::TailEntry,
            3 => Self::FusedCall,
            4 => Self::FusedBody,
            5 => Self::FusedEntry,
            6 => Self::FusedTail,
            7 => Self::ExecutionWordIntegerEntry,
            8 => Self::ExecutionWordIntegerBody,
            9 => Self::ScopedTermControlEntry,
            10 => Self::ScopedTermControlBody,
            11 => Self::ScopedTermControlOperationThunk,
            24 => Self::ScopedTransactionEntry,
            25 => Self::ScopedTransactionBody,
            26 => Self::ScopedTransactionOperationThunk,
            27 => Self::CanonicalRunEntry,
            _ => return None,
        })
    }
}

/// Artifact-local value identity of one native function definition.
///
/// The BEAM entry label is unique within a validated module generation. It is
/// a source value, not an emitter inventory position; declaration order cannot
/// change this identity. The role separates multiple native definitions of the
/// same source function without using atom text or a process-global counter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NativeFunctionIdentity {
    entry_label: u32,
    role: NativeFunctionRole,
}

impl NativeFunctionIdentity {
    /// Construct an identity from a validated BEAM entry label and native role.
    pub const fn new(entry_label: u32, role: NativeFunctionRole) -> Self {
        Self { entry_label, role }
    }

    /// Return the BEAM entry label within the artifact's module generation.
    pub const fn entry_label(self) -> u32 {
        self.entry_label
    }

    /// Return the native definition role.
    pub const fn role(self) -> NativeFunctionRole {
        self.role
    }
}

/// Deterministic, portable linker symbol for one artifact function.
///
/// The complete artifact-key digest supplies the module-generation and
/// compiler/runtime namespace. [`NativeFunctionIdentity`] supplies the stable
/// function value and role inside that artifact. The rendered name uses only a
/// fixed ASCII alphabet and fixed-width hexadecimal fields, so encoding is
/// injective without lossy sanitization of BEAM atom bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ArtifactFunctionSymbol {
    artifact: ArtifactKeyDigest,
    function: NativeFunctionIdentity,
}

impl ArtifactFunctionSymbol {
    /// Construct a symbol identity from an exact artifact and local function.
    pub const fn new(artifact: ArtifactKeyDigest, function: NativeFunctionIdentity) -> Self {
        Self { artifact, function }
    }

    /// Return the exact artifact-key digest that namespaces this symbol.
    pub const fn artifact(self) -> ArtifactKeyDigest {
        self.artifact
    }

    /// Return the function identity within the artifact.
    pub const fn function(self) -> NativeFunctionIdentity {
        self.function
    }

    /// Render the canonical portable linker name.
    pub fn linker_name(self) -> String {
        let mut name = String::with_capacity(94);
        name.push_str("dream_aot_f");
        push_hex_byte(&mut name, ARTIFACT_SYMBOL_ENCODING_VERSION);
        name.push_str("_a");
        for &byte in self.artifact.as_bytes() {
            push_hex_byte(&mut name, byte);
        }
        name.push_str("_e");
        for &byte in &self.function.entry_label().to_be_bytes() {
            push_hex_byte(&mut name, byte);
        }
        name.push_str("_r");
        push_hex_byte(&mut name, self.function.role().code());
        name
    }
}

pub(crate) fn push_hex_byte(out: &mut String, byte: u8) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    out.push(char::from(HEX[usize::from(byte >> 4)]));
    out.push(char::from(HEX[usize::from(byte & 0x0f)]));
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    fn symbol(artifact_byte: u8, entry_label: u32, role: NativeFunctionRole) -> String {
        ArtifactFunctionSymbol::new(
            ArtifactKeyDigest::new([artifact_byte; 32]),
            NativeFunctionIdentity::new(entry_label, role),
        )
        .linker_name()
    }

    #[test]
    fn linker_name_is_exact_and_reproducible() {
        let first = symbol(0xab, 0x0102_0304, NativeFunctionRole::FusedEntry);
        let second = symbol(0xab, 0x0102_0304, NativeFunctionRole::FusedEntry);

        assert_eq!(first, second);
        assert_eq!(
            first,
            concat!(
                "dream_aot_f01_a",
                "abababababababababababababababababababababababababababababababab",
                "_e01020304_r05"
            )
        );
        assert!(
            first
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        );
    }

    #[test]
    fn artifact_function_and_every_current_scc_role_are_distinct() {
        let roles = [
            NativeFunctionRole::Entry,
            NativeFunctionRole::TailBody,
            NativeFunctionRole::TailEntry,
            NativeFunctionRole::FusedCall,
            NativeFunctionRole::FusedBody,
            NativeFunctionRole::FusedEntry,
            NativeFunctionRole::FusedTail,
        ];
        let names: BTreeSet<_> = roles
            .into_iter()
            .map(|role| symbol(0x11, 7, role))
            .chain([
                symbol(0x11, 8, NativeFunctionRole::Entry),
                symbol(0x12, 7, NativeFunctionRole::Entry),
            ])
            .collect();

        assert_eq!(names.len(), roles.len() + 2);
    }

    #[test]
    fn unusual_export_bytes_never_enter_or_collapse_the_symbol_encoding() {
        // These names would collide under common lossy punctuation replacement
        // schemes. Artifact symbols deliberately use exact artifact identity,
        // entry label, and role instead of export or atom text.
        let unusual_exports: [&[u8]; 4] = [b"quote'fun", b"quote/fun", b"quote?fun", b"\0fun"];
        let names: BTreeSet<_> = unusual_exports
            .iter()
            .enumerate()
            .map(|(index, _)| {
                symbol(
                    0x33,
                    u32::try_from(index + 1).expect("small test index"),
                    NativeFunctionRole::Entry,
                )
            })
            .collect();

        assert_eq!(names.len(), unusual_exports.len());
        assert!(names.iter().all(|name| !name.contains("quote")));
    }
}
