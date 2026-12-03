//! `app` submodule: OTP application and supervision tree introspection.
//!
//! Wraps:
//! - `application:which_applications/0` (running applications)
//! - `application:loaded_applications/0` (loaded applications)
//! - `supervisor:which_children/1` (one level of a supervision tree)
//! - `supervisor:count_children/1` (child counters for a supervisor)
//! - `application_controller:get_master/1` (application master pid)
//! - `application_master:get_child/1` (top-level supervisor pid)
//!
//! Reference: `lib/kernel/src/application.erl`,
//! `lib/stdlib/src/supervisor.erl`,
//! `lib/kernel/src/application_controller.erl`,
//! `lib/kernel/src/application_master.erl`.
//!
//! The bare submodule API issues one RPC at a time; callers own any
//! recursive traversal and set their own traversal budget.
//!
//! `which_applications` and `loaded_applications` delegate to
//! `erly-app-runtime`'s public encoders and decoders so the wire
//! shape lives in one place. `supervision_tree`, `count_children`,
//! `application_master`, and `application_master_child` stay local:
//! none of these verbs are in `erly-app-runtime`'s scope.

use crate::app_runtime::{
    AppRuntimeError, encode_loaded_applications_call, encode_which_applications_call,
    parse_which_applications_reply,
};
use crate::deps::erly_rpc::{PendingId, Rpc};
use erly_etf::Term;
use erly_symbols::{Atom, Pid};

// ---------------------------------------------------------------------------
// ChildState
// ---------------------------------------------------------------------------

/// The `Child` field from `supervisor:which_children/1`. OTP returns either a
/// pid or one of two sentinel atoms; this enum preserves the distinction.
/// Pids belong to running children, `Restarting` means the child crashed and
/// a restart is in progress, and `Undefined` means no process has started (a
/// `simple_one_for_one` empty slot, or a child configured not to restart).
/// Reference: `lib/stdlib/src/supervisor.erl` (`child()` type,
/// `which_children/1`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChildState {
    /// The child has a running pid.
    Running(Pid),
    /// OTP atom `restarting`: child crashed, restart in progress.
    Restarting,
    /// OTP atom `undefined`: no process started.
    Undefined,
}

use crate::cluster::{
    ReplyParser,
    error::{ClusterError, ReplyParseError},
    parsers::{expect_atom, expect_list, expect_nonneg_integer, expect_tuple},
};

use crate::deps::erly_erldist::DistMessage;

// ---------------------------------------------------------------------------
// ApplicationEntry (re-exported from erly-app-runtime)
// ---------------------------------------------------------------------------

/// One entry from `application:which_applications/0` or
/// `application:loaded_applications/0`.
///
/// Wire shape and field set are owned by `erly-app-runtime`; this is a
/// re-export so the two crates cannot drift.
pub use crate::app_runtime::ApplicationEntry;

// ---------------------------------------------------------------------------
// SupervisorRef
// ---------------------------------------------------------------------------

/// A reference to a supervisor process.
///
/// This is the local convenience subset of OTP's `sup_ref()`: a direct
/// pid or a locally registered name. OTP's full reference type also
/// accepts node-qualified names (`{Name, Node}`) and registry names
/// (`{global, Name}`, `{via, Module, Name}`); the dedicated supervisor
/// codecs accept those as caller-supplied terms.
/// Reference: `lib/stdlib/src/supervisor.erl::sup_ref()` and
/// `which_children/1`.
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
    /// Current child process state: `Running(Pid)` for a live child,
    /// `Restarting` when the child crashed and a restart is in progress, or
    /// `Undefined` when no process is started (a `simple_one_for_one` empty
    /// slot or a child configured not to restart). See [`ChildState`].
    pub state: ChildState,
    /// Whether the child is a worker or a supervisor.
    pub kind: ChildKind,
    /// Either an explicit list of modules or the `dynamic` sentinel.
    pub modules: ChildModules,
}

