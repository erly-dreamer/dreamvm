//! `app` submodule -- OTP application and supervision tree introspection.
//!
//! Wraps:
//! - `application:which_applications/0` (running applications)
//! - `application:loaded_applications/0` (loaded applications)
//! - `supervisor:which_children/1` (one level of a supervision tree)
//! - `application_controller:get_master/1` (application master pid)
//!
//! Reference: `lib/kernel/src/application.erl`,
//! `lib/stdlib/src/supervisor.erl`,
//! `lib/kernel/src/application_controller.erl`.
//!
//! The recursive supervision-tree walk lives in [`crate::Session`]; the
//! bare submodule API is one RPC at a time.
//!
//! `which_applications` and `loaded_applications` delegate to
//! `rizer-app-runtime`'s public encoders and decoders so the wire
//! shape lives in one place (per ADR 0017, the sans-io codec is the
//! canonical home). `supervision_tree` and `application_master` stay
//! local: neither verb is in `rizer-app-runtime`'s scope.

use rizer_app_runtime::{
    AppRuntimeError, encode_loaded_applications_call, encode_which_applications_call,
    parse_which_applications_reply,
};
use rizer_etf::Term;
use rizer_rpc::{PendingId, Rpc};
use rizer_symbols::{Atom, Pid};

// ---------------------------------------------------------------------------
// ChildPidState
// ---------------------------------------------------------------------------

/// The `Child` field from `supervisor:which_children/1`. OTP returns either a
/// pid or one of two sentinel atoms; this enum preserves the distinction. Per
/// `~/github/erlang/otp/lib/stdlib/src/supervisor.erl` (`child()` type at
/// line 343 plus `restarting` handling), pids belong to running children,
/// `Restarting` means the child crashed and is being restarted, `Undefined`
/// means no process started yet (a `simple_one_for_one` empty slot, or a
/// child that won't restart).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChildPidState {
    /// The child has a running pid.
    Running(Pid),
    /// OTP atom `restarting`: child crashed, restart in progress.
    Restarting,
    /// OTP atom `undefined`: no process started.
    Undefined,
}

use crate::{
    ReplyParser,
    error::{ClusterError, ReplyParseError},
    parsers::{expect_atom, expect_list, expect_tuple},
};

use rizer_erldist::DistMessage;

// ---------------------------------------------------------------------------
// ApplicationEntry (re-exported from rizer-app-runtime)
// ---------------------------------------------------------------------------

/// One entry from `application:which_applications/0` or
/// `application:loaded_applications/0`.
///
/// Wire shape and field set are owned by `rizer-app-runtime`; this is a
/// re-export so the two crates cannot drift.
pub use rizer_app_runtime::ApplicationEntry;

// ---------------------------------------------------------------------------
// SupervisorRef
// ---------------------------------------------------------------------------

/// A reference to a supervisor process.
///
/// `supervisor:which_children/1` accepts either a pid or a registered name.
/// Reference: `lib/stdlib/src/supervisor.erl::which_children/1` spec.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SupervisorRef {
    /// A direct pid reference.
    Pid(Pid),
    /// A registered name.
    Name(Atom),
}

impl SupervisorRef {
    /// Convert to the ETF term shape OTP expects as an argument.
    pub(crate) fn to_term(&self) -> Term {
        match self {
            Self::Pid(p) => Term::Pid(p.clone()),
            Self::Name(a) => Term::Atom(a.clone()),
        }
    }
}

impl From<Pid> for SupervisorRef {
    fn from(p: Pid) -> Self {
        Self::Pid(p)
    }
}

impl From<Atom> for SupervisorRef {
    fn from(a: Atom) -> Self {
        Self::Name(a)
    }
}

// ---------------------------------------------------------------------------
// ChildKind / ChildSpec / SupervisionTree
// ---------------------------------------------------------------------------

/// Whether a supervisor child is a worker or a supervisor.
///
/// Reference: `lib/stdlib/src/supervisor.erl::which_children/1` reply spec.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChildKind {
    /// A worker process.
    Worker,
    /// A supervisor process (which may have its own children).
    Supervisor,
}

/// One child entry from `supervisor:which_children/1`.
///
/// Wire shape: `{Id, Child, Type, Modules}` where:
/// - `Id`: any term (child spec id).
/// - `Child`: a pid or the atom `restarting` or `undefined`.
/// - `Type`: `worker | supervisor`.
/// - `Modules`: list of atoms or the atom `dynamic` (see [`ChildModules`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChildSpec {
    /// Child specification identifier (any term).
    pub id: Term,
    /// The child process state: `Running(Pid)` for a live child, `Restarting`
    /// when the child crashed and a restart is in progress, or `Undefined`
    /// when no process is started (a `simple_one_for_one` empty slot or a
    /// child configured not to restart). See [`ChildPidState`].
    pub pid: ChildPidState,
    /// Whether the child is a worker or a supervisor.
    pub kind: ChildKind,
    /// Either an explicit list of modules or the `dynamic` sentinel.
    pub modules: ChildModules,
}

