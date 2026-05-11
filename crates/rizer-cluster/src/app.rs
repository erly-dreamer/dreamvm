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
/// - `Modules`: list of atoms or the atom `dynamic`.
#[derive(Debug, Clone)]
pub struct ChildSpec {
    /// Child specification identifier (any term).
    pub id: Term,
    /// The child pid, `None` if the process is not running.
    pub pid: Option<Pid>,
    /// Whether the child is a worker or a supervisor.
    pub kind: ChildKind,
    /// List of modules (or empty if `dynamic`).
    pub modules: Vec<Atom>,
}

/// A one-level view of a supervision tree.
///
/// The bare `supervision_tree` verb returns exactly one level.
/// The [`crate::Session::supervision_tree`] method walks recursively.
#[derive(Debug, Clone)]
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
        parse_which_applications_reply(t, label)
            .map_err(|e| reply_parse_error_from_app_runtime(e, label))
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
        parse_which_applications_reply(t, label)
            .map_err(|e| reply_parse_error_from_app_runtime(e, label))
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
    let root_copy = root.clone();
    let parser = ReplyParser::new(move |t| parse_which_children(t, root_copy.clone()));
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
            Term::Pid(p) => Some(p.clone()),
            Term::Atom(a) if a.as_str() == "restarting" => None,
            Term::Atom(a) if a.as_str() == "undefined" => None,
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
        // Modules is a list of atoms or the atom 'dynamic'.
        let modules = match &elems[3] {
            Term::Atom(a) if a.as_str() == "dynamic" => Vec::new(),
            t => {
                let items = expect_list(t, "which_children modules")?;
                let mut mods = Vec::with_capacity(items.len());
                for m in items {
                    mods.push(expect_atom(m, "which_children module")?);
                }
                mods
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
/// `AppRuntimeError` carries the three codec-side variants:
/// `UnexpectedReply` and `DecodeKey` (decoder shape errors) plus
/// `RpcEncode` (which the wire-level encoders never produce for
/// well-formed local-caller state, but the type permits). The
/// live-wrapper-only variants (`Connect`, `Adapter`, `RpcTimeout`,
/// `NodeDown`) live one crate up in `rizer-app-runtime-live` and
/// never reach this mapping.
///
/// Lossy mapping note: the source `TermDescription` discards list /
/// map / binary lengths; cluster's variants carry counts that we set
/// to 0. Reading "list(0)" in an error message means "the term was a
/// list of unknown length" here, not "the term was an empty list".
/// Tracked as a follow-up in `docs/crates/rizer-cluster.md::Open
/// questions` (optional-count variants).
fn reply_parse_error_from_app_runtime(
    err: AppRuntimeError,
    fallback_label: &'static str,
) -> ReplyParseError {
    use crate::error::TermDescription as Cluster;
    use rizer_app_runtime::TermDescription as SrcTd;

    fn map_td(td: SrcTd) -> Cluster {
        match td {
            SrcTd::Atom(s) => Cluster::Atom(s),
            SrcTd::Integer(_) => Cluster::Integer,
            SrcTd::Tuple(n) => Cluster::Tuple { arity: n },
            SrcTd::List => Cluster::List { length: 0 },
            SrcTd::Pid => Cluster::Pid,
            SrcTd::Port => Cluster::Port,
            SrcTd::Map => Cluster::Map { entries: 0 },
            SrcTd::Binary => Cluster::Binary { bytes: 0 },
            SrcTd::OtherShape => Cluster::Other,
        }
    }

    match err {
        AppRuntimeError::UnexpectedReply { call, term } => ReplyParseError::UnexpectedShape {
            context: call,
            got: crate::error::describe_term(&term),
        },
        AppRuntimeError::DecodeKey { call, key: _, got } => ReplyParseError::UnexpectedShape {
            context: call,
            got: map_td(got),
        },
        // RpcEncode only fires when `Rpc::call` is given a `creation == 0`
        // local-caller identity. The wire layer never produces that value
        // (ADR 0012), and the encoders this fn maps for do not even
        // touch creation. Reaching this arm would indicate a fabricated
        // caller identity upstream -- a programmer error rather than a
        // wire-level event.
        AppRuntimeError::RpcEncode(e) => unreachable!(
            "{fallback_label}: codec rpc-encode error (creation=0 never produced): {e}"
        ),
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn known_atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("statically-known atom fits the OTP cap")
}
