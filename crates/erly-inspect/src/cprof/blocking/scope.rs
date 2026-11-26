//! `CprofScope`, the argument vocabulary for `cprof:start/*` calls.

use erly_symbols::Atom;

/// Argument vocabulary for `cprof:start/*`.
///
/// Maps Rust variants to the four OTP arities:
///
/// | Variant            | OTP call                           |
/// |--------------------|------------------------------------|
/// | `All`              | `cprof:start/0`                    |
/// | `OnLoad`           | `cprof:start/1` (`{on_load}` arg)  |
/// | `Module(m)`        | `cprof:start/1` (atom arg)         |
/// | `Function(m, f)`   | `cprof:start/2`                    |
/// | `Mfa(m, f, a)`     | `cprof:start/3`                    |
///
/// `All` and `Module` are the most common. `Function` and `Mfa` allow
/// surgical scoping when only specific functions need measurement.
/// `OnLoad` instruments only modules loaded after the call, without
/// touching currently-loaded modules.
///
/// Reference: `lib/tools/src/cprof.erl`, `start/0` line 70; `start/1`
/// line 84; `start/2` line 107; `start/3` line 122.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CprofScope {
    /// Profile all loaded modules (and modules loaded in future).
    ///
    /// Maps to `cprof:start/0`. Instruments all currently-loaded modules
    /// and any modules loaded after this call. Use `OnLoad` to
    /// instrument only future loads.
    All,

    /// Profile only modules loaded after this call (on-load hook).
    ///
    /// Maps to `cprof:start/1` with the singleton-tuple arg `{on_load}`.
    /// Instruments only modules to be loaded in the future, without
    /// adding breakpoints to currently-loaded modules.
    ///
    /// OTP: `cprof.erl:92-93`, `start({FuncSpec}) -> tr(FuncSpec, true)`.
    OnLoad,

    /// Profile all functions in a single module.
    ///
    /// Maps to `cprof:start/1` with the module name atom.
    Module(Atom),

    /// Profile all arities of a single function in a module.
    ///
    /// Maps to `cprof:start/2` with module and function name atoms.
    Function(Atom, Atom),

    /// Profile an exact MFA (module, function, arity).
    ///
    /// Maps to `cprof:start/3` with module atom, function atom, and
    /// arity. The stored arity is a full `u32` so call sites do not
    /// need to cast, but OTP's `arity()` domain is 0..=255 and every
    /// control built from this scope (`start`, `stop`, `restart`,
    /// `pause`) rejects larger values with
    /// [`WireEncodeError::ArityOutOfRange`](crate::cprof::blocking::WireEncodeError)
    /// before sending.
    Mfa(Atom, Atom, u32),
}
