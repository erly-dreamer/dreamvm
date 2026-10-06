//! Native `os_mon` workers hosted as ordinary supervised BEAM processes.
//!
//! OTP's workers normally delegate to bundled port programs. DREAM reads the
//! Linux kernel interfaces directly, but keeps the visible worker lifecycle,
//! registered names, cached samples, timers, and `alarm_handler` protocol.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use dreamvm_bif_os_mon::{
    CpuStat, DiskUsage, cpu_sup_util_for_process, disksup_disk_data_from, disksup_disk_info_from,
    disksup_disk_info_path_from, enumerate_local_disks_cancellable, memory_total_alloc_bytes,
    memsup_system_memory_data, read_loadavg, statvfs_usage, sunify,
};
use dreamvm_resources::os_monitor::{OsMonitorConfig, OsMonitorState};
use dreamvm_term::Ref as DreamRef;
use erly_etf::Term as EtfTerm;
use erly_symbols::{Atom, Pid, Ref as ErlRef};

use crate::raw_gen_server::{
    Call, CallReply, CastReply, Context, ContinueReply, GenServer, InfoReply, ReplyTo,
};

fn prepare_worker<G: GenServer>(
    arguments: dreamvm_term::OwnedTerm,
    name: Atom,
    runtime: &tokio::runtime::Handle,
) -> Result<
    crate::gen_supervisor_host::PlannedChild,
    dreamvm_sched::SelectedNativeChildFactoryRefusal,
> {
    use dreamvm_sched::{SelectedNativeChildFactoryRefusal, SelectedNativeChildFactoryRefusalKind};
    use dreamvm_term::{
        OwnedTermBoundedVisitEvent, OwnedTermBoundedVisitor, OwnedTermVisitCursor,
        OwnedTermVisitCursorProgress, OwnedTermVisitCursorRejection,
    };
    struct NilArguments;
    impl OwnedTermBoundedVisitor for NilArguments {
        type Error = bool;
        fn visit(&mut self, event: OwnedTermBoundedVisitEvent) -> Result<(), bool> {
            Err(matches!(event, OwnedTermBoundedVisitEvent::Nil))
        }
    }
    let mut cursor = OwnedTermVisitCursor::new(arguments.clone());
    loop {
        match cursor.resume(&mut NilArguments, 1) {
            Err(failure) => match failure.rejection {
                OwnedTermVisitCursorRejection::Visitor(true) => break,
                OwnedTermVisitCursorRejection::Storage => {
                    return Err(SelectedNativeChildFactoryRefusal {
                        arguments,
                        kind: SelectedNativeChildFactoryRefusalKind::Storage,
                    });
                }
                _ => {
                    return Err(SelectedNativeChildFactoryRefusal {
                        arguments,
                        kind: SelectedNativeChildFactoryRefusalKind::Badarg,
                    });
                }
            },
            Ok(OwnedTermVisitCursorProgress::NeedCapacity { required, .. }) => {
                if cursor.reserve_work_capacity(required).is_err() {
                    return Err(SelectedNativeChildFactoryRefusal {
                        arguments,
                        kind: SelectedNativeChildFactoryRefusalKind::Storage,
                    });
                }
            }
            Ok(OwnedTermVisitCursorProgress::Pending { .. }) => {}
            _ => {
                return Err(SelectedNativeChildFactoryRefusal {
                    arguments,
                    kind: SelectedNativeChildFactoryRefusalKind::Badarg,
                });
            }
        }
    }
    Ok(crate::ServiceSpec::gen_server::<G>(EtfTerm::Nil)
        .registered(name)
        .start(runtime))
}

inventory::submit! {
    crate::CompiledNativeChildRegistration {
        name: "dreamvm_os_mon_cpu_sup", prepare: prepare_worker::<CpuSup>,
    }
}
inventory::submit! {
    crate::CompiledNativeChildRegistration {
        name: "dreamvm_os_mon_memsup", prepare: prepare_worker::<MemSup>,
    }
}
inventory::submit! {
    crate::CompiledNativeChildRegistration {
        name: "dreamvm_os_mon_disksup", prepare: prepare_worker::<DiskSup>,
    }
}

fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).expect("os_mon atoms are valid UTF-8")
}

fn atom_term(name: &str) -> EtfTerm {
    EtfTerm::Atom(atom(name))
}

fn tuple(items: impl Into<Vec<EtfTerm>>) -> EtfTerm {
    EtfTerm::Tuple(items.into())
}

