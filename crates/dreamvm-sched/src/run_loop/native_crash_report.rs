//! Bounded neighbour collection retained by the original uncaught settlement.
//!
//! The dying caller remains addressable until collection finishes. All target
//! data comes back through ordinary target-owned process-info requests. Forced
//! close withdraws the same settlement and retires this source without waiting.

use std::{
    future::Future,
    task::{Context, Poll, Waker},
};

use dreamvm_nif::{
    ConvError, Decode, DecodeCursor, DecodeCursorProgress, DecodeProgress,
    OwnedDecodeCapacityRequest, OwnedDecodeProgress, OwnedDecodeRejection, OwnedDecodeSession,
};
use dreamvm_resources::{ResidentIntrospectReplyWait, ResidentIntrospectResult};
use dreamvm_term::{
    OwnedTerm, OwnedTermBoundedVisitEvent, OwnedTermBoundedVisitor, OwnedTermRolePath,
    OwnedTermVisitCursor, OwnedTermVisitCursorProgress, Pid,
};
use erly_symbols::Atom;

const WORK: usize = 128;
const MAX_NEIGHBOURS: usize = 15;

pub(crate) struct PendingNativeCrashReport {
    pub(super) source: super::SelectedNativeCrashReportEncode,
    pub(super) destination: dreamvm_bif_erlang::vm_registries::SystemLoggerDestination,
    pub(super) neighbours: Neighbours,
}

impl PendingNativeCrashReport {
    pub(super) fn new(
        source: super::SelectedNativeCrashReportEncode,
        destination: dreamvm_bif_erlang::vm_registries::SystemLoggerDestination,
        links: Vec<Pid>,
    ) -> Result<Self, ()> {
        let neighbours = Neighbours::new(source.source.clone(), links)?;
        Ok(Self {
            source,
            destination,
            neighbours,
        })
    }
}

pub(super) const INFO_KEYS: [&str; 11] = [
    "registered_name",
    "initial_call",
    "current_function",
    "message_queue_len",
    "links",
    "trap_exit",
    "status",
    "heap_size",
    "stack_size",
    "reductions",
    "current_stacktrace",
];
pub(super) const DICT_KEYS: [&str; 3] = ["$process_label", "$initial_call", "$ancestors"];

pub(super) struct NeighbourInfo {
    pub pid: Pid,
    pub values: Vec<OwnedTerm>,
    pub dictionary: Vec<OwnedTerm>,
    pub initial_call: Option<InitialCall>,
}

pub(super) struct InitialCall {
    pub module: OwnedTerm,
    pub function: OwnedTerm,
    pub arity: usize,
}

impl Drop for InitialCall {
    fn drop(&mut self) {
        retire(std::mem::replace(
            &mut self.module,
            OwnedTerm::portable_nil(),
        ));
        retire(std::mem::replace(
            &mut self.function,
            OwnedTerm::portable_nil(),
        ));
    }
}

#[derive(Default)]
struct InitialHeader(Option<bool>);

impl OwnedTermBoundedVisitor for InitialHeader {
    type Error = ();
    fn visit(&mut self, event: OwnedTermBoundedVisitEvent) -> Result<(), ()> {
        // Match the tuple without decoding arbitrary module/function terms.
        self.0 = Some(matches!(
            event,
            OwnedTermBoundedVisitEvent::BeginTuple { arity: 3 }
        ));
        Err(())
    }
}

impl Drop for NeighbourInfo {
    fn drop(&mut self) {
        for value in self.values.drain(..).chain(self.dictionary.drain(..)) {
            retire(value);
        }
    }
}

// Port links are real links but proc_lib:no_trap/1 excludes them.
enum Link {
    Process(Pid),
    Port,
}

impl Decode for Link {
    type State = bool;

    fn begin_decode() -> Self::State {
        false
    }

    fn resume_decode(
        state: &mut Self::State,
        cursor: &mut DecodeCursor,
        work_budget: usize,
    ) -> DecodeProgress<Self> {
        if work_budget == 0 || *state {
            return DecodeProgress::Pending { work_charged: 0 };
        }
        let work_charged = match pull_event(cursor.next(false), 0) {
            Ok(work_charged) => work_charged,
            Err(progress) => return progress,
        };
        let event = cursor.current().expect("link event is retained").event();
        let (value, observed) = match event {
            dreamvm_nif::DecodeEvent::Pid(pid) => (Some(Self::Process(pid.clone())), "pid"),
            dreamvm_nif::DecodeEvent::Port(_) => (Some(Self::Port), "port"),
            _ => (None, link_event_name(event)),
        };
        cursor.consume();
        *state = true;
        match value {
            Some(value) => DecodeProgress::Ready {
                value,
                work_charged,
            },
            None => DecodeProgress::Failed {
                error: ConvError::wrong_type("process or port link", observed),
                work_charged,
            },
        }
    }
}

