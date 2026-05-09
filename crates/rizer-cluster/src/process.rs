//! `process` submodule -- per-process introspection verbs.
//!
//! Wraps the canonical OTP introspection BIFs:
//! - `erlang:processes/0` (list all pids)
//! - `erlang:process_info/2` (keyed info for one process)
//! - `erlang:registered/0` (registered names)
//! - `erlang:whereis/1` (name -> pid)
//! - `erlang:is_process_alive/1` (liveness check)
//!
//! Reference: `erts/preloaded/src/erlang.erl` lines ~5573 / ~8684
//! (process_info/2), ~10509 (system_info/1), ~9431 (statistics/1).
//!
//! Every public function returns a `(PendingId, DistMessage, ReplyParser<T>)`
//! triple per the crate-wide sans-io contract.

use rizer_etf::Term;
use rizer_rpc::{PendingId, Rpc};
use rizer_symbols::{Atom, Pid};

use crate::{
    ReplyParser,
    error::{ClusterError, ReplyParseError, TermDescription, describe_term},
    parsers::{
        decode_string, expect_atom, expect_bool, expect_integer, expect_list,
        expect_nonneg_integer, expect_pid, expect_tuple,
    },
};

use rizer_erldist::DistMessage;

// ---------------------------------------------------------------------------
// ProcessInfoKeys
// ---------------------------------------------------------------------------

/// A typed request set for `erlang:process_info/2`.
///
/// Construct with [`ProcessInfoKeys::ALL`] or by specifying individual keys.
/// The set is ordered: OTP returns the result list in the same order as the
/// keys passed in (per `erlang:process_info/2` documentation).
///
/// Reference: `erts/preloaded/src/erlang.erl` -- `process_info/2` spec.
#[derive(Debug, Clone)]
pub struct ProcessInfoKeys(pub Vec<ProcessInfoKey>);

impl ProcessInfoKeys {
    /// The full set of v0.1-supported keys, in a stable order.
    pub const ALL: &'static [ProcessInfoKey] = &[
        ProcessInfoKey::CurrentFunction,
        ProcessInfoKey::CurrentLocation,
        ProcessInfoKey::CurrentStacktrace,
        ProcessInfoKey::Status,
        ProcessInfoKey::Priority,
        ProcessInfoKey::TrapExit,
        ProcessInfoKey::MessageQueueLen,
        ProcessInfoKey::Messages,
        ProcessInfoKey::Dictionary,
        ProcessInfoKey::Links,
        ProcessInfoKey::MonitoredBy,
        ProcessInfoKey::Monitors,
        ProcessInfoKey::RegisteredName,
        ProcessInfoKey::GroupLeader,
        ProcessInfoKey::TotalHeapSize,
        ProcessInfoKey::HeapSize,
        ProcessInfoKey::StackSize,
        ProcessInfoKey::Memory,
        ProcessInfoKey::GarbageCollection,
        ProcessInfoKey::Reductions,
        ProcessInfoKey::LastCalls,
        ProcessInfoKey::Trace,
        ProcessInfoKey::ErrorHandler,
    ];

    /// Build a `ProcessInfoKeys` from the full v0.1-supported set.
    pub fn all() -> Self {
        Self(Self::ALL.to_vec())
    }
}