fn list(items: Vec<EtfTerm>) -> EtfTerm {
    if items.is_empty() {
        EtfTerm::Nil
    } else {
        EtfTerm::List {
            elements: items,
            tail: Box::new(EtfTerm::Nil),
        }
    }
}

fn charlist(value: &str) -> EtfTerm {
    list(value.bytes().map(EtfTerm::SmallInteger).collect())
}

fn integer(value: u64) -> EtfTerm {
    if let Ok(value) = u8::try_from(value) {
        EtfTerm::SmallInteger(value)
    } else if let Ok(value) = i32::try_from(value) {
        EtfTerm::Integer(value)
    } else {
        let bytes = value.to_le_bytes();
        let used = bytes
            .iter()
            .rposition(|byte| *byte != 0)
            .map_or(0, |index| index + 1);
        EtfTerm::BigInt(erly_etf::BigInt {
            sign: erly_etf::Sign::Positive,
            digits: bytes[..used].to_vec(),
        })
    }
}

fn signed_integer(value: i64) -> EtfTerm {
    if let Ok(value) = i32::try_from(value) {
        EtfTerm::Integer(value)
    } else if value >= 0 {
        integer(value as u64)
    } else {
        let magnitude = value.unsigned_abs();
        let bytes = magnitude.to_le_bytes();
        let used = bytes
            .iter()
            .rposition(|byte| *byte != 0)
            .map_or(0, |index| index + 1);
        EtfTerm::BigInt(erly_etf::BigInt {
            sign: erly_etf::Sign::Negative,
            digits: bytes[..used].to_vec(),
        })
    }
}

fn as_u64(term: &EtfTerm) -> Option<u64> {
    erly_etf::term_to_u64(term)
}

fn as_f64(term: &EtfTerm) -> Option<f64> {
    match term {
        EtfTerm::SmallInteger(value) => Some(f64::from(*value)),
        EtfTerm::Integer(value) => Some(f64::from(*value)),
        EtfTerm::Float(value) => Some(value.value()),
        _ => None,
    }
}

fn disk_interval_ms(term: &EtfTerm) -> Option<u64> {
    if let Some(minutes) = as_u64(term) {
        return minutes.checked_mul(60_000).filter(|value| *value > 0);
    }
    let EtfTerm::Tuple(parts) = term else {
        return None;
    };
    let [unit, time] = parts.as_slice() else {
        return None;
    };
    let time = as_u64(time)?;
    let units_per_second = match unit {
        EtfTerm::Atom(unit) => match unit.as_str() {
            "native" | "perf_counter" | "nanosecond" | "nano_seconds" => 1_000_000_000,
            "second" | "seconds" => 1,
            "millisecond" | "milli_seconds" => 1_000,
            "microsecond" | "micro_seconds" => 1_000_000,
            _ => return None,
        },
        _ => as_u64(unit).filter(|value| *value > 0)?,
    };
    time.checked_mul(1_000)?
        .checked_div(units_per_second)
        .filter(|value| *value > 0)
}

fn normal() -> EtfTerm {
    atom_term("normal")
}

fn bad_request(request: EtfTerm) -> EtfTerm {
    tuple(vec![atom_term("bad_request"), request])
}

fn arm_next(context: &mut Context<'_>, after_ms: u64, message: EtfTerm) -> Option<DreamRef> {
    context
        .send_after(
            EtfTerm::Pid(context.self_pid().clone()),
            after_ms.max(1),
            message,
        )
        .ok()
}

fn notify_alarm(context: &mut Context<'_>, action: &str, payload: EtfTerm) {
    let event = tuple(vec![atom_term(action), payload]);
    let _ = context.send(
        atom_term("alarm_handler"),
        tuple(vec![atom_term("notify"), event]),
    );
}

fn set_alarm(context: &mut Context<'_>, id: EtfTerm, description: EtfTerm) {
    notify_alarm(context, "set_alarm", tuple(vec![id, description]));
}

fn clear_alarm(context: &mut Context<'_>, id: EtfTerm) {
    notify_alarm(context, "clear_alarm", id);
}

fn disk_config(monitor: &OsMonitorState) -> (u64, i64) {
    (
        monitor
            .disksup_check_interval_ms()
            .to_string()
            .parse::<u64>()
            .unwrap_or(u64::MAX),
        monitor.disksup_almost_full_percent(),
    )
}

