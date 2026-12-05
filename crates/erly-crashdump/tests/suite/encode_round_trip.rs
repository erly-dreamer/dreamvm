//! Round-trip fidelity tests for the `erl_crash.dump` encoder.
//!
//! Strategy: a hand-written OTP-format crash dump (covering every
//! section the encoder emits) is parsed via `erly_crashdump::from_bytes`
//! to get a `CrashDump`, encoded back to text via
//! `erly_crashdump::encode::encode`, then re-parsed. The two `CrashDump`
//! values must carry the same field values.
//!
//! This is a self-consistency proof: the encoder's output has to satisfy
//! this crate reader's per-section line grammar, or the second parse
//! loses fields and the assertions fail. It pins the local
//! projection's stability across parse -> encode -> parse. It is not by
//! itself a proof of compatibility with OTP-produced text; that fidelity
//! comes from the committed OTP-captured fixtures and the
//! `crashdump_viewer`-extracted oracle (`oracle.rs`, `realfixture.rs`)
//! plus the OTP source citations in the encoder.
//!
//! Pid / port equality is asserted on `id()` / `serial()` (the fields
//! the crashdump text format carries); the format omits the node atom
//! and the creation value, so a byte-exact pid round-trip is not the
//! contract.

use erly_crashdump::encode::{encode, encode_binary_body};
use erly_crashdump::{
    CrashDump, EtsTableEntry, MfaArgsKind, MonitorTarget, PortEntry, PortState, ProcessState,
    from_bytes,
};
use erly_symbols::{Atom, Port};