/// A single key that can be requested from `erlang:process_info/2`.
///
/// The atom representation of each variant matches what OTP expects on
/// the wire exactly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessInfoKey {
    /// `current_function` -- `{M, F, A}`.
    CurrentFunction,
    /// `current_location` -- `{M, F, A, [{file, F}, {line, L}]}`.
    CurrentLocation,
    /// `current_stacktrace` -- list of `{M, F, A, Info}` frames.
    CurrentStacktrace,
    /// `status` -- one of `exiting | garbage_collecting | waiting | running | runnable | suspended`.
    Status,
    /// `priority` -- one of `low | normal | high | max`.
    Priority,
    /// `trap_exit` -- boolean.
    TrapExit,
    /// `message_queue_len` -- non-negative integer.
    MessageQueueLen,
    /// `messages` -- list of arbitrary terms (mailbox snapshot).
    Messages,
    /// `dictionary` -- list of `{Key, Value}` pairs (process dict snapshot).
    Dictionary,
    /// `links` -- list of pids.
    Links,
    /// `monitored_by` -- list of pids that monitor this process.
    MonitoredBy,
    /// `monitors` -- list of `{process, Pid | {Name, Node}}` etc.
    Monitors,
    /// `registered_name` -- atom, or `[]` when not registered.
    RegisteredName,
    /// `group_leader` -- pid.
    GroupLeader,
    /// `total_heap_size` -- non-negative integer (words).
    TotalHeapSize,
    /// `heap_size` -- non-negative integer (words).
    HeapSize,
    /// `stack_size` -- non-negative integer (words).
    StackSize,
    /// `memory` -- non-negative integer (bytes).
    Memory,
    /// `garbage_collection` -- list of `{Atom, Integer}` pairs.
    GarbageCollection,
    /// `reductions` -- non-negative integer.
    Reductions,
    /// `last_calls` -- list of `{M, F, A}` tuples, or `false`.
    LastCalls,
    /// `trace` -- integer bitmask.
    Trace,
    /// `error_handler` -- atom (module name).
    ErrorHandler,
}

impl ProcessInfoKey {
    /// The atom name OTP expects for this key.
    pub fn atom_name(self) -> &'static str {
        match self {
            Self::CurrentFunction => "current_function",
            Self::CurrentLocation => "current_location",
            Self::CurrentStacktrace => "current_stacktrace",
            Self::Status => "status",
            Self::Priority => "priority",
            Self::TrapExit => "trap_exit",
            Self::MessageQueueLen => "message_queue_len",
            Self::Messages => "messages",
            Self::Dictionary => "dictionary",
            Self::Links => "links",
            Self::MonitoredBy => "monitored_by",
            Self::Monitors => "monitors",
            Self::RegisteredName => "registered_name",
            Self::GroupLeader => "group_leader",
            Self::TotalHeapSize => "total_heap_size",
            Self::HeapSize => "heap_size",
            Self::StackSize => "stack_size",
            Self::Memory => "memory",
            Self::GarbageCollection => "garbage_collection",
            Self::Reductions => "reductions",
            Self::LastCalls => "last_calls",
            Self::Trace => "trace",
            Self::ErrorHandler => "error_handler",
        }
    }
}

// ---------------------------------------------------------------------------
// ProcessInfoMfa
// ---------------------------------------------------------------------------

/// A typed `{Module, Function, Arity}` triple with optional source location.
///
/// Used by `current_function`, `current_location`, and stack-trace frames.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessInfoMfa {
    /// The module atom.
    pub module: Atom,
    /// The function atom.
    pub function: Atom,
    /// The arity (0..=255).
    pub arity: u8,
    /// Optional source file, if location info was available.
    pub file: Option<String>,
    /// Optional line number, if location info was available.
    pub line: Option<u64>,
}

// ---------------------------------------------------------------------------
// ProcessStatus / ProcessPriority
// ---------------------------------------------------------------------------

/// The current scheduler status of a process.
///
/// Reference: `erlang:process_info/2` spec for key `status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessStatus {
    /// Process is in the exit phase.
    Exiting,
    /// Process is garbage collecting.
    GarbageCollecting,
    /// Process is waiting for a message or signal.
    Waiting,
    /// Process is currently running on a scheduler.
    Running,
    /// Process is runnable but not yet scheduled.
    Runnable,
    /// Process is suspended.
    Suspended,
}

/// The scheduling priority of a process.
///
/// Reference: `erlang:process_info/2` spec for key `priority`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessPriority {
    /// Low priority.
    Low,
    /// Normal priority (default).
    Normal,
    /// High priority.
    High,
    /// Maximum priority (reserved for the runtime).
    Max,
}

// ---------------------------------------------------------------------------
// MonitorTarget
// ---------------------------------------------------------------------------