fn mem_config(monitor: &OsMonitorState) -> (bool, u64, u64, f64, f64) {
    (
        monitor.memsup_system_only(),
        monitor
            .memsup_check_interval_ms()
            .to_string()
            .parse::<u64>()
            .unwrap_or(u64::MAX),
        monitor
            .memsup_helper_timeout_seconds()
            .to_string()
            .parse::<u64>()
            .unwrap_or(u64::MAX / 1_000),
        monitor.sysmem_high_watermark(),
        monitor.procmem_high_watermark(),
    )
}

// cpu_sup

pub(crate) struct CpuSup;

struct CpuClient {
    previous: Arc<[CpuStat]>,
    monitor_ref: DreamRef,
}

pub(crate) struct CpuState {
    clients: HashMap<Pid, CpuClient>,
}

impl GenServer for CpuSup {
    type State = CpuState;

    fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
        Ok(CpuState {
            clients: HashMap::new(),
        })
    }

    fn handle_call(
        mut state: Self::State,
        call: Call,
        context: &mut Context<'_>,
    ) -> CallReply<Self::State> {
        let request = call.request.clone();
        if let Ok(command) = erly_etf::decode_string(&request) {
            let load = || read_loadavg().ok();
            let reply = match command.as_str() {
                "n" => integer(load().map_or(0, |sample| sample.total)),
                "1" => signed_integer(load().map_or(0, |sample| sunify(sample.load1))),
                "5" => signed_integer(load().map_or(0, |sample| sunify(sample.load5))),
                "f" => signed_integer(load().map_or(0, |sample| sunify(sample.load15))),
                "p" => signed_integer(4711),
                "q" => return call.stop(atom_term("ok"), normal(), state),
                _ => return call.stop(atom_term("ok"), bad_request(request), state),
            };
            return call.reply(reply, state);
        }

        let EtfTerm::Tuple(parts) = &request else {
            return call.stop(atom_term("ok"), bad_request(request), state);
        };
        let [command, detailed, per_cpu] = parts.as_slice() else {
            return call.stop(atom_term("ok"), bad_request(request), state);
        };
        let Ok(command) = erly_etf::decode_string(command) else {
            return call.stop(atom_term("ok"), bad_request(request), state);
        };
        if command != "u" {
            return call.stop(atom_term("ok"), bad_request(request), state);
        }
        let detailed = matches!(detailed, EtfTerm::Atom(value) if value.as_str() == "true");
        let per_cpu = matches!(per_cpu, EtfTerm::Atom(value) if value.as_str() == "true");
        let options = list(
            [
                detailed.then(|| atom_term("detailed")),
                per_cpu.then(|| atom_term("per_cpu")),
            ]
            .into_iter()
            .flatten()
            .collect(),
        );
        if !state.clients.contains_key(&call.caller) {
            let Ok(monitor_ref) = context.monitor(call.caller.clone()) else {
                return call.stop(atom_term("ok"), atom_term("vm_stopped"), state);
            };
            state.clients.insert(
                call.caller.clone(),
                CpuClient {
                    previous: Arc::from([]),
                    monitor_ref,
                },
            );
        }
        let previous = &mut state
            .clients
            .get_mut(&call.caller)
            .expect("caller was inserted above")
            .previous;
        let reply = cpu_sup_util_for_process(Some(&options), previous).unwrap_or_else(|_| {
            tuple(vec![
                atom_term("all"),
                signed_integer(0),
                signed_integer(0),
                EtfTerm::Nil,
            ])
        });
        call.reply(reply, state)
    }

    fn handle_cast(
        state: Self::State,
        _msg: EtfTerm,
        _context: &mut Context<'_>,
    ) -> CastReply<Self::State> {
        CastReply::Continue { state }
    }

    fn handle_info(
        mut state: Self::State,
        msg: EtfTerm,
        _context: &mut Context<'_>,
    ) -> InfoReply<Self::State> {
        if let Some((reference, pid)) = down_process(&msg)
            && state
                .clients
                .get(pid)
                .is_some_and(|client| client.monitor_ref.to_erly() == *reference)
        {
            state.clients.remove(pid);
        }
        InfoReply::Continue { state }
    }
}

fn down_process(message: &EtfTerm) -> Option<(&ErlRef, &Pid)> {
    let EtfTerm::Tuple(parts) = message else {
        return None;
    };
    let [
        EtfTerm::Atom(tag),
        EtfTerm::Reference(reference),
        EtfTerm::Atom(kind),
        EtfTerm::Pid(pid),
        _reason,
    ] = parts.as_slice()
    else {
        return None;
    };
    (tag.as_str() == "DOWN" && kind.as_str() == "process").then_some((reference, pid))
}