/// A hand-written OTP-format dump exercising header, memory, two
/// processes (one with a registered name, links, and monitors),
/// a port, an ETS table, three schedulers, distribution (local + a
/// visible peer), loaded modules, and atoms. The section headers and
/// line shapes follow OTP source (cited in the encoder).
const SAMPLE: &[u8] = b"\
=erl_crash_dump:0.5
Wed Jun 10 12:34:56 2026
Slogan: test crash from round_trip
System version: Erlang/OTP 28 [erts-16.2] [64-bit]
Taints: my_nif,my_driver
Atoms: 8
Calling Thread: scheduler:1
=memory
total: 123456
processes: 65536
processes_used: 60000
system: 57920
atom: 1024
binary: 2048
ets: 4096
=proc:<0.42.0>
State: Running
Name: my_server
Spawned as: gen_server:init_it/6
Last scheduled in for: erlang:apply/2
Last calls: send
'receive'
timeout
lists:map/2
Spawned by: <0.41.0>
Message queue length: 3
Number of heap fragments: 2
Heap fragment data: 128
Link list: [<0.41.0>, {to,<0.99.0>,#Ref<0.0.0.7>}, {to,{registered_worker,nonode@nohost},#Ref<0.0.0.8>}]
Reductions: 987654
Stack+heap: 2584
OldHeap: 6772
Heap unused: 100
OldHeap unused: 88
BinVHeap: 321
OldBinVHeap: 654
BinVHeap unused: 11
OldBinVHeap unused: overflow
Memory: 21000
Program counter: 0x00007f0000000000 (gen_server:loop/7 + 200)
Internal State: ACT_PRIO_NORMAL | ACTIVE
=proc:<0.43.0>
State: WaitingForFutureOtp
Spawned as: custom_worker:init_it([arg1, arg2])
Current call: custom_worker:loop/1
Message queue length: 0
Reductions: 12
Stack+heap: 233
=port:#Port<0.5>
State: CONNECTED|BINARY_IO
Connected: <0.42.7>
Links: <0.42.7> <0.43.9>
Task Flags: 0x12
Monitors: <0.77.3>
Suspended: <0.88.5>
Registered as: port_owner
Slot: 7
Input: 4096
Output: 8192
Queue: 64
Port Data: 123
Port controls forker process: forker
=ets:<0.42.0>
Table: my_table
Name: my_table
Objects: 17
Words: 512
Type: set
Protection: public
Compressed: false
Read Concurrency: true
=scheduler:1
Scheduler Sleep Info Aux Work: DELAYED_AW_WAKEUP
Run Queue Max Length: 0
Run Queue High Length: 0
Run Queue Normal Length: 1
Run Queue Low Length: 0
Run Queue Port Length: 0
Run Queue Flags: OUT_OF_WORK
Current Process: <0.42.0>
Current Process State: Running
Current Process Program counter: 0x00007f0000000001 (my_server:handle_call/3 + 16)
=scheduler:2
Scheduler Sleep Info Flags: SLEEPING | WAITING
Run Queue Max Length: 0
Run Queue High Length: 0
Run Queue Normal Length: 0
Run Queue Low Length: 0
Run Queue Port Length: 0
Run Queue Flags: OUT_OF_WORK
=scheduler:3
Scheduler Sleep Info Flags:
Scheduler Sleep Info Aux Work:
Current Port:
Run Queue Max Length: 0
Run Queue High Length: 0
Run Queue Normal Length: 0
Run Queue Low Length: 0
Run Queue Port Length: 0
Run Queue Flags:
Current Process:
=node:nonode@nohost
=visible_node:peer@host
Name: peer@host
=loaded_modules
Current code: 999000
Old code: 678
=mod:gen_server
Current size: 12345
Old size: 678
=mod:my_server
Current size: 4321
=atoms
nonode@nohost
my_server
gen_server
my_table
peer@host
registered_worker
custom_worker
name.with.dots
=end
";

/// Parse `SAMPLE` once; this is the baseline the round-tripped dump is
/// compared against.
fn baseline() -> CrashDump<'static> {
    from_bytes(SAMPLE).expect("hand-written sample dump must parse")
}

fn local_node() -> Atom {
    Atom::known("nonode@nohost")
}

fn port(id: u64) -> Port {
    Port::new(local_node(), id, 1)
}

#[test]
fn encoded_output_re_parses() {
    let first = baseline();
    let text = encode(&first);
    let second = from_bytes(text.as_bytes()).expect("encoder output must parse back");

    assert_eq!(first.header.slogan, second.header.slogan);
    assert_eq!(
        first.processes.processes.len(),
        second.processes.processes.len()
    );
    assert_eq!(first.ports.ports.len(), second.ports.ports.len());
    assert_eq!(
        first.ets_tables.tables.len(),
        second.ets_tables.tables.len()
    );
    assert_eq!(first.schedulers.len(), second.schedulers.len());
    assert_eq!(
        first.loaded_modules.modules.len(),
        second.loaded_modules.modules.len()
    );
    assert_eq!(first.atoms.atoms.len(), second.atoms.atoms.len());
    assert_eq!(first.is_truncated(), second.is_truncated());
}

/// `encode_to` writes the same text as `encode`, section by section, and a
/// writer error stops the encoding at that section.
#[test]
fn encode_to_streams_sections_and_stops_on_a_writer_error() {
    use erly_crashdump::encode::encode_to;

    struct Sink {
        out: Vec<u8>,
        writes: usize,
        fail_at: Option<usize>,
    }
    impl std::io::Write for Sink {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.writes += 1;
            if self.fail_at == Some(self.writes) {
                return Err(std::io::Error::other("sink full"));
            }
            self.out.extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let dump = baseline();
    let mut all = Sink {
        out: Vec::new(),
        writes: 0,
        fail_at: None,
    };
    encode_to(&dump, &mut all).unwrap();
    assert_eq!(all.out, encode(&dump).into_bytes());
    assert!(all.writes > 2, "one write per section: {}", all.writes);

    let mut failing = Sink {
        out: Vec::new(),
        writes: 0,
        fail_at: Some(2),
    };
    assert!(encode_to(&dump, &mut failing).is_err());
    assert_eq!(failing.writes, 2, "no section is written after the error");
    assert!(failing.out.starts_with(b"=erl_crash_dump:0.5\n"));
}

#[test]
fn header_round_trips() {
    let first = baseline();
    let text = encode(&first);
    let second = from_bytes(text.as_bytes()).unwrap();
    assert_eq!(first.header.dump_version, second.header.dump_version);
    assert_eq!(first.header.dump_version, "0.5");
    assert_eq!(first.header.created, second.header.created);
    assert_eq!(first.header.slogan, second.header.slogan);
    assert_eq!(first.header.system_version, second.header.system_version);
    assert_eq!(first.header.atom_count, second.header.atom_count);
    assert_eq!(
        first.header.triggering_thread,
        second.header.triggering_thread
    );
    assert_eq!(first.header.taints, second.header.taints);
    assert_eq!(first.header.atom_count, Some(8));
}

#[test]
fn memory_round_trips() {
    let first = baseline();
    let text = encode(&first);
    let second = from_bytes(text.as_bytes()).unwrap();
    assert_eq!(first.memory.total, second.memory.total);
    assert_eq!(first.memory.processes, second.memory.processes);
    assert_eq!(first.memory.processes_used, second.memory.processes_used);
    assert_eq!(first.memory.system, second.memory.system);
    assert_eq!(first.memory.atom, second.memory.atom);
    assert_eq!(first.memory.binary, second.memory.binary);
    assert_eq!(first.memory.ets, second.memory.ets);
    // The encoder omits absent (None) keys, so code (absent in SAMPLE)
    // stays None on both sides.
    assert_eq!(first.memory.code, second.memory.code);
    assert_eq!(first.memory.code, None);
}

#[test]
fn processes_round_trip() {
    let first = baseline();
    let text = encode(&first);
    let second = from_bytes(text.as_bytes()).unwrap();

    assert_eq!(
        first.processes.processes.len(),
        second.processes.processes.len(),
        "process count must survive the round-trip"
    );
    assert_eq!(first.processes.processes.len(), 2);

    let p0a = &first.processes.processes[0];
    let p0b = &second.processes.processes[0];
    assert_eq!(p0a.pid.id(), p0b.pid.id());
    assert_eq!(p0a.pid.serial(), p0b.pid.serial());
    assert_eq!(p0a.pid.id(), 42);
    assert_eq!(p0a.state, p0b.state);
    assert_eq!(
        p0a.registered_name.as_ref().map(|a| a.as_str().to_string()),
        p0b.registered_name.as_ref().map(|a| a.as_str().to_string())
    );
    assert_eq!(
        p0a.registered_name.as_ref().map(|a| a.as_str()),
        Some("my_server")
    );
    assert_eq!(p0a.message_queue_length, p0b.message_queue_length);
    assert_eq!(p0a.reductions, p0b.reductions);
    assert_eq!(p0a.heap_total_words, p0b.heap_total_words);
    assert_eq!(p0a.old_heap_words, p0b.old_heap_words);
    assert_eq!(p0a.heap_unused, p0b.heap_unused);
    assert_eq!(p0a.old_heap_unused, p0b.old_heap_unused);
    assert_eq!(p0a.old_heap_unused, Some(88));
    assert_eq!(p0a.bin_vheap, p0b.bin_vheap);
    assert_eq!(p0a.bin_vheap, Some(321));
    assert_eq!(p0a.old_bin_vheap, p0b.old_bin_vheap);
    assert_eq!(p0a.old_bin_vheap, Some(654));
    assert_eq!(p0a.memory_bytes, p0b.memory_bytes);
    assert_eq!(p0a.program_counter, p0b.program_counter);
    assert_eq!(p0a.internal_state, p0b.internal_state);
    assert_eq!(p0a.spawned_by, p0b.spawned_by);
    assert_eq!(p0a.heap_fragment_count, p0b.heap_fragment_count);
    assert_eq!(p0a.heap_fragment_count, Some(2));
    assert_eq!(p0a.heap_fragment_data, p0b.heap_fragment_data);
    assert_eq!(p0a.heap_fragment_data, Some(128));
    assert_eq!(p0a.bin_vheap_unused, p0b.bin_vheap_unused);
    assert_eq!(
        p0a.bin_vheap_unused,
        Some(erly_crashdump::VHeapUnused::Words(11))
    );
    assert_eq!(p0a.old_bin_vheap_unused, p0b.old_bin_vheap_unused);
    assert_eq!(
        p0a.old_bin_vheap_unused,
        Some(erly_crashdump::VHeapUnused::Overflow)
    );

    // Spawned-as MFA survives.
    let mfa_a = p0a.spawned_as.as_ref().expect("p0 has spawned_as");
    let mfa_b = p0b
        .spawned_as
        .as_ref()
        .expect("re-parsed p0 has spawned_as");
    assert_eq!(mfa_a.module.as_str(), mfa_b.module.as_str());
    assert_eq!(mfa_a.function.as_str(), mfa_b.function.as_str());
    assert_eq!(mfa_a.module.as_str(), "gen_server");
    assert_eq!(mfa_a.function.as_str(), "init_it");
    let scheduled_a = p0a
        .last_scheduled_in_for
        .as_ref()
        .expect("p0 has last_scheduled_in_for");
    let scheduled_b = p0b
        .last_scheduled_in_for
        .as_ref()
        .expect("re-parsed p0 has last_scheduled_in_for");
    assert_eq!(scheduled_a.module.as_str(), scheduled_b.module.as_str());
    assert_eq!(scheduled_a.function.as_str(), scheduled_b.function.as_str());
    assert_eq!(scheduled_a.module.as_str(), "erlang");
    assert_eq!(scheduled_a.function.as_str(), "apply");
    assert_eq!(p0a.last_calls.len(), p0b.last_calls.len());
    assert_eq!(p0a.last_calls.len(), 4);
    // The three built-in markers must survive on both parsed sides.
    assert!(matches!(p0a.last_calls[0], erly_crashdump::SavedCall::Send));
    assert!(matches!(p0b.last_calls[0], erly_crashdump::SavedCall::Send));
    assert!(matches!(
        p0a.last_calls[1],
        erly_crashdump::SavedCall::Receive
    ));
    assert!(matches!(
        p0b.last_calls[1],
        erly_crashdump::SavedCall::Receive
    ));
    assert!(matches!(
        p0a.last_calls[2],
        erly_crashdump::SavedCall::Timeout
    ));
    assert!(matches!(
        p0b.last_calls[2],
        erly_crashdump::SavedCall::Timeout
    ));
    match (&p0a.last_calls[3], &p0b.last_calls[3]) {
        (erly_crashdump::SavedCall::Mfa(a), erly_crashdump::SavedCall::Mfa(b)) => {
            assert_eq!(a.module.as_str(), b.module.as_str());
            assert_eq!(a.function.as_str(), b.function.as_str());
            assert_eq!(a.module.as_str(), "lists");
            assert_eq!(a.function.as_str(), "map");
        }
        other => panic!("expected MFA saved call on both sides, got {other:?}"),
    }

    // Links and the pid monitor survive, with full ordered identities.
    assert_eq!(p0a.links.len(), p0b.links.len());
    assert_eq!(p0a.links.len(), 1, "one plain link (<0.41.0>)");
    let link_ids = |links: &[erly_symbols::Pid]| -> Vec<(u32, u32)> {
        links.iter().map(|p| (p.id(), p.serial())).collect()
    };
    assert_eq!(link_ids(&p0a.links), link_ids(&p0b.links));
    assert_eq!(link_ids(&p0a.links), vec![(41, 0)]);
    assert_eq!(p0a.monitors.len(), p0b.monitors.len());
    assert_eq!(p0a.monitors.len(), 2, "pid monitor + name monitor");
    match (&p0a.monitors[0], &p0b.monitors[0]) {
        (erly_symbols::MonitorTarget::Pid(a), erly_symbols::MonitorTarget::Pid(b)) => {
            assert_eq!(a.id(), b.id());
            assert_eq!(a.id(), 99);
        }
        other => panic!("expected pid monitor on both sides, got {other:?}"),
    }
    match (&p0a.monitors[1], &p0b.monitors[1]) {
        (MonitorTarget::Name(a), MonitorTarget::Name(b)) => {
            assert_eq!(a.as_str(), b.as_str());
            assert_eq!(a.as_str(), "registered_worker");
        }
        other => panic!("expected name monitor on both sides, got {other:?}"),
    }

    let p1a = &first.processes.processes[1];
    let p1b = &second.processes.processes[1];
    assert_eq!(p1a.state, p1b.state);
    assert!(matches!(
        &p1a.state,
        ProcessState::Other(s) if s == "WaitingForFutureOtp"
    ));
    let mfa_a = p1a.spawned_as.as_ref().expect("p1 has spawned_as");
    let mfa_b = p1b
        .spawned_as
        .as_ref()
        .expect("re-parsed p1 has spawned_as");
    assert_eq!(mfa_a.module.as_str(), mfa_b.module.as_str());
    assert_eq!(mfa_a.function.as_str(), mfa_b.function.as_str());
    let current_a = p1a.current_call.as_ref().expect("p1 has current_call");
    let current_b = p1b
        .current_call
        .as_ref()
        .expect("re-parsed p1 has current_call");
    assert_eq!(current_a.module.as_str(), current_b.module.as_str());
    assert_eq!(current_a.function.as_str(), current_b.function.as_str());
    assert_eq!(current_a.module.as_str(), "custom_worker");
    assert_eq!(current_a.function.as_str(), "loop");
    match (&mfa_a.args, &mfa_b.args) {
        (MfaArgsKind::Source(a), MfaArgsKind::Source(b)) => {
            assert_eq!(*a, *b);
            assert_eq!(*a, "([arg1, arg2])");
        }
        other => panic!("expected source-form spawned_as on both sides, got {other:?}"),
    }
}

#[test]
fn ports_round_trip() {
    let first = baseline();
    let text = encode(&first);
    let second = from_bytes(text.as_bytes()).unwrap();

    assert_eq!(first.ports.ports.len(), second.ports.ports.len());
    assert_eq!(first.ports.ports.len(), 1);
    let a = &first.ports.ports[0];
    let b = &second.ports.ports[0];
    assert_eq!(a.port.id(), b.port.id());
    assert_eq!(a.port.id(), 5);
    assert_eq!(a.state.flags, b.state.flags);
    assert!(a.state.flags.contains(&erly_crashdump::PortFlag::Connected));
    assert!(a.state.flags.contains(&erly_crashdump::PortFlag::BinaryIo));
    assert_eq!(a.state.raw, b.state.raw);
    let pid_ids = |p: Option<&erly_symbols::Pid>| p.map(|p| (p.id(), p.serial()));
    assert_eq!(
        pid_ids(a.connected_pid.as_ref()),
        pid_ids(b.connected_pid.as_ref())
    );
    assert_eq!(pid_ids(a.connected_pid.as_ref()), Some((42, 7)));
    assert_eq!(a.links.len(), b.links.len());
    assert_eq!(a.links.len(), 2);
    // The complete ordered link identities survive, serial included.
    let link_ids = |links: &[erly_symbols::Pid]| -> Vec<(u32, u32)> {
        links.iter().map(|p| (p.id(), p.serial())).collect()
    };
    assert_eq!(link_ids(&a.links), link_ids(&b.links));
    assert_eq!(link_ids(&a.links), vec![(42, 7), (43, 9)]);
    assert_eq!(a.task_flags, b.task_flags);
    assert_eq!(a.task_flags, Some("0x12"));
    assert_eq!(a.monitors.len(), b.monitors.len());
    assert_eq!(a.monitors.len(), 1);
    assert_eq!((a.monitors[0].id(), a.monitors[0].serial()), (77, 3));
    assert_eq!((b.monitors[0].id(), b.monitors[0].serial()), (77, 3));
    assert_eq!(a.suspended.len(), b.suspended.len());
    assert_eq!(a.suspended.len(), 1);
    assert_eq!((a.suspended[0].id(), a.suspended[0].serial()), (88, 5));
    assert_eq!((b.suspended[0].id(), b.suspended[0].serial()), (88, 5));
    assert_eq!(
        a.registered_name.as_ref().map(|n| n.as_str()),
        Some("port_owner")
    );
    assert_eq!(
        b.registered_name.as_ref().map(|n| n.as_str()),
        Some("port_owner")
    );
    assert_eq!(a.slot, b.slot);
    assert_eq!(a.input_bytes, b.input_bytes);
    assert_eq!(a.output_bytes, b.output_bytes);
    assert_eq!(a.queue_bytes, b.queue_bytes);
    assert_eq!(a.queue_bytes, Some(64));
    assert_eq!(a.port_data, b.port_data);
    assert_eq!(a.port_data, Some("123"));
    assert_eq!(a.driver, b.driver);
    assert_eq!(a.driver, "forker");
    // The model carries no port-kind discriminator, so the writer emits
    // its documented `external process` control label and the reader
    // keys off the generic `Port controls ` prefix.
    assert!(
        text.contains("Port controls external process: forker\n"),
        "writer emits the documented control label, got:\n{text}"
    );
}

#[test]
fn ets_round_trips() {
    let first = baseline();
    let text = encode(&first);
    let second = from_bytes(text.as_bytes()).unwrap();

    assert_eq!(
        first.ets_tables.tables.len(),
        second.ets_tables.tables.len()
    );
    assert_eq!(first.ets_tables.tables.len(), 1);
    let a = &first.ets_tables.tables[0];
    let b = &second.ets_tables.tables[0];
    assert_eq!(
        a.owner.as_ref().map(|p| p.id()),
        b.owner.as_ref().map(|p| p.id())
    );
    assert_eq!(a.size, b.size);
    assert_eq!(a.size, Some(17));
    // Words -> *8 on read; the encoder divides back, so memory_bytes
    // must survive exactly.
    assert_eq!(a.memory_bytes, b.memory_bytes);
    assert_eq!(a.memory_bytes, Some(512 * 8));
    assert_eq!(a.table_type, b.table_type);
    assert_eq!(a.table_type, "set");
    assert_eq!(a.protection, b.protection);
    assert_eq!(a.protection, "public");
    assert_eq!(a.compressed, b.compressed);
    assert_eq!(a.read_concurrency, b.read_concurrency);
    assert_eq!(
        a.registered_name.as_ref().map(|n| n.as_str().to_string()),
        b.registered_name.as_ref().map(|n| n.as_str().to_string())
    );
}

#[test]
fn ets_non_word_aligned_memory_rounds_up_to_words() {
    let mut first = baseline();
    first.ets_tables.tables[0].memory_bytes = Some(13);

    let text = encode(&first);
    assert!(
        text.contains("Words: 2\n"),
        "13 bytes must encode as 2 BEAM words, got:\n{text}"
    );

    let second = from_bytes(text.as_bytes()).unwrap();
    assert_eq!(second.ets_tables.tables[0].memory_bytes, Some(16));
}

#[test]
fn schedulers_round_trip() {
    let first = baseline();
    let text = encode(&first);
    let second = from_bytes(text.as_bytes()).unwrap();

    assert_eq!(first.schedulers.len(), second.schedulers.len());
    assert_eq!(first.schedulers.len(), 3);
    let a = &first.schedulers[0];
    let b = &second.schedulers[0];
    assert_eq!(a.scheduler_id, b.scheduler_id);
    assert_eq!(a.run_queue_normal_length, b.run_queue_normal_length);
    assert_eq!(a.run_queue_flags, b.run_queue_flags);
    assert_eq!(
        a.current_process.as_ref().map(|p| p.id()),
        b.current_process.as_ref().map(|p| p.id())
    );
    assert_eq!(a.current_process_state, b.current_process_state);
    assert_eq!(
        a.current_process_program_counter,
        b.current_process_program_counter
    );
    assert_eq!(
        a.current_process_program_counter.as_deref(),
        Some("0x00007f0000000001 (my_server:handle_call/3 + 16)")
    );
    // Second scheduler is idle: no current process on either side.
    assert!(first.schedulers[1].current_process.is_none());
    assert!(second.schedulers[1].current_process.is_none());

    // Third scheduler has empty optional fields. The encoder emits blank
    // values, and the reader converts them back to None / empty strings.
    let c = &second.schedulers[2];
    assert_eq!(c.sleep_info_flags, "");
    assert_eq!(c.sleep_info_aux_work, "");
    assert_eq!(c.current_port, None);
    assert_eq!(c.current_process, None);
    assert_eq!(c.current_process_state, None);
    assert_eq!(c.current_process_program_counter, None);
    assert_eq!(c.run_queue_flags, "");
}

#[test]
fn distribution_round_trips() {
    let first = baseline();
    let text = encode(&first);
    let second = from_bytes(text.as_bytes()).unwrap();

    assert_eq!(
        first
            .distribution
            .local_node
            .as_ref()
            .map(|n| n.as_str().to_string()),
        second
            .distribution
            .local_node
            .as_ref()
            .map(|n| n.as_str().to_string())
    );
    assert_eq!(
        first.distribution.visible_nodes.len(),
        second.distribution.visible_nodes.len()
    );
    assert_eq!(first.distribution.visible_nodes.len(), 1);
    assert_eq!(
        first.distribution.visible_nodes[0].as_str(),
        second.distribution.visible_nodes[0].as_str()
    );
    assert_eq!(first.distribution.visible_nodes[0].as_str(), "peer@host");
    assert!(!second.distribution.no_distribution);
}

#[test]
fn loaded_modules_round_trip() {
    let first = baseline();
    let text = encode(&first);
    let second = from_bytes(text.as_bytes()).unwrap();

    assert_eq!(
        first.loaded_modules.total_bytes,
        second.loaded_modules.total_bytes
    );
    assert_eq!(first.loaded_modules.total_bytes, 999000);
    assert_eq!(
        first.loaded_modules.old_total_bytes,
        second.loaded_modules.old_total_bytes
    );
    assert_eq!(first.loaded_modules.old_total_bytes, Some(678));
    assert_eq!(
        first.loaded_modules.modules.len(),
        second.loaded_modules.modules.len()
    );
    assert_eq!(first.loaded_modules.modules.len(), 2);
    let a = &first.loaded_modules.modules[0];
    let b = &second.loaded_modules.modules[0];
    assert_eq!(a.module.as_str(), b.module.as_str());
    assert_eq!(a.current_code_size, b.current_code_size);
    assert_eq!(a.old_code_size, b.old_code_size);
    assert_eq!(a.old_code_size, Some(678));
    // Second module: identity, current size, and absent Old size all
    // survive on both sides.
    let a1 = &first.loaded_modules.modules[1];
    let b1 = &second.loaded_modules.modules[1];
    assert_eq!(a1.module.as_str(), b1.module.as_str());
    assert_eq!(a1.module.as_str(), "my_server");
    assert_eq!(a1.current_code_size, b1.current_code_size);
    assert_eq!(a1.current_code_size, 4321);
    assert_eq!(a1.old_code_size, None);
    assert_eq!(b1.old_code_size, None);
}

#[test]
fn atoms_round_trip() {
    let first = baseline();
    let text = encode(&first);
    let second = from_bytes(text.as_bytes()).unwrap();

    let names_a: Vec<&str> = first.atoms.atoms.iter().map(|a| a.as_str()).collect();
    let names_b: Vec<&str> = second.atoms.atoms.iter().map(|a| a.as_str()).collect();
    assert_eq!(names_a, names_b);
    assert_eq!(
        names_a,
        vec![
            "nonode@nohost",
            "my_server",
            "gen_server",
            "my_table",
            "peer@host",
            "registered_worker",
            "custom_worker",
            "name.with.dots"
        ]
    );
}

#[test]
fn synthetic_special_atom_names_round_trip() {
    let mut first = baseline();
    first.atoms.atoms.push(Atom::known("=sectionish"));
    first.atoms.atoms.push(Atom::known("'already_prefixed"));
    first.atoms.atoms.push(Atom::known("embedded'quote"));
    first.atoms.atoms.push(Atom::known("back\\slash"));
    first.atoms.atoms.push(Atom::known("line\nfeed"));
    first.atoms.atoms.push(Atom::known("control\u{1}byte"));
    first.atoms.atoms.push(Atom::known("c1\u{80}byte"));
    first.atoms.atoms.push(Atom::known("héllo 世界"));
    first.atoms.atoms.push(Atom::known("caf\u{e9}"));

    let text = encode(&first);
    assert!(
        text.contains("'=sectionish'\n"),
        "section-shaped atom names need OTP quote delimiters"
    );
    assert!(
        text.contains("'\\'already_prefixed'\n"),
        "leading-quote atom names need escaping inside OTP quote delimiters"
    );
    assert!(text.contains("'embedded\\'quote'\n"));
    assert!(text.contains("'back\\\\slash'\n"));
    assert!(text.contains("'line\\nfeed'\n"));
    assert!(text.contains("'control\\001byte'\n"));
    assert!(text.contains("'c1\\200byte'\n"));
    assert!(text.contains("'héllo 世界'\n"));
    assert!(text.contains("\ncafé\n"), "safe Latin-1 remains unquoted");

    let second = from_bytes(text.as_bytes()).unwrap();
    let names: Vec<&str> = second.atoms.atoms.iter().map(|a| a.as_str()).collect();
    assert!(names.contains(&"=sectionish"));
    assert!(names.contains(&"'already_prefixed"));
    assert!(names.contains(&"embedded'quote"));
    assert!(names.contains(&"back\\slash"));
    assert!(names.contains(&"line\nfeed"));
    assert!(names.contains(&"control\u{1}byte"));
    assert!(names.contains(&"c1\u{80}byte"));
    assert!(names.contains(&"héllo 世界"));
    assert!(names.contains(&"caf\u{e9}"));
}

#[test]
fn truncation_bit_survives() {
    // A dump without `=end` must re-encode without `=end` so the
    // truncation bit round-trips.
    let truncated_src = b"\
=erl_crash_dump:0.5
Wed Jun 10 12:34:56 2026
Slogan: truncated
System version: Erlang/OTP 28
Taints: \nAtoms: 1
Calling Thread: scheduler:1
=no_distribution
=memory
total: 100
=atoms
nonode@nohost
";
    let first = from_bytes(truncated_src).expect("truncated dump parses");
    assert!(first.is_truncated(), "source has no =end -> truncated");
    let text = encode(&first);
    assert!(
        !text.contains("=end"),
        "encoder must not add =end to a truncated dump"
    );
    let second = from_bytes(text.as_bytes()).unwrap();
    assert!(
        second.is_truncated(),
        "truncation bit must survive the round-trip"
    );
    assert!(second.distribution.no_distribution);
}

/// Round-trip the committed hand-crafted `with-distribution.dump`
/// fixture: parse it, re-encode, re-parse, and assert the high-value
/// summary fields survive. The fixture is hand-constructed, not an
/// OTP-produced capture; it exercises the numeric-channel distribution
/// shape (`=node:<id>` / `=visible_node:<channel>` headings) on a dump
/// with no real crash behind it, which the synthetic SAMPLE above does
/// not cover. Fidelity against genuinely OTP-produced dumps is pinned
/// separately by the oracle and realfixture suites.
#[test]
fn real_fixture_distribution_round_trips() {
    // The fixture lives in this crate's corpus. Cargo runs tests with
    // CWD = the crate dir.
    let bytes = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/with-distribution.dump"
    ))
    .expect("committed with-distribution.dump fixture must exist");

    let first = from_bytes(&bytes).expect("distribution fixture parses");
    let text = encode(&first);
    let second = from_bytes(text.as_bytes()).expect("re-encoded fixture parses back");

    // Header.
    assert_eq!(first.header.slogan, second.header.slogan);
    assert_eq!(first.header.atom_count, second.header.atom_count);

    // Distribution: local node and the visible/hidden peers survive by
    // name, regardless of the channel-id vs name section shape.
    assert_eq!(
        first
            .distribution
            .local_node
            .as_ref()
            .map(|n| n.as_str().to_string()),
        second
            .distribution
            .local_node
            .as_ref()
            .map(|n| n.as_str().to_string())
    );
    let names = |nodes: &[erly_crashdump::NodeName]| -> Vec<String> {
        nodes.iter().map(|n| n.as_str().to_string()).collect()
    };
    assert_eq!(
        names(&first.distribution.visible_nodes),
        names(&second.distribution.visible_nodes)
    );
    assert_eq!(
        names(&first.distribution.hidden_nodes),
        names(&second.distribution.hidden_nodes)
    );
    assert_eq!(
        names(&first.distribution.not_connected_nodes),
        names(&second.distribution.not_connected_nodes)
    );

    // Atom table order survives.
    let atoms = |cd: &CrashDump| -> Vec<String> {
        cd.atoms
            .atoms
            .iter()
            .map(|a| a.as_str().to_string())
            .collect()
    };
    assert_eq!(atoms(&first), atoms(&second));
}

