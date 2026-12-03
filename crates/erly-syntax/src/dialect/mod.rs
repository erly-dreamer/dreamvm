//! Cross-dialect rendering of BEAM identity types: Erlang, Elixir,
//! and Gleam.
//!
//! Every tool that surfaces BEAM identifiers to a reader picks a rendering
//! convention. A [`Pid`] can appear as `<0.42.0>` (Erlang shell) or
//! `#PID<0.42.0>` (Elixir iex); an Elixir module can appear as
//! `Elixir.Foo.Bar` (BEAM atom) or `Foo.Bar` (source alias). [`Dialect`]
//! picks the convention; the formatter methods on `Dialect` return
//! `Display` wrappers you can `format!("{}", ...)` or store for later.
//!
//! ## Quick start
//!
//! ```
//! use erly_syntax::dialect::Dialect;
//! use erly_symbols::Atom;
//!
//! let d = Dialect::Elixir;
//! let ok = Atom::known("ok");
//!
//! assert_eq!(format!("{}", d.atom(&ok)), ":ok");
//! ```
//!
//! ## Background
//!
//! Three languages compile to the BEAM and each has its own surface syntax
//! for the same underlying values. Erlang is the canonical reference:
//! shell formatting rules live in `erts`. Elixir's `iex` re-renders
//! atoms, pids, and maps through its `Inspect` protocol. Gleam inherits
//! Erlang's primitive forms and adds its own module-path syntax
//! (`mod/sub`). This crate picks one rendering per dialect so a tool can
//! show output in the convention its reader already knows.
//!
//! ## Main entry points
//!
//! - [`Dialect`] - the `Copy` enum (`Erlang`, `Elixir`, `Gleam`). Carry
//!   one in config and call its formatter methods.
//! - [`Dialect::atom`], [`Dialect::module`], [`Dialect::function`],
//!   [`Dialect::mfa`], [`Dialect::pid`], [`Dialect::port`],
//!   [`Dialect::reference`], [`Dialect::term`] - produce a `Display`
//!   wrapper for the corresponding identity type.
//! - `AtomDisplay<'_>`, `ModuleDisplay<'_>`, `FunctionDisplay<'_>`,
//!   `MfaDisplay<'_>`, `PidDisplay<'_>`, `PortDisplay<'_>`,
//!   `RefDisplay<'_>`, `TermDisplay<'_>` - the wrapper types themselves.
//!   Public so you can store them in a struct field or `Vec` without
//!   re-calling the formatter.
//! - [`Dialect::term_limited`] - the same rendering with a
//!   caller-supplied nesting bound; sub-trees past it render as `...`.
//!
//! ## Rendering matrix
//!
//! | Value | Erlang | Elixir | Gleam |
//! |-------|--------|--------|-------|
//! | atom `foo` | `foo` | `:foo` | `foo` |
//! | Elixir module `Elixir.Foo.Bar` | `'Elixir.Foo.Bar'` | `Foo.Bar` | `'Elixir.Foo.Bar'` |
//! | Gleam module `mod@sub` | `mod@sub` | `:"mod@sub"` | `mod/sub` |
//! | local pid | `<0.42.0>` | `#PID<0.42.0>` | `<0.42.0>` |
//! | map | `#{k => v}` | `%{k => v}` | `#{k => v}` |
//!
//! ## Related crates
//!
//! - `erly-symbols` - the identity types this crate renders (`Atom`,
//!   `Pid`, `Port`, `Ref`, `NodeName`, `ModuleRef`, `FunctionRef`,
//!   `Mfa`).
//! - `erly-etf` - the `Term` enum rendered by [`Dialect::term`].
//!
//! ## Runtime stance
//!
//! Pure data. No I/O, no async, no logging. Every wrapper is `Send +
//! Sync` where the underlying identity type is.
//!
//! The `serde` feature (off by default) adds `Serialize` and
//! `Deserialize` on [`Dialect`]. It round-trips as a lowercase variant
//! name (`"erlang"`, `"elixir"`, `"gleam"`), matching the `Display`
//! and [`FromStr`] impls.

mod atom_fmt;
mod function_fmt;
mod mfa_fmt;
mod module_fmt;
mod node_fmt;
mod term_fmt;

use std::fmt;
use std::str::FromStr;

pub use erly_etf::Term;
pub use erly_symbols::{Atom, FunctionRef, Mfa, ModuleRef, NodeName, Pid, Port, Ref};

