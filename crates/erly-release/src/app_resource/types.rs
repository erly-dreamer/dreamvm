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
/// `other` verbatim. Recognition is normalized, not lossless: a repeated
/// known property keeps its first value and later duplicates are dropped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct App {
    /// Application name atom (the `Name` in the 3-tuple).
    pub name: Atom,

    /// Free-form description text. Present in well-formed app resources
    /// but not required by the parser; missing entries surface as `None`.
    pub description: Option<String>,

    /// The application `id` property. OTP defines this as a free-form
    /// charlist.
    pub id: Option<String>,

    /// Application version. Mix-style `.app.src` files carry literal
    /// strings (often the `"%VSN%"` placeholder pre-substitution).
    /// rebar3 `.app.src` files may carry directive shapes that rebar3
    /// resolves at compile time; see [`Vsn`].
    pub vsn: Option<Vsn>,

    /// Modules the application owns. Order is preserved from the source.
    /// Duplicate detection is not performed at parse time.
    pub modules: Vec<Atom>,

    /// Globally registered names the application's processes expect to claim.
    /// `systools` checks these for collisions across applications when it
    /// builds a release (`duplicate_register` diagnostics in
    /// `systools_make`).
    pub registered: Vec<Atom>,

    /// Other applications this application depends on at start time. Order
    /// is preserved (start order matters for release_handler).
    pub applications: Vec<Atom>,

    /// Applications this application optionally depends on. OTP starts only
    /// the applications listed in `applications`; an entry that is *also*
    /// named in `optional_applications` is skipped instead of failing the
    /// start when it cannot be loaded (missing on disk). Listing an
    /// application here without naming it in `applications` does not start
    /// it (kernel `application.erl`, `enqueue_or_start/5`).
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

    /// Deprecated `maxP` process limit. OTP's application documentation marks
    /// the property "Deprecated - is ignored": it is retained in the
    /// descriptor shape for compatibility, and no limit is derived from the
    /// value. This parser keeps it as descriptor metadata (serialized back
    /// on print). `None` means the descriptor omits it.
    pub max_p: Option<MaxLimit>,

    /// `maxT` run time limit in milliseconds.
    /// `None` means the descriptor omits it and OTP defaults to `infinity`.
    pub max_t: Option<MaxLimit>,

    /// Minimum-version runtime dependency strings (OTP-26+
    /// `runtime_dependencies` property). Each entry is an `"AppName-X.Y"`
    /// string, carried verbatim; typed parsing into `(application, version)`
    /// pairs is not performed by this crate.
    pub runtime_dependencies: Vec<String>,

    /// All other properties not pulled into a typed field. Keys are atoms,
    /// values are arbitrary `erly_etf::Term` values. Order is preserved from
    /// the source. Both serializers omit names owned by typed properties.
    pub other: Vec<(Atom, Term)>,
}

// ---------------------------------------------------------------------------
// Sub-types
// ---------------------------------------------------------------------------

/// A descriptor limit for `maxP` or `maxT`, as a `u64` or `infinity`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaxLimit {
    /// A finite limit. Zero is accepted.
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
/// `.app.src` files use directive shapes that rebar3 resolves at build
/// time (bare VCS atom, `{cmd, ...}`, `{file, ...}`, `{VCS, Args}`);
/// the parser preserves the directive verbatim so a build-tool
/// caller can interpret it without re-parsing the source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Vsn {
    /// A literal version string (or Mix-style placeholder like
    /// `"%VSN%"`; the parser does not interpret placeholders).
    ///
    /// rebar3 also accepts a charlist like `"git"` in the `vsn` slot and
    /// resolves it as the VCS directive atom `git` via
    /// `list_to_existing_atom/1`. The parser cannot distinguish a literal
    /// version string that happens to look like a VCS name from a VCS
    /// directive in charlist form without the atom table, so it surfaces
    /// both as [`Vsn::Literal`]. Tool builders that need VCS-directive
    /// awareness should treat short literals matching known VCS names as
    /// ambiguous.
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

