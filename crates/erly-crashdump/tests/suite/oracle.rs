//! Differential oracle test for erly-crashdump.
//!
//! Loads the committed oracle file (generated against OTP by the retired
//! `gen-crashdump-oracle` xtask selector) and asserts that our parser's output matches the OTP-extracted fields for
//! each fixture.
//!
//! Per ADR 0008: the oracle is committed and tests run against it; OTP is
//! only needed to regenerate the oracle. If the oracle file is absent (i.e.
//! `gen-crashdump-oracle` has not been run), the test is skipped with a
//! diagnostic message.

use serde::Deserialize;
use std::path::Path;

#[derive(Debug, Deserialize)]
struct OracleEntry {
    fixture: String,
    slogan: String,
    system_version: String,
    atom_count: i64,
    process_count: i64,
    port_count: i64,
    ets_table_count: i64,
    no_distribution: bool,
    visible_node_count: i64,
    hidden_node_count: i64,
    not_connected_count: i64,
    total_memory: Option<i64>,
    processes_memory: Option<i64>,
    system_memory: Option<i64>,
    atom_memory: Option<i64>,
    binary_memory: Option<i64>,
    code_memory: Option<i64>,
    ets_memory: Option<i64>,
    loaded_module_count: i64,
    truncated: bool,
    /// Empty string means absent in the dump (older OTP, or no native code
    /// loaded). Non-empty means present, with verbatim contents from the
    /// `Taints:` line.
    #[serde(default)]
    taints: String,
    #[serde(default = "default_neg_one")]
    scheduler_count: i64,
    #[serde(default = "default_neg_one")]
    dirty_cpu_scheduler_count: i64,
    #[serde(default = "default_neg_one")]
    dirty_io_scheduler_count: i64,
    #[serde(default)]
    dirty_cpu_run_queue: bool,
    #[serde(default)]
    dirty_io_run_queue: bool,
    #[serde(default = "default_neg_one")]
    allocator_count: i64,
    #[serde(default = "default_neg_one")]
    timer_count: i64,
    #[serde(default = "default_neg_one")]
    proc_stack_count: i64,
    #[serde(default = "default_neg_one")]
    fun_count: i64,
    #[serde(default = "default_neg_one")]
    proc_heap_count: i64,
    #[serde(default = "default_neg_one")]
    proc_messages_count: i64,
    #[serde(default = "default_neg_one")]
    proc_dictionary_count: i64,
    #[serde(default)]
    persistent_terms_present: bool,
    #[serde(default)]
    literals_present: bool,
    #[serde(default = "default_neg_one")]
    binary_count: i64,

    // Field-level slice: first scheduler (scheduler[0]).
    // -1 means "skip this check".
    #[serde(default = "default_neg_one")]
    first_scheduler_run_queue_high_length: i64,
    /// Empty means "skip"; non-empty must match verbatim.
    #[serde(default)]
    first_scheduler_sleep_info_flags: String,
    /// Whether the first scheduler has a current_process.
    #[serde(default)]
    first_scheduler_has_current_process: Option<bool>,

    // Field-level slice: first process (processes[0]).
    /// Verbatim process state string; empty means "skip".
    #[serde(default)]
    first_process_state: String,
    #[serde(default = "default_neg_one")]
    first_process_heap_total_words: i64,
    #[serde(default = "default_neg_one")]
    first_process_links_count: i64,
    #[serde(default = "default_neg_one")]
    first_process_monitors_count: i64,

    // Field-level slice: first port (ports[0]).
    /// Verbatim driver string; empty means "skip".
    #[serde(default)]
    first_port_driver: String,
    #[serde(default)]
    first_port_has_slot: Option<bool>,
    /// Whether the first port's state includes the CONNECTED flag.
    #[serde(default)]
    first_port_state_connected: Option<bool>,

