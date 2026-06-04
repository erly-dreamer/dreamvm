//! Typed `ChildSpec` builder for `supervisor:start_child/2`.
//!
//! Emits the canonical OTP map form `#{id => Id, start => {M,F,A}, ...}`
//! introduced in OTP-18. Map-form only for v0.1; the legacy 6-tuple path
//! is deferred with engineering reason (speculative ergonomics; the raw-Term
//! encoder remains available). See *Deferred* in `docs/crates/erly-supervisor.md`.
//!
//! ## Field semantics
//!
//! | Field       | OTP default    | Type          | Reference (supervisor.erl) |
//! |-------------|----------------|---------------|----------------------------|
//! | `id`        | mandatory       | `child_id()`  | line 343                   |
//! | `start`     | mandatory       | `mfargs()`    | line 350                   |
//! | `restart`   | `permanent`     | `restart()`   | line 447                   |
//! | `shutdown`  | `5000` (worker) | `shutdown()`  | lines 2181-2185           |
//! | `type`      | `worker`        | `worker()`    | line 447                   |
//! | `modules`   | `[M]`           | `modules()`   | line 448                   |
//!
//! Absent optional fields are omitted from the encoded map -- OTP applies its
//! defaults in `do_check_childspec/2` (`supervisor.erl` lines 2156-2193).

use erly_etf::Term;
use erly_symbols::{Atom, Mfa};

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/// A typed child specification for `supervisor:start_child/2`.
///
/// Encodes to the OTP map form `#{id => Id, start => {M,F,A}, ...}`.
/// Optional fields are omitted when `None`; OTP fills its defaults in
/// `do_check_childspec/2` (`supervisor.erl` lines 2156-2193).
///
/// Build with [`ChildSpec::new`] then chain the optional setters.
///
/// ```rust
/// use erly_supervisor::{ChildSpec, Restart, Shutdown, ChildSpecType, Modules};
/// use erly_etf::Term;
/// use erly_symbols::{Atom, Mfa};
///
/// let id = Term::Atom(Atom::from_utf8(b"worker1").unwrap());
/// let mfa = Mfa {
///     module: Atom::from_utf8(b"my_module").unwrap(),
///     function: Atom::from_utf8(b"start_link").unwrap(),
///     arity: 0,
/// };
/// let spec = ChildSpec::new(id, mfa)
///     .with_restart(Restart::Permanent)
///     .with_shutdown(Shutdown::Millis(5000))
///     .with_child_type(ChildSpecType::Worker);
/// let term = spec.encode();
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct ChildSpec {
    /// Mandatory child identifier (`child_id() :: term()`).
    ///
    /// OTP allows any term as a child id (`supervisor.erl` line 343).
    pub id: Term,
    /// Mandatory start function (`mfargs() :: {M :: module(), F :: atom(), A :: [term()]}`).
    ///
    /// `erly_symbols::Mfa` carries `(module, function, arity)`. The encoded
    /// args list is always empty (`[]`) because `ChildSpec` models the
    /// *spec-level* MFA (the supervisor stores these args and appends them at
    /// start time), not a live call. For `simple_one_for_one` supervisors the
    /// extra args come from the `start_child` call itself; for regular
    /// supervisors the args in the spec are the complete call arguments.
    ///
    /// If you need a non-empty args list, use the raw-Term path via
    /// [`encode_start_child_call`](crate::encode_start_child_call) directly.
    pub start: Mfa,
    /// Optional restart type (`permanent | transient | temporary`).
    ///
    /// When `None`, OTP applies its default `permanent`
    /// (`supervisor.erl` line 447: `-define(default_child_spec, #{restart => permanent, ...})`).
    pub restart: Option<Restart>,
    /// Optional shutdown strategy.
    ///
    /// When `None`, OTP applies `5000` for workers and `infinity` for
    /// supervisors (`supervisor.erl` lines 2181-2185).
    pub shutdown: Option<Shutdown>,
    /// Optional child process type (`worker | supervisor`).
    ///
    /// When `None`, OTP applies its default `worker`
    /// (`supervisor.erl` line 447: `-define(default_child_spec, #{... type => worker})`).
    pub child_type: Option<ChildSpecType>,
    /// Optional callback modules list (`[atom()] | dynamic`).
    ///
    /// When `None`, OTP derives `[M]` from the start MFA
    /// (`supervisor.erl` lines 2186-2189).
    pub modules: Option<Modules>,
}