#[test]
fn end_marker_present_for_complete_dump() {
    let first = baseline();
    assert!(!first.is_truncated(), "SAMPLE ends with =end");
    let text = encode(&first);
    assert!(
        text.contains("=end\n"),
        "complete dump must round-trip the =end marker"
    );
    let second = from_bytes(text.as_bytes()).unwrap();
    assert!(!second.is_truncated());
}

#[test]
fn minimal_empty_dump_reparses() {
    let src = b"\
=erl_crash_dump:0.5
Wed Jun 10 12:34:56 2026
Slogan: minimal
System version: Erlang/OTP 28
Atoms: 1
Calling Thread: scheduler:1
=no_distribution
=atoms
nonode@nohost
=end
";
    let first = from_bytes(src).expect("minimal dump parses");
    assert!(first.processes.processes.is_empty());
    assert!(first.ports.ports.is_empty());
    assert!(first.ets_tables.tables.is_empty());
    assert!(first.schedulers.is_empty());

    let text = encode(&first);
    let second = from_bytes(text.as_bytes()).expect("encoded minimal dump parses");
    assert!(second.processes.processes.is_empty());
    assert!(second.ports.ports.is_empty());
    assert!(second.ets_tables.tables.is_empty());
    assert!(second.schedulers.is_empty());
    assert!(second.distribution.no_distribution);
}