/// Modules field from `supervisor:which_children/1`.
///
/// OTP defines `modules() :: [module()] | 'dynamic'`
/// (`lib/stdlib/src/supervisor.erl`). A child belonging to a
/// `simple_one_for_one` supervisor reports `dynamic`; other children
/// report an explicit module list. Collapsing both onto `Vec<Atom>`
/// would drop the distinction between "explicitly empty" and
/// "determined at runtime," which hot-code-reload safety analysis
/// depends on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChildModules {
    /// Explicit module list (`[module()]`).
    Static(Vec<Atom>),
    /// `dynamic` sentinel (`simple_one_for_one`).
    Dynamic,
}

/// A one-level view of a supervision tree.
///
/// The bare `supervision_tree` verb returns exactly one level.
/// The [`crate::Session::supervision_tree`] method walks recursively.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SupervisionTree {
    /// The supervisor whose children were queried.
    pub supervisor: SupervisorRef,
    /// The direct children of `supervisor`.
    pub children: Vec<ChildSpec>,
}

// ---------------------------------------------------------------------------
// Public verb functions
// ---------------------------------------------------------------------------

/// Build a request for `application:which_applications/0`.
///
/// Reply is a list of `{Name, Description, Vsn}` 3-tuples.
/// Reference: `lib/kernel/src/application.erl::which_applications/0`.
///
/// Delegates to `rizer-app-runtime` for both the wire envelope and the
/// reply decoder so the two crates cannot drift on the application
/// BIF shape.
pub fn which_applications(
    rpc: &mut Rpc,
) -> Result<(PendingId, DistMessage, ReplyParser<Vec<ApplicationEntry>>), ClusterError> {
    let env = encode_which_applications_call();
    let label = env.label;
    let (id, msg) = rpc.call(env.module, env.function, env.args);
    let parser = ReplyParser::new(move |t| {
        parse_which_applications_reply(t, label).map_err(reply_parse_error_from_app_runtime)
    });
    Ok((id, msg, parser))
}

/// Build a request for `application:loaded_applications/0`.
///
/// Reply is a list of `{Name, Description, Vsn}` 3-tuples (same wire
/// shape as `which_applications/0`, per the OTP spec at
/// `lib/kernel/src/application.erl:746-749`), so the same decoder
/// applies.
pub fn loaded_applications(
    rpc: &mut Rpc,
) -> Result<(PendingId, DistMessage, ReplyParser<Vec<ApplicationEntry>>), ClusterError> {
    let env = encode_loaded_applications_call();
    let label = env.label;
    let (id, msg) = rpc.call(env.module, env.function, env.args);
    let parser = ReplyParser::new(move |t| {
        parse_which_applications_reply(t, label).map_err(reply_parse_error_from_app_runtime)
    });
    Ok((id, msg, parser))
}

/// Build a request for `supervisor:which_children/1`.
///
/// Reply is a list of `{Id, Child, Type, Modules}` 4-tuples.
/// Reference: `lib/stdlib/src/supervisor.erl::which_children/1`.
pub fn supervision_tree(
    rpc: &mut Rpc,
    root: SupervisorRef,
) -> Result<(PendingId, DistMessage, ReplyParser<SupervisionTree>), ClusterError> {
    let supervisor = known_atom("supervisor");
    let which_children = known_atom("which_children");
    let args = Term::List {
        elements: vec![root.to_term()],
        tail: Box::new(Term::Nil),
    };
    let (id, msg) = rpc.call(supervisor, which_children, args);
    let parser = ReplyParser::new(move |t| parse_which_children(t, root));
    Ok((id, msg, parser))
}