/// A monitor target from the `monitors` process-info key.
///
/// Defined locally to avoid importing rizer-erldist types at this layer.
/// The wire shape is `{process, Pid | {Name, Node}}`.
///
/// Reference: `erlang:process_info/2` spec for key `monitors`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MonitorInfo {
    /// The monitored target is a direct pid.
    Pid(Pid),
    /// The monitored target is a registered name on a node.
    Name {
        /// Registered name.
        name: Atom,
        /// Node name atom.
        node: Atom,
    },
}

// ---------------------------------------------------------------------------
// ProcessInfo
// ---------------------------------------------------------------------------

/// Typed output of `erlang:process_info/2`.
///
/// Every field is `Option<T>` because `process_info/2` returns only the
/// keys it could resolve (and the process may have exited mid-call).
/// When `erlang:process_info/2` returns the atom `undefined` (dead process),
/// all fields are `None` and `undefined` is `true`.
///
/// Reference: `erts/preloaded/src/erlang.erl::process_info/2`.
#[derive(Debug, Clone, Default)]
pub struct ProcessInfo {
    /// Whether `process_info` returned the atom `undefined` (dead process).
    pub undefined: bool,
    /// `current_function`: the function currently executing.
    pub current_function: Option<ProcessInfoMfa>,
    /// `current_location`: like `current_function` with file/line info.
    pub current_location: Option<ProcessInfoMfa>,
    /// `current_stacktrace`: list of stack frames.
    pub current_stacktrace: Option<Vec<ProcessInfoMfa>>,
    /// `status`: scheduler status.
    pub status: Option<ProcessStatus>,
    /// `priority`: scheduling priority.
    pub priority: Option<ProcessPriority>,
    /// `trap_exit`: whether the process traps exits.
    pub trap_exit: Option<bool>,
    /// `message_queue_len`: number of messages in the mailbox.
    pub message_queue_len: Option<u64>,
    /// `messages`: mailbox contents (sampled snapshot).
    pub messages: Option<Vec<Term>>,
    /// `dictionary`: process dictionary entries.
    pub dictionary: Option<Vec<(Term, Term)>>,
    /// `links`: pids linked to this process.
    pub links: Option<Vec<Pid>>,
    /// `monitored_by`: pids that monitor this process.
    pub monitored_by: Option<Vec<Pid>>,
    /// `monitors`: targets this process monitors.
    pub monitors: Option<Vec<MonitorInfo>>,
    /// `registered_name`: registered name, `None` if not registered.
    pub registered_name: Option<Atom>,
    /// `group_leader`: group leader pid.
    pub group_leader: Option<Pid>,
    /// `total_heap_size`: total heap size in words.
    pub total_heap_size: Option<u64>,
    /// `heap_size`: heap size in words.
    pub heap_size: Option<u64>,
    /// `stack_size`: stack size in words.
    pub stack_size: Option<u64>,
    /// `memory`: memory consumption in bytes.
    pub memory: Option<u64>,
    /// `garbage_collection`: GC metadata key-value pairs.
    ///
    /// OTP 28+ returns some values (e.g. `max_heap_size`) as maps rather than
    /// plain integers. The value term is preserved verbatim.
    pub garbage_collection: Option<Vec<(Atom, Term)>>,
    /// `reductions`: reduction count since last call.
    pub reductions: Option<u64>,
    /// `last_calls`: recently executed MFAs (when enabled), or `None`.
    pub last_calls: Option<Vec<ProcessInfoMfa>>,
    /// `trace`: trace flag bitmask.
    pub trace: Option<i64>,
    /// `error_handler`: the module registered as the error handler.
    pub error_handler: Option<Atom>,
}

// ---------------------------------------------------------------------------
// RegisteredEntry
// ---------------------------------------------------------------------------

/// A registered name entry from `erlang:registered/0`.
///
/// Reference: `erlang:registered/0` -- returns `[atom()]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisteredEntry {
    /// The registered name.
    pub name: Atom,
}

// ---------------------------------------------------------------------------
// Public verb functions
// ---------------------------------------------------------------------------

