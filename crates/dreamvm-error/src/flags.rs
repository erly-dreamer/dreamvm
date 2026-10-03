//! [`ExceptionFlags`] -- packed `freason` metadata bits.
//!
//! BEAM's `freason` field on the `Process` struct packs exception class,
//! exception flags, and a pre-built-exception index into a single integer.
//! `ExceptionFlags` holds the flag and index portions as a `u16` newtype;
//! the class bits are managed by [`Class`](crate::Class) in the resident
//! exception owner.
//!
//! ## `freason` layout
//!
//! ```text
//! bits [1:0]   -- exception class tag  (EXTAG_ERROR=0, EXIT=1, THROWN=2)
//! bits [9:2]   -- exception flags      (8 bits, EXF_* constants)
//! bits [14:10] -- pre-built code index (5 bits, 0..=22; 23 defined codes)
//! bit  [15]    -- reserved / zero
//! ```
//!
//! OTP source: `erts/emulator/beam/error.h` lines 46-100.

/// Packed `freason` flags and pre-built exception code index.
///
/// Wraps a `u16` carrying the flag bits (bits `9:2`) and the pre-built
/// exception code index (bits `14:10`) from OTP's `freason` layout.
/// Zero is the "plain unadorned exception" value.
///
/// The two class-tag bits (`freason` bits `1:0`) are not stored here;
/// they are the domain of [`Class`](crate::Class).
///
/// OTP source: `erts/emulator/beam/error.h` lines 46-100.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct ExceptionFlags(u16);

impl ExceptionFlags {
    /// Constructs flags with all bits zero (the common-case "plain exception").
    pub const fn new() -> Self {
        Self(0)
    }

    /// Construct the exact flag portion of OTP's generic `error:Reason`.
    ///
    /// Destination-scoped owned exceptions use this scalar constructor when
    /// installing a fresh reason under the complete root inventory.
    #[doc(hidden)]
    #[must_use]
    pub const fn generic_error() -> Self {
        Self(Self::FLAG_SAVETRACE | Self::FLAG_LOG)
    }

    /// Construct metadata for an incoming signal that terminates its owner.
    ///
    /// Signal termination skips catches and exception unwind. The caller
    /// retains the exact exit reason separately and uses the exit class.
    /// OTP's `erts_set_self_exiting` selects `EXTAG_EXIT | EXF_PANIC`, kills
    /// catches, and enters `beam_exit` (`erts/emulator/beam/erl_process.c`).
    #[must_use]
    pub const fn signal_exit() -> Self {
        Self(Self::FLAG_PANIC)
    }

    // -----------------------------------------------------------------------
    // Class bits (lowest two bits of freason) -- managed by Class, not here.
    // Exposed as a mask constant for completeness.
    // -----------------------------------------------------------------------

    /// Mask for the two exception-class bits (bits `1:0`).
    ///
    /// OTP: `EXC_CLASSBITS` (`error.h` line 58).
    pub const CLASS_MASK: u16 = 0b11;

    // -----------------------------------------------------------------------
    // Exception flag bits (bits [9:2], EXF_* in OTP error.h)
    // -----------------------------------------------------------------------

    /// Bit 2: ignore catch frames; cannot be caught.
    ///
    /// OTP: `EXF_PANIC` (`error.h` line 71).
    pub const FLAG_PANIC: u16 = 1 << 2;

    /// Bit 3: exception is a non-local throw (raised via `erlang:throw/1`).
    ///
    /// OTP: `EXF_THROWN` (`error.h` line 72).
    pub const FLAG_THROWN: u16 = 1 << 3;

    /// Bit 4: write to the error logger on unhandled process termination.
    ///
    /// OTP: `EXF_LOG` (`error.h` line 73).
    pub const FLAG_LOG: u16 = 1 << 4;

    /// Bit 5: exception originated in native (NIF) code.
    ///
    /// OTP: `EXF_NATIVE` (`error.h` line 74).
    pub const FLAG_NATIVE: u16 = 1 << 5;

    /// Bit 6: save the stack trace in the process's internal form.
    ///
    /// Set on all three primary exceptions (`EXC_ERROR`, `EXC_EXIT`,
    /// `EXC_THROWN`).
    ///
    /// OTP: `EXF_SAVETRACE` (`error.h` line 75).
    pub const FLAG_SAVETRACE: u16 = 1 << 6;