fn link_event_name(event: &dreamvm_nif::DecodeEvent) -> &'static str {
    match event {
        dreamvm_nif::DecodeEvent::Resource => "resource",
        dreamvm_nif::DecodeEvent::Small(_) | dreamvm_nif::DecodeEvent::BeginBigInt { .. } => {
            "integer"
        }
        dreamvm_nif::DecodeEvent::Atom(_) => "atom",
        dreamvm_nif::DecodeEvent::Nil => "nil",
        dreamvm_nif::DecodeEvent::Float(_) => "float",
        dreamvm_nif::DecodeEvent::BigIntLimb(_) | dreamvm_nif::DecodeEvent::EndBigInt => {
            "integer continuation"
        }
        dreamvm_nif::DecodeEvent::Reference(_) => "reference",
        dreamvm_nif::DecodeEvent::Port(_) => "port",
        dreamvm_nif::DecodeEvent::Pid(_) => "pid",
        dreamvm_nif::DecodeEvent::BeginBinary { .. }
        | dreamvm_nif::DecodeEvent::BinaryChunk { .. }
        | dreamvm_nif::DecodeEvent::EndBinary => "binary",
        dreamvm_nif::DecodeEvent::BeginTuple { .. } => "tuple",
        dreamvm_nif::DecodeEvent::BeginCons => "list",
        dreamvm_nif::DecodeEvent::BeginMap { .. } => "map",
        dreamvm_nif::DecodeEvent::BeginFun(_) => "fun",
        dreamvm_nif::DecodeEvent::BeginNativeRecord { .. }
        | dreamvm_nif::DecodeEvent::NativeRecordField { .. }
        | dreamvm_nif::DecodeEvent::NativeRecordValue { .. } => "native record",
        dreamvm_nif::DecodeEvent::End => "container end",
    }
}

fn pull_event<T>(
    progress: DecodeCursorProgress,
    charged: usize,
) -> Result<usize, DecodeProgress<T>> {
    match progress {
        DecodeCursorProgress::Value { work_charged } => Ok(charged + work_charged),
        DecodeCursorProgress::Pending { work_charged } => Err(DecodeProgress::Pending {
            work_charged: charged + work_charged,
        }),
        DecodeCursorProgress::NeedCapacity {
            work_charged,
            required,
        } => Err(DecodeProgress::NeedCursorCapacity {
            work_charged: charged + work_charged,
            required,
        }),
        DecodeCursorProgress::Ready { work_charged } => Err(DecodeProgress::Rejected {
            rejection: OwnedDecodeRejection::Projection,
            work_charged: charged + work_charged,
        }),
        DecodeCursorProgress::Failed {
            rejection,
            work_charged,
        } => Err(DecodeProgress::Rejected {
            rejection,
            work_charged: charged + work_charged,
        }),
    }
}

enum Walk {
    // OTP evaluates no_trap over the complete links list before visit/2.
    Filter {
        links: Vec<Link>,
        next: usize,
        eligible: Vec<Pid>,
    },
    Visit {
        pids: Vec<Pid>,
        next: usize,
    },
    AfterAdjacents {
        siblings: Vec<Pid>,
        next: usize,
    },
}

#[derive(Clone, Copy)]
pub(super) enum Query {
    Links,
    TrapExit,
    Info,
    Dictionary,
}

/// proc_lib's fixed-shape RPC normalization, without decoding the payload.
enum RpcCheck {
    Ordinary,
    NodeDown,
    BadRpc,
}

impl Decode for RpcCheck {
    type State = u8;

    fn begin_decode() -> Self::State {
        0
    }

    fn resume_decode(
        state: &mut Self::State,
        cursor: &mut DecodeCursor,
        work_budget: usize,
    ) -> DecodeProgress<Self> {
        let mut work_charged = 0;
        while work_charged < work_budget {
            let pulled = match pull_event(cursor.next(false), work_charged) {
                Ok(pulled) => pulled,
                Err(progress) => return progress,
            };
            let event = cursor
                .current()
                .expect("RPC header event is retained")
                .event();
            let terminal = match *state {
                0 => {
                    *state = 1;
                    (!matches!(event, dreamvm_nif::DecodeEvent::BeginTuple { arity: 2 }))
                        .then_some(Self::Ordinary)
                }
                1 => {
                    *state = 2;
                    (!matches!(event, dreamvm_nif::DecodeEvent::Atom(atom) if atom.as_str() == "badrpc"))
                        .then_some(Self::Ordinary)
                }
                2 => {
                    *state = 3;
                    Some(
                        if matches!(event, dreamvm_nif::DecodeEvent::Atom(atom) if atom.as_str() == "nodedown")
                        {
                            Self::NodeDown
                        } else {
                            Self::BadRpc
                        },
                    )
                }
                _ => return DecodeProgress::Pending { work_charged: 0 },
            };
            cursor.consume();
            work_charged = pulled;
            if let Some(value) = terminal {
                return DecodeProgress::Ready {
                    value,
                    work_charged,
                };
            }
        }
        DecodeProgress::Pending { work_charged }
    }
}

