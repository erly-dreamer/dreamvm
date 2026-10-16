//! Retained, bounded documents for selected module-tracer callback arguments.

use std::sync::Arc;

use dreamvm_bif_traits::{
    NifCallTermDocument as Document, NifLoadTermDocument, NifLoadTermDocumentCapacityRequest,
    NifLoadTermDocumentParts, NifLoadTermDocumentProgress, NifLoadTermDocumentSession,
    NifLoadTermNode, NifLoadTermNodeId, NifLoadTermNodeKind,
};
use dreamvm_process::inbox::{
    ResidentGcTraceInfo, ResidentRelationshipTraceTarget, ResidentSendTraceOperation,
    ResidentSendTraceTarget, ResidentTracePortParts, ResidentTracePortTarget,
};
use dreamvm_term::OwnedTerm;
use erly_symbols::Atom;

type Doc = Arc<Document>;

#[derive(Debug)]
pub(crate) enum SelectedTracerEventDocumentFailure {
    EmptyBudget,
    Projection,
}

pub(crate) enum SelectedTracerEventDocumentProgress {
    Pending { work: usize },
    Ready { work: usize },
}

#[allow(
    clippy::large_enum_variant,
    reason = "retain the resumable owned session without introducing an infallible boxing admission"
)]
enum Plan {
    Ready(Doc),
    Owned(Option<NifLoadTermDocumentSession>, Option<Doc>),
    Tuple(Vec<Plan>),
    List(Vec<Plan>),
    Map(Vec<(Plan, Plan)>),
}

impl Plan {
    fn owned(source: &OwnedTerm) -> Self {
        Self::Owned(Some(NifLoadTermDocumentSession::new(source.clone())), None)
    }

