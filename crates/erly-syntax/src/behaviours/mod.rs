//! Discover OTP behaviour declarations in an Erlang module and validate
//! implementation modules against a behaviour's declared callback surface.
//!
//! The crate is generic over any behaviour, not only OTP's standard set
//! (`gen_server`, `gen_statem`, `gen_event`, `supervisor`,
//! `application`). You pass a parsed [`Module`] value (typically lifted
//! from a `.beam` file via `erly-beam` and `erly_syntax::erl_ast`); the
//! callback surface comes from the behaviour module's own `-callback`
//! attributes, so it tracks the OTP version you run against with no
//! hardcoded table. Only declared `-callback` attributes are read: the
//! legacy `behaviour_info/1` route (a behaviour exporting
//! `behaviour_info/1` without `-callback` attributes) is not inferred
//! here; callers that need such a surface must construct the
//! [`CallbackSurface`] themselves.
//!
//! ## Quick start
//!
//! ```
//! use erly_syntax::behaviours::{
//!     discover_behaviours, validate, CallbackDecl, CallbackSurface, FunRef, Module,
//! };
//! use erly_syntax::erl_ast::{Anno, Form};
//! use erly_symbols::Atom;
//!
//! fn atom(s: &str) -> Atom {
//!     s.parse().unwrap()
//! }
//!
//! // An implementation module that claims `my_behaviour` and exports `init/1`.
//! let imp = Module {
//!     name: atom("my_server"),
//!     forms: vec![
//!         Form::Behaviour {
//!             name: atom("my_behaviour"),
//!             attribute_atom: atom("behaviour"),
//!             anno: Anno::new(1),
//!         },
//!         Form::Export {
//!             entries: vec![FunRef { name: atom("init"), arity: 1 }],
//!             anno: Anno::new(1),
//!         },
//!     ],
//! };
//!
//! // The surface `my_behaviour` declares. Normally read from the behaviour
//! // module's own `-callback` attributes via `extract_callback_surface`.
//! let surface = CallbackSurface {
//!     behaviour: atom("my_behaviour"),
//!     callbacks: vec![CallbackDecl {
//!         name: atom("init"),
//!         arity: 1,
//!         clauses: vec![],
//!     }],
//!     optional: vec![],
//! };
//!
//! assert_eq!(discover_behaviours(&imp)[0].name.as_str(), "my_behaviour");
//! assert!(validate(&imp, &surface).is_complete());
//! ```
//!
//! ## Background
//!
//! An OTP *behaviour* splits a module into a generic part (the behaviour,
//! e.g. `gen_server`) and a callback module (your code). The behaviour
//! declares its callbacks with `-callback Name(Args) -> Ret.` attributes;
//! an implementation opts in with `-behaviour(M).` and must export every
//! required callback. The Erlang compiler warns when a required callback
//! is missing; this crate returns the same information as a typed
//! [`Validation`] for linters, hot-code-reload safety checks,
//! documentation generators, and LSP completions.
//! `-optional_callbacks([Name/Arity, ...])` marks callbacks a behaviour
//! treats as optional.
//!
//! ## Main entry points
//!
//! - [`discover_behaviours`] - list the `-behaviour(M).` declarations in
//!   an implementation module, preserving the `behaviour` / `behavior`
//!   spelling actually written.
//! - [`extract_callback_surface`] - read a behaviour module's `-callback`
//!   attributes and optional set into a [`CallbackSurface`].
//! - [`validate`] - classify an implementation module's callbacks against
//!   a [`CallbackSurface`] into missing and present required, plus present
//!   and absent optional.
//! - [`Validation::is_complete`] - `true` when no required callback is
//!   missing.
//!
//! [`Module`], [`FunRef`], and [`FunctionType`] are re-exported from
//! `erly_syntax::erl_ast` so the basic shapes are available without a direct dep
//! on it.
//!
//! ## Related crates
//!
//! - `erly_syntax::erl_ast` - the parsed Erlang abstract form (`Module`, `Form`)
//!   this crate walks.
//! - `erly-beam` - lifts a `.beam` file's debug info chunk into an
//!   `erly_syntax::erl_ast` `Module`; the usual way to produce the input.
//! - `erly-symbols` - the `Atom` type used for behaviour and callback
//!   names.
//!
//! ## Runtime stance and limitations
//!
//! Pure data and pure walkers: no I/O, no async, no logging. Every public
//! type is `Send + Sync + 'static`. The surface is std-only plus
//! `erly-symbols` and `erly_syntax::erl_ast`.
//!
//! The validator checks the compiler's *effective* exports: the union
//! of the `-export` attributes, or every defined function when the
//! module carries `-compile(export_all)` (matching `erl_lint`'s
//! behaviour-callback check, `erl_lint.erl:1523-1537,2100-2106`). It
//! does not verify that an exported callback is actually defined (an
//! exported but undefined function fails at compile time and never
//! reaches a `.beam` file), nor that a callback's body matches its
//! declared type signature (Dialyzer-style type checking is separate
//! work).

mod discovery;
mod surface;
mod validation;

pub mod types;

pub use types::{CallbackDecl, CallbackSurface, DeclaredBehaviour, Validation};

// Re-exports so callers do not need a direct dep on erly_syntax::erl_ast.
pub use crate::erl_ast::{FunRef, FunctionType, Module};

// `CallbackDecl::name` and the declared-behaviour names are `Atom`s.
pub use erly_symbols::Atom;

/// Discover all OTP behaviour declarations in an implementation module.
///
/// Walks `-behaviour(M).` and `-behavior(M).` attributes in declaration order.
/// Returns an empty `Vec` when the module declares no behaviour; that is not
/// an error condition.
pub fn discover_behaviours(module: &Module) -> Vec<DeclaredBehaviour> {
    discovery::discover(module)
}

/// Extract the callback surface declared by a behaviour module.
///
/// Walks `-callback Name(...) -> ...` attributes and the
/// `-optional_callbacks([Name/Arity, ...])` attribute. Multiple
/// `-optional_callbacks` declarations are merged.
///
/// This is a pure projection of the parsed forms: unlike the compiler's
/// `erl_lint` pass, it does not diagnose duplicate `-callback`
/// identities or repeated optional entries. The legacy
/// `behaviour_info/1` callback route is likewise not consulted.
///
/// A malformed `-optional_callbacks` value (not a proper list, or any
/// element that is not a `{Name, Arity}` 2-tuple) is dropped wholesale:
/// no partial result is kept. This matches `erl_lint`'s `is_fa_list/1`
/// check, which rejects the whole list on the first bad element.
///
/// Returns a [`CallbackSurface`] with `callbacks` empty when the module
/// declares no `-callback` attributes; that is not an error condition.
pub fn extract_callback_surface(behaviour_module: &Module) -> CallbackSurface {
    surface::extract(behaviour_module)
}

/// Validate an implementation module against a behaviour's callback surface.
///
/// Checks which required callbacks are present in (or absent from) the
/// impl's effective export set, and which optional callbacks are present
/// or absent. The effective set is the union of the `-export` attributes,
/// or every defined function under `-compile(export_all)` (matching the
/// compiler's behaviour-callback check, `erl_lint.erl:1523-1537`,
/// `2100-2106`). The validator does not check that functions are actually
/// defined: the export surface is the load-time contract, and an exported
/// but undefined function fails at compile time and never reaches a
/// compiled `.beam` file.
///
/// Use [`Validation::is_complete`] for a simple yes/no completeness check.
pub fn validate(impl_module: &Module, surface: &CallbackSurface) -> Validation {
    validation::validate(impl_module, surface)
}
