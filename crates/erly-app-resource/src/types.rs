//! Public types for the `.app` resource view.
//!
//! All structs are `Send + Sync + 'static`. No borrows into the source
//! `Term`; every value is owned.

use erly_etf::Term;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Top-level
// ---------------------------------------------------------------------------

/// A parsed Erlang `.app` or `.app.src` resource file.
///
/// Corresponds to the single `{application, Name, Properties}` 3-tuple
/// every OTP application carries. Typed fields cover every property in the
/// canonical OTP property catalogue; unrecognized properties flow into
/// `other` so the source is faithfully preserved even for vendor-specific
/// keys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct App {
    /// Application name atom (the `Name` in the 3-tuple).
    pub name: Atom,

    /// Free-form description text. Present in well-formed app resources
    /// but not required by the parser; missing entries surface as `None`.
    pub description: Option<String>,

    /// The application `id` property. OTP defines this as a free-form charlist
    /// (per `~/github/erlang/otp/lib/sasl/src/systools_make.erl` lines
    /// 726-730).
    pub id: Option<String>,

    /// Application version. Mix-style `.app.src` files carry literal
    /// strings (often the `"%VSN%"` placeholder pre-substitution).
    /// rebar3 `.app.src` files may carry directive shapes that rebar3
    /// resolves at compile time -- see [`Vsn`].
    pub vsn: Option<Vsn>,

    /// Modules the application owns. Order is preserved from the source.
    /// Duplicate detection is not performed at parse time.
    pub modules: Vec<Atom>,

    /// Globally registered names the application's processes expect to claim.
    /// Used by the release_handler to detect name collisions across applications.
    pub registered: Vec<Atom>,

    /// Other applications this application depends on at start time. Order
    /// is preserved (start order matters for release_handler).
    pub applications: Vec<Atom>,

    /// Applications this application optionally depends on. Started if
    /// available; no error if missing. OTP enforces an atom list per
    /// `~/github/erlang/otp/lib/sasl/src/systools_make.erl` lines 741-745.
    pub optional_applications: Vec<Atom>,

    /// Application environment as a key/value list. Values are arbitrary
    /// terms; the parser carries them through as `erly_etf::Term` rather
    /// than imposing a typed shape.
    pub env: Vec<(Atom, Term)>,

    /// `{Module, StartArgs}` callback for an active application. `None` for
    /// library applications (which omit the `mod` property entirely) and for
    /// the degenerate `{mod, []}` library-shape declaration.
    pub mod_callback: Option<ModCallback>,

    /// Start phases as a list of `{Phase, PhaseArgs}` pairs, or `None` for
    /// applications that omit the property. OTP also allows the literal atom
    /// `undefined` in this slot, which surfaces as `None`.
    pub start_phases: Option<Vec<StartPhase>>,

    /// Applications that share this application's process tree at the
    /// supervision-tree level. Distinct from `applications`, which are
    /// start-time dependencies.
    pub included_applications: Vec<Atom>,

    /// Maximum number of processes the application is allowed to have.
    /// OTP spec: `pos_integer | infinity` (default `infinity`).
    pub max_p: Option<MaxLimit>,

    /// Maximum time, in milliseconds, that the application is allowed to run.
    /// After the specified time the application terminates automatically.
    /// OTP spec: `pos_integer | infinity` (default `infinity`).
    /// Ref: OTP `app(5)` -- `maxT` definition.
    pub max_t: Option<MaxLimit>,

    /// Minimum-version runtime dependency strings (OTP-26+ `runtime_dependencies`
    /// property). Each entry is an `"AppName-X.Y"` string; v0.1 carries them
    /// as raw `String` values without typed parsing.
    pub runtime_dependencies: Vec<String>,

    /// All other properties not pulled into a typed field. Keys are atoms,
    /// values are arbitrary `erly_etf::Term` values. Order is preserved from
    /// the source. Vendor-specific keys flow here.
    pub other: Vec<(Atom, Term)>,
}

// ---------------------------------------------------------------------------
// Sub-types
// ---------------------------------------------------------------------------

/// OTP `pos_integer | infinity` shape used by `maxP` and `maxT`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaxLimit {
    /// A positive integer limit.
    Limit(u64),
    /// The atom `infinity`.
    Infinity,
}

/// The `{Module, StartArgs}` callback declared in the `mod` property.
///
/// Present for active OTP applications; absent (`None` on [`App`]) for
/// library applications.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModCallback {
    /// The callback module (typically `<app>_app` or the application name).
    pub module: Atom,
    /// Start arguments passed to `Module:start/2`. OTP defines this as
    /// `term()` (any Erlang term).
    pub args: Term,
}

/// Application `vsn` slot.
///
/// Mix-style `.app.src` files use [`Vsn::Literal`] (often the
/// `"%VSN%"` placeholder pre-substitution). rebar3 ecosystem
/// `.app.src` files use directive shapes per
/// `~/github/erlang/rebar3/apps/rebar/src/rebar_utils.erl::vcs_vsn_cmd/3`
/// that rebar3 resolves at build time -- the parser preserves the
/// directive verbatim so a build-tool consumer can interpret it
/// without re-parsing the source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Vsn {
    /// A literal version string (or Mix-style placeholder like
    /// `"%VSN%"` -- the parser does not interpret placeholders).
    ///
    /// Note: rebar3 also accepts a charlist like `"git"` in the
    /// `vsn` slot and resolves it as the VCS directive atom `git`
    /// via `list_to_existing_atom/1` (per
    /// `~/github/erlang/rebar3/apps/rebar/src/rebar_utils.erl::vcs_vsn_cmd/3`
    /// lines 787-797). The parser cannot distinguish "literal
    /// version string that happens to look like a VCS name" from
    /// "VCS directive in charlist form" without the atom table; it
    /// surfaces both as [`Vsn::Literal`]. Tool builders that need
    /// VCS-directive awareness should treat short literals matching
    /// known VCS names as ambiguous.
    Literal(String),
    /// A bare VCS directive atom (`git`, `hg`, `semver`, ...).
    /// rebar3 resolves these by querying the VCS at build time.
    Vcs(Atom),
    /// A `{cmd, ShellCommand}` directive. rebar3 runs the command
    /// at build time and uses its trimmed stdout as the version.
    Cmd(String),
    /// A `{file, FileName}` directive. rebar3 reads the named file
    /// at build time and uses its trimmed contents as the version.
    File(String),
    /// A `{VCS, Args}` 2-tuple where `VCS` is an atom other than
    /// `cmd` / `file`. Carries the args term verbatim since rebar3
    /// resource plugins interpret the second element freely
    /// (e.g. `{git, short}` -> args=`Atom("short")`,
    /// `{git, long}` -> args=`Atom("long")`, custom resources may
    /// pass arbitrary terms).
    VcsTagged {
        /// VCS atom (`git`, `hg`, ...).
        vcs: Atom,
        /// Tail term passed to the resource plugin.
        args: Term,
    },
}

/// A single `{Phase, PhaseArgs}` pair from the `start_phases` property.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartPhase {
    /// The phase atom (e.g. `crypto`, `kernel`).
    pub phase: Atom,
    /// Phase arguments passed to `Module:start_phase/3`. OTP defines this as
    /// `term()` (any Erlang term).
    pub args: Term,
}
