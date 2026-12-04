//! Typed `ChildSpec` builder for `supervisor:start_child/2`.
//!
//! Emits the canonical OTP map form `#{id => Id, start => {M,F,A}, ...}`
//! introduced in OTP-18. Map-form only for v0.1; the legacy 6-tuple path
//! is deferred with engineering reason (speculative ergonomics; the raw-Term
//! encoder remains available).
//!
//! ## Field semantics
//!
//! | Field       | OTP default    | Type          | Reference (supervisor.erl) |
//! |-------------|----------------|---------------|----------------------------|
//! | `id`        | mandatory       | `child_id()`  | line 343                   |
//! | `start`     | mandatory       | `mfargs()`    | line 350                   |
//! | `restart`   | `permanent`     | `restart()`   | line 447                   |
//! | `significant` | `false`       | `significant()` | lines 413, 2207-2215    |
//! | `shutdown`  | `5000` (worker) | `shutdown()`  | lines 2181-2185           |
//! | `type`      | `worker`        | `worker()`    | line 447                   |
//! | `modules`   | `[M]`           | `modules()`   | line 448                   |
//!
//! Absent optional fields are omitted from the encoded map -- OTP applies its
//! defaults in `do_check_childspec/2` (`supervisor.erl` lines 2156-2193).

use erly_etf::Term;
use erly_symbols::Atom;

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
/// use erly_inspect::supervisor::{
///     ChildSpec, ChildStart, Restart, Shutdown, ChildSpecType, Modules,
/// };
/// use erly_etf::Term;
/// use erly_symbols::Atom;
///
/// let id = Term::Atom(Atom::from_utf8(b"worker1").unwrap());
/// let start = ChildStart::new(
///     Atom::from_utf8(b"my_module").unwrap(),
///     Atom::from_utf8(b"start_link").unwrap(),
///     vec![Term::Atom(Atom::from_utf8(b"configured").unwrap())],
/// );
/// let spec = ChildSpec::new(id, start)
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
    /// Mandatory start function and its stored call arguments
    /// (`mfargs() :: {M :: module(), F :: atom(), A :: [term()]}`).
    pub start: ChildStart,
    /// Optional restart type (`permanent | transient | temporary`).
    ///
    /// When `None`, OTP applies its default `permanent`
    /// (`supervisor.erl` line 447: `-define(default_child_spec, #{restart => permanent, ...})`).
    pub restart: Option<Restart>,
    /// Optional significance flag for the supervisor's automatic
    /// self-shutdown (`significant() :: boolean()`).
    ///
    /// When `None`, OTP applies its default `false`
    /// (`supervisor.erl` line 413; the `check_childspec` validation at
    /// lines 2207-2215 only accepts a significant child whose restart type
    /// is `transient` or `temporary` and whose supervisor has an
    /// `auto_shutdown` policy that uses significance).
    pub significant: Option<bool>,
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
    pub fn new(id: Term, start: ChildStart) -> Self {
        ChildSpec {
            id,
            start,
            restart: None,
            significant: None,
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

    /// Set the significance flag for automatic supervisor self-shutdown.
    pub fn with_significant(mut self, significant: bool) -> Self {
        self.significant = Some(significant);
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
        let mut pairs: Vec<(Term, Term)> = Vec::with_capacity(7);

        // id => Id
        pairs.push((atom_term("id"), self.id.clone()));

        // start => {M, F, Args}
        pairs.push((atom_term("start"), encode_mfa(&self.start)));

        // restart => permanent | transient | temporary
        if let Some(ref r) = self.restart {
            pairs.push((atom_term("restart"), r.encode()));
        }

        // significant => true | false
        if let Some(sig) = self.significant {
            pairs.push((
                atom_term("significant"),
                atom_term(if sig { "true" } else { "false" }),
            ));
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

/// The start function stored in an OTP child specification.
///
/// Unlike [`erly_symbols::Mfa`], which identifies code by module, function,
/// and arity, a child start entry carries the concrete argument terms OTP will
/// pass to the function. The encoded wire shape is `{Module, Function, Args}`.
#[derive(Debug, Clone, PartialEq)]
pub struct ChildStart {
    /// Module containing the child start function.
    pub module: Atom,
    /// Child start function name.
    pub function: Atom,
    /// Arguments OTP passes to the start function.
    pub args: Vec<Term>,
}

impl ChildStart {
    /// Build a child start entry from its module, function, and arguments.
    pub fn new(module: Atom, function: Atom, args: Vec<Term>) -> Self {
        Self {
            module,
            function,
            args,
        }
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
    Millis(u64),
    /// Wait indefinitely for the child to stop (`infinity` atom on the wire).
    Infinity,
}

impl Shutdown {
    fn encode(self) -> Term {
        match self {
            Shutdown::Brutal => atom_term("brutal_kill"),
            Shutdown::Millis(n) => {
                // OTP accepts any non_neg_integer(); Term::Integer is i32 so a
                // u64 above i32::MAX would silently wrap to a negative wire
                // value that OTP's validShutdown/1 rejects. Emit BigInt for
                // the over-i32 range to preserve magnitude.
                if n <= i32::MAX as u64 {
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

/// Encode the start entry as `{Module, Function, Args}`.
fn encode_mfa(start: &ChildStart) -> Term {
    let args = if start.args.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements: start.args.clone(),
            tail: Box::new(Term::Nil),
        }
    };
    Term::Tuple(vec![
        Term::Atom(start.module.clone()),
        Term::Atom(start.function.clone()),
        args,
    ])
}

/// Intern a statically-known UTF-8 atom and return it as `Term::Atom`.
fn atom_term(s: &str) -> Term {
    Term::Atom(Atom::from_utf8(s.as_bytes()).expect("statically-known atom fits the OTP cap"))
}