// disksup

pub(crate) struct DiskSup;

pub(crate) struct DiskState {
    interval_ms: u64,
    threshold_percent: i64,
    cached: EtfTerm,
    timer: Option<DreamRef>,
    active_alarms: HashSet<String>,
    collecting: bool,
    /// `get_disk_data` callers that arrived while a scan was in flight.
    ///
    /// OTP scans inside `handle_info(timeout, ...)`, which blocks the disksup
    /// gen_server for its whole duration (`disksup.erl:265-303` ends `init/1`
    /// with `self() ! timeout`, so the first scan is already ahead of any
    /// external call in the mailbox). A caller therefore never observes the
    /// pre-scan sample: it waits, and is answered with the sample the scan
    /// produced. DREAM runs the scan on the blocking pool, so without this
    /// queue the service would answer from `cached` while the scan is still
    /// running and answer differently a moment later, two consecutive reads
    /// disagreeing where OTP guarantees they cannot.
    pending: Vec<ReplyTo>,
}

impl DiskState {
    fn start_collection(mut self, context: &mut Context<'_>) -> Self {
        if self.collecting {
            return self;
        }
        if let Some(timer) = self.timer.take() {
            let _ = context.cancel_timer(&timer);
        }
        let (interval_ms, threshold_percent) = disk_config(context.os_monitor_state());
        self.interval_ms = interval_ms;
        self.threshold_percent = threshold_percent;
        let admitted = context.spawn_blocking_message(
            "disksup collection",
            |cancel| enumerate_local_disks_cancellable(&cancel),
            |disks| disk_collection_message(disks.unwrap_or_default()),
        );
        if admitted.is_ok() {
            self.collecting = true;
            self
        } else {
            self.finish_collection(disksup_disk_data_from(&[]), Vec::new(), context)
        }
    }

    fn finish_collection(
        mut self,
        cached: EtfTerm,
        usages: Vec<(String, u64)>,
        context: &mut Context<'_>,
    ) -> Self {
        let (interval_ms, threshold_percent) = disk_config(context.os_monitor_state());
        self.interval_ms = interval_ms;
        self.threshold_percent = threshold_percent;
        let full: HashSet<String> = usages
            .into_iter()
            .filter(|(_, capacity)| *capacity >= self.threshold_percent.max(0) as u64)
            .map(|(mount, _)| mount)
            .collect();

        for mount in full.difference(&self.active_alarms) {
            set_alarm(
                context,
                tuple(vec![atom_term("disk_almost_full"), charlist(mount)]),
                EtfTerm::Nil,
            );
        }
        for mount in self.active_alarms.difference(&full) {
            clear_alarm(
                context,
                tuple(vec![atom_term("disk_almost_full"), charlist(mount)]),
            );
        }
        self.active_alarms = full;
        self.cached = cached;
        self.collecting = false;
        // Answer everyone who blocked on the scan with the sample it produced,
        // which is what they would have got from OTP's serialised gen_server.
        for pending in self.pending.drain(..) {
            let _ = pending.reply(self.cached.clone());
        }
        self.timer = arm_next(context, self.interval_ms, atom_term("timeout"));
        self
    }
}

fn disk_collection_message(disks: Vec<DiskUsage>) -> EtfTerm {
    let cached = disksup_disk_data_from(&disks);
    let usages = list(
        disks
            .into_iter()
            .map(|disk| tuple(vec![charlist(&disk.id), integer(disk.capacity)]))
            .collect(),
    );
    tuple(vec![
        atom_term("$dreamvm_disksup_collection"),
        cached,
        usages,
    ])
}

fn disk_collection_result(message: &EtfTerm) -> Option<(EtfTerm, Vec<(String, u64)>)> {
    let EtfTerm::Tuple(parts) = message else {
        return None;
    };
    let [EtfTerm::Atom(tag), cached, usages] = parts.as_slice() else {
        return None;
    };
    if tag.as_str() != "$dreamvm_disksup_collection" {
        return None;
    }
    let EtfTerm::List { elements, tail } = usages else {
        return None;
    };
    if !matches!(tail.as_ref(), EtfTerm::Nil) {
        return None;
    }
    let mut decoded = Vec::with_capacity(elements.len());
    for usage in elements {
        let EtfTerm::Tuple(parts) = usage else {
            return None;
        };
        let [mount, capacity] = parts.as_slice() else {
            return None;
        };
        decoded.push((
            erly_etf::decode_string(mount).ok()?,
            erly_etf::term_to_u64(capacity)?,
        ));
    }
    Some((cached.clone(), decoded))
}