#[test]
fn synthetic_empty_port_state_emits_no_flags_sentinel() {
    let mut first = baseline();
    first.ports.ports.push(PortEntry {
        port: port(6),
        state: PortState::default(),
        connected_pid: None,
        driver: "",
        links: Vec::new(),
        task_flags: None,
        slot: None,
        monitors: Vec::new(),
        suspended: Vec::new(),
        registered_name: None,
        input_bytes: None,
        output_bytes: None,
        queue_bytes: None,
        port_data: None,
    });

    let text = encode(&first);
    assert!(
        text.contains("=port:#Port<0.6>\nState: 0x0\n"),
        "empty port state must encode as the OTP no-flags sentinel"
    );

    let second = from_bytes(text.as_bytes()).unwrap();
    let encoded = second
        .ports
        .ports
        .iter()
        .find(|p| p.port.id() == 6)
        .expect("synthetic port round-trips");
    assert!(encoded.state.flags.is_empty());
    assert_eq!(encoded.state.raw.as_deref(), Some("0x0"));
}

#[test]
fn synthetic_ets_optional_fields_round_trip() {
    let mut first = baseline();
    first.ets_tables.tables.push(EtsTableEntry {
        owner: None,
        registered_name: None,
        table_type: "ordered_set",
        size: None,
        memory_bytes: None,
        protection: "private",
        table_id: Some("#Ref<0.0.0.42>"),
        buckets: Some(3),
        chain_length_avg: Some(1.5),
        chain_length_max: Some(2),
        chain_length_min: Some(0),
        chain_length_std_dev: Some(0.5),
        chain_length_expected_std_dev: Some(0.25),
        fixed: Some(true),
        compressed: Some(false),
        write_concurrency: Some("auto"),
        read_concurrency: Some(false),
    });

    let text = encode(&first);
    let section = text
        .split("Table: #Ref<0.0.0.42>")
        .nth(1)
        .and_then(|rest| rest.split("\n=").next())
        .expect("synthetic ETS section is emitted");
    assert!(
        !section.contains("Objects:") && !section.contains("Words:"),
        "unknown ETS statistics are omitted, not written as zero: {section}"
    );
    let second = from_bytes(text.as_bytes()).unwrap();
    let encoded = second
        .ets_tables
        .tables
        .iter()
        .find(|t| t.table_id == Some("#Ref<0.0.0.42>"))
        .expect("synthetic ETS table round-trips");
    // Absence of an owner survives the round trip (the tag-only `=ets`
    // heading), instead of coming back as a fabricated `<0.0.0>` pid.
    assert_eq!(encoded.owner, None);
    assert_eq!(encoded.size, None);
    assert_eq!(encoded.memory_bytes, None);
    assert_eq!(encoded.table_type, "ordered_set");
    assert_eq!(encoded.protection, "private");
    assert_eq!(encoded.buckets, Some(3));
    assert_eq!(encoded.chain_length_max, Some(2));
    assert_eq!(encoded.fixed, Some(true));
    assert_eq!(encoded.write_concurrency, Some("auto"));
    assert_eq!(encoded.read_concurrency, Some(false));
}

#[test]
fn binary_body_round_trips_through_reader() {
    let body = encode_binary_body(b"/home/devuser/");
    let src = format!(
        "\
=erl_crash_dump:0.5
Wed Jun 10 12:34:56 2026
Slogan: binary
System version: Erlang/OTP 28
Atoms: 1
Calling Thread: scheduler:1
=no_distribution
=binary:55eaa4c901c0
{body}
=atoms
nonode@nohost
=end
"
    );

    let dump = from_bytes(src.as_bytes()).expect("binary dump parses");
    let (data, warnings) = dump
        .parse_binary("55eaa4c901c0")
        .expect("binary section exists");
    assert!(warnings.is_empty());
    let data = data.expect("binary body decodes");
    assert_eq!(data.address, 0x55eaa4c901c0);
    assert_eq!(data.size, 14);
    assert_eq!(data.data, b"/home/devuser/");
}
