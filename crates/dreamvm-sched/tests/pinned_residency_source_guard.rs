//! Source guards for the permanent pinned-resident scheduler policy.

use std::fs;
use std::path::{Path, PathBuf};

fn read(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path.as_ref())
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", path.as_ref().display()))
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("dreamvm-sched must remain under <workspace>/crates")
        .to_path_buf()
}

fn collect_rust_sources(path: &Path, sources: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(path)
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", path.display()))
    {
        let path = entry.expect("workspace directory entry").path();
        if path.is_dir() {
            collect_rust_sources(&path, sources);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            sources.push(path);
        }
    }
}

fn crate_sources(root: &Path, crate_name: &str) -> Vec<(PathBuf, String)> {
    let source_root = root.join("crates").join(crate_name).join("src");
    let mut paths = Vec::new();
    collect_rust_sources(&source_root, &mut paths);
    paths.sort();
    paths
        .into_iter()
        .map(|path| {
            let relative = path
                .strip_prefix(root)
                .expect("crate source must remain below the workspace root")
                .to_path_buf();
            (relative, read(path))
        })
        .collect()
}

fn assert_symbols_absent(crate_name: &str, sources: &[(PathBuf, String)], symbols: &[&str]) {
    for symbol in symbols {
        let sites = sources
            .iter()
            .filter(|(_, source)| source.contains(symbol))
            .map(|(path, _)| path.display().to_string())
            .collect::<Vec<_>>();
        assert!(
            sites.is_empty(),
            "split resident movement authority returned in {crate_name}: {symbol} at {sites:?}"
        );
    }
}

fn token_sites(sources: &[(PathBuf, String)], token: &str) -> Vec<String> {
    let mut sites = sources
        .iter()
        .flat_map(|(path, source)| {
            source
                .match_indices(token)
                .map(move |_| path.display().to_string())
        })
        .collect::<Vec<_>>();
    sites.sort();
    sites
}

#[test]
fn production_crates_expose_no_split_resident_movement() {
    let root = workspace_root();
    let sched = crate_sources(&root, "dreamvm-sched");
    let process = crate_sources(&root, "dreamvm-process");
    let resources = crate_sources(&root, "dreamvm-resources");

    // These are exact identifiers from the deleted split-record movement
    // implementation. Deliberately do not reject general owner, grant, route,
    // or migration vocabulary: inactive owner-grant and route precursors may
    // exist without acquiring process or task movement authority.
    assert_symbols_absent(
        "dreamvm-sched",
        &sched,
        &[
            "MigratableProcess",
            "CrossSchedSignal::Migrate(",
            "CrossSchedSignal::MigrateRequest",
            "pack_and_route_migration",
            "install_migration",
            "grant_migration",
            "try_steal_on_idle",
            "try_push_rebalance",
            "evacuate_offline_to_online",
            "pack_task(",
            "install_migrated(",
            "pool_stealers(",
            "install_steal_state(",
            "pending_migration_arrivals",
            "pending_migration_controls",
            "pending_migration_queries",
            "MigrationTransit",
            "StealState",
            "StealHandles",
            "AfterMigrationReservation",
            "runnable_pids",
            "inbound_migration_retries",
            "task_register_bank_handoffs",
            "handoff_x_register_slots",
            "handoff_live_y_register_words",
        ],
    );
    assert_symbols_absent(
        "dreamvm-process",
        &process,
        &[
            "MigratingProcess",
            "MigrationPidReservation",
            "PreparedRouteHomeUpdate",
            "prepare_route_home_update",
            "MigrationHomeResolver",
            "migration_home:",
            "pack_for_migration",
            "install_migrated",
            "is_migratable",
            "migration_pinned",
            "DistSpawnMigrationReservation",
            "begin_pending_reply_migration",
            "migrations_in_flight",
        ],
    );
    assert_symbols_absent(
        "dreamvm-resources",
        &resources,
        &[
            "CrossSchedSignal::Migrate(",
            "CrossSchedSignal::MigrateRequest",
            "MigratePayload",
            "MigrationPayload",
            "MigrationTransit",
            "set_swallow_migration_wakes",
            "swallow_migration_wakes",
            "pub fn set(&self, pid: Pid, home: usize)",
        ],
    );
}

#[test]
fn queue_observation_cannot_remove_another_owners_token() {
    let root = workspace_root();
    let store = read(root.join("crates/dreamvm-sched/src/resident_store.rs"));
    let scheduler_set = read(root.join("crates/dreamvm-sched/src/scheduler_set.rs"));
    let beam = read(root.join("crates/dreamvm-sched/src/beam.rs"));

    assert!(store.contains("pub(crate) struct ResidentRunQueueObserver"));
    assert!(store.contains("queued_depth: Arc<AtomicUsize>"));
    assert!(!store.contains("pub struct StealHandles"));
    assert!(!store.contains("pub fn stealers("));
    assert!(!scheduler_set.contains("sibling_stealers"));
    assert!(!beam.contains("pub fn pool_stealers("));
}

#[test]
fn placement_override_is_static_admission_only() {
    let root = workspace_root();
    let sched = crate_sources(&root, "dreamvm-sched");

    assert_eq!(
        token_sites(&sched, ".prepare_fresh_set(&pid_term, i)"),
        ["crates/dreamvm-sched/src/scheduler_set.rs"],
        "pre-wiring must prepare each existing resident's fixed home once"
    );
    assert_eq!(
        token_sites(&sched, ".prepare_fresh_set(&pid, home)"),
        [
            "crates/dreamvm-sched/src/process_kernel.rs",
            "crates/dreamvm-sched/src/run_loop/drain.rs",
            "crates/dreamvm-sched/src/run_loop/drain.rs",
            "crates/dreamvm-sched/src/run_loop/mod.rs",
        ],
        "BEAM and native admissions must prepare fixed-home publication"
    );
    assert_eq!(
        token_sites(&sched, "placement.publish();"),
        [
            "crates/dreamvm-sched/src/process_kernel.rs",
            "crates/dreamvm-sched/src/run_loop/drain.rs",
            "crates/dreamvm-sched/src/run_loop/mod.rs",
        ],
        "each admission tail must publish its prepared fixed-home record once"
    );
    assert_eq!(
        token_sites(&sched, "migration_override.remove(&term_pid)"),
        [
            "crates/dreamvm-sched/src/run_loop/exit_policy.rs",
            "crates/dreamvm-sched/src/run_loop/mod.rs",
        ],
        "only ordinary and lease-held process-exit cleanup retire fixed homes"
    );
    assert_eq!(
        token_sites(&sched, "placement.remove(&pid);"),
        ["crates/dreamvm-sched/src/process_kernel.rs"],
        "failed hosted-service rollback has one exact placement writer; its \
         post-selection ordering is covered by the composite rollback test"
    );
    assert!(
        token_sites(&sched, "override_dir.remove(").is_empty(),
        "pre-wired fixed homes must not acquire a dynamic removal writer"
    );

    let beam = std::fs::read_to_string(root.join("crates/dreamvm-sched/src/beam.rs"))
        .expect("read scheduler source");
    let production = beam
        .split("#[cfg(test)]\nmod tests")
        .next()
        .expect("scheduler source has a production prefix");
    assert!(
        !production.contains("process_table_mut().spawn("),
        "production scheduler code must not bypass joined static placement"
    );
}
