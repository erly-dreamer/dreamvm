//! Extract supervisor child specs from a parsed Core Erlang module.
//!
//! Given an [`crate::core_erlang::Module`], [`extract_child_specs`] finds
//! the supervisor's `init/1` and surfaces each child's `id`, start MFA,
//! restart type, shutdown strategy, child type, callback modules, and
//! `significant` flag as typed values. Both child-spec forms are
//! supported: the modern map form (`#{id => ..., start => {M,F,A}, ...}`)
//! and the legacy 6-tuple `{Id, {M,F,A}, Restart, Shutdown, Type, Modules}`.
//!
//! ## Quick start
//!
//! ```
//! use erly_syntax::childspec::{extract_child_specs, Modules, Resolved};
//! use erly_syntax::core_erlang::{CVar, Cerl, CFun, CLiteral, FunctionName, Module, VarName};
//! use erly_etf::Term;
//! use erly_symbols::Atom;
//!
//! // One child: #{id => worker, start => {my_worker, start_link, []}}.
//! // The outer {ok, {#{}, [Child]}} is the supervisor `init/1` return shape.
//! let child = Term::Map(vec![
//!     (Term::Atom(Atom::known("id")), Term::Atom(Atom::known("worker"))),
//!     (Term::Atom(Atom::known("start")), Term::Tuple(vec![
//!         Term::Atom(Atom::known("my_worker")),
//!         Term::Atom(Atom::known("start_link")),
//!         Term::Nil,
//!     ])),
//! ]);
//! let init_return = Term::Tuple(vec![
//!     Term::Atom(Atom::known("ok")),
//!     Term::Tuple(vec![
//!         Term::Map(Vec::new()), // supervisor flags slot, not parsed here
//!         Term::List { elements: vec![child], tail: Box::new(Term::Nil) },
//!     ]),
//! ]);
//!
//! let module = Module {
//!     anno: Vec::new(),
//!     name: Atom::known("my_sup"),
//!     exports: vec![FunctionName { name: Atom::known("init"), arity: 1 }],
//!     attrs: Vec::new(),
//!     defs: vec![(
//!         FunctionName { name: Atom::known("init"), arity: 1 },
//!         Cerl::Fun(CFun {
//!             anno: Vec::new(),
//!             vars: vec![Cerl::Var(CVar {
//!                 anno: Vec::new(),
//!                 name: VarName::Atom(Atom::known("_Config")),
//!             })],
//!             body: Box::new(Cerl::Literal(CLiteral {
//!                 anno: Vec::new(),
//!                 val: init_return,
//!             })),
//!         }),
//!     )],
//! };
//!
//! let specs = extract_child_specs(&module).expect("supervisor init/1");
//! assert_eq!(specs.children.len(), 1);
//! let child = &specs.children[0];
//! assert!(matches!(child.id, Resolved::Known(_)));
//! assert!(matches!(child.modules, Resolved::Known(Modules::List(_))));
//! ```
//!
//! ## Background
//!
//! An OTP supervisor starts and supervises a tree of child processes.
//! Each child is described by a *child spec* the supervisor's `init/1`
//! callback returns as part of `{ok, {SupFlags, [ChildSpec, ...]}}`.
//! Tools that need to know which modules a supervisor wires up (dead-
//! code analysis, cross-module dependency graphs, hot-code-reload
//! safety checks) want those specs without running the supervisor.
//!
//! If you are coming from Rust and have not worked with OTP: the input
//! here is a parsed Core Erlang module (the de-sugared IR the OTP
//! compiler emits between abstract format and Kernel Erlang). This
//! crate walks the typed tree of `init/1` and reads the literal child
//! specs straight off the IR, the same way a Rust const-evaluator
//! reads literal arguments off an AST. A spec built at run time from
//! some literal and some computed parts (a map or tuple with a variable
//! value) keeps its literal fields as `Known`; a variable bound by a
//! `let` to a literal value resolves to that value, while any field
//! that is genuinely non-literal (a helper-call result, an unresolvable
//! variable) surfaces as [`Resolved::Unknown`] rather than a fabricated
//! value. A map spec whose
//! key set is not fully literal (an updated base map, a computed key) gets
//! no OTP defaults for absent keys: those fields are `Unknown` too.
//!
//! ## Main entry points
//!
//! - [`extract_child_specs`] - the extractor. Returns `None` when the
//!   module has no `init/1` or its return is not the supervisor shape;
//!   returns `Some` with the per-child specs otherwise.
//! - [`SupervisorChildSpecs`] - the top-level result, carrying the
//!   per-child [`ChildSpec`] list and a [`Completeness`] flag.
//! - [`ChildSpec`] - one child's typed spec. Each field is a
//!   [`Resolved<T>`] so you can tell a literal value (`Known`) from a
//!   non-literal one (`Unknown`).
//! - [`StartMfa`], [`RestartType`], [`Shutdown`], [`ChildType`],
//!   [`Modules`] - the typed field values.
//!
//! ## Related crates
//!
//! - `erly_syntax::core_erlang` - decodes OTP compiler output into the
//!   [`crate::core_erlang::Module`] values this crate walks.
//! - `erly-etf` - carries the [`erly_etf::Term`] values used for the
//!   free-form `id` field and for literal child specs at the cerl level.
//! - `erly-symbols` - identity types ([`erly_symbols::Atom`]) used by
//!   the typed fields.
//! - `erly-inspect` - live supervisor clients (`erly_inspect::supervisor`,
//!   with `blocking` and `tokio` submodules) for talking to a running
//!   supervisor over a dist connection (e.g. `which_children/1`). Use
//!   this crate when you want the static spec from the source; use
//!   `erly-inspect` when you want the live child list at runtime.
//!
//! ## Runtime stance and limitations
//!
//! Pure data and a pure walker. No I/O, no async, no logging,
//! no `unsafe`. The extractor is total: any unexpected cerl shape
//! produces [`Resolved::Unknown`] for the field or
//! [`Completeness::Partial`] for the branch, never a panic.
//!
//! Two things this crate deliberately does not do:
//!
//! - **Runtime-built specs.** Child lists assembled by a helper call
//!   (`ChildSpecs = build_specs()`) or pulled from process dictionary
//!   / ETS are not statically visible. The branch is marked
//!   [`Completeness::Partial`] and the spec is omitted; sibling
//!   literal specs from the same list are still returned.
//! - **Supervisor flags.** The `SupFlags` slot of
//!   `{ok, {SupFlags, ChildList}}` is not parsed; only the child list
//!   is extracted.

mod extract;
mod types;

// The input and value vocabulary this crate's surface takes and hands
// back: `extract_child_specs` takes a Core Erlang `Module`,
// `ChildSpec::id` is a `Term`, and `StartMfa`'s module / function are
// `Atom`s.
pub use crate::core_erlang::Module;
pub use erly_etf::Term;
pub use erly_symbols::Atom;

pub use extract::extract_child_specs;
pub use types::{
    ChildSpec, ChildType, Completeness, Modules, Resolved, RestartType, Shutdown, StartMfa,
    SupervisorChildSpecs,
};