enum Awaiting {
    RpcReady {
        target: Pid,
        purpose: Query,
    },
    RpcActive {
        target: Pid,
        purpose: Query,
    },
    RpcReturned {
        target: Pid,
        purpose: Query,
        source: OwnedTerm,
        check: OwnedDecodeSession<RpcCheck>,
    },
    Reply {
        target: Pid,
        purpose: Query,
        wait: ResidentIntrospectReplyWait,
    },
    Links(OwnedDecodeSession<(Atom, Vec<Link>)>),
    TrapExit {
        target: Pid,
        session: OwnedDecodeSession<(Atom, bool)>,
    },
    InitialHeader {
        info: NeighbourInfo,
        cursor: OwnedTermVisitCursor,
    },
    InitialArity {
        info: NeighbourInfo,
        module: OwnedTerm,
        function: OwnedTerm,
        session: OwnedDecodeSession<usize>,
    },
}

pub(super) enum Progress {
    Advanced,
    Waiting,
    Query { target: Pid, purpose: Query },
    Complete,
}

/// One original completion's bounded walk and target-owned reply custody.
pub(super) struct Neighbours {
    walk: Vec<Walk>,
    // Insertion order is the reverse of proc_lib's final visited-list order.
    visited: Vec<Pid>,
    next_report: usize,
    awaiting: Option<Awaiting>,
    current: Option<NeighbourInfo>,
    pub reports: Vec<NeighbourInfo>,
}

impl Drop for Neighbours {
    fn drop(&mut self) {
        if let Some(awaiting) = self.awaiting.take() {
            match awaiting {
                Awaiting::RpcReady { .. } | Awaiting::RpcActive { .. } => {}
                Awaiting::RpcReturned { source, check, .. } => {
                    retire(source);
                    retire(check);
                }
                Awaiting::Reply { wait, .. } => retire(wait),
                Awaiting::Links(session) => retire(session),
                Awaiting::TrapExit { session, .. } => retire(session),
                Awaiting::InitialHeader { info, cursor } => {
                    retire(cursor);
                    retire(info);
                }
                Awaiting::InitialArity {
                    info,
                    module,
                    function,
                    session,
                } => {
                    retire(session);
                    retire(module);
                    retire(function);
                    retire(info);
                }
            }
        }
        retire(self.current.take());
        for report in self.reports.drain(..) {
            retire(report);
        }
    }
}

impl Neighbours {
    pub fn new(source: Pid, links: Vec<Pid>) -> Result<Self, ()> {
        let mut walk = Vec::new();
        walk.try_reserve(MAX_NEIGHBOURS * 2 + 1).map_err(|_| ())?;
        let mut visited = Vec::new();
        visited.try_reserve(MAX_NEIGHBOURS + 1).map_err(|_| ())?;
        visited.push(source);
        let mut root_links = Vec::new();
        root_links.try_reserve(links.len()).map_err(|_| ())?;
        root_links.extend(links.into_iter().map(Link::Process));
        walk.push(Walk::Filter {
            links: root_links,
            next: 0,
            eligible: Vec::new(),
        });
        let mut reports = Vec::new();
        reports.try_reserve(MAX_NEIGHBOURS).map_err(|_| ())?;
        Ok(Self {
            walk,
            visited,
            next_report: 0,
            awaiting: None,
            current: None,
            reports,
        })
    }

    pub fn accept_query(&mut self, target: Pid, purpose: Query, wait: ResidentIntrospectReplyWait) {
        assert!(self.awaiting.is_none());
        self.awaiting = Some(Awaiting::Reply {
            target,
            purpose,
            wait,
        });
    }

    /// A refused or missing query has the same best-effort omission as proc_lib.
    pub fn refuse_query(&mut self, purpose: Query) {
        if matches!(purpose, Query::Info | Query::Dictionary) {
            self.current = None;
            self.next_report += 1;
        }
    }

