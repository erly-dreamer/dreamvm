//! Cross-dialect rendering of BEAM identity types.
//!
//! # Overview
//!
//! Every tool that surfaces BEAM identifiers to a user must choose a rendering
//! convention: should a [`Pid`] appear as `<0.42.0>` (Erlang shell) or
//! `#PID<0.42.0>` (Elixir iex)? Should an Elixir module appear as
//! `Elixir.Foo.Bar` (BEAM atom) or `Foo.Bar` (source alias)?
//!
//! [`Dialect`] is the answer. It is a `Copy` enum with three variants, one per
//! supported source language. Formatter methods live on `Dialect`:
//!
//! ```rust
//! use rizer_dialect::Dialect;
//! use rizer_symbols::Atom;
//!
//! let d = Dialect::Elixir;
//! let atom: Atom = "ok".parse().unwrap();
//! println!("{}", d.atom(&atom)); // ":ok"
//! ```
//!
//! Each method returns a public wrapper type (`AtomDisplay<'_>`,
//! `PidDisplay<'_>`, ...) that implements [`std::fmt::Display`]. Wrapper
//! types are public so callers can store a `PidDisplay<'_>` in a struct
//! field or a `Vec` without re-calling the method.
//!
//! # Term depth cap
//!
//! [`Dialect::term`] recurses into [`Term`] children. Deeply nested terms
//! would cause unbounded stack growth without a cap. [`MAX_TERM_DEPTH`]
//! controls the cutoff; sub-trees at depth >= the cap are rendered as `...`.
//!
//! # Rendering matrix
//!
//! See the crate scope doc (`docs/crates/rizer-dialect.md`) for the full
//! cross-dialect rendering matrix. The short version:
//!
//! | Value | Erlang | Elixir | Gleam |
//! |-------|--------|--------|-------|
//! | Erlang atom `foo` | `foo` | `:foo` | `foo` |
//! | Elixir module `Elixir.Foo.Bar` | `Elixir.Foo.Bar` | `Foo.Bar` | `Elixir.Foo.Bar` |
//! | Gleam module `mod@sub` | `mod@sub` | `:mod@sub` | `mod/sub` |
//! | Local pid | `<0.42.0>` | `#PID<0.42.0>` | `<0.42.0>` |
//! | Map | `#{k => v}` | `%{k => v}` | `#{k => v}` |
//!
//! # Oracle status
//!
//! At v0.1 the Erlang and Elixir dialect renderings are verified by
//! hand-curated unit tests against known OTP-shell and iex output. A
//! `cargo xtask gen-dialect-oracle` subcommand following ADR 0008 is
//! deferred to v0.2 or when a real consumer surfaces byte-equality
//! requirements. ADR 0021.

#![forbid(unsafe_code)]

mod atom_fmt;
mod function_fmt;
mod mfa_fmt;
mod module_fmt;
mod node_fmt;
mod term_fmt;

use std::fmt;
use std::str::FromStr;

pub use rizer_etf::Term;
pub use rizer_symbols::{Atom, FunctionRef, Mfa, NodeName, Pid, Port, Ref};

/// Maximum depth to which [`Dialect::term`] recurses into a [`Term`] tree.
///
/// Sub-trees at depth >= `MAX_TERM_DEPTH` are rendered as `...`. The value
/// matches the established constant in `rizer-crashdump-engine`. It is the
/// public contract for this crate; downstream tools may document this value
/// to set user expectations about truncation.
pub const MAX_TERM_DEPTH: usize = 10;

/// The target output language dialect for rendering BEAM identifiers.
///
/// `Dialect` is `Copy` so it can be carried in config structs and plumbed
/// through call chains without ownership overhead. Three variants match the
/// three source languages that compile to BEAM.
///
/// # Adding a fourth dialect
///
/// The enum is closed. Adding a dialect requires an ADR that justifies it,
/// an implementation with test coverage, and a scope-doc update. Dialects
/// are facts about languages, not user-extensible hooks.
///
/// # Serde
///
/// With the optional `serde` feature, `Dialect` derives `Serialize` /
/// `Deserialize`. It round-trips as a lowercase variant name string
/// (`"erlang"`, `"elixir"`, `"gleam"`) consistent with its `Display` and
/// `FromStr` impls.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "lowercase"))]
pub enum Dialect {
    /// Erlang/OTP shell conventions: bare atoms, `<0.id.serial>` pids,
    /// `#{k => v}` maps.
    Erlang,
    /// Elixir iex conventions: colon-prefixed atoms, `#PID<0.id.serial>`
    /// pids, `%{k => v}` maps, `Foo.Bar` module aliases.
    Elixir,
    /// Gleam conventions: Erlang-form fallbacks for primitives; `mod/sub`
    /// Gleam-source module syntax.
    Gleam,
}