impl ChildSpec {
    /// Create a new `ChildSpec` with only the two mandatory fields set.
    ///
    /// All optional fields default to `None`; OTP will apply its own
    /// defaults when the spec is submitted via `start_child/2`.
    pub fn new(id: Term, start: Mfa) -> Self {
        ChildSpec {
            id,
            start,
            restart: None,
            shutdown: None,
            child_type: None,
            modules: None,
        }
    }

    /// Set the restart type.
    pub fn with_restart(mut self, restart: Restart) -> Self {
        self.restart = Some(restart);
        self
    }

    /// Set the shutdown strategy.
    pub fn with_shutdown(mut self, shutdown: Shutdown) -> Self {
        self.shutdown = Some(shutdown);
        self
    }

    /// Set the child process type.
    pub fn with_child_type(mut self, child_type: ChildSpecType) -> Self {
        self.child_type = Some(child_type);
        self
    }

    /// Set the callback modules list.
    pub fn with_modules(mut self, modules: Modules) -> Self {
        self.modules = Some(modules);
        self
    }

    /// Encode this spec as the OTP map form `#{id => Id, start => {M,F,A}, ...}`.
    ///
    /// Only mandatory fields plus any `Some` optional fields are included in
    /// the map. OTP fills in its defaults for absent optional keys in
    /// `do_check_childspec/2` (`supervisor.erl` lines 2156-2193).
    pub fn encode(&self) -> Term {
        let mut pairs: Vec<(Term, Term)> = Vec::with_capacity(6);

        // id => Id
        pairs.push((atom_term("id"), self.id.clone()));

        // start => {M, F, []}
        pairs.push((atom_term("start"), encode_mfa(&self.start)));

        // restart => permanent | transient | temporary
        if let Some(ref r) = self.restart {
            pairs.push((atom_term("restart"), r.encode()));
        }

        // shutdown => brutal_kill | non_neg_integer() | infinity
        if let Some(ref s) = self.shutdown {
            pairs.push((atom_term("shutdown"), s.encode()));
        }

        // type => worker | supervisor
        if let Some(ref t) = self.child_type {
            pairs.push((atom_term("type"), t.encode()));
        }

        // modules => [atom()] | dynamic
        if let Some(ref m) = self.modules {
            pairs.push((atom_term("modules"), m.encode()));
        }

        Term::Map(pairs)
    }
}

// ---------------------------------------------------------------------------
// Restart
// ---------------------------------------------------------------------------

/// OTP restart type for a child spec.
///
/// Reference: `supervisor.erl` `-type restart() :: 'permanent' | 'transient' | 'temporary'`
/// (implicit; described in documentation around line 214).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Restart {
    /// The child is always restarted on exit (`permanent` atom on the wire).
    Permanent,
    /// The child is restarted only on abnormal exit (`transient` atom on the wire).
    Transient,
    /// The child is never restarted (`temporary` atom on the wire).
    Temporary,
}

impl Restart {
    fn encode(self) -> Term {
        match self {
            Restart::Permanent => atom_term("permanent"),
            Restart::Transient => atom_term("transient"),
            Restart::Temporary => atom_term("temporary"),
        }
    }
}

// ---------------------------------------------------------------------------
// Shutdown
// ---------------------------------------------------------------------------

/// OTP shutdown strategy for a child spec.
///
/// Reference: `supervisor.erl` `-type shutdown() :: 'brutal_kill' | timeout()`.
/// `timeout()` covers `non_neg_integer() | 'infinity'`; `infinity` means the
/// supervisor waits indefinitely, `0` means immediate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shutdown {
    /// Kill the child immediately with `exit(Pid, kill)` (`brutal_kill` atom on the wire).
    Brutal,
    /// Wait up to `n` milliseconds for the child to stop, then `exit(Pid, kill)`.
    Millis(u32),
    /// Wait indefinitely for the child to stop (`infinity` atom on the wire).
    Infinity,
}