    pub fn advance(&mut self) -> Result<Progress, ()> {
        if let Some(awaiting) = self.awaiting.take() {
            return self.advance_query(awaiting);
        }
        if let Some(step) = self.walk.pop() {
            match step {
                Walk::Filter {
                    links,
                    mut next,
                    mut eligible,
                } => {
                    if next == links.len() {
                        // Erlang evaluates adjacents(P) before visit(Ps,...),
                        // but visits that saved adjacency after the siblings.
                        let siblings =
                            if matches!(self.walk.last(), Some(Walk::AfterAdjacents { .. })) {
                                self.walk.pop()
                            } else {
                                None
                            };
                        self.walk.push(Walk::Visit {
                            pids: eligible,
                            next: 0,
                        });
                        if let Some(Walk::AfterAdjacents { siblings, next }) = siblings {
                            self.walk.push(Walk::Visit {
                                pids: siblings,
                                next,
                            });
                        }
                    } else {
                        let target = match &links[next] {
                            Link::Process(pid) => Some(pid.clone()),
                            Link::Port => None,
                        };
                        next += 1;
                        // Reserve before publishing a query whose successful
                        // answer needs to append this exact candidate.
                        eligible.try_reserve(1).map_err(|_| ())?;
                        self.walk.push(Walk::Filter {
                            links,
                            next,
                            eligible,
                        });
                        if let Some(target) = target {
                            return Ok(Progress::Query {
                                target,
                                purpose: Query::TrapExit,
                            });
                        }
                    }
                }
                Walk::Visit { pids, mut next } => {
                    if self.visited.len() <= MAX_NEIGHBOURS && next < pids.len() {
                        let pid = pids[next].clone();
                        next += 1;
                        if !self.visited.contains(&pid) {
                            self.visited.push(pid.clone());
                            self.walk.push(Walk::AfterAdjacents {
                                siblings: pids,
                                next,
                            });
                            return Ok(Progress::Query {
                                target: pid,
                                purpose: Query::Links,
                            });
                        }
                        self.walk.push(Walk::Visit { pids, next });
                    }
                }
                Walk::AfterAdjacents { siblings, next } => {
                    // A refused adjacency query contributes no children; the
                    // original sibling continuation still progresses.
                    self.walk.push(Walk::Visit {
                        pids: siblings,
                        next,
                    });
                }
            }
            return Ok(Progress::Advanced);
        }
        if self.next_report == 0 {
            self.next_report = 1;
        }
        if self.next_report >= self.visited.len() {
            return Ok(Progress::Complete);
        }
        let target = self.visited[self.visited.len() - self.next_report].clone();
        Ok(Progress::Query {
            target,
            purpose: if self.current.is_some() {
                Query::Dictionary
            } else {
                Query::Info
            },
        })
    }

    fn accept_source(&mut self, target: Pid, purpose: Query, source: OwnedTerm) -> Result<(), ()> {
        match purpose {
            Query::Links => self.awaiting = Some(Awaiting::Links(OwnedDecodeSession::new(source))),
            Query::TrapExit => {
                self.awaiting = Some(Awaiting::TrapExit {
                    target,
                    session: OwnedDecodeSession::new(source),
                })
            }
            Query::Info => match select_values(source, INFO_KEYS.len()) {
                Ok(values) => {
                    self.current = Some(NeighbourInfo {
                        pid: target,
                        values,
                        dictionary: Vec::new(),
                        initial_call: None,
                    })
                }
                Err(()) => self.refuse_query(purpose),
            },
            Query::Dictionary => {
                let mut info = self.current.take().ok_or(())?;
                let Ok(dictionary) = select_values(source, DICT_KEYS.len()) else {
                    self.refuse_query(purpose);
                    return Ok(());
                };
                let initial = dictionary[1].clone();
                info.dictionary = dictionary;
                self.awaiting = Some(Awaiting::InitialHeader {
                    info,
                    cursor: OwnedTermVisitCursor::new_for_diagnostic_observation(initial),
                });
            }
        }
        Ok(())
    }