impl fmt::Display for Dialect {
    /// Displays the lowercase variant name: `"erlang"`, `"elixir"`, or
    /// `"gleam"`. Round-trips with [`FromStr`].
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Erlang => "erlang",
            Self::Elixir => "elixir",
            Self::Gleam => "gleam",
        })
    }
}

/// Error returned when [`Dialect::from_str`] encounters an unrecognised
/// dialect name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownDialect(pub String);

impl fmt::Display for UnknownDialect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "unknown dialect {:?}; expected erlang, elixir, or gleam",
            self.0
        )
    }
}

impl std::error::Error for UnknownDialect {}

impl FromStr for Dialect {
    type Err = UnknownDialect;

    /// Parses a dialect name, case-insensitively.
    ///
    /// Recognised names: `"erlang"`, `"elixir"`, `"gleam"` (any capitalisation).
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "erlang" => Ok(Self::Erlang),
            "elixir" => Ok(Self::Elixir),
            "gleam" => Ok(Self::Gleam),
            _ => Err(UnknownDialect(s.to_owned())),
        }
    }
}

impl Dialect {
    /// Render an [`Atom`] in this dialect.
    ///
    /// - **Erlang**: bare if safe (`foo`), single-quoted otherwise (`'Foo'`,
    ///   `'hello world'`). Uses the canonical `rizer_symbols::push_atom_name`
    ///   quoting rules.
    /// - **Elixir**: colon-prefixed (`:foo`, `:'Foo'`).
    /// - **Gleam**: same as Erlang (Gleam has no widely-established atom
    ///   display convention distinct from Erlang's).
    pub fn atom<'a>(&self, atom: &'a Atom) -> AtomDisplay<'a> {
        AtomDisplay {
            dialect: *self,
            atom,
        }
    }

    /// Render a [`rizer_symbols::ModuleRef`] in this dialect.
    ///
    /// - **Erlang**: BEAM atom verbatim (`lists`, `Elixir.Foo.Bar`, `mod@sub`).
    /// - **Elixir**: Elixir source alias (strip `Elixir.` prefix -> `Foo.Bar`);
    ///   Erlang modules rendered as atom (`:lists`); Gleam modules as atom
    ///   (`:"mod@sub"`).
    /// - **Gleam**: Gleam module `mod@sub` rendered as `mod/sub`; others
    ///   rendered as Erlang-form BEAM atom.
    pub fn module<'a>(&self, module: &'a rizer_symbols::ModuleRef) -> ModuleDisplay<'a> {
        ModuleDisplay {
            dialect: *self,
            module,
        }
    }

    /// Render a [`FunctionRef`] in this dialect.
    ///
    /// - **Erlang**: `module:function/arity` (colon separator, BEAM-canonical
    ///   form).
    /// - **Elixir**: `Module.function/arity` (dot separator per Elixir
    ///   convention). The `=>` syntax is used for map display; this follows
    ///   the Elixir style of capturing captures qualified calls.
    /// - **Gleam**: `mod/sub.function/arity` for Gleam modules; Erlang-form
    ///   for others.
    pub fn function<'a>(&self, func: &'a FunctionRef) -> FunctionDisplay<'a> {
        FunctionDisplay {
            dialect: *self,
            func,
        }
    }

    /// Render an [`Mfa`] in this dialect.
    ///
    /// [`Mfa`] carries a plain `Atom` for the module field (no source-language
    /// tag). The module atom is classified at format time via
    /// `ModuleRef::from_atom`, and per-dialect rendering follows the same matrix
    /// as [`Dialect::function`]:
    ///
    /// - **Erlang**: `module:function/arity`. Atom quoting via
    ///   `push_atom_name` on both module and function. Output is byte-equal to
    ///   `format!("{}", mfa)` (the `Mfa::Display` impl).
    /// - **Elixir**: dispatch on the classified module variant:
    ///   - Erlang module (`lists`) -> `:lists.function/arity`
    ///   - Elixir module (`Elixir.Foo.Bar`) -> `Foo.Bar.function/arity`
    ///   - Gleam module (`mod@sub`) -> `:mod@sub.function/arity`
    /// - **Gleam**: dispatch on the classified module variant:
    ///   - Gleam module (`mod@sub`) -> `mod/sub.function/arity`
    ///   - Others -> Erlang-form fallback `module:function/arity`
    pub fn mfa<'a>(&self, mfa: &'a Mfa) -> MfaDisplay<'a> {
        MfaDisplay {
            dialect: *self,
            mfa,
        }
    }

    /// Render a [`Pid`] in this dialect.
    ///
    /// `local_node` is matched against the pid's node atom. A pid is
    /// considered local when:
    /// - `local_node` is `Some(n)` and `pid.node().as_str() == n.name()`, or
    /// - `pid.node().as_str() == "nonode@nohost"` (the OTP-standard
    ///   non-distributed node name).
    ///
    /// Local pids use `0` in the node position; remote pids use the node
    /// atom string.
    ///
    /// `local_node` is per-call so tools that format pids from multiple
    /// nodes in the same output can pass the correct local node each time
    /// without storing it on `Dialect`.
    pub fn pid<'a>(&self, pid: &'a Pid, local_node: Option<&'a NodeName>) -> PidDisplay<'a> {
        PidDisplay {
            dialect: *self,
            pid,
            local_node,
        }
    }

    /// Render a [`Port`] in this dialect.
    ///
    /// All three dialects use `#Port<node.id>` at v0.1.
    pub fn port<'a>(&self, port: &'a Port, local_node: Option<&'a NodeName>) -> PortDisplay<'a> {
        PortDisplay {
            dialect: *self,
            port,
            local_node,
        }
    }

    /// Render a [`Ref`] in this dialect.
    ///
    /// All three dialects use `#Ref<node.id0.id1...>` at v0.1.
    pub fn reference<'a>(&self, r: &'a Ref, local_node: Option<&'a NodeName>) -> RefDisplay<'a> {
        RefDisplay {
            dialect: *self,
            r,
            local_node,
        }
    }

    /// Render a [`Term`] in this dialect.
    ///
    /// Recurses into [`Term::List`], [`Term::Tuple`], and [`Term::Map`]
    /// children. Recursion depth is capped at [`MAX_TERM_DEPTH`]; sub-trees
    /// beyond the cap are rendered as `...`.
    pub fn term<'a>(&self, term: &'a Term) -> TermDisplay<'a> {
        TermDisplay {
            dialect: *self,
            term,
        }
    }
}