fn charlist_term(value: &str) -> Term {
    if value.is_empty() {
        return Term::Nil;
    }
    let elements: Vec<Term> = value
        .chars()
        .map(|ch| {
            let cp = ch as u32;
            match u8::try_from(cp) {
                Ok(b) => Term::SmallInteger(b),
                Err(_) => Term::Integer(cp as i32),
            }
        })
        .collect();
    Term::List {
        elements,
        tail: Box::new(Term::Nil),
    }
}

fn proper_list(elements: Vec<Term>) -> Term {
    if elements.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements,
            tail: Box::new(Term::Nil),
        }
    }
}

fn max_limit_term(limit: MaxLimit) -> Term {
    match limit {
        MaxLimit::Infinity => Term::Atom(Atom::from_static("infinity")),
        MaxLimit::Limit(v) => {
            if let Ok(b) = u8::try_from(v) {
                Term::SmallInteger(b)
            } else if let Ok(i) = i32::try_from(v) {
                Term::Integer(i)
            } else {
                let le = v.to_le_bytes();
                let len = le.iter().rposition(|&d| d != 0).map_or(1, |i| i + 1);
                Term::BigInt(erly_etf::BigInt {
                    sign: erly_etf::Sign::Positive,
                    digits: le[..len].to_vec(),
                })
            }
        }
    }
}

fn vsn_term(vsn: Option<&Vsn>) -> Term {
    match vsn {
        None => charlist_term(""),
        Some(Vsn::Literal(s)) => charlist_term(s),
        Some(Vsn::Vcs(atom)) => Term::Atom(atom.clone()),
        Some(Vsn::Cmd(cmd)) => Term::Tuple(vec![
            Term::Atom(Atom::from_static("cmd")),
            charlist_term(cmd),
        ]),
        Some(Vsn::File(path)) => Term::Tuple(vec![
            Term::Atom(Atom::from_static("file")),
            charlist_term(path),
        ]),
        Some(Vsn::VcsTagged { vcs, args }) => {
            Term::Tuple(vec![Term::Atom(vcs.clone()), args.clone()])
        }
    }
}

impl App {
    /// Convert this [`App`] into the canonical packed
    /// `{application, Name, Properties}` [`Term`] expected by OTP's
    /// `application_controller:load/1` and `systools_make:pack_app/1`.
    ///
    /// Missing optional scalar defaults (`description`, `vsn`, `id`, `maxT`,
    /// `maxP`) are materialized with their OTP defaults (`""` and `infinity`),
    /// and `start_phases`, `mod`, `runtime_dependencies`, and unrecognized
    /// vendor keys in [`App::other`] are preserved in full.
    #[must_use]
    pub fn to_packed_term(&self) -> Term {
        let kv = |key: &'static str, val: Term| {
            Term::Tuple(vec![Term::Atom(Atom::from_static(key)), val])
        };
        let atom_list =
            |items: &[Atom]| proper_list(items.iter().cloned().map(Term::Atom).collect());