    /// Bit 7: the exception carries an argument list for the topmost frame.
    ///
    /// Used by `erlang:error/2` and `erlang:error/3` when substituting the
    /// supplied arguments into the top stack frame.
    ///
    /// OTP: `EXF_ARGLIST` (`error.h` line 76).
    pub const FLAG_ARGLIST: u16 = 1 << 7;

    /// Bit 8: restore the original BIF/NIF code pointer after unwinding.
    ///
    /// OTP: `EXF_RESTORE_NFUNC` (`error.h` line 77).
    pub const FLAG_RESTORE_NFUNC: u16 = 1 << 8;

    /// Bit 9: exception carries extended info (used with `EXF_ARGLIST`).
    ///
    /// OTP: `EXF_HAS_EXT_INFO` (`error.h` line 78).
    pub const FLAG_HAS_EXT_INFO: u16 = 1 << 9;

    // -----------------------------------------------------------------------
    // Pre-built exception code index (bits [14:10])
    // -----------------------------------------------------------------------

    /// Shift to reach the pre-built exception code index in bits `14:10`.
    ///
    /// OTP: `EXC_OFFSET` (`error.h` line 94).
    pub const REASON_CODE_SHIFT: u16 = 10;

    /// Mask for the 5-bit pre-built exception code index.
    ///
    /// Covers bits `14:10` (5 bits at `EXC_OFFSET = 10`). Bit 15 is reserved
    /// and zero per OTP (`error.h`): `EXC_INDEXBITS = ((1<<(5+10))-1) & ~((1<<10)-1)
    /// = 0x7C00`.
    ///
    /// OTP: `EXC_BITS = 5` (`error.h` line 95); 23 codes are defined (indices
    /// 0-22).
    pub const REASON_CODE_MASK: u16 = 0b0111_1100_0000_0000;

    // -----------------------------------------------------------------------
    // Accessors
    // -----------------------------------------------------------------------

    /// Returns the raw `u16`.
    pub fn bits(self) -> u16 {
        self.0
    }

    /// Returns `true` if the PANIC flag is set.
    pub fn is_panic(self) -> bool {
        self.0 & Self::FLAG_PANIC != 0
    }

    /// Returns `true` if the THROWN flag is set.
    pub fn is_thrown(self) -> bool {
        self.0 & Self::FLAG_THROWN != 0
    }

    /// Returns `true` if the LOG flag is set.
    pub fn is_log(self) -> bool {
        self.0 & Self::FLAG_LOG != 0
    }

    /// Returns `true` if the NATIVE flag is set.
    pub fn is_native(self) -> bool {
        self.0 & Self::FLAG_NATIVE != 0
    }

    /// Returns `true` if the SAVETRACE flag is set.
    pub fn is_savetrace(self) -> bool {
        self.0 & Self::FLAG_SAVETRACE != 0
    }

    /// Returns `true` if the ARGLIST flag is set.
    pub fn is_arglist(self) -> bool {
        self.0 & Self::FLAG_ARGLIST != 0
    }

    /// Returns the pre-built exception code index from bits `14:10`.
    ///
    /// Returns `0` when no pre-built code is set (generic exception).
    pub fn reason_code_index(self) -> u8 {
        ((self.0 & Self::REASON_CODE_MASK) >> Self::REASON_CODE_SHIFT) as u8
    }

    // -----------------------------------------------------------------------
    // Builders
    // -----------------------------------------------------------------------

    /// Returns a copy with the given flag bits set.
    #[must_use]
    pub(crate) const fn with_bits(self, bits: u16) -> Self {
        Self(self.0 | bits)
    }

