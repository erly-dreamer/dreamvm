//! Producer round-trip: build a [`CrashDump`] with the new
//! [`CrashDump::builder`] (no source bytes to parse), encode it to OTP
//! text, and parse it back through the reader.
//!
//! This is the fidelity proof for the *producer* path that DREAM uses: a
//! live VM has structured state, not dump bytes. It assembles a
//! `CrashDump` via the builder, hands it to `encode`, and the bytes must
//! satisfy the reader's line grammar so the re-parse recovers the same
//! field values. The builder fills the parse-only bookkeeping with empty
//! defaults; this test proves those defaults do not corrupt the encoded
//! output.

use erly_crashdump::encode::encode;
use erly_crashdump::{
    CrashDump, CrashDumpHeader, DistributionSummary, LoadedModuleEntry, LoadedModulesSummary,
    MemoryInfo, MfaArgs, MfaArgsKind, ProcessEntry, ProcessState, SchedulerInfo, from_bytes,
};
use erly_symbols::{Atom, Pid};

fn local_node() -> Atom {
    Atom::known("nonode@nohost")
}

fn pid(id: u32, serial: u32) -> Pid {
    Pid::new(local_node(), id, serial, 0)
}

/// A representative process entry: registered name, a spawned-as MFA, a
/// link, and the heap/reduction counters the encoder emits.
fn sample_process() -> ProcessEntry<'static> {
    ProcessEntry {
        pid: pid(42, 0),
        registered_name: Some(Atom::known("my_server")),
        state: ProcessState::Running,
        spawned_as: Some(MfaArgs {
            module: Atom::known("gen_server"),
            function: Atom::known("init_it"),
            args: MfaArgsKind::Arity(6),
        }),
        last_scheduled_in_for: None,
        current_call: None,
        message_queue_length: Some(3),
        heap_fragment_count: None,
        heap_fragment_data: None,
        last_calls: Vec::new(),
        heap_total_words: Some(2584),
        old_heap_words: Some(6772),
        links: vec![pid(41, 0)],
        monitors: Vec::new(),
        reductions: Some(987654),
        memory_bytes: Some(21000),
        program_counter: None,
        spawned_by: Some("<0.41.0>"),
        internal_state: None,
        heap_unused: Some(100),
        old_heap_unused: None,
        bin_vheap: None,
        old_bin_vheap: None,
        bin_vheap_unused: None,
        old_bin_vheap_unused: None,
    }
}

fn header() -> CrashDumpHeader {
    CrashDumpHeader {
        dump_version: "0.5".to_string(),
        created: "Wed Jun 10 12:34:56 2026".to_string(),
        slogan: "init terminating in do_boot".to_string(),
        system_version: "Erlang/OTP 29 [erts-16.2] [64-bit]".to_string(),
        atom_count: Some(2),
        triggering_thread: "scheduler:1".to_string(),
        taints: Some("my_nif".to_string()),
    }
}