        let mut props = Vec::with_capacity(14 + self.other.len());
        props.push(kv(
            "description",
            charlist_term(self.description.as_deref().unwrap_or("")),
        ));
        props.push(kv("vsn", vsn_term(self.vsn.as_ref())));
        props.push(kv("id", charlist_term(self.id.as_deref().unwrap_or(""))));
        props.push(kv("modules", atom_list(&self.modules)));
        props.push(kv("registered", atom_list(&self.registered)));
        props.push(kv("applications", atom_list(&self.applications)));
        props.push(kv(
            "optional_applications",
            atom_list(&self.optional_applications),
        ));
        props.push(kv(
            "included_applications",
            atom_list(&self.included_applications),
        ));
        props.push(kv(
            "env",
            proper_list(
                self.env
                    .iter()
                    .map(|(k, v)| Term::Tuple(vec![Term::Atom(k.clone()), v.clone()]))
                    .collect(),
            ),
        ));
        props.push(kv(
            "maxT",
            max_limit_term(self.max_t.unwrap_or(MaxLimit::Infinity)),
        ));
        props.push(kv(
            "maxP",
            max_limit_term(self.max_p.unwrap_or(MaxLimit::Infinity)),
        ));
        if let Some(phases) = &self.start_phases {
            let phase_terms = phases
                .iter()
                .map(|sp| Term::Tuple(vec![Term::Atom(sp.phase.clone()), sp.args.clone()]))
                .collect();
            props.push(kv("start_phases", proper_list(phase_terms)));
        }
        if let Some(cb) = &self.mod_callback {
            props.push(kv(
                "mod",
                Term::Tuple(vec![Term::Atom(cb.module.clone()), cb.args.clone()]),
            ));
        }
        if !self.runtime_dependencies.is_empty() {
            let deps = self
                .runtime_dependencies
                .iter()
                .map(|d| charlist_term(d))
                .collect();
            props.push(kv("runtime_dependencies", proper_list(deps)));
        }
        for (k, v) in &self.other {
            if !is_reserved_key(k.as_str()) {
                props.push(Term::Tuple(vec![Term::Atom(k.clone()), v.clone()]));
            }
        }

        Term::Tuple(vec![
            Term::Atom(Atom::from_static("application")),
            Term::Atom(self.name.clone()),
            proper_list(props),
        ])
    }
}

/// Property names owned by the typed application fields.
pub(super) fn is_reserved_key(name: &str) -> bool {
    matches!(
        name,
        "description"
            | "id"
            | "vsn"
            | "modules"
            | "registered"
            | "applications"
            | "optional_applications"
            | "env"
            | "mod"
            | "start_phases"
            | "included_applications"
            | "maxP"
            | "maxT"
            | "runtime_dependencies"
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn to_packed_term_materializes_missing_scalar_defaults() {
        // `{application, foo, []}.` omits description, vsn, id, maxT and
        // maxP; the packed form fills each with its OTP default and the
        // reparse must surface the materialized values.
        let parsed =
            crate::app_resource::from_source_bytes(b"{application, foo, []}.").expect("parse");
        let reparsed = crate::app_resource::from_term(parsed.to_packed_term()).expect("reparse");
        assert_eq!(reparsed.description, Some(String::new()));
        assert_eq!(
            reparsed.vsn,
            Some(crate::app_resource::Vsn::Literal(String::new()))
        );
        assert_eq!(reparsed.id, Some(String::new()));
        assert_eq!(reparsed.max_p, Some(super::MaxLimit::Infinity));
        assert_eq!(reparsed.max_t, Some(super::MaxLimit::Infinity));
    }

    #[test]
    fn to_packed_term_preserves_start_phases_and_roundtrips() {
        let src = br#"{application, sample_app,
 [{description, "Sample"},
  {vsn, "0.2.0"},
  {id, "sample-id"},
  {modules, [sample_a, sample_b]},
  {registered, [sample_sup]},
  {applications, [kernel, stdlib]},
  {optional_applications, [crypto]},
  {included_applications, [sasl]},
  {env, [{port, 4000}]},
  {maxT, 5000},
  {maxP, infinity},
  {start_phases, [{init_db, [primary]}, {warm_cache, ok}]},
  {mod, {sample_app, [prod]}},
  {runtime_dependencies, ["erts-15.0", "kernel-10.0"]},
  {licenses, ["Apache-2.0"]}]}.
"#;
        let parsed = crate::app_resource::from_source_bytes(src).expect("parse sample app");
        let packed = parsed.to_packed_term();
        let reparsed = crate::app_resource::from_term(packed).expect("reparse packed term");
        assert_eq!(reparsed, parsed);
        assert_eq!(reparsed.start_phases.as_ref().map(Vec::len), Some(2));
    }
}