    fn advance_query(&mut self, awaiting: Awaiting) -> Result<Progress, ()> {
        match awaiting {
            awaiting @ (Awaiting::RpcReady { .. } | Awaiting::RpcActive { .. }) => {
                self.awaiting = Some(awaiting);
                return Ok(Progress::Waiting);
            }
            Awaiting::RpcReturned {
                target,
                purpose,
                source,
                check,
            } => match decode(check) {
                Read::Pending(check) => {
                    self.awaiting = Some(Awaiting::RpcReturned {
                        target,
                        purpose,
                        source,
                        check,
                    })
                }
                Read::Done(Some(RpcCheck::NodeDown)) => {
                    retire(source);
                    self.refuse_query(purpose);
                }
                Read::Done(Some(RpcCheck::BadRpc)) => {
                    // proc_lib check unwraps other badrpc reasons before its
                    // ordinary process-info shape checks.
                    let paths = (|| {
                        let mut paths = Vec::new();
                        paths.try_reserve_exact(1).map_err(|_| ())?;
                        paths.push(OwnedTermRolePath::root().tuple_field(1).map_err(|_| ())?);
                        Ok::<_, ()>(paths.into_boxed_slice())
                    })();
                    let source = match paths {
                        Ok(paths) => source
                            .select_same_backing_roles(paths)
                            .map(|roles| {
                                roles
                                    .into_roles()
                                    .pop()
                                    .expect("one checked RPC error role")
                            })
                            .map_err(retire),
                        Err(()) => {
                            retire(source);
                            Err(())
                        }
                    };
                    match source {
                        Ok(source) => self.accept_source(target, purpose, source)?,
                        Err(()) => self.refuse_query(purpose),
                    }
                }
                Read::Done(Some(RpcCheck::Ordinary)) => {
                    self.accept_source(target, purpose, source)?
                }
                Read::Done(None) => {
                    retire(source);
                    self.refuse_query(purpose);
                }
            },
            Awaiting::Reply {
                target,
                purpose,
                mut wait,
            } => {
                let result = match std::pin::Pin::new(&mut wait)
                    .poll(&mut Context::from_waker(Waker::noop()))
                {
                    Poll::Pending => {
                        self.awaiting = Some(Awaiting::Reply {
                            target,
                            purpose,
                            wait,
                        });
                        return Ok(Progress::Waiting);
                    }
                    Poll::Ready(result) => result,
                };
                let ResidentIntrospectResult::Term(source) = result else {
                    self.refuse_query(purpose);
                    return Ok(Progress::Advanced);
                };
                let source = source.into_owned().map_err(|_| ())?;
                self.accept_source(target, purpose, source)?;
            }
            Awaiting::Links(session) => match decode(session) {
                Read::Pending(session) => self.awaiting = Some(Awaiting::Links(session)),
                Read::Done(Some((_, links))) => self.walk.push(Walk::Filter {
                    links,
                    next: 0,
                    eligible: Vec::new(),
                }),
                Read::Done(None) => {}
            },
            Awaiting::TrapExit { target, session } => match decode(session) {
                Read::Pending(session) => {
                    self.awaiting = Some(Awaiting::TrapExit { target, session })
                }
                Read::Done(Some((_, false))) => {
                    let Some(Walk::Filter { eligible, .. }) = self.walk.last_mut() else {
                        return Err(());
                    };
                    eligible.push(target);
                }
                Read::Done(_) => {}
            },
            Awaiting::InitialHeader { info, mut cursor } => {
                let mut header = InitialHeader::default();
                match cursor.resume(&mut header, WORK) {
                    Ok(OwnedTermVisitCursorProgress::NeedCapacity { required, .. }) => {
                        if cursor.reserve_work_capacity(required).is_err() {
                            retire(cursor);
                            return Err(());
                        }
                        self.awaiting = Some(Awaiting::InitialHeader { info, cursor });
                    }
                    Ok(OwnedTermVisitCursorProgress::Pending { .. }) => {
                        self.awaiting = Some(Awaiting::InitialHeader { info, cursor })
                    }
                    _ if header.0 == Some(true) => {
                        let source = cursor.into_source();
                        let paths = (|| {
                            let mut paths = Vec::new();
                            paths.try_reserve_exact(3).map_err(|_| ())?;
                            for index in 0..3 {
                                paths.push(
                                    OwnedTermRolePath::root()
                                        .tuple_field(index)
                                        .map_err(|_| ())?,
                                );
                            }
                            Ok::<_, ()>(paths.into_boxed_slice())
                        })();
                        let Ok(paths) = paths else {
                            retire(source);
                            return Err(());
                        };
                        let mut roles = source
                            .select_same_backing_roles(paths)
                            .map_err(retire)?
                            .into_roles();
                        let arity = roles.pop().expect("tuple arity role");
                        let function = roles.pop().expect("tuple function role");
                        let module = roles.pop().expect("tuple module role");
                        self.awaiting = Some(Awaiting::InitialArity {
                            info,
                            module,
                            function,
                            session: OwnedDecodeSession::new(arity),
                        });
                    }
                    _ => {
                        retire(cursor);
                        self.reports.push(info);
                        self.next_report += 1;
                    }
                }
            }
            Awaiting::InitialArity {
                mut info,
                module,
                function,
                session,
            } => match decode(session) {
                Read::Pending(session) => {
                    self.awaiting = Some(Awaiting::InitialArity {
                        info,
                        module,
                        function,
                        session,
                    })
                }
                Read::Done(Some(arity)) => {
                    info.initial_call = Some(InitialCall {
                        module,
                        function,
                        arity,
                    });
                    self.reports.push(info);
                    self.next_report += 1;
                }
                Read::Done(None) => {
                    retire(module);
                    retire(function);
                    // A matching tuple with unusable arity is not the raw
                    // fallback case. proc_lib's report construction fails;
                    // retain the original terminal without a partial report.
                    return Err(());
                }
            },
        }
        Ok(Progress::Advanced)
    }
}