/// Build a dump from owned producer state, encode, re-parse, and assert
/// the header / memory / process / module / atom fields survive.
#[test]
fn builder_dump_encodes_and_reparses() {
    let built: CrashDump<'_> = CrashDump::builder(header())
        .memory(MemoryInfo {
            total: Some(123456),
            processes: Some(65536),
            system: Some(57920),
            ..MemoryInfo::default()
        })
        .processes(vec![sample_process()])
        .loaded_modules(LoadedModulesSummary {
            modules: vec![LoadedModuleEntry {
                module: Atom::known("gen_server"),
                current_code_size: 12345,
                old_code_size: Some(678),
            }],
            total_bytes: 999000,
            old_total_bytes: Some(678),
        })
        .distribution(DistributionSummary {
            local_node: None,
            no_distribution: true,
            ..DistributionSummary::default()
        })
        .atoms(vec![Atom::known("my_server"), Atom::known("gen_server")])
        .build();

    // The builder produced a complete (non-truncated) dump.
    assert!(!built.is_truncated());

    let text = encode(&built);
    let reparsed = from_bytes(text.as_bytes()).expect("builder-encoded dump must parse back");

    // Header.
    assert_eq!(reparsed.header.dump_version, "0.5");
    assert_eq!(reparsed.header.slogan, "init terminating in do_boot");
    assert_eq!(
        reparsed.header.system_version,
        "Erlang/OTP 29 [erts-16.2] [64-bit]"
    );
    assert_eq!(reparsed.header.atom_count, Some(2));
    assert_eq!(reparsed.header.taints.as_deref(), Some("my_nif"));

    // Memory: the keys we set survive; the ones we left None stay None.
    assert_eq!(reparsed.memory.total, Some(123456));
    assert_eq!(reparsed.memory.processes, Some(65536));
    assert_eq!(reparsed.memory.system, Some(57920));
    assert_eq!(reparsed.memory.atom, None);

    // Process.
    assert_eq!(reparsed.processes.processes.len(), 1);
    let p = &reparsed.processes.processes[0];
    assert_eq!(p.pid.id(), 42);
    assert_eq!(p.state, ProcessState::Running);
    assert_eq!(
        p.registered_name.as_ref().map(|a| a.as_str()),
        Some("my_server")
    );
    assert_eq!(p.message_queue_length, Some(3));
    assert_eq!(p.reductions, Some(987654));
    assert_eq!(p.heap_total_words, Some(2584));
    assert_eq!(p.old_heap_words, Some(6772));
    assert_eq!(p.memory_bytes, Some(21000));
    assert_eq!(p.spawned_by, Some("<0.41.0>"));
    assert_eq!(p.links.len(), 1);
    assert_eq!(p.links[0].id(), 41);
    let mfa = p.spawned_as.as_ref().expect("spawned_as survives");
    assert_eq!(mfa.module.as_str(), "gen_server");
    assert_eq!(mfa.function.as_str(), "init_it");
    assert!(matches!(mfa.args, MfaArgsKind::Arity(6)));

    // Loaded modules.
    assert_eq!(reparsed.loaded_modules.total_bytes, 999000);
    assert_eq!(reparsed.loaded_modules.modules.len(), 1);
    let m = &reparsed.loaded_modules.modules[0];
    assert_eq!(m.module.as_str(), "gen_server");
    assert_eq!(m.current_code_size, 12345);
    assert_eq!(m.old_code_size, Some(678));

    // Distribution: no_distribution survives.
    assert!(reparsed.distribution.no_distribution);

    // Atoms.
    let atoms: Vec<&str> = reparsed.atoms.atoms.iter().map(|a| a.as_str()).collect();
    assert_eq!(atoms, vec!["my_server", "gen_server"]);
}

/// A truncated producer dump (the VM died mid-dump) must encode without
/// the `=end` marker so the truncation bit round-trips.
#[test]
fn builder_truncation_bit_round_trips() {
    let built = CrashDump::builder(header())
        .distribution(DistributionSummary {
            no_distribution: true,
            ..DistributionSummary::default()
        })
        .truncated(true)
        .build();

    assert!(built.is_truncated());
    let text = encode(&built);
    assert!(
        !text.contains("=end"),
        "a truncated dump must not get an =end marker"
    );
    let reparsed = from_bytes(text.as_bytes()).unwrap();
    assert!(reparsed.is_truncated());
}

/// The minimal builder (header only) produces a parseable dump with every
/// section empty.
#[test]
fn builder_minimal_dump_reparses() {
    let built = CrashDump::builder(header())
        .distribution(DistributionSummary {
            no_distribution: true,
            ..DistributionSummary::default()
        })
        .build();

    let text = encode(&built);
    let reparsed = from_bytes(text.as_bytes()).expect("minimal builder dump parses");
    assert!(reparsed.processes.processes.is_empty());
    assert!(reparsed.ports.ports.is_empty());
    assert!(reparsed.ets_tables.tables.is_empty());
    assert!(reparsed.schedulers.is_empty());
    assert!(reparsed.atoms.atoms.is_empty());
    assert!(!reparsed.is_truncated());
}

#[test]
fn builder_absent_process_counters_round_trip_without_lines() {
    let mut process = sample_process();
    // Dump pid syntax carries no creation; the reader uses creation 1.
    process.pid = Pid::new(local_node(), 42, 0, 1);
    process.links = vec![Pid::new(local_node(), 41, 0, 1)];
    process.message_queue_length = None;
    process.heap_total_words = None;
    process.reductions = None;
    let dump = CrashDump::builder(header())
        .processes(vec![process])
        .build();
    let text = encode(&dump);
    for key in ["Message queue length:", "Stack+heap:", "Reductions:"] {
        assert!(!text.contains(key), "invented {key} in {text}");
    }
    let reparsed = from_bytes(text.as_bytes()).unwrap();
    assert_eq!(
        format!("{:?}", reparsed.processes.processes),
        format!("{:?}", dump.processes.processes),
    );
}