impl GenServer for DiskSup {
    type State = DiskState;

    fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
        let config = OsMonitorConfig::default();
        Ok(DiskState {
            interval_ms: config
                .disksup_check_interval_ms
                .to_string()
                .parse::<u64>()
                .expect("default disksup interval fits u64"),
            threshold_percent: config.disksup_almost_full_percent,
            cached: disksup_disk_data_from(&[]),
            timer: None,
            active_alarms: HashSet::new(),
            collecting: false,
            pending: Vec::new(),
        })
    }

    fn init_continue(_state: &Self::State) -> Option<EtfTerm> {
        Some(atom_term("collect"))
    }

    fn handle_continue(
        state: Self::State,
        _msg: EtfTerm,
        context: &mut Context<'_>,
    ) -> ContinueReply<Self::State> {
        ContinueReply::NoReply {
            state: state.start_collection(context),
        }
    }

    fn handle_call(
        mut state: Self::State,
        call: Call,
        context: &mut Context<'_>,
    ) -> CallReply<Self::State> {
        let request = call.request.clone();
        let reply = match &request {
            EtfTerm::Atom(value) if value.as_str() == "get_disk_data" => {
                if state.collecting {
                    let (_, _, reply_to) = call.into_parts();
                    state.pending.push(reply_to);
                    return CallReply::Defer { state };
                }
                state.cached.clone()
            }
            EtfTerm::Atom(value) if value.as_str() == "get_disk_info" => {
                let (_, _, reply_to) = call.into_parts();
                let _ = context.spawn_blocking_reply(
                    "disksup get_disk_info",
                    reply_to,
                    |cancel| enumerate_local_disks_cancellable(&cancel),
                    |disks| disksup_disk_info_from(disks.as_deref().unwrap_or_default()),
                );
                return CallReply::Defer { state };
            }
            EtfTerm::Atom(value) if value.as_str() == "get_check_interval" => {
                integer(disk_config(context.os_monitor_state()).0)
            }
            EtfTerm::Atom(value) if value.as_str() == "get_almost_full_threshold" => {
                signed_integer(disk_config(context.os_monitor_state()).1)
            }
            EtfTerm::Tuple(parts)
                if parts.len() == 2
                    && matches!(&parts[0], EtfTerm::Atom(value) if value.as_str() == "get_disk_info") =>
            {
                let Ok(path) = erly_etf::decode_string(&parts[1]) else {
                    return call.stop(atom_term("ok"), bad_request(request), state);
                };
                let (_, _, reply_to) = call.into_parts();
                let worker_path = path.clone();
                let reply_path = path;
                let _ = context.spawn_blocking_reply(
                    "disksup get_disk_info path",
                    reply_to,
                    move |cancel| {
                        if cancel.is_cancelled() {
                            None
                        } else {
                            statvfs_usage(&worker_path).ok()
                        }
                    },
                    move |usage| {
                        disksup_disk_info_path_from(
                            &reply_path,
                            usage.as_ref().and_then(Option::as_ref),
                        )
                    },
                );
                return CallReply::Defer { state };
            }
            EtfTerm::Tuple(parts)
                if parts.len() == 2
                    && matches!(&parts[0], EtfTerm::Atom(value) if value.as_str() == "set_check_interval") =>
            {
                let Some(value) = disk_interval_ms(&parts[1]) else {
                    return call.stop(atom_term("ok"), bad_request(request), state);
                };
                state.interval_ms = value;
                context
                    .os_monitor_state()
                    .set_disksup_check_interval_ms(value.into());
                atom_term("ok")
            }
            EtfTerm::Tuple(parts)
                if parts.len() == 2
                    && matches!(&parts[0], EtfTerm::Atom(value) if value.as_str() == "set_almost_full_threshold") =>
            {
                let Some(value) = as_f64(&parts[1]).filter(|value| (0.0..=1.0).contains(value))
                else {
                    return call.stop(atom_term("ok"), bad_request(request), state);
                };
                state.threshold_percent = (value * 100.0).round() as i64;
                context
                    .os_monitor_state()
                    .set_disksup_almost_full_percent(state.threshold_percent);
                atom_term("ok")
            }
            EtfTerm::Tuple(parts)
                if parts.len() == 2
                    && matches!(&parts[0], EtfTerm::Atom(value) if value.as_str() == "set_threshold") =>
            {
                let Some(value) = as_u64(&parts[1]).and_then(|value| i64::try_from(value).ok())
                else {
                    return call.stop(atom_term("ok"), bad_request(request), state);
                };
                state.threshold_percent = value;
                context
                    .os_monitor_state()
                    .set_disksup_almost_full_percent(value);
                atom_term("ok")
            }
            _ => return call.stop(atom_term("ok"), bad_request(request), state),
        };
        call.reply(reply, state)
    }

    fn handle_cast(
        state: Self::State,
        _msg: EtfTerm,
        _context: &mut Context<'_>,
    ) -> CastReply<Self::State> {
        CastReply::Continue { state }
    }

    fn handle_info(
        state: Self::State,
        msg: EtfTerm,
        context: &mut Context<'_>,
    ) -> InfoReply<Self::State> {
        if matches!(msg, EtfTerm::Atom(ref value) if value.as_str() == "timeout") {
            InfoReply::Continue {
                state: state.start_collection(context),
            }
        } else if let Some((cached, usages)) = disk_collection_result(&msg) {
            InfoReply::Continue {
                state: state.finish_collection(cached, usages, context),
            }
        } else {
            InfoReply::Continue { state }
        }
    }

    fn terminate(_reason: EtfTerm, state: Self::State, context: &mut Context<'_>) {
        if let Some(timer) = state.timer {
            let _ = context.cancel_timer(&timer);
        }
        for mount in state.active_alarms {
            clear_alarm(
                context,
                tuple(vec![atom_term("disk_almost_full"), charlist(&mount)]),
            );
        }
    }
}

