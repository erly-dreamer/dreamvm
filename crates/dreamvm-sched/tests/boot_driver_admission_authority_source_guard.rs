//! Source guard for the boot driver's prepublication resident preparation.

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

fn rust_item<'a>(source: &'a str, marker: &str) -> &'a str {
    let start = source
        .find(marker)
        .unwrap_or_else(|| panic!("missing Rust item: {marker}"));
    let body = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .unwrap_or_else(|| panic!("missing Rust item body: {marker}"));
    let mut depth = 0usize;
    for (offset, byte) in source[body..].bytes().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth = depth
                    .checked_sub(1)
                    .unwrap_or_else(|| panic!("unbalanced Rust item: {marker}"));
                if depth == 0 {
                    return &source[start..=body + offset];
                }
            }
            _ => {}
        }
    }
    panic!("unterminated Rust item: {marker}")
}

#[test]
fn boot_controller_cannot_recover_raw_resident_authority() {
    let root = workspace_root();
    let boot = read(root.join("crates/dreamvm-sched/src/controllers/boot_executor.rs"));
    let start = rust_item(&boot, "fn start_boot_driver(");

    assert!(start.contains("scheduler.spawn_boot_driver("));
    for forbidden in [
        "process_table(",
        "process_table_mut(",
        "ResidentOps::bind",
        ".initial_call =",
        ".migration_pinned =",
        ".group_leader =",
    ] {
        assert!(
            !start.contains(forbidden),
            "boot controller regained raw resident authority: {forbidden}"
        );
    }

    let spawn = start
        .find("scheduler.spawn_boot_driver(")
        .expect("boot controller uses specialized admission");
    let domain = start
        .find("local_parts(scheduler.vm_identity_domain())")
        .expect("boot controller validates the published pid domain");
    let parent = start
        .find("scheduler.record_boot_parent(")
        .expect("application-controller boot retains its parent identity");
    assert!(spawn < domain);
    assert!(domain < parent);
}

#[test]
fn boot_preparation_precedes_the_single_publication_tail() {
    let root = workspace_root();
    let run_loop = read(root.join("crates/dreamvm-sched/src/run_loop/mod.rs"));
    let spawn = rust_item(&run_loop, "pub(crate) fn spawn_boot_driver(");
    let reserve = spawn
        .find("reserve_direct_beam_process(")
        .expect("boot path reuses direct admission");
    let prepare = spawn
        .find("reserved.prepare_boot_driver(")
        .expect("direct admission applies exact boot preparation");
    let final_fault = spawn
        .find("DirectAdmissionFailpoint::BeforePublication")
        .expect("fault injection observes the prepared private candidate");
    let publish = spawn
        .find("reserved.publish()")
        .expect("direct admission retains one publication tail");

    assert!(reserve < prepare);
    assert!(prepare < final_fault);
    assert!(final_fault < publish);
    assert!(prepare < publish);
    assert_eq!(spawn.matches(".publish()").count(), 1);
    assert!(!spawn.contains("ResidentOps"));

    let ordinary = rust_item(&run_loop, "pub fn try_spawn_module_arc(");
    assert!(ordinary.contains("reserve_direct_beam_process("));
    assert!(ordinary.contains("reserved.publish()"));
    assert!(!ordinary.contains("BootDriverPreparation"));

    let reserve = rust_item(&run_loop, "fn reserve_direct_beam_process(");
    assert!(reserve.contains("Ok(ReservedBeamProcess"));
    assert!(!reserve.contains("DirectAdmissionFailpoint::BeforePublication"));
    assert!(!reserve.contains(".publish()"));

    let table = read(root.join("crates/dreamvm-process/src/table.rs"));
    let prepare = rust_item(&table, "pub fn prepare_boot_driver(");
    assert!(prepare.contains("self.process.initial_call = initial_call.map"));
    assert!(prepare.contains("self.process.flags.migration_pinned = true"));
    assert!(prepare.contains("self.process.group_leader = group_leader"));
    assert!(!prepare.contains("ProcessTable"));
}
