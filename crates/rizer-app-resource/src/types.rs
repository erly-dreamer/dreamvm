//! Public types for the `.app` resource view.
//!
//! All structs are `Send + Sync + 'static`. No borrows into the source
//! `Term`; every value is owned.

use rizer_etf::Term;
use rizer_symbols::Atom;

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

    /// Application environment as a key/value list. Values are arbitrary
    /// terms; the parser carries them through as `rizer_etf::Term` rather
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

    /// Minimum-version runtime dependency strings (OTP-26+ `runtime_dependencies`
    /// property). Each entry is an `"AppName-X.Y"` string; v0.1 carries them
    /// as raw `String` values without typed parsing.
    pub runtime_dependencies: Vec<String>,

    /// Per-call surface declarations (`api_funs` property), if present.
    ///
    /// `api_funs` names the stable external-call surface that cross-application
    /// callers are expected to use. The property is not part of the OTP-29
    /// canonical property catalogue (it does not appear in
    /// `lib/kernel/doc/references/app.md` or OTP kernel/tools source); the
    /// parser recognises it as a non-OTP extension that follows the `[{Name,
    /// Arity}]` shape. See Open question 2 in
    /// `docs/crates/rizer-app-resource.md` for the research status.
    ///
    /// Yields an empty [`ApiSurface`] when the property is absent.
    pub api_funs: ApiSurface,

    /// All other properties not pulled into a typed field. Keys are atoms,
    /// values are arbitrary `rizer_etf::Term` values. Order is preserved from
    /// the source. Vendor-specific keys flow here.
    pub other: Vec<(Atom, Term)>,
}

// ---------------------------------------------------------------------------
// Sub-types
// ---------------------------------------------------------------------------

/// The `{Module, StartArgs}` callback declared in the `mod` property.
///
/// Present for active OTP applications; absent (`None` on [`App`]) for
/// library applications.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModCallback {
    /// The callback module (typically `<app>_app` or the application name).
    pub module: Atom,
    /// Start arguments passed to `Module:start/2`. Arbitrary terms; the
    /// parser does not interpret them.
    pub args: Vec<Term>,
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
    /// Phase arguments passed to `Module:start_phase/3`. Arbitrary terms.
    pub args: Vec<Term>,
}

/// The declared external-call surface from the `api_funs` property.
///
/// Each entry is a `(Name, Arity)` pair naming a function that cross-
/// application callers are expected to call through the declared stable
/// surface.
///
/// Constructed from the wire shape `[{Name, Arity}]` where `Name` is
/// an atom and `Arity` is a non-negative integer in `0..=255`. Yields
/// the empty surface when the property is absent from the `.app` file.
///
/// # Note on OTP provenance
///
/// `api_funs` is not part of the OTP-29 canonical property catalogue
/// (absent from `lib/kernel/doc/references/app.md` and OTP kernel/tools
/// source). The parser models the `[{Name, Arity}]` shape faithfully;
/// the semantic contract of the property is an open question -- see Open
/// question 2 in `docs/crates/rizer-app-resource.md`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ApiSurface(Vec<(Atom, u8)>);

impl ApiSurface {
    /// Construct an `ApiSurface` from a vec of `(name, arity)` pairs.
    pub fn new(pairs: Vec<(Atom, u8)>) -> Self {
        Self(pairs)
    }

    /// Returns `true` if no functions are declared in this surface.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Returns the number of declared functions.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Iterate over the `(name, arity)` pairs.
    pub fn iter(&self) -> impl Iterator<Item = (&Atom, u8)> {
        self.0.iter().map(|(name, arity)| (name, *arity))
    }

    /// Consume `self` and return the underlying vec of `(name, arity)` pairs.
    pub fn into_vec(self) -> Vec<(Atom, u8)> {
        self.0
    }
}