// memsup

pub(crate) struct MemSup;

pub(crate) struct MemState {
    system_only: bool,
    interval_ms: u64,
    helper_timeout_seconds: u64,
    system_watermark: f64,
    process_watermark: f64,
    cached: Option<EtfTerm>,
    timer: Option<DreamRef>,
    pending: Vec<ReplyTo>,
    collecting: bool,
    sample: Option<(i64, i64)>,
    system_alarm: bool,
    process_alarm: bool,
}

impl MemState {
    fn start_collection(mut self, context: &mut Context<'_>) -> Result<Self, (EtfTerm, Self)> {
        if self.collecting {
            return Ok(self);
        }
        if let Some(timer) = self.timer.take() {
            let _ = context.cancel_timer(&timer);
        }
        let (system_only, interval_ms, helper_timeout_seconds, system_watermark, process_watermark) =
            mem_config(context.os_monitor_state());
        self.system_only = system_only;
        self.interval_ms = interval_ms;
        self.helper_timeout_seconds = helper_timeout_seconds;
        self.system_watermark = system_watermark;
        self.process_watermark = process_watermark;
        self.sample = Some(memory_total_alloc_bytes().unwrap_or((0, 0)));
        self.collecting = true;
        if self.system_only {
            Ok(self.finish_collection(atom_term("undefined"), context))
        } else {
            if context
                .request_largest_process_memory(atom_term("$dreamvm_os_mon_largest_process"))
                .is_err()
            {
                return Err((
                    tuple(vec![atom_term("error"), atom_term("scheduler_stopped")]),
                    self,
                ));
            }
            Ok(self)
        }
    }

    fn finish_collection(mut self, worst: EtfTerm, context: &mut Context<'_>) -> Self {
        let (total, allocated) = self.sample.take().unwrap_or((0, 0));
        let system_high = total > 0 && allocated as f64 > self.system_watermark * total as f64;
        if system_high != self.system_alarm {
            if system_high {
                set_alarm(
                    context,
                    atom_term("system_memory_high_watermark"),
                    EtfTerm::Nil,
                );
            } else {
                clear_alarm(context, atom_term("system_memory_high_watermark"));
            }
            self.system_alarm = system_high;
        }

        let process_high = match &worst {
            EtfTerm::Tuple(parts) if parts.len() == 2 => as_u64(&parts[1]).is_some_and(|bytes| {
                total > 0 && bytes as f64 > self.process_watermark * total as f64
            }),
            _ => false,
        };
        if process_high != self.process_alarm {
            if process_high {
                let description = match &worst {
                    EtfTerm::Tuple(parts) => parts[0].clone(),
                    _ => atom_term("undefined"),
                };
                set_alarm(
                    context,
                    atom_term("process_memory_high_watermark"),
                    description,
                );
            } else {
                clear_alarm(context, atom_term("process_memory_high_watermark"));
            }
            self.process_alarm = process_high;
        }

        let value = tuple(vec![
            signed_integer(total),
            signed_integer(allocated),
            worst,
        ]);
        for pending in self.pending.drain(..) {
            let _ = pending.reply(value.clone());
        }
        self.cached = Some(value);
        self.collecting = false;
        self.timer = arm_next(context, self.interval_ms, atom_term("time_to_collect"));
        self
    }
}

