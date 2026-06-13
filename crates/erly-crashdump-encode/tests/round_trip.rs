//! Round-trip fidelity tests for the `erl_crash.dump` encoder.
//!
//! Strategy: a hand-written OTP-format crash dump (covering every
//! section the encoder emits) is parsed via `erly_crashdump::from_bytes`
//! to get a `CrashDump`, encoded back to text via
//! `erly_crashdump_encode::encode`, then re-parsed. The two `CrashDump`
//! values must carry the same field values.
//!
//! This is the fidelity proof: the encoder's output has to satisfy the
//! reader's per-section line grammar -- the same grammar OTP's
//! `crashdump_viewer` uses -- or the second parse loses fields and the
//! assertions fail. A self-invented format would not round-trip.
//!
//! Pid / port equality is asserted on `id()` / `serial()` (the fields
//! the crashdump text format carries); the format omits the node atom
//! and the creation value, so a byte-exact pid round-trip is not the
//! contract.

use erly_crashdump::{CrashDump, from_bytes};
use erly_crashdump_encode::encode;

/// A hand-written OTP-format dump exercising header, memory, two
/// processes (one with a registered name, links, and a pid monitor),
/// a port, an ETS table, two schedulers, distribution (local + a
/// visible peer), loaded modules, and atoms. The section headers and
/// line shapes follow OTP source (cited in the encoder).
const SAMPLE: &[u8] = b"\
=erl_crash_dump:0.5
Tue Jun 10 12:34:56 2026
Slogan: test crash from round_trip
System version: Erlang/OTP 28 [erts-16.2] [64-bit]
Taints: my_nif,my_driver
Atoms: 5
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
Spawned by: <0.41.0>
Message queue length: 3
Link list: [<0.41.0>, {to,<0.99.0>,#Ref<0.0.0.7>}]
Reductions: 987654
Stack+heap: 2584
OldHeap: 6772
Heap unused: 100
Memory: 21000
Program counter: 0x00007f0000000000 (gen_server:loop/7 + 200)
Internal State: ACT_PRIO_NORMAL | ACTIVE
=proc:<0.43.0>
State: Waiting
Message queue length: 0
Reductions: 12
Stack+heap: 233
=port:#Port<0.5>
State: CONNECTED|BINARY_IO
Connected: <0.42.0>
Links: <0.42.0> <0.43.0>
Slot: 7
Input: 4096
Output: 8192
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
=scheduler:2
Scheduler Sleep Info Flags: SLEEPING | WAITING
Run Queue Max Length: 0
Run Queue High Length: 0
Run Queue Normal Length: 0
Run Queue Low Length: 0
Run Queue Port Length: 0
Run Queue Flags: OUT_OF_WORK
=node:nonode@nohost
=visible_node:peer@host
Name: peer@host
=loaded_modules
Current code: 999000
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
=end
";

/// Parse `SAMPLE` once; this is the baseline the round-tripped dump is
/// compared against.
fn baseline() -> CrashDump<'static> {
    from_bytes(SAMPLE).expect("hand-written sample dump must parse")
}

#[test]
fn encoded_output_re_parses() {
    let first = baseline();
    let text = encode(&first);
    // Must round-trip cleanly through the reader.
    from_bytes(text.as_bytes()).expect("encoder output must parse back through the reader");
}

#[test]
fn header_round_trips() {
    let first = baseline();
    let text = encode(&first);
    let second = from_bytes(text.as_bytes()).unwrap();
    assert_eq!(first.header.created, second.header.created);
    assert_eq!(first.header.slogan, second.header.slogan);
    assert_eq!(first.header.system_version, second.header.system_version);
    assert_eq!(first.header.atom_count, second.header.atom_count);
    assert_eq!(
        first.header.triggering_thread,
        second.header.triggering_thread
    );
    assert_eq!(first.header.taints, second.header.taints);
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
    assert_eq!(p0a.memory_bytes, p0b.memory_bytes);
    assert_eq!(p0a.program_counter, p0b.program_counter);
    assert_eq!(p0a.internal_state, p0b.internal_state);
    assert_eq!(p0a.spawned_by, p0b.spawned_by);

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

    // Links and the pid monitor survive.
    assert_eq!(p0a.links.len(), p0b.links.len());
    assert_eq!(p0a.links.len(), 1, "one plain link (<0.41.0>)");
    assert_eq!(p0a.links[0].id(), 41);
    assert_eq!(p0a.monitors.len(), p0b.monitors.len());
    assert_eq!(p0a.monitors.len(), 1, "one pid monitor (<0.99.0>)");
    match (&p0a.monitors[0], &p0b.monitors[0]) {
        (erly_symbols::MonitorTarget::Pid(a), erly_symbols::MonitorTarget::Pid(b)) => {
            assert_eq!(a.id(), b.id());
            assert_eq!(a.id(), 99);
        }
        other => panic!("expected pid monitor on both sides, got {other:?}"),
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
    assert_eq!(
        a.connected_pid.as_ref().map(|p| p.id()),
        b.connected_pid.as_ref().map(|p| p.id())
    );
    assert_eq!(a.links.len(), b.links.len());
    assert_eq!(a.links.len(), 2);
    assert_eq!(a.slot, b.slot);
    assert_eq!(a.input_bytes, b.input_bytes);
    assert_eq!(a.output_bytes, b.output_bytes);
    assert_eq!(a.driver, b.driver);
    assert_eq!(a.driver, "forker");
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
    assert_eq!(a.size, 17);
    // Words -> *8 on read; the encoder divides back, so memory_bytes
    // must survive exactly.
    assert_eq!(a.memory_bytes, b.memory_bytes);
    assert_eq!(a.memory_bytes, 512 * 8);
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
fn schedulers_round_trip() {
    let first = baseline();
    let text = encode(&first);
    let second = from_bytes(text.as_bytes()).unwrap();

    assert_eq!(first.schedulers.len(), second.schedulers.len());
    assert_eq!(first.schedulers.len(), 2);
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
    // Second scheduler is idle: no current process on either side.
    assert!(first.schedulers[1].current_process.is_none());
    assert!(second.schedulers[1].current_process.is_none());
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
    // Second module has no Old size.
    assert_eq!(first.loaded_modules.modules[1].old_code_size, None);
    assert_eq!(second.loaded_modules.modules[1].old_code_size, None);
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
            "peer@host"
        ]
    );
}

#[test]
fn truncation_bit_survives() {
    // A dump without `=end` must re-encode without `=end` so the
    // truncation bit round-trips.
    let truncated_src = b"\
=erl_crash_dump:0.5
Tue Jun 10 12:34:56 2026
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

/// Round-trip a committed real `erly-crashdump` fixture: parse it,
/// re-encode, re-parse, and assert the high-value summary fields
/// survive. This proves the encoder handles a dump shaped the way OTP
/// actually writes one (here the hand-crafted distribution fixture from
/// the reader's corpus), not just the synthetic SAMPLE above.
#[test]
fn real_fixture_distribution_round_trips() {
    // The fixture lives in the sibling reader crate. Cargo runs tests
    // with CWD = the crate dir, so reach across to the reader's corpus.
    let bytes = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../erly-crashdump/tests/fixtures/with-distribution.dump"
    ))
    .expect("committed with-distribution.dump fixture must exist");

    let first = from_bytes(&bytes).expect("real distribution fixture parses");
    let text = encode(&first);
    let second = from_bytes(text.as_bytes()).expect("re-encoded fixture parses back");

    // Header.
    assert_eq!(first.header.slogan, second.header.slogan);
    assert_eq!(first.header.atom_count, second.header.atom_count);

    // Distribution: local node + the visible/hidden peers survive
    // (node names, regardless of the channel-id vs name section shape).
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
    let names = |cd: &CrashDump| -> Vec<String> {
        cd.distribution
            .visible_nodes
            .iter()
            .map(|n| n.as_str().to_string())
            .collect()
    };
    assert_eq!(names(&first), names(&second));
    assert_eq!(
        first.distribution.hidden_nodes.len(),
        second.distribution.hidden_nodes.len()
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
