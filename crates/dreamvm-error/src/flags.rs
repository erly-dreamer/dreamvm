//! [`ExceptionFlags`] -- packed `freason` metadata bits.
//!
//! BEAM's `freason` field on the `Process` struct packs exception class,
//! exception flags, and a pre-built-exception index into a single integer.
//! `ExceptionFlags` holds the flag and index portions as a `u16` newtype;
//! the class bits are managed by [`Exception`](crate::Exception) via the
//! [`Class`](crate::Class) field.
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
/// Wraps a `u16` carrying the flag bits (bits [9:2]) and the pre-built
/// exception code index (bits [14:10]) from OTP's `freason` layout.
/// Zero is the "plain unadorned exception" value.
///
/// The two class-tag bits (`freason` bits [1:0]) are NOT stored here;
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

    // -----------------------------------------------------------------------
    // Class bits (lowest two bits of freason) -- managed by Class, not here.
    // Exposed as a mask constant for completeness.
    // -----------------------------------------------------------------------

    /// Mask for the two exception-class bits (bits [1:0]).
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
    /// Used by `erlang:error/2` and `erlang:error/3`. The argument-list
    /// capture logic is deferred to v0.2 (no v0.1 BIF uses it); this
    /// constant is defined for completeness and future test coverage.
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

    /// Shift to reach the pre-built exception code index in bits [14:10].
    ///
    /// OTP: `EXC_OFFSET` (`error.h` line 94).
    pub const REASON_CODE_SHIFT: u16 = 10;

    /// Mask for the 5-bit pre-built exception code index (after shifting).
    ///
    /// OTP: `EXC_BITS = 5` (`error.h` line 95); 23 codes defined (indices
    /// 0-22). Index 0 is `EXC_PRIMARY` (generic).
    pub const REASON_CODE_MASK: u16 = 0b1111_1100_0000_0000;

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

    /// Returns the pre-built exception code index from bits [14:10].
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
    pub const fn with_bits(self, bits: u16) -> Self {
        Self(self.0 | bits)
    }

    /// Returns a copy with the pre-built exception code index set.
    ///
    /// `index` must fit in 5 bits (0..=31). Indices 0-22 are defined by OTP;
    /// the upper range is reserved.
    #[must_use]
    pub const fn with_reason_code(self, index: u8) -> Self {
        let cleared = self.0 & !Self::REASON_CODE_MASK;
        Self(cleared | (((index as u16) << Self::REASON_CODE_SHIFT) & Self::REASON_CODE_MASK))
    }
}