    /// Returns a copy with the pre-built exception code index set.
    ///
    /// `index` must name one of OTP's 23 entries (`0..=22`).
    #[must_use]
    pub(crate) const fn with_reason_code(self, index: u8) -> Self {
        assert!(index <= 22, "OTP exception reason index must be in 0..=22");
        let cleared = self.0 & !Self::REASON_CODE_MASK;
        Self(cleared | ((index as u16) << Self::REASON_CODE_SHIFT))
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// Verify flag bit positions match OTP `error.h` exactly.
    ///
    /// OTP: `EXF_OFFSET = 2`; each flag is `1 << (N + EXF_OFFSET)`.
    #[test]
    fn flag_bit_positions_match_otp() {
        // EXF_PANIC = 1 << (0 + 2) = 4
        assert_eq!(ExceptionFlags::FLAG_PANIC, 1 << 2);
        // EXF_THROWN = 1 << (1 + 2) = 8
        assert_eq!(ExceptionFlags::FLAG_THROWN, 1 << 3);
        // EXF_LOG = 1 << (2 + 2) = 16
        assert_eq!(ExceptionFlags::FLAG_LOG, 1 << 4);
        // EXF_NATIVE = 1 << (3 + 2) = 32
        assert_eq!(ExceptionFlags::FLAG_NATIVE, 1 << 5);
        // EXF_SAVETRACE = 1 << (4 + 2) = 64
        assert_eq!(ExceptionFlags::FLAG_SAVETRACE, 1 << 6);
        // EXF_ARGLIST = 1 << (5 + 2) = 128
        assert_eq!(ExceptionFlags::FLAG_ARGLIST, 1 << 7);
        // EXF_RESTORE_NFUNC = 1 << (6 + 2) = 256
        assert_eq!(ExceptionFlags::FLAG_RESTORE_NFUNC, 1 << 8);
        // EXF_HAS_EXT_INFO = 1 << (7 + 2) = 512
        assert_eq!(ExceptionFlags::FLAG_HAS_EXT_INFO, 1 << 9);
        // EXC_OFFSET = EXF_OFFSET + EXF_BITS = 2 + 8 = 10
        assert_eq!(ExceptionFlags::REASON_CODE_SHIFT, 10);
    }

    /// Verify REASON_CODE_MASK is exactly OTP's EXC_INDEXBITS = 0x7C00.
    ///
    /// OTP: `EXC_INDEXBITS = ((1<<(5+10))-1) & ~((1<<10)-1)
    ///     = 0x7FFF & ~0x03FF = 0x7C00`.
    /// Bit 15 must NOT be set (reserved per OTP).
    #[test]
    fn reason_code_mask_matches_otp_exc_indexbits() {
        assert_eq!(ExceptionFlags::REASON_CODE_MASK, 0x7C00);
    }

    /// EXC_ERROR bits: SAVETRACE | LOG (class tag excluded from flags field).
    ///
    /// OTP: `EXC_ERROR = EXC_PRIMARY | EXTAG_ERROR | EXF_LOG`
    /// where `EXC_PRIMARY = EXF_SAVETRACE`. EXTAG_ERROR = 0 (the error class tag,
    /// stored in `Class` not here). So the flag portion is `EXF_SAVETRACE | EXF_LOG`.
    #[test]
    fn exc_error_flags_match_otp() {
        let flags = ExceptionFlags::new()
            .with_bits(ExceptionFlags::FLAG_SAVETRACE | ExceptionFlags::FLAG_LOG);
        // 0x40 | 0x10 = 0x50
        assert_eq!(flags.bits(), 0x50);
    }

    /// EXC_EXIT flags: SAVETRACE only (no LOG, no class tag).
    ///
    /// OTP: `EXC_EXIT = EXC_PRIMARY | EXTAG_EXIT` where EXTAG_EXIT = 1 (class tag;
    /// not in flags field). `EXC_PRIMARY = EXF_SAVETRACE`. So flags = SAVETRACE.
    #[test]
    fn exc_exit_flags_match_otp() {
        let flags = ExceptionFlags::new().with_bits(ExceptionFlags::FLAG_SAVETRACE);
        assert_eq!(flags.bits(), 0x40);
    }

    /// EXC_THROWN flags: SAVETRACE | THROWN.
    ///
    /// OTP: `EXC_THROWN = EXC_PRIMARY | EXTAG_THROWN | EXF_THROWN`. The EXTAG_THROWN
    /// is the class tag (stored in `Class`). The flag portion is SAVETRACE | THROWN.
    #[test]
    fn exc_thrown_flags_match_otp() {
        let flags = ExceptionFlags::new()
            .with_bits(ExceptionFlags::FLAG_SAVETRACE | ExceptionFlags::FLAG_THROWN);
        // 0x40 | 0x08 = 0x48
        assert_eq!(flags.bits(), 0x48);
    }

    /// Pre-built exception code indices are packed into bits [14:10] exactly.
    #[test]
    fn reason_code_round_trip() {
        for index in [0u8, 3, 4, 5, 9, 10, 11, 22] {
            let flags = ExceptionFlags::new().with_reason_code(index);
            assert_eq!(
                flags.reason_code_index(),
                index,
                "round-trip failed for index {index}"
            );
            // Bit 15 must always be zero.
            assert_eq!(flags.bits() & (1 << 15), 0, "bit 15 must not be set");
        }
    }

    #[test]
    #[should_panic(expected = "OTP exception reason index must be in 0..=22")]
    fn reason_code_rejects_reserved_indices() {
        let _ = ExceptionFlags::new().with_reason_code(23);
    }
}
