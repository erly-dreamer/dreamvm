//! [`Class`] -- the three-class BEAM exception taxonomy.

/// The three classes of BEAM exceptions.
///
/// Maps directly to BEAM's `EXTAG_*` constants in
/// `erts/emulator/beam/error.h`:
///
/// | Variant  | `freason` bits [1:0] | OTP macro     |
/// |----------|----------------------|---------------|
/// | `Error`  | `0b00`               | `EXTAG_ERROR` |
/// | `Exit`   | `0b01`               | `EXTAG_EXIT`  |
/// | `Throw`  | `0b10`               | `EXTAG_THROWN`|
///
/// OTP source: `erts/emulator/beam/error.h` lines 46-51.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Class {
    /// `erlang:error/1,2,3` -- programming error; stack trace captured by
    /// default; written to the logger on unhandled process termination.
    Error,
    /// `erlang:exit/1` -- explicit process termination; not necessarily a
    /// bug; no stack trace by default.
    Exit,
    /// `erlang:throw/1` -- non-local control flow; if uncaught becomes a
    /// `nocatch` error at the process boundary.
    Throw,
}

impl Class {
    /// Returns the atom name as a `&'static str`.
    ///
    /// Yields `"error"`, `"exit"`, or `"throw"` -- the atom names OTP uses
    /// in `{Class, Reason, Stacktrace}` tuples returned by `try`/`catch`.
    pub fn as_str(self) -> &'static str {
        match self {
            Class::Error => "error",
            Class::Exit => "exit",
            Class::Throw => "throw",
        }
    }

    /// The `freason` class tag bits (bits [1:0]).
    ///
    /// Used by `dreamvm-interp` when packing the raw `freason` integer
    /// for a running process.
    ///
    /// OTP source: `erts/emulator/beam/error.h` lines 49-51.
    pub fn freason_tag(self) -> u16 {
        match self {
            Class::Error => 0, // EXTAG_ERROR
            Class::Exit => 1,  // EXTAG_EXIT
            Class::Throw => 2, // EXTAG_THROWN
        }
    }
}