#[test]
fn builder_zero_process_counters_round_trip_with_lines() {
    let mut process = sample_process();
    process.message_queue_length = Some(0);
    process.heap_total_words = Some(0);
    process.reductions = Some(0);
    let dump = CrashDump::builder(header())
        .processes(vec![process])
        .build();
    let text = encode(&dump);
    for key in ["Message queue length", "Stack+heap", "Reductions"] {
        assert!(
            text.contains(&format!("{key}: 0\n")),
            "missing {key} in {text}"
        );
    }
    let reparsed = from_bytes(text.as_bytes()).unwrap();
    assert_eq!(
        reparsed.processes.processes[0].message_queue_length,
        Some(0)
    );
    assert_eq!(reparsed.processes.processes[0].heap_total_words, Some(0));
    assert_eq!(reparsed.processes.processes[0].reductions, Some(0));
}

/// A scheduler whose queue lines are absent encodes without the absent
/// `Run Queue * Length:` lines, and a present zero still encodes as a
/// `0` line; the re-parse recovers the same absence.
#[test]
fn scheduler_absent_queue_lines_are_omitted() {
    let sched = SchedulerInfo {
        scheduler_id: 1,
        sleep_info_flags: String::new(),
        sleep_info_aux_work: String::new(),
        current_port: None,
        run_queue_max_length: None,
        run_queue_high_length: None,
        run_queue_normal_length: Some(0),
        run_queue_low_length: None,
        run_queue_port_length: None,
        run_queue_flags: "OUT_OF_WORK".to_string(),
        current_process: None,
        current_process_state: None,
        current_process_program_counter: None,
        current_process_internal_state: None,
        current_process_stack_trace: Vec::new(),
    };
    let built: CrashDump<'_> = CrashDump::builder(header()).schedulers(vec![sched]).build();
    let text = encode(&built);

    assert!(text.contains("Run Queue Normal Length: 0"));
    assert!(!text.contains("Run Queue Max Length:"));
    assert!(!text.contains("Run Queue High Length:"));
    assert!(!text.contains("Run Queue Low Length:"));
    assert!(!text.contains("Run Queue Port Length:"));

    let reparsed = from_bytes(text.as_bytes()).expect("encoded dump must parse back");
    assert_eq!(reparsed.schedulers.len(), 1);
    let back = &reparsed.schedulers[0];
    assert_eq!(back.run_queue_normal_length, Some(0));
    assert_eq!(back.run_queue_max_length, None);
    assert_eq!(back.run_queue_high_length, None);
    assert_eq!(back.run_queue_low_length, None);
    assert_eq!(back.run_queue_port_length, None);
}

/// The current process's internal state and limited stack trace are
/// retained by the typed summary and survive an encode/parse round trip.
#[test]
fn scheduler_internal_state_and_stack_trace_round_trip() {
    let sched = SchedulerInfo {
        scheduler_id: 1,
        sleep_info_flags: String::new(),
        sleep_info_aux_work: String::new(),
        current_port: None,
        run_queue_max_length: None,
        run_queue_high_length: None,
        run_queue_normal_length: None,
        run_queue_low_length: None,
        run_queue_port_length: None,
        run_queue_flags: String::new(),
        current_process: Some(pid(10, 0)),
        current_process_state: Some("Running".to_string()),
        current_process_program_counter: Some("0x1 (m:f/1 + 4)".to_string()),
        current_process_internal_state: Some("ACTIVE | RUNNING".to_string()),
        current_process_stack_trace: vec![
            "0x1:SReturn addr 0x2 (m:f/1 + 4)".to_string(),
            "0x3: skipping 12 frames".to_string(),
        ],
    };
    let built: CrashDump<'_> = CrashDump::builder(header())
        .schedulers(vec![sched.clone()])
        .build();
    let text = encode(&built);
    let reparsed = from_bytes(text.as_bytes()).expect("encoded dump must parse back");
    let back = &reparsed.schedulers[0];
    assert_eq!(
        back.current_process_internal_state.as_deref(),
        Some("ACTIVE | RUNNING")
    );
    assert_eq!(
        back.current_process_stack_trace,
        sched.current_process_stack_trace
    );
}