// This short-lived result transfers the existing session back to its original
// awaiting seat. Boxing it would add a fallible allocation to every retry.
#[allow(clippy::large_enum_variant)]
enum Read<T: Decode> {
    Pending(OwnedDecodeSession<T>),
    Done(Option<T>),
}

fn decode<T: Decode>(session: OwnedDecodeSession<T>) -> Read<T> {
    match session.resume(WORK) {
        OwnedDecodeProgress::Ready { value, source, .. } => {
            retire(source);
            Read::Done(Some(value))
        }
        OwnedDecodeProgress::Failed { source, .. } => {
            retire(source);
            Read::Done(None)
        }
        OwnedDecodeProgress::Pending { session, .. } => Read::Pending(session),
        OwnedDecodeProgress::NeedCapacity {
            session,
            request: OwnedDecodeCapacityRequest::CursorWork(required),
            ..
        } => match session.reserve_cursor_capacity(required) {
            Ok(session) => Read::Pending(session),
            Err(failure) => {
                retire(failure.session);
                Read::Done(None)
            }
        },
        OwnedDecodeProgress::NeedCapacity { session, .. } => {
            retire(session);
            Read::Done(None)
        }
    }
}

fn select_values(source: OwnedTerm, count: usize) -> Result<Vec<OwnedTerm>, ()> {
    let paths = (|| {
        let mut paths = Vec::new();
        paths.try_reserve_exact(count).map_err(|_| ())?;
        let mut list = OwnedTermRolePath::root();
        for _ in 0..count {
            paths.push(
                list.cons_head()
                    .map_err(|_| ())?
                    .tuple_field(1)
                    .map_err(|_| ())?,
            );
            list = list.cons_tail().map_err(|_| ())?;
        }
        Ok::<_, ()>(paths.into_boxed_slice())
    })();
    let Ok(paths) = paths else {
        retire(source);
        return Err(());
    };
    source
        .select_same_backing_roles(paths)
        .map(|roles| roles.into_roles())
        .map_err(|failure| {
            retire(failure);
        })
}

fn retire<T>(source: T) {
    if let Some(incident) = crate::process_kernel::retire_selected_send_values(source) {
        crate::host_attachment::retire_panic_contained(incident);
    }
}

impl crate::process_kernel::ProcessKernel {
    /// Advance only the report retained by this original terminal settlement.
    pub(crate) fn advance_native_crash_report(&mut self, pid: &Pid) -> (bool, bool) {
        let pending = self
            .with_beam_task_mut(pid, |task| {
                let parent = task.process_apply_parent.as_mut()?;
                let crate::task::ProcessApplySettlement::Terminal { completion, .. } =
                    parent[0].result.as_mut()?
                else {
                    return None;
                };
                completion.native_crash_report.take()
            })
            .flatten();
        let Some(mut pending) = pending else {
            return (true, false);
        };
        let (complete, advanced) = match pending.neighbours.advance() {
            Err(()) => {
                retire(pending);
                return (true, true);
            }
            Ok(Progress::Complete) => (true, true),
            Ok(Progress::Advanced) => (false, true),
            Ok(Progress::Waiting) => (false, false),
            Ok(Progress::Query { target, purpose }) => {
                if target.local_parts(self.state().identity_domain()).is_none() {
                    // proc_lib queries only connected visible nodes, through
                    // ordinary RPC under the original dying process.
                    let visible = self
                        .state()
                        .identity_domain()
                        .snapshot_node_entries(|_| {})
                        .ok()
                        .is_some_and(|entries| {
                            entries.iter().any(|entry| {
                                entry.node == target.node_atom()
                                    && entry.connected.is_some_and(|connection| {
                                        connection.visibility
                                            == dreamvm_term::VmNodeVisibility::Visible
                                    })
                            })
                        });
                    if visible {
                        pending.neighbours.awaiting = Some(Awaiting::RpcReady { target, purpose });
                    } else {
                        pending.neighbours.refuse_query(purpose);
                    }
                } else {
                    match self.prepare_native_crash_query(pid, &target, purpose) {
                        Some(wait) => pending.neighbours.accept_query(target, purpose, wait),
                        None => pending.neighbours.refuse_query(purpose),
                    }
                }
                (false, true)
            }
        };
        if !complete {
            self.with_beam_task_mut(pid, |task| {
                let parent = task
                    .process_apply_parent
                    .as_mut()
                    .expect("original reporting caller");
                let Some(crate::task::ProcessApplySettlement::Terminal { completion, .. }) =
                    parent[0].result.as_mut()
                else {
                    unreachable!("reporting retains its original terminal");
                };
                completion.native_crash_report = Some(pending);
            })
            .expect("the reporting task retains original residence");
            return (false, advanced);
        }
        pending.source.neighbours = std::mem::take(&mut pending.neighbours.reports);
        let report = match dreamvm_nif::EncodeRecipe::try_from_owned(pending.source) {
            Ok(recipe) => self
                .prepare_stopped_emulator_report_message(recipe)
                .ok()
                .map(|message| super::PendingEmulatorErrorReport {
                    system_logger: pending.destination,
                    message,
                }),
            Err(failure) => {
                retire(failure);
                None
            }
        };
        self.with_beam_task_mut(pid, |task| {
            let parent = task
                .process_apply_parent
                .as_mut()
                .expect("original reporting caller");
            let Some(crate::task::ProcessApplySettlement::Terminal { completion, .. }) =
                parent[0].result.as_mut()
            else {
                unreachable!("reporting retains its original terminal");
            };
            let super::PostBeamSlotEffect::ApplyException {
                emulator_report, ..
            } = &mut completion.post_effect
            else {
                unreachable!("native crash report belongs to uncaught completion");
            };
            *emulator_report = report;
        })
        .expect("the completed report retains original residence");
        (true, advanced)
    }