impl GenServer for MemSup {
    type State = MemState;

    fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
        let config = OsMonitorConfig::default();
        Ok(MemState {
            system_only: config.memsup_system_only,
            interval_ms: config
                .memsup_check_interval_ms
                .to_string()
                .parse::<u64>()
                .expect("default memsup interval fits u64"),
            helper_timeout_seconds: config
                .memsup_helper_timeout_seconds
                .to_string()
                .parse::<u64>()
                .expect("default helper timeout fits u64"),
            system_watermark: config.sysmem_high_watermark,
            process_watermark: config.procmem_high_watermark,
            cached: None,
            timer: None,
            pending: Vec::new(),
            collecting: false,
            sample: None,
            system_alarm: false,
            process_alarm: false,
        })
    }

    fn init_continue(_state: &Self::State) -> Option<EtfTerm> {
        Some(atom_term("collect"))
    }

    fn handle_continue(
        state: Self::State,
        _msg: EtfTerm,
        context: &mut Context<'_>,
    ) -> ContinueReply<Self::State> {
        match state.start_collection(context) {
            Ok(state) => ContinueReply::NoReply { state },
            Err((reason, state)) => ContinueReply::Stop { reason, state },
        }
    }

    fn handle_call(
        mut state: Self::State,
        call: Call,
        context: &mut Context<'_>,
    ) -> CallReply<Self::State> {
        let request = call.request.clone();
        let reply = match &request {
            EtfTerm::Atom(value) if value.as_str() == "get_memory_data" => {
                if let Some(value) = state.cached.clone() {
                    value
                } else {
                    let (_, _, reply_to) = call.into_parts();
                    state.pending.push(reply_to);
                    return match state.start_collection(context) {
                        Ok(state) => CallReply::Defer { state },
                        Err((reason, state)) => CallReply::StopNoReply { reason, state },
                    };
                }
            }
            EtfTerm::Atom(value) if value.as_str() == "get_system_memory_data" => {
                memsup_system_memory_data()
            }
            EtfTerm::Atom(value) if value.as_str() == "get_os_wordsize" => {
                integer(u64::from(usize::BITS))
            }
            EtfTerm::Atom(value) if value.as_str() == "get_check_interval" => {
                integer(mem_config(context.os_monitor_state()).1)
            }
            EtfTerm::Atom(value) if value.as_str() == "get_helper_timeout" => {
                integer(mem_config(context.os_monitor_state()).2)
            }
            EtfTerm::Atom(value) if value.as_str() == "get_sysmem_high_watermark" => {
                signed_integer(context.os_monitor_state().sysmem_high_watermark_percent())
            }
            EtfTerm::Atom(value) if value.as_str() == "get_procmem_high_watermark" => {
                signed_integer(context.os_monitor_state().procmem_high_watermark_percent())
            }
            EtfTerm::Tuple(parts)
                if parts.len() == 2
                    && matches!(&parts[0], EtfTerm::Atom(value) if value.as_str() == "set_check_interval") =>
            {
                let Some(value) = as_u64(&parts[1]).filter(|value| *value > 0) else {
                    return call.stop(atom_term("ok"), bad_request(request), state);
                };
                state.interval_ms = value;
                context
                    .os_monitor_state()
                    .set_memsup_check_interval_ms(value.into());
                atom_term("ok")
            }
            EtfTerm::Tuple(parts)
                if parts.len() == 2
                    && matches!(&parts[0], EtfTerm::Atom(value) if value.as_str() == "set_helper_timeout") =>
            {
                let Some(value) = as_u64(&parts[1]).filter(|value| *value > 0) else {
                    return call.stop(atom_term("ok"), bad_request(request), state);
                };
                state.helper_timeout_seconds = value;
                context
                    .os_monitor_state()
                    .set_memsup_helper_timeout_seconds(value.into());
                atom_term("ok")
            }
            EtfTerm::Tuple(parts)
                if parts.len() == 2
                    && matches!(&parts[0], EtfTerm::Atom(value) if value.as_str() == "set_sysmem_high_watermark" || value.as_str() == "set_sys_hw") =>
            {
                let Some(value) = as_f64(&parts[1]).filter(|value| (0.0..=1.0).contains(value))
                else {
                    return call.stop(atom_term("ok"), bad_request(request), state);
                };
                state.system_watermark = value;
                context.os_monitor_state().set_sysmem_high_watermark(value);
                atom_term("ok")
            }
            EtfTerm::Tuple(parts)
                if parts.len() == 2
                    && matches!(&parts[0], EtfTerm::Atom(value) if value.as_str() == "set_procmem_high_watermark" || value.as_str() == "set_pid_hw") =>
            {
                let Some(value) = as_f64(&parts[1]).filter(|value| (0.0..=1.0).contains(value))
                else {
                    return call.stop(atom_term("ok"), bad_request(request), state);
                };
                state.process_watermark = value;
                context.os_monitor_state().set_procmem_high_watermark(value);
                atom_term("ok")
            }
            _ => return call.stop(atom_term("ok"), bad_request(request), state),
        };
        call.reply(reply, state)
    }

    fn handle_cast(
        state: Self::State,
        _msg: EtfTerm,
        _context: &mut Context<'_>,
    ) -> CastReply<Self::State> {
        CastReply::Continue { state }
    }

    fn handle_info(
        state: Self::State,
        msg: EtfTerm,
        context: &mut Context<'_>,
    ) -> InfoReply<Self::State> {
        if matches!(msg, EtfTerm::Atom(ref value) if value.as_str() == "time_to_collect") {
            return match state.start_collection(context) {
                Ok(state) => InfoReply::Continue { state },
                Err((reason, state)) => InfoReply::Stop { reason, state },
            };
        }
        let EtfTerm::Tuple(parts) = &msg else {
            return InfoReply::Continue { state };
        };
        if parts.len() == 2
            && matches!(&parts[0], EtfTerm::Atom(value) if value.as_str() == "$dreamvm_os_mon_largest_process")
        {
            if let EtfTerm::Tuple(failure) = &parts[1]
                && matches!(failure.as_slice(), [EtfTerm::Atom(tag), EtfTerm::Atom(_)] if tag.as_str() == "error")
            {
                return InfoReply::Stop {
                    reason: parts[1].clone(),
                    state,
                };
            }
            return InfoReply::Continue {
                state: state.finish_collection(parts[1].clone(), context),
            };
        }
        InfoReply::Continue { state }
    }

    fn terminate(_reason: EtfTerm, state: Self::State, context: &mut Context<'_>) {
        if let Some(timer) = state.timer {
            let _ = context.cancel_timer(&timer);
        }
        if state.system_alarm {
            clear_alarm(context, atom_term("system_memory_high_watermark"));
        }
        if state.process_alarm {
            clear_alarm(context, atom_term("process_memory_high_watermark"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_sup_commands_are_the_same_charlists_as_otp() {
        for command in ["n", "1", "5", "f", "p", "q", "u"] {
            assert_eq!(
                erly_etf::decode_string(&charlist(command)).unwrap(),
                command
            );
        }
    }

    #[test]
    fn cpu_sup_recognizes_process_down_messages() {
        let node = atom("nonode@nohost");
        let reference = ErlRef::new(node.clone(), 0, &[7, 0, 0]).unwrap();
        let pid = Pid::new(node, 42, 0, 0);
        let message = tuple(vec![
            atom_term("DOWN"),
            EtfTerm::Reference(reference.clone()),
            atom_term("process"),
            EtfTerm::Pid(pid.clone()),
            atom_term("normal"),
        ]);

        assert_eq!(down_process(&message), Some((&reference, &pid)));
        assert_eq!(down_process(&atom_term("DOWN")), None);
    }

    #[test]
    fn host_integer_preserves_timer_sized_values() {
        assert_eq!(as_u64(&integer(u64::MAX)), Some(u64::MAX));
    }

    #[test]
    fn disk_intervals_match_the_otp_direct_service_protocol() {
        assert_eq!(disk_interval_ms(&integer(3)), Some(180_000));
        assert_eq!(
            disk_interval_ms(&tuple(vec![atom_term("second"), integer(2)])),
            Some(2_000)
        );
        assert_eq!(
            disk_interval_ms(&tuple(vec![integer(100), integer(2)])),
            Some(20)
        );
        assert_eq!(disk_interval_ms(&integer(0)), None);
    }

    #[test]
    fn floats_accept_otp_configuration_numbers() {
        let ratio = EtfTerm::Float(erly_etf::EtfFloat::try_from(0.8).unwrap());
        assert_eq!(as_f64(&ratio), Some(0.8));
    }
}