/// Build a request for `erlang:processes/0`.
///
/// Reply is a list of pids of all processes on the node.
/// Reference: `erts/preloaded/src/erlang.erl::processes/0`.
pub fn list(
    rpc: &mut Rpc,
) -> Result<(PendingId, DistMessage, ReplyParser<Vec<Pid>>), ClusterError> {
    let erlang = known_atom("erlang");
    let processes = known_atom("processes");
    let (id, msg) = rpc.call(erlang, processes, Term::Nil);
    let parser = ReplyParser::new(parse_pid_list);
    Ok((id, msg, parser))
}

fn parse_pid_list(t: Term) -> Result<Vec<Pid>, ReplyParseError> {
    let items = expect_list(&t, "processes reply")?;
    let mut pids = Vec::with_capacity(items.len());
    for item in items {
        pids.push(expect_pid(item, "processes reply item")?);
    }
    Ok(pids)
}

/// Build a request for `erlang:process_info/2` with a list of keys.
///
/// Reply is a proplist `[{Key, Value}]` in the same order as the requested
/// keys, or the atom `undefined` if the process has exited.
///
/// Reference: `erts/preloaded/src/erlang.erl::process_info/2`.
pub fn info(
    rpc: &mut Rpc,
    pid: Pid,
    keys: ProcessInfoKeys,
) -> Result<(PendingId, DistMessage, ReplyParser<ProcessInfo>), ClusterError> {
    let erlang = known_atom("erlang");
    let process_info = known_atom("process_info");

    // Build the key-list term: [key1, key2, ...]
    let key_terms: Vec<Term> = keys
        .0
        .iter()
        .map(|k| Term::Atom(known_atom(k.atom_name())))
        .collect();

    let key_list = if key_terms.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements: key_terms,
            tail: Box::new(Term::Nil),
        }
    };

    let args = Term::List {
        elements: vec![Term::Pid(pid), key_list],
        tail: Box::new(Term::Nil),
    };

    let (id, msg) = rpc.call(erlang, process_info, args);
    let requested_keys = keys.0.clone();
    let parser = ReplyParser::new(move |t| parse_process_info(t, &requested_keys));
    Ok((id, msg, parser))
}

fn parse_process_info(t: Term, keys: &[ProcessInfoKey]) -> Result<ProcessInfo, ReplyParseError> {
    // When the process has exited, OTP returns the atom `undefined`.
    if let Term::Atom(ref a) = t
        && a.as_str() == "undefined"
    {
        return Ok(ProcessInfo {
            undefined: true,
            ..Default::default()
        });
    }

    // Otherwise it's a proplist [{Key, Value}].
    let items = expect_list(&t, "process_info reply")?;
    let mut info = ProcessInfo::default();

    for (item, key) in items.iter().zip(keys.iter()) {
        // Each item is `{KeyAtom, Value}` or the atom `undefined`
        // (when that particular key was not available).
        match item {
            Term::Atom(a) if a.as_str() == "undefined" => {
                // Key not available; field stays None.
                continue;
            }
            Term::Tuple(elems) if elems.len() == 2 => {
                let value = &elems[1];
                apply_process_info_key(&mut info, *key, value)?;
            }
            other => {
                return Err(ReplyParseError::UnexpectedShape {
                    context: "process_info reply item",
                    got: describe_term(other),
                });
            }
        }
    }

    Ok(info)
}