    pub(crate) fn native_crash_report_pending(&self, pid: &Pid) -> bool {
        self.with_beam_task(pid, |task| {
            task.process_apply_parent.as_ref().and_then(|parent| parent[0].result.as_ref())
                .is_some_and(|result| matches!(result, crate::task::ProcessApplySettlement::Terminal { completion, .. } if completion.native_crash_report.is_some()))
        }).unwrap_or(false)
    }

    pub(super) fn take_native_crash_rpc(&mut self, pid: &Pid) -> Option<(Pid, Query)> {
        self.with_beam_task_mut(pid, |task| {
            let parent = task.process_apply_parent.as_mut()?;
            let crate::task::ProcessApplySettlement::Terminal { completion, .. } =
                parent[0].result.as_mut()?
            else {
                return None;
            };
            let report = completion.native_crash_report.as_mut()?;
            let awaiting = report.neighbours.awaiting.take()?;
            match awaiting {
                Awaiting::RpcReady { target, purpose } => {
                    report.neighbours.awaiting = Some(Awaiting::RpcActive {
                        target: target.clone(),
                        purpose,
                    });
                    Some((target, purpose))
                }
                other => {
                    report.neighbours.awaiting = Some(other);
                    None
                }
            }
        })
        .flatten()
    }

    pub(crate) fn finish_native_crash_query(
        &mut self,
        pid: &Pid,
        result: dreamvm_messaging::ProcessApplyResult,
    ) {
        let mut result = Some(result);
        self.with_beam_task_mut(pid, |task| {
            let parent = task
                .process_apply_parent
                .as_mut()
                .expect("original terminal report");
            let crate::task::ProcessApplySettlement::Terminal { completion, .. } =
                parent[0].result.as_mut().expect("original terminal")
            else {
                unreachable!("diagnostic restores original terminal");
            };
            let report = completion
                .native_crash_report
                .as_mut()
                .expect("original report retains query");
            let Some(Awaiting::RpcActive { target, purpose }) = report.neighbours.awaiting.take()
            else {
                unreachable!("one active diagnostic child");
            };
            match result.take().expect("one diagnostic result") {
                Ok(source) => {
                    report.neighbours.awaiting = Some(Awaiting::RpcReturned {
                        target,
                        purpose,
                        check: OwnedDecodeSession::new(source.clone()),
                        source,
                    })
                }
                Err(error) => {
                    report.neighbours.refuse_query(purpose);
                    result = Some(Err(error));
                }
            }
        });
        retire(result);
        self.nominate_native_crash_report(pid);
    }

    fn nominate_native_crash_report(&mut self, pid: &Pid) {
        self.nominate_pending_resident_service(pid, 0, dreamvm_timer::now_ms())
            .expect("original terminal report retains Service membership");
    }