// ---------------------------------------------------------------------------
// Public wrapper types for each formatter method.
// These are public so consumers can store a `PidDisplay<'a>` in a struct
// field without re-calling the method -- per ADR 0021.
// ---------------------------------------------------------------------------

/// Display wrapper returned by [`Dialect::atom`].
pub struct AtomDisplay<'a> {
    dialect: Dialect,
    atom: &'a Atom,
}

impl fmt::Display for AtomDisplay<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        atom_fmt::fmt_atom(f, self.dialect, self.atom)
    }
}

/// Display wrapper returned by [`Dialect::module`].
pub struct ModuleDisplay<'a> {
    dialect: Dialect,
    module: &'a rizer_symbols::ModuleRef,
}

impl fmt::Display for ModuleDisplay<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        module_fmt::fmt_module(f, self.dialect, self.module)
    }
}

/// Display wrapper returned by [`Dialect::function`].
pub struct FunctionDisplay<'a> {
    dialect: Dialect,
    func: &'a FunctionRef,
}

impl fmt::Display for FunctionDisplay<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        function_fmt::fmt_function(f, self.dialect, self.func)
    }
}

/// Display wrapper returned by [`Dialect::mfa`].
pub struct MfaDisplay<'a> {
    dialect: Dialect,
    mfa: &'a Mfa,
}

impl fmt::Display for MfaDisplay<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        mfa_fmt::fmt_mfa(f, self.dialect, self.mfa)
    }
}

/// Display wrapper returned by [`Dialect::pid`].
pub struct PidDisplay<'a> {
    dialect: Dialect,
    pid: &'a Pid,
    local_node: Option<&'a NodeName>,
}

impl fmt::Display for PidDisplay<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        node_fmt::fmt_pid(f, self.dialect, self.pid, self.local_node)
    }
}

/// Display wrapper returned by [`Dialect::port`].
pub struct PortDisplay<'a> {
    dialect: Dialect,
    port: &'a Port,
    local_node: Option<&'a NodeName>,
}

impl fmt::Display for PortDisplay<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        node_fmt::fmt_port(f, self.dialect, self.port, self.local_node)
    }
}

/// Display wrapper returned by [`Dialect::reference`].
pub struct RefDisplay<'a> {
    dialect: Dialect,
    r: &'a Ref,
    local_node: Option<&'a NodeName>,
}

impl fmt::Display for RefDisplay<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        node_fmt::fmt_ref(f, self.dialect, self.r, self.local_node)
    }
}

/// Display wrapper returned by [`Dialect::term`].
pub struct TermDisplay<'a> {
    dialect: Dialect,
    term: &'a Term,
}

impl fmt::Display for TermDisplay<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        term_fmt::fmt_term(f, self.dialect, self.term, 0)
    }
}