    fn advance(
        &mut self,
        remaining: &mut usize,
    ) -> Result<bool, SelectedTracerEventDocumentFailure> {
        match self {
            Self::Ready(_) | Self::Owned(_, Some(_)) => Ok(true),
            Self::Owned(session, ready) => {
                if *remaining == 0 {
                    return Ok(false);
                }
                let active = session
                    .take()
                    .expect("unfinished role retains its document session");
                match active.resume(*remaining) {
                    NifLoadTermDocumentProgress::Pending {
                        session: active,
                        work_charged,
                    } => {
                        *remaining -= work_charged;
                        *session = Some(active);
                        Ok(false)
                    }
                    NifLoadTermDocumentProgress::NeedCapacity {
                        session: active,
                        request,
                        work_charged,
                    } => {
                        *remaining -= work_charged;
                        *session = Some(match request {
                            NifLoadTermDocumentCapacityRequest::CursorWork(required) => {
                                match active.reserve_cursor_capacity(required) {
                                    Ok(active) => active,
                                    Err(failure) => failure.session,
                                }
                            }
                            NifLoadTermDocumentCapacityRequest::DocumentWork(_) => active,
                        });
                        Ok(false)
                    }
                    NifLoadTermDocumentProgress::Ready {
                        source,
                        document,
                        work_charged,
                    } => {
                        *remaining -= work_charged;
                        // The session owner retains the original state and parts;
                        // this returned source is an additional projection loan.
                        drop(source);
                        let document = Arc::new(document);
                        *ready = Some(Arc::new(Document::Bounded {
                            node: document.root(),
                            document,
                        }));
                        Ok(true)
                    }
                    NifLoadTermDocumentProgress::Failed { source, .. } => {
                        *session = Some(NifLoadTermDocumentSession::new(source));
                        Err(SelectedTracerEventDocumentFailure::Projection)
                    }
                }
            }
            Self::Tuple(fields) | Self::List(fields) => {
                for field in fields {
                    if !field.advance(remaining)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            Self::Map(pairs) => {
                for (key, value) in pairs {
                    if !key.advance(remaining)? || !value.advance(remaining)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
        }
    }

    fn finish(&self) -> Result<Doc, ()> {
        match self {
            Self::Ready(value) | Self::Owned(_, Some(value)) => Ok(Arc::clone(value)),
            Self::Owned(_, None) => Err(()),
            Self::Tuple(fields) => {
                let mut values = Vec::new();
                values.try_reserve_exact(fields.len()).map_err(|_| ())?;
                for field in fields {
                    values.push(field.finish()?);
                }
                Ok(Arc::new(Document::Tuple(values)))
            }
            Self::List(fields) => {
                let mut tail = Arc::new(Document::Nil);
                for field in fields.iter().rev() {
                    tail = Arc::new(Document::Cons(field.finish()?, tail));
                }
                Ok(tail)
            }
            Self::Map(pairs) => {
                let mut values = Vec::new();
                values.try_reserve_exact(pairs.len()).map_err(|_| ())?;
                for (key, value) in pairs {
                    values.push((key.finish()?, value.finish()?));
                }
                Ok(Arc::new(Document::map(values)))
            }
        }
    }
}

fn atom(name: &str) -> Plan {
    Plan::Ready(Arc::new(Document::Atom(Atom::known(name))))
}
fn named_atom(value: &Atom) -> Plan {
    Plan::Ready(Arc::new(Document::Atom(value.clone())))
}
fn integer(value: usize) -> Plan {
    Plan::Ready(Arc::new(Document::Integer(value.into())))
}
fn pid(value: &dreamvm_term::Pid) -> Plan {
    Plan::Ready(Arc::new(Document::Pid(value.clone())))
}
fn fields<const N: usize>(items: [Plan; N]) -> Result<Vec<Plan>, ()> {
    let mut fields = Vec::new();
    fields.try_reserve_exact(N).map_err(|_| ())?;
    fields.extend(items);
    Ok(fields)
}
fn mfa(module: &Atom, function: &Atom, last: Plan) -> Result<Plan, ()> {
    Ok(Plan::Tuple(fields([
        named_atom(module),
        named_atom(function),
        last,
    ])?))
}
fn port(value: &dreamvm_term::Port) -> Result<Plan, ()> {
    let mut nodes = Vec::new();
    nodes.try_reserve_exact(1).map_err(|_| ())?;
    nodes.push(NifLoadTermNode {
        kind: NifLoadTermNodeKind::Port(value.clone()),
        parent: None,
        first_child: None,
        last_child: None,
        next_sibling: None,
    });
    let document = Arc::new(NifLoadTermDocument::from_bounded_visit(
        NifLoadTermDocumentParts {
            nodes,
            root: NifLoadTermNodeId(0),
            limbs: Vec::new(),
            bytes: Vec::new(),
            native_field_names: Vec::new(),
        },
    ));
    Ok(Plan::Ready(Arc::new(Document::Bounded {
        node: document.root(),
        document,
    })))
}
fn target(value: &ResidentTracePortTarget) -> Result<Plan, ()> {
    match value {
        ResidentTracePortTarget::Owned(value) => Ok(Plan::owned(value)),
        ResidentTracePortTarget::Rootless(value) => match value {
            ResidentSendTraceTarget::Pid(value) => Ok(pid(value)),
            ResidentSendTraceTarget::Alias(value) => {
                Ok(Plan::Ready(Arc::new(Document::Reference(value.clone()))))
            }
            ResidentSendTraceTarget::Port(value) => port(value),
            ResidentSendTraceTarget::Registered(value) => Ok(named_atom(value)),
            ResidentSendTraceTarget::RegisteredAtNode { name, node } => {
                Ok(Plan::Tuple(fields([named_atom(name), named_atom(node)])?))
            }
        },
    }
}

/// Owns every original event source until guard-free callback cleanup.
/// Construction only retains sources; bounded projection starts in `resume`.
pub(crate) struct SelectedTracerEventDocumentSession {
    state: OwnedTerm,
    parts: ResidentTracePortParts,
    flags: u32,
    scheduler_id: u32,
    plans: Option<[Plan; 5]>,
    arguments: Option<([Doc; 3], [Doc; 5])>,
}

impl SelectedTracerEventDocumentSession {
    pub(crate) fn new(
        state: OwnedTerm,
        parts: ResidentTracePortParts,
        flags: u32,
        scheduler_id: u32,
    ) -> Self {
        Self {
            state,
            parts,
            flags,
            scheduler_id,
            plans: None,
            arguments: None,
        }
    }

    /// Optional callback family names for this exact retained event.
    /// Mandatory `enabled/3` and `trace/5` are selected only when the current
    /// loaded NIF generation omits the corresponding optional callback.
    pub(crate) fn event_kind(&self) -> (&'static str, &'static str) {
        match &self.parts {
            ResidentTracePortParts::PortSchedule { .. } => {
                ("enabled_running_ports", "trace_running_ports")
            }
            ResidentTracePortParts::PortProcessEvent { .. }
            | ResidentTracePortParts::PortNameEvent { .. }
            | ResidentTracePortParts::PortOpen { .. }
            | ResidentTracePortParts::PortClosed { .. } => ("enabled_ports", "trace_ports"),
            ResidentTracePortParts::PortSendConnected { .. }
            | ResidentTracePortParts::PortSendClosed { .. }
            | ResidentTracePortParts::PortSendMessage { .. } => ("enabled_send", "trace_send"),
            ResidentTracePortParts::Send {
                operation: ResidentSendTraceOperation::Receive,
                ..
            }
            | ResidentTracePortParts::Receive { .. }
            | ResidentTracePortParts::PortReceive { .. } => ("enabled_receive", "trace_receive"),
            ResidentTracePortParts::Send { .. } => ("enabled_send", "trace_send"),
            ResidentTracePortParts::Call { .. }
            | ResidentTracePortParts::ReturnFrom { .. }
            | ResidentTracePortParts::ReturnTo { .. }
            | ResidentTracePortParts::ExceptionFrom { .. } => ("enabled_call", "trace_call"),
            ResidentTracePortParts::GarbageCollection { .. } => {
                ("enabled_garbage_collection", "trace_garbage_collection")
            }
            ResidentTracePortParts::Schedule { .. } => {
                ("enabled_running_procs", "trace_running_procs")
            }
            ResidentTracePortParts::Spawn { .. }
            | ResidentTracePortParts::Relationship { .. }
            | ResidentTracePortParts::Name { .. }
            | ResidentTracePortParts::Exit { .. } => ("enabled_procs", "trace_procs"),
        }
    }

    pub(crate) fn arguments(&self) -> Option<(&[Doc; 3], &[Doc; 5])> {
        self.arguments
            .as_ref()
            .map(|(enabled, trace)| (enabled, trace))
    }

    pub(crate) fn resume(
        &mut self,
        budget: usize,
    ) -> Result<SelectedTracerEventDocumentProgress, SelectedTracerEventDocumentFailure> {
        if budget == 0 {
            return Err(SelectedTracerEventDocumentFailure::EmptyBudget);
        }
        if self.arguments.is_some() {
            return Ok(SelectedTracerEventDocumentProgress::Ready { work: 0 });
        }
        let mut remaining = budget;
        if self.plans.is_none() {
            match self.prepare_plans() {
                Ok(plans) => self.plans = Some(plans),
                Err(()) => return Ok(SelectedTracerEventDocumentProgress::Pending { work: 0 }),
            }
            remaining -= 1;
        }
        let plans = self
            .plans
            .as_mut()
            .expect("prepared event roles remain owned");
        for plan in plans.iter_mut() {
            if !plan.advance(&mut remaining)? {
                return Ok(SelectedTracerEventDocumentProgress::Pending {
                    work: budget - remaining,
                });
            }
        }
        if remaining == 0 {
            return Ok(SelectedTracerEventDocumentProgress::Pending { work: budget });
        }
        let result = (|| -> Result<[Doc; 5], ()> {
            Ok([
                plans[0].finish()?,
                plans[1].finish()?,
                plans[2].finish()?,
                plans[3].finish()?,
                plans[4].finish()?,
            ])
        })();
        let Ok(trace) = result else {
            return Ok(SelectedTracerEventDocumentProgress::Pending {
                work: budget - remaining,
            });
        };
        let enabled = [
            Arc::clone(&trace[0]),
            Arc::clone(&trace[1]),
            Arc::clone(&trace[2]),
        ];
        self.arguments = Some((enabled, trace));
        Ok(SelectedTracerEventDocumentProgress::Ready {
            work: budget - remaining + 1,
        })
    }

    fn prepare_plans(&self) -> Result<[Plan; 5], ()> {
        let (tag, tracee, message, extra, result) = match &self.parts {
            ResidentTracePortParts::PortProcessEvent {
                tracee,
                operation,
                peer,
                ..
            } => (operation.as_str(), port(tracee)?, pid(peer), None, None),
            ResidentTracePortParts::PortSchedule {
                tracee,
                operation,
                location,
                ..
            } => {
                let location = match location {
                    dreamvm_process::inbox::ResidentPortScheduleWhere::Operation(operation) => {
                        named_atom(operation)
                    }
                    dreamvm_process::inbox::ResidentPortScheduleWhere::Queued => integer(0),
                };
                (operation.as_str(), port(tracee)?, location, None, None)
            }
            ResidentTracePortParts::PortNameEvent {
                tracee,
                operation,
                name,
                ..
            } => (
                operation.as_str(),
                port(tracee)?,
                named_atom(name),
                None,
                None,
            ),
            ResidentTracePortParts::PortSendConnected {
                tracee, receiver, ..
            } => (
                "send",
                port(tracee)?,
                Plan::Tuple(fields([
                    port(tracee)?,
                    named_atom(&erly_symbols::Atom::known("connected")),
                ])?),
                Some(pid(receiver)),
                None,
            ),
            ResidentTracePortParts::PortSendMessage {
                tracee,
                receiver,
                message,
                recipient_exists,
                ..
            } => (
                if *recipient_exists {
                    "send"
                } else {
                    "send_to_non_existing_process"
                },
                port(tracee)?,
                Plan::owned(message),
                Some(pid(receiver)),
                None,
            ),
            ResidentTracePortParts::PortSendClosed {
                tracee, receiver, ..
            } => (
                "send",
                port(tracee)?,
                named_atom(&erly_symbols::Atom::known("closed")),
                Some(pid(receiver)),
                None,
            ),
            ResidentTracePortParts::PortOpen {
                tracee,
                owner,
                driver_name,
                ..
            } => (
                "open",
                port(tracee)?,
                pid(owner),
                Some(named_atom(driver_name)),
                None,
            ),
            ResidentTracePortParts::PortClosed { tracee, reason, .. } => {
                ("closed", port(tracee)?, Plan::owned(reason), None, None)
            }
            ResidentTracePortParts::PortReceive {
                tracee, message, ..
            } => ("receive", port(tracee)?, Plan::owned(message), None, None),
            ResidentTracePortParts::Spawn {
                spawned,
                tracee,
                child,
                module,
                function,
                arguments,
                ..
            } => (
                if *spawned { "spawned" } else { "spawn" },
                pid(tracee),
                pid(child),
                Some(mfa(module, function, Plan::owned(arguments))?),
                None,
            ),
            ResidentTracePortParts::GarbageCollection {
                tracee,
                major,
                start,
                info,
                ..
            } => {
                let tag = match (*major, *start) {
                    (true, true) => "gc_major_start",
                    (true, false) => "gc_major_end",
                    (false, true) => "gc_minor_start",
                    (false, false) => "gc_minor_end",
                };
                let mut rows = Vec::new();
                rows.try_reserve_exact(ResidentGcTraceInfo::KEYS.len())
                    .map_err(|_| ())?;
                for (key, value) in ResidentGcTraceInfo::KEYS.iter().zip(info.values) {
                    rows.push(Plan::Tuple(fields([atom(key), integer(value)])?));
                }
                (tag, pid(tracee), Plan::List(rows), None, None)
            }
            ResidentTracePortParts::Schedule {
                tracee,
                operation,
                mfa: current,
                ..
            } => {
                let message = match current {
                    Some((module, function, arity)) => {
                        mfa(module, function, integer(*arity as usize))?
                    }
                    None => integer(0),
                };
                (operation.atom_name(), pid(tracee), message, None, None)
            }
            ResidentTracePortParts::Relationship {
                tracee,
                operation,
                target,
                ..
            } => {
                let message = match target {
                    ResidentRelationshipTraceTarget::Pid(value) => pid(value),
                    ResidentRelationshipTraceTarget::Owned(value) => Plan::owned(value),
                };
                (operation.atom_name(), pid(tracee), message, None, None)
            }
            ResidentTracePortParts::Name {
                tracee,
                name,
                registered,
                ..
            } => (
                if *registered {
                    "register"
                } else {
                    "unregister"
                },
                pid(tracee),
                named_atom(name),
                None,
                None,
            ),
            ResidentTracePortParts::Exit { tracee, reason, .. } => {
                ("exit", pid(tracee), Plan::owned(reason), None, None)
            }
            ResidentTracePortParts::Call {
                tracee,
                module,
                function,
                arity,
                arguments,
                result,
                ..
            } => {
                let last = arguments
                    .as_ref()
                    .map_or_else(|| integer(*arity as usize), Plan::owned);
                (
                    "call",
                    pid(tracee),
                    mfa(module, function, last)?,
                    None,
                    result
                        .as_ref()
                        .filter(|value| {
                            value
                                .as_portable_atom()
                                .is_none_or(|value| value.as_str() != "true")
                        })
                        .map(Plan::owned),
                )
            }
            ResidentTracePortParts::ReturnFrom {
                tracee,
                module,
                function,
                arity,
                value,
                ..
            } => (
                "return_from",
                pid(tracee),
                mfa(module, function, integer(*arity as usize))?,
                Some(Plan::owned(value)),
                None,
            ),
            ResidentTracePortParts::ReturnTo {
                tracee,
                module,
                function,
                arity,
                ..
            } => (
                "return_to",
                pid(tracee),
                mfa(module, function, integer(*arity as usize))?,
                None,
                None,
            ),
            ResidentTracePortParts::ExceptionFrom {
                tracee,
                module,
                function,
                arity,
                class,
                value,
                ..
            } => {
                let class = match class {
                    dreamvm_error::Class::Error => "error",
                    dreamvm_error::Class::Exit => "exit",
                    dreamvm_error::Class::Throw => "throw",
                };
                (
                    "exception_from",
                    pid(tracee),
                    mfa(module, function, integer(*arity as usize))?,
                    Some(Plan::Tuple(fields([atom(class), Plan::owned(value)])?)),
                    None,
                )
            }
            ResidentTracePortParts::Send {
                tracee,
                message,
                target: destination,
                operation,
                match_spec_result,
                ..
            } => {
                let tag = match operation {
                    ResidentSendTraceOperation::Send => "send",
                    ResidentSendTraceOperation::SendToNonExistingProcess => {
                        "send_to_non_existing_process"
                    }
                    ResidentSendTraceOperation::Receive => "receive",
                };
                (
                    tag,
                    pid(tracee),
                    Plan::owned(message),
                    Some(target(destination)?),
                    match_spec_result.as_ref().map(Plan::owned),
                )
            }
            ResidentTracePortParts::Receive {
                tracee,
                message,
                match_spec_result,
                ..
            } => (
                "receive",
                pid(tracee),
                Plan::owned(message),
                None,
                match_spec_result.as_ref().map(Plan::owned),
            ),
        };
        let mut options = Vec::new();
        options.try_reserve_exact(4).map_err(|_| ())?;
        if let Some(extra) = extra {
            options.push((atom("extra"), extra));
        }
        if let Some(result) = result {
            options.push((atom("match_spec_result"), result));
        }
        if self.flags & dreamvm_trace::flags::TRACE_SCHED_NO != 0 {
            options.push((atom("scheduler_id"), integer(self.scheduler_id as usize)));
        }
        let timestamp = match dreamvm_trace::flags::ts_type(self.flags) {
            dreamvm_trace::flags::TRACE_TS_NOW => Some("timestamp"),
            dreamvm_trace::flags::TRACE_TS_MONOTONIC => Some("monotonic"),
            dreamvm_trace::flags::TRACE_TS_STRICT_MONOTONIC => Some("strict_monotonic"),
            _ => None,
        };
        if let Some(timestamp) = timestamp {
            options.push((atom("timestamp"), atom(timestamp)));
        }
        Ok([
            atom(tag),
            Plan::owned(&self.state),
            tracee,
            message,
            Plan::Map(options),
        ])
    }
}