fn parse_which_children(
    t: Term,
    supervisor: SupervisorRef,
) -> Result<SupervisionTree, ReplyParseError> {
    let items = expect_list(&t, "which_children reply")?;
    let mut children = Vec::with_capacity(items.len());
    for item in items {
        let elems = expect_tuple(item, 4, "which_children entry")?;
        let id = elems[0].clone();
        // Child is pid | 'restarting' | 'undefined'.
        let pid = match &elems[1] {
            Term::Pid(p) => ChildPidState::Running(p.clone()),
            Term::Atom(a) if a.as_str() == "restarting" => ChildPidState::Restarting,
            Term::Atom(a) if a.as_str() == "undefined" => ChildPidState::Undefined,
            other => {
                return Err(ReplyParseError::UnexpectedShape {
                    context: "which_children child pid",
                    got: crate::error::describe_term(other),
                });
            }
        };
        let kind_atom = expect_atom(&elems[2], "which_children type")?;
        let kind = match kind_atom.as_str() {
            "worker" => ChildKind::Worker,
            "supervisor" => ChildKind::Supervisor,
            other => {
                return Err(ReplyParseError::UnexpectedShape {
                    context: "which_children type",
                    got: crate::error::TermDescription::Atom(other.to_owned()),
                });
            }
        };
        // Modules is a list of atoms or the atom 'dynamic'
        // (supervisor.erl `modules() :: [module()] | 'dynamic'`).
        let modules = match &elems[3] {
            Term::Atom(a) if a.as_str() == "dynamic" => ChildModules::Dynamic,
            t => {
                let items = expect_list(t, "which_children modules")?;
                let mut mods = Vec::with_capacity(items.len());
                for m in items {
                    mods.push(expect_atom(m, "which_children module")?);
                }
                ChildModules::Static(mods)
            }
        };
        children.push(ChildSpec {
            id,
            pid,
            kind,
            modules,
        });
    }
    Ok(SupervisionTree {
        supervisor,
        children,
    })
}

/// Build a request for `application_controller:get_master/1`.
///
/// Reply is a pid (the application master) or the atom `undefined`.
///
/// Note: `application_controller:get_master/1` is a published function in the
/// `application_controller` module; it is not part of the public `application`
/// API but is widely used in tooling.
/// Reference: `lib/kernel/src/application_controller.erl::get_master/1`.
pub fn application_master(
    rpc: &mut Rpc,
    app: Atom,
) -> Result<(PendingId, DistMessage, ReplyParser<Option<Pid>>), ClusterError> {
    let application_controller = known_atom("application_controller");
    let get_master = known_atom("get_master");
    let args = Term::List {
        elements: vec![Term::Atom(app)],
        tail: Box::new(Term::Nil),
    };
    let (id, msg) = rpc.call(application_controller, get_master, args);
    let parser = ReplyParser::new(parse_master_reply);
    Ok((id, msg, parser))
}

fn parse_master_reply(t: Term) -> Result<Option<Pid>, ReplyParseError> {
    match t {
        Term::Atom(a) if a.as_str() == "undefined" => Ok(None),
        Term::Pid(p) => Ok(Some(p)),
        other => Err(ReplyParseError::UnexpectedShape {
            context: "application_master reply",
            got: crate::error::describe_term(&other),
        }),
    }
}

// ---------------------------------------------------------------------------
// Error mapping
// ---------------------------------------------------------------------------

/// Map `rizer-app-runtime`'s sans-io codec error onto cluster's
/// `ReplyParseError`.
///
/// `AppRuntimeError` carries the two codec-side variants:
/// `UnexpectedReply` and `DecodeKey` (decoder shape errors). The
/// live-wrapper-only variants (`Connect`, `Adapter`, `RpcTimeout`,
/// `NodeDown`) live one crate up in `rizer-app-runtime-blocking` and
/// never reach this mapping.
///
/// The source codec's `TermDescription` carries list / map / binary
/// counts (matching cluster's shape), so the mapping is information-
/// preserving for those variants.
fn reply_parse_error_from_app_runtime(err: AppRuntimeError) -> ReplyParseError {
    use crate::error::TermDescription as Cluster;
    use rizer_app_runtime::TermDescription as SrcTd;

    fn map_td(td: SrcTd) -> Cluster {
        match td {
            SrcTd::Atom(s) => Cluster::Atom(s),
            SrcTd::Integer(_) => Cluster::Integer,
            SrcTd::Tuple(n) => Cluster::Tuple { arity: n },
            SrcTd::List { length } => Cluster::List { length },
            SrcTd::Pid => Cluster::Pid,
            SrcTd::Port => Cluster::Port,
            SrcTd::Map { entries } => Cluster::Map { entries },
            SrcTd::Binary { bytes } => Cluster::Binary { bytes },
            SrcTd::AtomCacheRef { index } => Cluster::AtomCacheRef { index },
            SrcTd::OtherShape => Cluster::Other,
        }
    }

    match err {
        AppRuntimeError::BadRpc { call, reason } => ReplyParseError::UnexpectedShape {
            context: call,
            got: crate::error::describe_term(&reason),
        },
        AppRuntimeError::UnexpectedReply { call, term } => ReplyParseError::UnexpectedShape {
            context: call,
            got: crate::error::describe_term(&term),
        },
        AppRuntimeError::DecodeKey { call, key: _, got } => ReplyParseError::UnexpectedShape {
            context: call,
            got: map_td(got),
        },
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn known_atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("statically-known atom fits the OTP cap")
}