    fn prepare_native_crash_query(
        &mut self,
        requester: &Pid,
        target: &Pid,
        query: Query,
    ) -> Option<ResidentIntrospectReplyWait> {
        // Local queries retain ordinary target-owned introspection custody.
        target.local_parts(self.state().identity_domain())?;
        let request = match query {
            Query::Links => dreamvm_resources::IntrospectItems::OwnerRead(
                OwnedTerm::portable_atom(Atom::known("links")),
            ),
            Query::TrapExit => dreamvm_resources::IntrospectItems::OwnerRead(
                OwnedTerm::portable_atom(Atom::known("trap_exit")),
            ),
            Query::Info | Query::Dictionary => {
                let recipe = dreamvm_nif::EncodeRecipe::try_from_owned(QueryKeys(query)).ok()?;
                let (owned, plan) = recipe.into_parts();
                let source = match dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_recoverable(
                    self.state().term_domain_lease(),
                    owned,
                    plan,
                    |atom: Atom| self.state().atom_table().intern(atom.as_str()),
                ) {
                    Ok((source, _)) => source,
                    Err(source) => {
                        retire(source);
                        return None;
                    }
                };
                dreamvm_resources::IntrospectItems::KeyList(source)
            }
        };
        let target = self
            .state()
            .prepare_resident_delivery_route(target)
            .ok()??;
        let (ack, wait) = dreamvm_resources::ResidentIntrospectReplyAck::channel();
        let reply = self
            .state()
            .prepare_transferable_resident_delivery_route(requester)
            .ok()??
            .prepare_introspect_reply(ack)
            .ok()?;
        let request = target
            .prepare_introspect_request(request, reply, false)
            .ok()?;
        self.with_resident_owner(|owner| {
            dreamvm_process::commit_prepared_resident_signal_delivery(owner, request)
        })
        .ok()?;
        Some(wait)
    }
}

struct RpcArguments {
    target: Pid,
    query: Query,
}

impl dreamvm_nif::Encode for RpcArguments {
    fn encode<'build>(
        &self,
        context: &mut dreamvm_nif::EncodeContext<'build, '_>,
    ) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
        let item = match self.query {
            Query::Links => context.atom(Atom::known("links"))?,
            Query::TrapExit => context.atom(Atom::known("trap_exit"))?,
            query => QueryKeys(query).encode(context)?,
        };
        let target = self.target.encode(context)?;
        let nil = context.nil()?;
        let args = context.cons(item, nil)?;
        let args = context.cons(target, args)?;
        let function = context.atom(Atom::known("process_info"))?;
        let module = context.atom(Atom::known("erlang"))?;
        let node = context.atom(self.target.node_atom())?;
        let nil = context.nil()?;
        let list = context.cons(args, nil)?;
        let list = context.cons(function, list)?;
        let list = context.cons(module, list)?;
        context.cons(node, list)
    }
}

impl super::Scheduler {
    pub(super) fn start_native_crash_rpc(&mut self, pid: &Pid) -> bool {
        let Some((target, query)) = self.kernel.take_native_crash_rpc(pid) else {
            return false;
        };
        let task = self.prepare_same_pid_apply_task(
            pid,
            dreamvm_messaging::ProcessApplyTarget::Mfa {
                module: Atom::known("rpc"),
                function: Atom::known("call"),
            },
            dreamvm_node_substrate::ProcessApplyArguments::Encoded {
                arity: 4,
                source: dreamvm_nif::EncodeSource::from_owned(RpcArguments { target, query }),
            },
        );
        match task {
            Ok((task, literal_area_admissions)) => {
                let entered = self.kernel.enter_process_apply_child(
                    pid,
                    task,
                    crate::task::ProcessApplyResume::DiagnosticQuery,
                );
                drop(literal_area_admissions);
                match entered {
                    Ok(()) => return true,
                    Err(error) => retire(error),
                }
            }
            Err(error) => retire(error),
        }
        self.kernel
            .finish_native_crash_query(pid, Err(dreamvm_messaging::ProcessApplyError::Resources));
        false
    }
}

struct QueryKeys(Query);

impl dreamvm_nif::Encode for QueryKeys {
    fn encode<'build>(
        &self,
        context: &mut dreamvm_nif::EncodeContext<'build, '_>,
    ) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
        let keys: &[&str] = if matches!(self.0, Query::Info) {
            &INFO_KEYS
        } else {
            &DICT_KEYS
        };
        let mut list = context.nil()?;
        for key in keys.iter().rev() {
            let mut value = context.atom(Atom::known(key))?;
            if matches!(self.0, Query::Dictionary) {
                let dictionary = context.atom(Atom::known("dictionary"))?;
                value = context.tuple(&[dictionary, value])?;
            }
            list = context.cons(value, list)?;
        }
        Ok(list)
    }
}