fn apply_process_info_key(
    info: &mut ProcessInfo,
    key: ProcessInfoKey,
    value: &Term,
) -> Result<(), ReplyParseError> {
    match key {
        ProcessInfoKey::CurrentFunction => {
            info.current_function = Some(parse_mfa_tuple(value, "current_function")?);
        }
        ProcessInfoKey::CurrentLocation => {
            info.current_location = Some(parse_mfa_with_location(value, "current_location")?);
        }
        ProcessInfoKey::CurrentStacktrace => {
            let frames = expect_list(value, "current_stacktrace")?;
            let mut v = Vec::with_capacity(frames.len());
            for f in frames {
                v.push(parse_mfa_with_location(f, "current_stacktrace frame")?);
            }
            info.current_stacktrace = Some(v);
        }
        ProcessInfoKey::Status => {
            let a = expect_atom(value, "status")?;
            info.status = Some(match a.as_str() {
                "exiting" => ProcessStatus::Exiting,
                "garbage_collecting" => ProcessStatus::GarbageCollecting,
                "waiting" => ProcessStatus::Waiting,
                "running" => ProcessStatus::Running,
                "runnable" => ProcessStatus::Runnable,
                "suspended" => ProcessStatus::Suspended,
                other => {
                    return Err(ReplyParseError::UnexpectedShape {
                        context: "status",
                        got: TermDescription::Atom(other.to_owned()),
                    });
                }
            });
        }
        ProcessInfoKey::Priority => {
            let a = expect_atom(value, "priority")?;
            info.priority = Some(match a.as_str() {
                "low" => ProcessPriority::Low,
                "normal" => ProcessPriority::Normal,
                "high" => ProcessPriority::High,
                "max" => ProcessPriority::Max,
                other => {
                    return Err(ReplyParseError::UnexpectedShape {
                        context: "priority",
                        got: TermDescription::Atom(other.to_owned()),
                    });
                }
            });
        }
        ProcessInfoKey::TrapExit => {
            info.trap_exit = Some(expect_bool(value, "trap_exit")?);
        }
        ProcessInfoKey::MessageQueueLen => {
            info.message_queue_len = Some(expect_nonneg_integer(value, "message_queue_len")?);
        }
        ProcessInfoKey::Messages => {
            let items = expect_list(value, "messages")?;
            info.messages = Some(items.iter().map(|t| (*t).clone()).collect());
        }
        ProcessInfoKey::Dictionary => {
            let items = expect_list(value, "dictionary")?;
            let mut pairs = Vec::with_capacity(items.len());
            for item in items {
                let elems = expect_tuple(item, 2, "dictionary entry")?;
                pairs.push((elems[0].clone(), elems[1].clone()));
            }
            info.dictionary = Some(pairs);
        }
        ProcessInfoKey::Links => {
            let items = expect_list(value, "links")?;
            let mut pids = Vec::with_capacity(items.len());
            for item in items {
                // Links may be pids or ports; skip ports for v0.1.
                if let Term::Pid(_) = item {
                    pids.push(expect_pid(item, "links item")?);
                }
                // Ports are silently skipped per scope doc.
            }
            info.links = Some(pids);
        }
        ProcessInfoKey::MonitoredBy => {
            let items = expect_list(value, "monitored_by")?;
            let mut pids = Vec::with_capacity(items.len());
            for item in items {
                if let Term::Pid(_) = item {
                    pids.push(expect_pid(item, "monitored_by item")?);
                }
                // Ports and references silently skipped for v0.1.
            }
            info.monitored_by = Some(pids);
        }
        ProcessInfoKey::Monitors => {
            let items = expect_list(value, "monitors")?;
            let mut monitors = Vec::with_capacity(items.len());
            for item in items {
                let elems = expect_tuple(item, 2, "monitors entry")?;
                let tag = expect_atom(&elems[0], "monitors entry tag")?;
                if tag.as_str() != "process" {
                    // port monitors and other kinds skipped for v0.1.
                    continue;
                }
                let target = match &elems[1] {
                    Term::Pid(p) => MonitorInfo::Pid(p.clone()),
                    Term::Tuple(t) if t.len() == 2 => {
                        let name = expect_atom(&t[0], "monitors name")?;
                        let node = expect_atom(&t[1], "monitors node")?;
                        MonitorInfo::Name { name, node }
                    }
                    other => {
                        return Err(ReplyParseError::UnexpectedShape {
                            context: "monitors target",
                            got: describe_term(other),
                        });
                    }
                };
                monitors.push(target);
            }
            info.monitors = Some(monitors);
        }
        ProcessInfoKey::RegisteredName => {
            // OTP returns `[]` when the process has no registered name.
            match value {
                Term::Nil => {
                    info.registered_name = None;
                }
                Term::List { elements, .. } if elements.is_empty() => {
                    info.registered_name = None;
                }
                Term::Atom(_) => {
                    info.registered_name = Some(expect_atom(value, "registered_name")?);
                }
                other => {
                    return Err(ReplyParseError::UnexpectedShape {
                        context: "registered_name",
                        got: describe_term(other),
                    });
                }
            }
        }
        ProcessInfoKey::GroupLeader => {
            info.group_leader = Some(expect_pid(value, "group_leader")?);
        }
        ProcessInfoKey::TotalHeapSize => {
            info.total_heap_size = Some(expect_nonneg_integer(value, "total_heap_size")?);
        }
        ProcessInfoKey::HeapSize => {
            info.heap_size = Some(expect_nonneg_integer(value, "heap_size")?);
        }
        ProcessInfoKey::StackSize => {
            info.stack_size = Some(expect_nonneg_integer(value, "stack_size")?);
        }
        ProcessInfoKey::Memory => {
            info.memory = Some(expect_nonneg_integer(value, "memory")?);
        }
        ProcessInfoKey::GarbageCollection => {
            // OTP spec says `[{atom(), non_neg_integer()}]` but OTP 28+ returns
            // some values (e.g. `max_heap_size`) as maps rather than integers.
            // The value term is preserved verbatim.
            // Reference: erts/preloaded/src/erlang.erl::process_info/2 spec.
            let items = expect_list(value, "garbage_collection")?;
            let mut pairs = Vec::with_capacity(items.len());
            for item in items {
                let elems = expect_tuple(item, 2, "garbage_collection entry")?;
                let k = expect_atom(&elems[0], "garbage_collection key")?;
                pairs.push((k, elems[1].clone()));
            }
            info.garbage_collection = Some(pairs);
        }
        ProcessInfoKey::Reductions => {
            info.reductions = Some(expect_nonneg_integer(value, "reductions")?);
        }
        ProcessInfoKey::LastCalls => match value {
            Term::Atom(a) if a.as_str() == "false" => {
                info.last_calls = None;
            }
            _ => {
                let frames = expect_list(value, "last_calls")?;
                let mut v = Vec::with_capacity(frames.len());
                for f in frames {
                    v.push(parse_mfa_tuple(f, "last_calls frame")?);
                }
                info.last_calls = Some(v);
            }
        },
        ProcessInfoKey::Trace => {
            info.trace = Some(expect_integer(value, "trace")?);
        }
        ProcessInfoKey::ErrorHandler => {
            info.error_handler = Some(expect_atom(value, "error_handler")?);
        }
    }
    Ok(())
}