impl Shutdown {
    fn encode(self) -> Term {
        match self {
            Shutdown::Brutal => atom_term("brutal_kill"),
            Shutdown::Millis(n) => {
                // OTP accepts any non_neg_integer(); Term::Integer is i32 so a
                // u32 above i32::MAX would silently wrap to a negative wire
                // value that OTP's validShutdown/1 rejects. Emit BigInt for
                // the over-i32 range to preserve magnitude.
                if n <= i32::MAX as u32 {
                    Term::Integer(n as i32)
                } else {
                    let mut digits = Vec::new();
                    let mut v = n;
                    while v > 0 {
                        digits.push((v & 0xff) as u8);
                        v >>= 8;
                    }
                    Term::BigInt(erly_etf::BigInt {
                        sign: erly_etf::Sign::Positive,
                        digits,
                    })
                }
            }
            Shutdown::Infinity => atom_term("infinity"),
        }
    }
}

// ---------------------------------------------------------------------------
// ChildSpecType
// ---------------------------------------------------------------------------

/// OTP child process type for a child spec.
///
/// Named `ChildSpecType` to avoid shadowing the reply-decoder's `ChildType`
/// (which carries the same semantic but lives in `types.rs` for the decoder
/// reply shapes). Both map `worker` and `supervisor` atoms; they are the same
/// concept, declared separately because the codec and the spec-builder are
/// distinct surfaces.
///
/// Reference: `supervisor.erl` `-type worker() :: 'worker' | 'supervisor'`
/// (line 355).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChildSpecType {
    /// A plain worker process (`worker` atom on the wire).
    Worker,
    /// A nested supervisor process (`supervisor` atom on the wire).
    Supervisor,
}

impl ChildSpecType {
    fn encode(self) -> Term {
        match self {
            ChildSpecType::Worker => atom_term("worker"),
            ChildSpecType::Supervisor => atom_term("supervisor"),
        }
    }
}

// ---------------------------------------------------------------------------
// Modules
// ---------------------------------------------------------------------------

/// The `modules` field of a child spec.
///
/// Reference: `supervisor.erl` `-type modules() :: 'dynamic' | [module()]`
/// (implicit in the `child_spec()` type definition; `validMods/1` at line
/// 2196-2200 accepts `dynamic` or a list of atoms).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Modules {
    /// An explicit list of callback module atoms (`[module()]` on the wire).
    List(Vec<Atom>),
    /// Open module set -- used when the callback module is not known until
    /// runtime (e.g. `gen_event` handlers). Encodes as the atom `dynamic`.
    Dynamic,
}

impl Modules {
    fn encode(&self) -> Term {
        match self {
            Modules::Dynamic => atom_term("dynamic"),
            Modules::List(atoms) => {
                if atoms.is_empty() {
                    Term::Nil
                } else {
                    Term::List {
                        elements: atoms.iter().map(|a| Term::Atom(a.clone())).collect(),
                        tail: Box::new(Term::Nil),
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Encode the start MFA as `{Module, Function, []}`.
///
/// The args list is always empty (`[]` / `Term::Nil`) because this builder
/// targets the spec-level MFA (the args stored in the child spec and passed
/// at start time). Callers needing a populated args list should use the
/// raw-Term path directly.
fn encode_mfa(mfa: &Mfa) -> Term {
    Term::Tuple(vec![
        Term::Atom(mfa.module.clone()),
        Term::Atom(mfa.function.clone()),
        Term::Nil,
    ])
}

/// Intern a statically-known UTF-8 atom and return it as `Term::Atom`.
fn atom_term(s: &str) -> Term {
    Term::Atom(Atom::from_utf8(s.as_bytes()).expect("statically-known atom fits the OTP cap"))
}