/// Modules field from `supervisor:which_children/1`.
///
/// OTP defines `modules() :: [module()] | 'dynamic'`
/// (`lib/stdlib/src/supervisor.erl`). The reply projects the child
/// specification's stored `modules` declaration verbatim, defaulting to
/// `[StartModule]` when the key is omitted; `dynamic` is a declaration
/// for children with a runtime-determined module set (for example
/// `gen_event` handlers), independent of the supervisor's restart
/// strategy. Collapsing both onto `Vec<Atom>` would drop the
/// distinction between "explicitly empty" and "declared dynamic," which
/// hot-code-reload safety analysis depends on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChildModules {
    /// Explicit module list (`[module()]`).
    Static(Vec<Atom>),
    /// `dynamic` sentinel (`'dynamic'`).
    Dynamic,
}

/// A one-level view of a supervision tree.
///
/// The bare `supervision_tree` verb returns exactly one level.
/// The [`crate::cluster::Session::supervision_tree`] method also returns one
/// level; recursive walks are owned by callers that can set their own
/// traversal budget.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SupervisionTree {
    /// The supervisor whose children were queried.
    pub supervisor: SupervisorRef,
    /// The direct children of `supervisor`.
    pub children: Vec<ChildSpec>,
}

/// Counters returned by `supervisor:count_children/1`.
///
/// Reference: `lib/stdlib/src/supervisor.erl::count_children/1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChildCounts {
    /// Total child specs known to the supervisor.
    pub specs: u64,
    /// OTP's reported active count. For most supervisors this counts
    /// children whose process is alive; for a `simple_one_for_one`
    /// supervisor OTP reports the tracked dynamic child count minus
    /// pending restarts, without a per-child liveness check
    /// (`lib/stdlib/src/supervisor.erl::count_children/1`).
    pub active: u64,
    /// Children whose type is `supervisor`.
    pub supervisors: u64,
    /// Children whose type is `worker`.
    pub workers: u64,
}

// ---------------------------------------------------------------------------
// Public verb functions
// ---------------------------------------------------------------------------

/// Build a request for `application:which_applications/0`.
///
/// Reply is a list of `{Name, Description, Vsn}` 3-tuples.
/// Reference: `lib/kernel/src/application.erl::which_applications/0`.
///
/// Delegates to `erly-app-runtime` for both the wire envelope and the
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
    let supervisor = Atom::known("supervisor");
    let which_children = Atom::known("which_children");
    let args = Term::List {
        elements: vec![root.to_term()],
        tail: Box::new(Term::Nil),
    };
    let (id, msg) = rpc.call(supervisor, which_children, args);
    let parser = ReplyParser::new(move |t| parse_which_children(t, root));
    Ok((id, msg, parser))
}