/// Parse `{M, F, A}` -- basic MFA without location.
fn parse_mfa_tuple(t: &Term, ctx: &'static str) -> Result<ProcessInfoMfa, ReplyParseError> {
    let elems = expect_tuple(t, 3, ctx)?;
    let module = expect_atom(&elems[0], ctx)?;
    let function = expect_atom(&elems[1], ctx)?;
    let arity = expect_nonneg_integer(&elems[2], ctx)? as u8;
    Ok(ProcessInfoMfa {
        module,
        function,
        arity,
        file: None,
        line: None,
    })
}

/// Parse `{M, F, A}` or `{M, F, A, [{file, F}, {line, L}]}` (4-element tuple).
fn parse_mfa_with_location(t: &Term, ctx: &'static str) -> Result<ProcessInfoMfa, ReplyParseError> {
    match t {
        Term::Tuple(elems) if elems.len() == 3 => parse_mfa_tuple(t, ctx),
        Term::Tuple(elems) if elems.len() == 4 => {
            let module = expect_atom(&elems[0], ctx)?;
            let function = expect_atom(&elems[1], ctx)?;
            let arity = expect_nonneg_integer(&elems[2], ctx)? as u8;
            let (file, line) = parse_location_info(&elems[3], ctx)?;
            Ok(ProcessInfoMfa {
                module,
                function,
                arity,
                file,
                line,
            })
        }
        other => Err(ReplyParseError::UnexpectedShape {
            context: ctx,
            got: describe_term(other),
        }),
    }
}