    // Field-level slice: first ETS table (ets_tables.tables[0]).
    /// Verbatim table_type; empty means "skip".
    #[serde(default)]
    first_ets_table_type: String,
    /// Verbatim protection; empty means "skip".
    #[serde(default)]
    first_ets_protection: String,
    /// Whether chain_length_avg is present.
    #[serde(default)]
    first_ets_has_chain_length_stats: Option<bool>,
}

fn default_neg_one() -> i64 {
    -1
}

#[derive(Deserialize)]
struct OracleFile {
    entry: Vec<OracleEntry>,
}

fn fixtures_dir() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

#[test]
fn oracle_matches_parser() {
    let oracle_path = fixtures_dir().join("crashdump_oracle.toml");
    if !oracle_path.exists() {
        eprintln!(
            "oracle file not found at {}; it is committed with the crate",
            oracle_path.display()
        );
        // Skip rather than fail -- the oracle is not present in fresh checkouts
        // until explicitly generated.
        return;
    }

    let oracle_text = std::fs::read_to_string(&oracle_path)
        .unwrap_or_else(|e| panic!("failed to read oracle: {e}"));
    let oracle: OracleFile =
        toml::from_str(&oracle_text).unwrap_or_else(|e| panic!("failed to parse oracle: {e}"));

    for entry in &oracle.entry {
        check_entry(entry);
    }
}