/// The target output language dialect for rendering BEAM identifiers.
///
/// `Dialect` is `Copy` so it can be carried in config structs and plumbed
/// through call chains without ownership overhead. Three variants match
/// the three source languages that compile to BEAM.
///
/// The enum is intentionally closed: the BEAM language set is not
/// user-extensible, so callers can match exhaustively.
///
/// # Serde
///
/// With the optional `serde` feature, `Dialect` derives `Serialize` /
/// `Deserialize`. It round-trips as a lowercase variant name string
/// (`"erlang"`, `"elixir"`, `"gleam"`), matching its `Display` and
/// [`FromStr`] impls.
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
    ///   `'hello world'`). Uses the canonical `erly_symbols::write_atom_name`
    ///   quoting rules.
    /// - **Elixir**: colon-prefixed (`:foo`); names that are not bare-safe
    ///   Elixir identifiers use the quoted `:"name"` form with Elixir's own
    ///   escape rules (`Code.Identifier.escape`), so control characters and
    ///   other names never re-parse as different bytes.
    /// - **Gleam**: same as Erlang (Gleam has no widely-established atom
    ///   display convention distinct from Erlang's).
    pub fn atom<'a>(&self, atom: &'a Atom) -> AtomDisplay<'a> {
        AtomDisplay {
            dialect: *self,
            atom,
        }
    }

    /// Render a [`erly_symbols::ModuleRef`] in this dialect.
    ///
    /// - **Erlang**: BEAM atom verbatim (`lists`, `Elixir.Foo.Bar`, `mod@sub`).
    /// - **Elixir**: Elixir source alias (strip `Elixir.` prefix -> `Foo.Bar`),
    ///   with the reserved `Elixir.Elixir...` prefix kept verbatim; Erlang
    ///   modules rendered as atom (`:lists`); Gleam modules as atom
    ///   (`:"mod@sub"`).
    /// - **Gleam**: Gleam module `mod@sub` rendered as `mod/sub`; others
    ///   rendered as Erlang-form BEAM atom.
    pub fn module<'a>(&self, module: &'a erly_symbols::ModuleRef) -> ModuleDisplay<'a> {
        ModuleDisplay {
            dialect: *self,
            module,
        }
    }

    /// Render a [`FunctionRef`] in this dialect.
    ///
    /// - **Erlang**: `module:function/arity` (colon separator, BEAM-canonical
    ///   form).
    /// - **Elixir**: `Module.function/arity` (dot separator per Elixir's
    ///   qualified-call capture syntax). The name uses Elixir's remote-call
    ///   spelling, so names that are not bare-safe identifiers render
    ///   escaped inside double quotes and never re-parse as different bytes.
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
    /// tag). The borrowed module atom text is classified at format time, and
    /// per-dialect rendering follows the same matrix as [`Dialect::function`]:
    ///
    /// - **Erlang**: `module:function/arity`. Atom quoting via
    ///   canonical quoting on both module and function. Output is byte-equal to
    ///   `format!("{}", mfa)` (the `Mfa::Display` impl).
    /// - **Elixir**: dispatch on the classified module variant:
    ///   - Erlang module (`lists`) -> `:lists.function/arity`
    ///   - Elixir module (`Elixir.Foo.Bar`) -> `Foo.Bar.function/arity`,
    ///     with the reserved `Elixir.Elixir...` prefix kept verbatim
    ///   - Gleam module (`mod@sub`) -> `:mod@sub.function/arity`
    ///
    ///   Names use Elixir's remote-call spelling (see [`Dialect::function`]).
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
    /// - `local_node` is `Some(n)` and `pid.node().as_str() == n.as_str()`
    ///   (full `name@host` comparison), or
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
    /// All three dialects use `#Port<node.id>`.
    pub fn port<'a>(&self, port: &'a Port, local_node: Option<&'a NodeName>) -> PortDisplay<'a> {
        PortDisplay {
            dialect: *self,
            port,
            local_node,
        }
    }

    /// Render a [`Ref`] in this dialect.
    ///
    /// All three dialects use `#Ref<node.id0.id1...>`.
    pub fn reference<'a>(&self, r: &'a Ref, local_node: Option<&'a NodeName>) -> RefDisplay<'a> {
        RefDisplay {
            dialect: *self,
            r,
            local_node,
        }
    }

    /// Render a [`Term`] in this dialect with unbounded nesting: the whole
    /// tree is rendered however deep it goes, matching OTP's `~p`. Large
    /// payload leaves are an independent policy: binaries over 32 bytes
    /// that are not printable UTF-8 render as a `<<...>> (N bytes)`
    /// placeholder, and bitstrings render as `<<N bits>>`. Use
    /// [`Dialect::term_limited`] when the reader is better served by a
    /// truncated view.
    pub fn term<'a>(&self, term: &'a Term) -> TermDisplay<'a> {
        TermDisplay {
            dialect: *self,
            term,
            max_depth: None,
        }
    }

    /// Render a [`Term`] in this dialect, truncated past `max_depth`
    /// nesting levels.
    ///
    /// The term itself is at depth 0, its children at depth 1, and so on;
    /// a sub-term at depth `>= max_depth` renders as `...`. `max_depth`
    /// of 0 therefore renders the whole term as `...`.
    ///
    /// This is the counterpart of OTP's `~P` / `~W`, which likewise take
    /// the depth from the caller rather than fixing one. (`io_lib`'s
    /// element-counting flavour of that depth lives in `erly-io-lib`'s
    /// `write_limited`; the bound here is plain nesting.)
    pub fn term_limited<'a>(&self, term: &'a Term, max_depth: usize) -> TermDisplay<'a> {
        TermDisplay {
            dialect: *self,
            term,
            max_depth: Some(max_depth),
        }
    }
}

// ---------------------------------------------------------------------------
// Public wrapper types for each formatter method.
// These are public so callers can store a `PidDisplay<'a>` in a struct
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
    module: &'a erly_symbols::ModuleRef,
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
    /// `None` renders the term in full; `Some(limit)` truncates sub-terms
    /// at nesting depth `>= limit` to `...`.
    max_depth: Option<usize>,
}

impl fmt::Display for TermDisplay<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        term_fmt::fmt_term(f, self.dialect, self.term, self.max_depth)
    }
}