/// Parse the 4th element of a location tuple: `[{file, F}, {line, L}]` or `[]`.
fn parse_location_info(
    t: &Term,
    ctx: &'static str,
) -> Result<(Option<String>, Option<u64>), ReplyParseError> {
    let items = expect_list(t, ctx)?;
    let mut file = None;
    let mut line = None;
    for item in items {
        let elems = expect_tuple(item, 2, ctx)?;
        let key = expect_atom(&elems[0], ctx)?;
        match key.as_str() {
            "file" => {
                file = Some(decode_string(&elems[1], "location file")?);
            }
            "line" => {
                line = Some(expect_nonneg_integer(&elems[1], "location line")?);
            }
            _ => {} // Unknown location fields ignored.
        }
    }
    Ok((file, line))
}

/// Build a request for `erlang:registered/0`.
///
/// Reply is a list of atoms (registered names).
/// Reference: `erts/preloaded/src/erlang.erl::registered/0`.
pub fn registered(
    rpc: &mut Rpc,
) -> Result<(PendingId, DistMessage, ReplyParser<Vec<RegisteredEntry>>), ClusterError> {
    let erlang = known_atom("erlang");
    let registered_f = known_atom("registered");
    let (id, msg) = rpc.call(erlang, registered_f, Term::Nil);
    let parser = ReplyParser::new(parse_registered);
    Ok((id, msg, parser))
}

fn parse_registered(t: Term) -> Result<Vec<RegisteredEntry>, ReplyParseError> {
    let items = expect_list(&t, "registered reply")?;
    let mut entries = Vec::with_capacity(items.len());
    for item in items {
        let name = expect_atom(item, "registered item")?;
        entries.push(RegisteredEntry { name });
    }
    Ok(entries)
}

/// Build a request for `erlang:whereis/1`.
///
/// Reply is a pid, or the atom `undefined` if not registered.
/// Reference: `erts/preloaded/src/erlang.erl::whereis/1`.
pub fn whereis(
    rpc: &mut Rpc,
    name: Atom,
) -> Result<(PendingId, DistMessage, ReplyParser<Option<Pid>>), ClusterError> {
    let erlang = known_atom("erlang");
    let whereis_f = known_atom("whereis");
    let args = Term::List {
        elements: vec![Term::Atom(name)],
        tail: Box::new(Term::Nil),
    };
    let (id, msg) = rpc.call(erlang, whereis_f, args);
    let parser = ReplyParser::new(parse_whereis);
    Ok((id, msg, parser))
}

fn parse_whereis(t: Term) -> Result<Option<Pid>, ReplyParseError> {
    match t {
        Term::Atom(a) if a.as_str() == "undefined" => Ok(None),
        Term::Pid(p) => Ok(Some(p)),
        other => Err(ReplyParseError::UnexpectedShape {
            context: "whereis reply",
            got: describe_term(&other),
        }),
    }
}

/// Build a request for `erlang:is_process_alive/1`.
///
/// Reply is the atom `true` or `false`.
/// Reference: `erts/preloaded/src/erlang.erl::is_process_alive/1`.
pub fn is_alive(
    rpc: &mut Rpc,
    pid: Pid,
) -> Result<(PendingId, DistMessage, ReplyParser<bool>), ClusterError> {
    let erlang = known_atom("erlang");
    let is_alive_f = known_atom("is_process_alive");
    let args = Term::List {
        elements: vec![Term::Pid(pid)],
        tail: Box::new(Term::Nil),
    };
    let (id, msg) = rpc.call(erlang, is_alive_f, args);
    let parser = ReplyParser::new(|t| expect_bool(&t, "is_process_alive reply"));
    Ok((id, msg, parser))
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn known_atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("statically-known atom fits the OTP cap")
}