fn parse_which_children(
    mut t: Term,
    supervisor: SupervisorRef,
) -> Result<SupervisionTree, ReplyParseError> {
    if let Some(err) = crate::cluster::parsers::badrpc_error(&t, "supervisor:which_children/1") {
        return Err(err);
    }
    expect_list(&t, "which_children reply")?;
    let items = match &mut t {
        Term::Nil => Vec::new(),
        Term::List { elements, .. } => std::mem::take(elements),
        _ => unreachable!("expect_list accepted a non-list term"),
    };
    let mut children = Vec::with_capacity(items.len());
    for mut item in items {
        expect_tuple(&item, 4, "which_children entry")?;
        let mut elems = match &mut item {
            Term::Tuple(elements) => std::mem::take(elements),
            _ => unreachable!("expect_tuple accepted a non-tuple term"),
        };
        let modules_term = elems.pop().expect("validated tuple/4 has modules");
        let kind_term = elems.pop().expect("validated tuple/4 has type");
        let state_term = elems.pop().expect("validated tuple/4 has child");
        let id = elems.pop().expect("validated tuple/4 has id");

        // Child is pid | 'restarting' | 'undefined'.
        let state = match &state_term {
            Term::Pid(p) => ChildState::Running(p.clone()),
            Term::Atom(a) if a.as_str() == "restarting" => ChildState::Restarting,
            Term::Atom(a) if a.as_str() == "undefined" => ChildState::Undefined,
            other => {
                return Err(ReplyParseError::UnexpectedShape {
                    context: "which_children child pid",
                    got: crate::cluster::error::describe_term(other),
                });
            }
        };
        let kind_atom = expect_atom(&kind_term, "which_children type")?;
        let kind = match kind_atom.as_str() {
            "worker" => ChildKind::Worker,
            "supervisor" => ChildKind::Supervisor,
            other => {
                return Err(ReplyParseError::UnexpectedShape {
                    context: "which_children type",
                    got: crate::cluster::error::TermDescription::Atom(other.to_owned()),
                });
            }
        };
        // Modules is a list of atoms or the atom 'dynamic'
        // (supervisor.erl `modules() :: [module()] | 'dynamic'`).
        let modules = match &modules_term {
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
            state,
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
    let application_controller = Atom::known("application_controller");
    let get_master = Atom::known("get_master");
    let args = Term::List {
        elements: vec![Term::Atom(app)],
        tail: Box::new(Term::Nil),
    };
    let (id, msg) = rpc.call(application_controller, get_master, args);
    let parser = ReplyParser::new(parse_master_reply);
    Ok((id, msg, parser))
}

fn parse_master_reply(t: Term) -> Result<Option<Pid>, ReplyParseError> {
    if let Some(err) =
        crate::cluster::parsers::badrpc_error(&t, "application_controller:get_master/1")
    {
        return Err(err);
    }
    match &t {
        Term::Atom(a) if a.as_str() == "undefined" => Ok(None),
        Term::Pid(p) => Ok(Some(p.clone())),
        other => Err(ReplyParseError::UnexpectedShape {
            context: "application_master reply",
            got: crate::cluster::error::describe_term(other),
        }),
    }
}

/// Build a request for `supervisor:count_children/1`.
///
/// Reply is a proplist with `specs`, `active`, `supervisors`, and
/// `workers` counters. Unknown proplist keys are ignored before their
/// value is validated, and a repeated recognized counter keeps its first
/// occurrence (OTP's proplist lookup convention).
/// Reference: `lib/stdlib/src/supervisor.erl::count_children/1`.
pub fn count_children(
    rpc: &mut Rpc,
    root: SupervisorRef,
) -> Result<(PendingId, DistMessage, ReplyParser<ChildCounts>), ClusterError> {
    let supervisor = Atom::known("supervisor");
    let count_children_fn = Atom::known("count_children");
    let args = Term::List {
        elements: vec![root.to_term()],
        tail: Box::new(Term::Nil),
    };
    let (id, msg) = rpc.call(supervisor, count_children_fn, args);
    let parser = ReplyParser::new(parse_count_children);
    Ok((id, msg, parser))
}

fn parse_count_children(t: Term) -> Result<ChildCounts, ReplyParseError> {
    if let Some(err) = crate::cluster::parsers::badrpc_error(&t, "supervisor:count_children/1") {
        return Err(err);
    }
    let mut counts = ChildCounts {
        specs: 0,
        active: 0,
        supervisors: 0,
        workers: 0,
    };
    let mut seen_specs = false;
    let mut seen_active = false;
    let mut seen_supervisors = false;
    let mut seen_workers = false;

    for item in expect_list(&t, "count_children reply")? {
        let elems = expect_tuple(item, 2, "count_children entry")?;
        let key = expect_atom(&elems[0], "count_children key")?;
        // Classify the key before validating the value: the request contract
        // ignores unknown property keys, so a well-formed extension property
        // whose value is outside the integer domain must not abort the
        // decode. Required counters keep the numeric contract below, and the
        // first occurrence of a counter wins (OTP's proplist lookup
        // convention selects the first matching property).
        match key.as_str() {
            "specs" if !seen_specs => {
                counts.specs = expect_nonneg_integer(&elems[1], "count_children specs value")?;
                seen_specs = true;
            }
            "active" if !seen_active => {
                counts.active = expect_nonneg_integer(&elems[1], "count_children active value")?;
                seen_active = true;
            }
            "supervisors" if !seen_supervisors => {
                counts.supervisors =
                    expect_nonneg_integer(&elems[1], "count_children supervisors value")?;
                seen_supervisors = true;
            }
            "workers" if !seen_workers => {
                counts.workers = expect_nonneg_integer(&elems[1], "count_children workers value")?;
                seen_workers = true;
            }
            _ => {}
        }
    }

    if seen_specs && seen_active && seen_supervisors && seen_workers {
        Ok(counts)
    } else {
        // The reply was a well-formed list of counter pairs but omitted a
        // required one; name the first missing counter in check order so
        // the caller sees which key the peer never sent.
        let field = if !seen_specs {
            "specs"
        } else if !seen_active {
            "active"
        } else if !seen_supervisors {
            "supervisors"
        } else {
            "workers"
        };
        Err(ReplyParseError::MissingField {
            context: "count_children reply",
            field,
        })
    }
}

/// Build a request for `application_master:get_child/1`.
///
/// Reply is `{RootSupervisorPid, AppCallbackModule}` or the atom `error`.
/// Returns `Some(pid)` for the root supervisor pid, or `None` when the
/// peer reports the requested child unavailable: the monitored call
/// answers `error` when the application master is down, when it is
/// terminating (outstanding requests are answered with `error`), or
/// when the top supervisor process is not alive.
/// Reference: `lib/kernel/src/application_master.erl::get_child/1`,
/// `call/2`, `get_child_i/3`, `terminate/2`.
pub fn application_master_child(
    rpc: &mut Rpc,
    master: Pid,
) -> Result<(PendingId, DistMessage, ReplyParser<Option<Pid>>), ClusterError> {
    let application_master = Atom::known("application_master");
    let get_child = Atom::known("get_child");
    let args = Term::List {
        elements: vec![Term::Pid(master)],
        tail: Box::new(Term::Nil),
    };
    let (id, msg) = rpc.call(application_master, get_child, args);
    let parser = ReplyParser::new(parse_master_child_reply);
    Ok((id, msg, parser))
}

fn parse_master_child_reply(t: Term) -> Result<Option<Pid>, ReplyParseError> {
    if let Some(err) = crate::cluster::parsers::badrpc_error(&t, "application_master:get_child/1") {
        return Err(err);
    }
    match &t {
        Term::Atom(a) if a.as_str() == "error" => Ok(None),
        Term::Tuple(elements) if elements.len() == 2 => {
            let root = match &elements[0] {
                Term::Pid(pid) => pid.clone(),
                other => {
                    return Err(ReplyParseError::UnexpectedShape {
                        context: "application_master get_child root",
                        got: crate::cluster::error::describe_term(other),
                    });
                }
            };
            let _callback_module =
                expect_atom(&elements[1], "application_master get_child module")?;
            Ok(Some(root))
        }
        other => Err(ReplyParseError::UnexpectedShape {
            context: "application_master get_child reply",
            got: crate::cluster::error::describe_term(other),
        }),
    }
}

// ---------------------------------------------------------------------------
// Error mapping
// ---------------------------------------------------------------------------

/// Map `erly-app-runtime`'s sans-io codec error onto cluster's
/// `ReplyParseError`.
///
/// `AppRuntimeError` carries the codec-side variants: `BadRpc`,
/// `UnexpectedReply`, `DecodeKey` (decoder shape errors), and the
/// mutation-reply error variants `MutationFailed` /
/// `EnsureAllStartedFailed` (a remote `{error, Reason}` from a
/// lifecycle mutation). The live-wrapper-only variants (`Connect`,
/// `Adapter`, `RpcTimeout`, `NodeDown`) live one crate up in
/// `erly-app-runtime-blocking` and never reach this mapping.
///
/// The source codec's `TermDescription` carries list / map / binary
/// counts (matching cluster's shape), so the mapping is information-
/// preserving for those variants. Two variants narrow to bare markers:
/// `BitBinary` drops the byte and trailing-bit counts the canonical
/// descriptor carries, and `Integer` drops the `i64` value.
///
/// `DecodeKey`'s `ErrorKey` discriminator is dropped: the only decoder
/// routed through this bridge reports the whole `which_applications`
/// list (and every row field) under one key family, so the per-route
/// call label already carries the discriminating context.
fn reply_parse_error_from_app_runtime(err: AppRuntimeError) -> ReplyParseError {
    use crate::app_runtime::TermDescription as SrcTd;
    use crate::cluster::error::TermDescription as Cluster;

    fn map_td(td: SrcTd) -> Cluster {
        match td {
            SrcTd::Atom(s) => Cluster::Atom(s),
            SrcTd::Integer(_) => Cluster::Integer,
            SrcTd::Tuple(n) => Cluster::Tuple { arity: n },
            SrcTd::List { length } => Cluster::List { length },
            SrcTd::Pid => Cluster::Pid,
            SrcTd::Port => Cluster::Port,
            SrcTd::Map { entries } => Cluster::Map { entries },
            SrcTd::NativeRecord { fields } => Cluster::NativeRecord { fields },
            SrcTd::Binary { bytes } => Cluster::Binary { bytes },
            SrcTd::BitBinary { .. } => Cluster::BitBinary,
            SrcTd::OtherShape => Cluster::Other,
        }
    }

    match err {
        AppRuntimeError::BadRpc { call, reason } => ReplyParseError::BadRpc {
            context: call,
            reason: crate::cluster::error::describe_term(&reason),
        },
        AppRuntimeError::UnexpectedReply { call, term } => ReplyParseError::UnexpectedShape {
            context: call,
            got: crate::cluster::error::describe_term(&term),
        },
        AppRuntimeError::DecodeKey { call, key: _, got } => ReplyParseError::UnexpectedShape {
            context: call,
            got: map_td(got),
        },
        // A remote `{error, Reason}` from a lifecycle mutation is a
        // documented failure envelope, not a malformed reply. The reason
        // term is summarised to cluster's `TermDescription`; the `app` field
        // of `EnsureAllStartedFailed` has no slot in `ReplyParseError`, so the
        // reason remains the load-bearing diagnostic.
        AppRuntimeError::MutationFailed { call, reason }
        | AppRuntimeError::EnsureAllStartedFailed { call, reason, .. } => {
            ReplyParseError::RemoteError {
                context: call,
                reason: crate::cluster::error::describe_term(&reason),
            }
        }
    }
}

#[cfg(test)]
mod error_mapping_tests {
    use super::*;
    use crate::cluster::error::TermDescription;

    #[test]
    fn mutation_failure_is_a_remote_error() {
        let error = AppRuntimeError::MutationFailed {
            call: "application:start",
            reason: Box::new(Term::Atom(Atom::known("not_loaded"))),
        };

        assert_eq!(
            reply_parse_error_from_app_runtime(error),
            ReplyParseError::RemoteError {
                context: "application:start",
                reason: TermDescription::Atom("not_loaded".to_owned()),
            }
        );
    }

    #[test]
    fn ensure_all_started_failure_is_a_remote_error() {
        let error = AppRuntimeError::EnsureAllStartedFailed {
            call: "application:ensure_all_started",
            app: Atom::known("missing_app"),
            reason: Box::new(Term::Tuple(vec![
                Term::Atom(Atom::known("missing_dependency")),
                Term::Atom(Atom::known("dependency")),
            ])),
        };

        assert_eq!(
            reply_parse_error_from_app_runtime(error),
            ReplyParseError::RemoteError {
                context: "application:ensure_all_started",
                reason: TermDescription::Tuple { arity: 2 },
            }
        );
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------