fn check_entry(entry: &OracleEntry) {
    let fixture_path = fixtures_dir().join(&entry.fixture);
    let bytes = std::fs::read(&fixture_path)
        .unwrap_or_else(|e| panic!("failed to read fixture {:?}: {e}", fixture_path));

    let cd = erly_crashdump::from_bytes(&bytes)
        .unwrap_or_else(|e| panic!("failed to parse fixture {:?}: {e}", entry.fixture));

    assert_eq!(
        cd.header.slogan, entry.slogan,
        "fixture {:?}: slogan mismatch",
        entry.fixture
    );

    if !entry.system_version.is_empty() {
        assert!(
            cd.header
                .system_version
                .contains(entry.system_version.split_whitespace().next().unwrap_or("")),
            "fixture {:?}: system_version mismatch: got {:?}, expected to contain {:?}",
            entry.fixture,
            cd.header.system_version,
            entry.system_version
        );
    }

    if entry.atom_count >= 0 {
        assert_eq!(
            cd.header.atom_count as i64, entry.atom_count,
            "fixture {:?}: atom_count mismatch",
            entry.fixture
        );
    }

    if entry.process_count >= 0 {
        assert_eq!(
            cd.processes.processes.len() as i64,
            entry.process_count,
            "fixture {:?}: process_count mismatch",
            entry.fixture
        );
    }

    if entry.port_count >= 0 {
        assert_eq!(
            cd.ports.ports.len() as i64,
            entry.port_count,
            "fixture {:?}: port_count mismatch",
            entry.fixture
        );
    }

    if entry.ets_table_count >= 0 {
        assert_eq!(
            cd.ets_tables.tables.len() as i64,
            entry.ets_table_count,
            "fixture {:?}: ets_table_count mismatch",
            entry.fixture
        );
    }

    assert_eq!(
        cd.distribution.no_distribution, entry.no_distribution,
        "fixture {:?}: no_distribution mismatch",
        entry.fixture
    );

    assert_eq!(
        cd.distribution.visible_nodes.len() as i64,
        entry.visible_node_count,
        "fixture {:?}: visible_node_count mismatch",
        entry.fixture
    );

    assert_eq!(
        cd.distribution.hidden_nodes.len() as i64,
        entry.hidden_node_count,
        "fixture {:?}: hidden_node_count mismatch",
        entry.fixture
    );

    assert_eq!(
        cd.distribution.not_connected_nodes.len() as i64,
        entry.not_connected_count,
        "fixture {:?}: not_connected_count mismatch",
        entry.fixture
    );

    if let Some(expected_total) = entry.total_memory
        && expected_total >= 0
    {
        assert_eq!(
            cd.memory.total.unwrap_or(0) as i64,
            expected_total,
            "fixture {:?}: total_memory mismatch",
            entry.fixture
        );
    }

    if let Some(expected_procs) = entry.processes_memory
        && expected_procs >= 0
    {
        assert_eq!(
            cd.memory.processes.unwrap_or(0) as i64,
            expected_procs,
            "fixture {:?}: processes_memory mismatch",
            entry.fixture
        );
    }

    if let Some(expected_system) = entry.system_memory
        && expected_system >= 0
    {
        assert_eq!(
            cd.memory.system.unwrap_or(0) as i64,
            expected_system,
            "fixture {:?}: system_memory mismatch",
            entry.fixture
        );
    }

    if let Some(expected_atom) = entry.atom_memory
        && expected_atom >= 0
    {
        assert_eq!(
            cd.memory.atom.unwrap_or(0) as i64,
            expected_atom,
            "fixture {:?}: atom_memory mismatch",
            entry.fixture
        );
    }

    if let Some(expected_binary) = entry.binary_memory
        && expected_binary >= 0
    {
        assert_eq!(
            cd.memory.binary.unwrap_or(0) as i64,
            expected_binary,
            "fixture {:?}: binary_memory mismatch",
            entry.fixture
        );
    }

    if let Some(expected_code) = entry.code_memory
        && expected_code >= 0
    {
        assert_eq!(
            cd.memory.code.unwrap_or(0) as i64,
            expected_code,
            "fixture {:?}: code_memory mismatch",
            entry.fixture
        );
    }

    if let Some(expected_ets) = entry.ets_memory
        && expected_ets >= 0
    {
        assert_eq!(
            cd.memory.ets.unwrap_or(0) as i64,
            expected_ets,
            "fixture {:?}: ets_memory mismatch",
            entry.fixture
        );
    }

    if entry.loaded_module_count >= 0 {
        assert_eq!(
            cd.loaded_modules.modules.len() as i64,
            entry.loaded_module_count,
            "fixture {:?}: loaded_module_count mismatch",
            entry.fixture
        );
    }

    assert_eq!(
        cd.is_truncated(),
        entry.truncated,
        "fixture {:?}: truncated mismatch",
        entry.fixture
    );

    // Taints: empty oracle string means absent; otherwise must match.
    let parsed_taints = cd.header.taints.as_deref().unwrap_or("");
    assert_eq!(
        parsed_taints, entry.taints,
        "fixture {:?}: taints mismatch (parsed={:?}, oracle={:?})",
        entry.fixture, parsed_taints, entry.taints
    );

    // New typed-projection counts. -1 in the oracle means "skip this check"
    // (e.g. older oracles that pre-date the field, or fixtures where OTP
    // could not extract the value).
    if entry.scheduler_count >= 0 {
        assert_eq!(
            cd.schedulers.len() as i64,
            entry.scheduler_count,
            "fixture {:?}: scheduler_count mismatch",
            entry.fixture
        );
    }
    if entry.dirty_cpu_scheduler_count >= 0 || entry.dirty_io_scheduler_count >= 0 {
        let cpu = cd
            .dirty_schedulers
            .iter()
            .filter(|s| s.scheduler_type == erly_crashdump::DirtySchedulerType::DirtyCpu)
            .count() as i64;
        let io = cd
            .dirty_schedulers
            .iter()
            .filter(|s| s.scheduler_type == erly_crashdump::DirtySchedulerType::DirtyIo)
            .count() as i64;
        if entry.dirty_cpu_scheduler_count >= 0 {
            assert_eq!(
                cpu, entry.dirty_cpu_scheduler_count,
                "fixture {:?}: dirty_cpu_scheduler_count mismatch",
                entry.fixture
            );
        }
        if entry.dirty_io_scheduler_count >= 0 {
            assert_eq!(
                io, entry.dirty_io_scheduler_count,
                "fixture {:?}: dirty_io_scheduler_count mismatch",
                entry.fixture
            );
        }
    }
    assert_eq!(
        cd.dirty_cpu_run_queue.is_some(),
        entry.dirty_cpu_run_queue,
        "fixture {:?}: dirty_cpu_run_queue mismatch",
        entry.fixture
    );
    assert_eq!(
        cd.dirty_io_run_queue.is_some(),
        entry.dirty_io_run_queue,
        "fixture {:?}: dirty_io_run_queue mismatch",
        entry.fixture
    );
    if entry.allocator_count >= 0 {
        assert_eq!(
            cd.allocators.len() as i64,
            entry.allocator_count,
            "fixture {:?}: allocator_count mismatch",
            entry.fixture
        );
    }
    if entry.timer_count >= 0 {
        assert_eq!(
            cd.timers.len() as i64,
            entry.timer_count,
            "fixture {:?}: timer_count mismatch",
            entry.fixture
        );
    }
    if entry.proc_stack_count >= 0 {
        assert_eq!(
            cd.stacks.len() as i64,
            entry.proc_stack_count,
            "fixture {:?}: proc_stack_count mismatch",
            entry.fixture
        );
    }
    if entry.fun_count >= 0 {
        assert_eq!(
            cd.funs.len() as i64,
            entry.fun_count,
            "fixture {:?}: fun_count mismatch",
            entry.fixture
        );
    }
    // Term-section counts: validate via the lazy iterators rather than
    // requiring `load_all_terms`, so the test exercises the on-demand
    // path consumers use for big dumps.
    if entry.proc_heap_count >= 0 {
        let mut count: i64 = 0;
        cd.iter_proc_heaps(|_, _| count += 1);
        assert_eq!(
            count, entry.proc_heap_count,
            "fixture {:?}: proc_heap_count mismatch",
            entry.fixture
        );
    }
    if entry.proc_messages_count >= 0 {
        let mut count: i64 = 0;
        cd.iter_proc_messages(|_, _| count += 1);
        assert_eq!(
            count, entry.proc_messages_count,
            "fixture {:?}: proc_messages_count mismatch",
            entry.fixture
        );
    }
    if entry.proc_dictionary_count >= 0 {
        let mut count: i64 = 0;
        cd.iter_proc_dictionaries(|_, _| count += 1);
        assert_eq!(
            count, entry.proc_dictionary_count,
            "fixture {:?}: proc_dictionary_count mismatch",
            entry.fixture
        );
    }
    let (persistent_terms, _) = cd.parse_persistent_terms();
    assert_eq!(
        !persistent_terms.is_empty()
            || cd
                .sections
                .sections
                .iter()
                .any(|s| s.tag == "persistent_terms"),
        entry.persistent_terms_present,
        "fixture {:?}: persistent_terms_present mismatch",
        entry.fixture
    );
    assert_eq!(
        cd.parse_literals().is_some(),
        entry.literals_present,
        "fixture {:?}: literals_present mismatch",
        entry.fixture
    );
    if entry.binary_count >= 0 {
        let mut count: i64 = 0;
        cd.iter_binaries(|b, _| {
            if b.is_some() {
                count += 1;
            }
        });
        assert_eq!(
            count, entry.binary_count,
            "fixture {:?}: binary_count mismatch",
            entry.fixture
        );
    }

    // Field-level slice: first scheduler.
    if let Some(first_sched) = cd.schedulers.first() {
        if entry.first_scheduler_run_queue_high_length >= 0 {
            assert_eq!(
                first_sched.run_queue_high_length,
                Some(
                    u32::try_from(entry.first_scheduler_run_queue_high_length).unwrap_or(u32::MAX)
                ),
                "fixture {:?}: first_scheduler_run_queue_high_length mismatch",
                entry.fixture
            );
        }
        if !entry.first_scheduler_sleep_info_flags.is_empty() {
            assert_eq!(
                first_sched.sleep_info_flags, entry.first_scheduler_sleep_info_flags,
                "fixture {:?}: first_scheduler_sleep_info_flags mismatch",
                entry.fixture
            );
        }
        if let Some(expected_has_process) = entry.first_scheduler_has_current_process {
            assert_eq!(
                first_sched.current_process.is_some(),
                expected_has_process,
                "fixture {:?}: first_scheduler_has_current_process mismatch",
                entry.fixture
            );
        }
    }

    // Field-level slice: first process.
    if let Some(first_proc) = cd.processes.processes.first() {
        if !entry.first_process_state.is_empty() {
            let state_str = match &first_proc.state {
                erly_crashdump::ProcessState::Running => "Running",
                erly_crashdump::ProcessState::Scheduled => "Scheduled",
                erly_crashdump::ProcessState::Waiting => "Waiting",
                erly_crashdump::ProcessState::Suspended => "Suspended",
                erly_crashdump::ProcessState::Garbing => "Garbing",
                erly_crashdump::ProcessState::Exiting => "Exiting",
                erly_crashdump::ProcessState::NonExisting => "Non Existing",
                erly_crashdump::ProcessState::Undefined => "Undefined",
                erly_crashdump::ProcessState::Other(s) => s.as_str(),
            };
            assert_eq!(
                state_str, entry.first_process_state,
                "fixture {:?}: first_process_state mismatch",
                entry.fixture
            );
        }
        if entry.first_process_heap_total_words >= 0 {
            assert_eq!(
                first_proc.heap_total_words.map(|n| n as i64),
                Some(entry.first_process_heap_total_words),
                "fixture {:?}: first_process_heap_total_words mismatch",
                entry.fixture
            );
        }
        if entry.first_process_links_count >= 0 {
            assert_eq!(
                first_proc.links.len() as i64,
                entry.first_process_links_count,
                "fixture {:?}: first_process_links_count mismatch",
                entry.fixture
            );
        }
        if entry.first_process_monitors_count >= 0 {
            assert_eq!(
                first_proc.monitors.len() as i64,
                entry.first_process_monitors_count,
                "fixture {:?}: first_process_monitors_count mismatch",
                entry.fixture
            );
        }
    }

    // Field-level slice: first port.
    if let Some(first_port) = cd.ports.ports.first() {
        if !entry.first_port_driver.is_empty() {
            assert_eq!(
                first_port.driver, entry.first_port_driver,
                "fixture {:?}: first_port_driver mismatch",
                entry.fixture
            );
        }
        if let Some(expected_has_slot) = entry.first_port_has_slot {
            assert_eq!(
                first_port.slot.is_some(),
                expected_has_slot,
                "fixture {:?}: first_port_has_slot mismatch",
                entry.fixture
            );
        }
        if let Some(expected_connected) = entry.first_port_state_connected {
            assert_eq!(
                first_port
                    .state
                    .flags
                    .contains(&erly_crashdump::PortFlag::Connected),
                expected_connected,
                "fixture {:?}: first_port_state_connected mismatch",
                entry.fixture
            );
        }
    }

    // Field-level slice: first ETS table.
    if let Some(first_ets) = cd.ets_tables.tables.first() {
        if !entry.first_ets_table_type.is_empty() {
            assert_eq!(
                first_ets.table_type, entry.first_ets_table_type,
                "fixture {:?}: first_ets_table_type mismatch",
                entry.fixture
            );
        }
        if !entry.first_ets_protection.is_empty() {
            assert_eq!(
                first_ets.protection, entry.first_ets_protection,
                "fixture {:?}: first_ets_protection mismatch",
                entry.fixture
            );
        }
        if let Some(expected_has_stats) = entry.first_ets_has_chain_length_stats {
            let has_stats = first_ets.chain_length_avg.is_some();
            assert_eq!(
                has_stats, expected_has_stats,
                "fixture {:?}: first_ets_has_chain_length_stats mismatch",
                entry.fixture
            );
        }
    }
}
