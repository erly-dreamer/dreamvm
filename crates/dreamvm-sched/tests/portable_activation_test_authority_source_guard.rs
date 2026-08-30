//! Source guard for scheduler-test portable activation authority.

use std::fs;
use std::path::{Path, PathBuf};

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("dreamvm-sched must remain under <workspace>/crates")
        .to_path_buf()
}

fn read(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path.as_ref())
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", path.as_ref().display()))
}

fn rust_sources_below(path: &Path, sources: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(path)
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", path.display()))
    {
        let path = entry.expect("test source directory entry").path();
        if path.is_dir() {
            rust_sources_below(&path, sources);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            sources.push(path);
        }
    }
}

fn enclosing_function(source: &str, position: usize) -> &str {
    let prefix = &source[..position];
    let start = prefix
        .rfind("\n    fn ")
        .unwrap_or_else(|| panic!("raw scheduler call is not inside a test function"));
    let name = &source[start + "\n    fn ".len()..];
    &name[..name
        .find('(')
        .expect("test function carrying a raw scheduler call has a name")]
}

#[test]
fn integration_tests_activate_portable_modules_before_exact_spawn() {
    let root = workspace_root();
    let tests = root.join("crates/dreamvm-sched/tests");
    let mut sources = Vec::new();
    rust_sources_below(&tests, &mut sources);
    let register = [".", "register_module("].concat();
    let try_register = [".", "try_register_module("].concat();
    let raw_spawn = [".", "spawn("].concat();
    let raw_shared_spawn = [".", "spawn_module_arc("].concat();
    let raw_try_spawn = [".", "try_spawn("].concat();
    let raw_try_shared_spawn = [".", "try_spawn_module_arc("].concat();

    for path in sources {
        let source = read(&path);
        for forbidden in [
            register.as_str(),
            try_register.as_str(),
            raw_shared_spawn.as_str(),
            raw_try_spawn.as_str(),
            raw_try_shared_spawn.as_str(),
        ] {
            assert!(
                !source.contains(forbidden),
                "{} retains raw portable test authority: {forbidden}",
                path.display()
            );
        }

        for (position, _) in source.match_indices(&raw_spawn) {
            let tail = source[position + raw_spawn.len()..].trim_start();
            let line_start = source[..position].rfind('\n').map_or(0, |line| line + 1);
            let line_end = source[position..]
                .find('\n')
                .map_or(source.len(), |line| position + line);
            let line = &source[line_start..line_end];
            let is_host_thread = tail.starts_with("move ||") || tail.starts_with("||");
            let is_guard_literal = line.contains("contains(");
            assert!(
                is_host_thread || is_guard_literal,
                "{} retains raw Scheduler::spawn test authority: {line}",
                path.display()
            );
        }
    }
}

#[test]
fn unit_tests_limit_raw_spawn_to_direct_admission_contracts() {
    let root = workspace_root();
    let beam = read(root.join("crates/dreamvm-sched/src/beam.rs"));
    let tests = beam
        .find("#[cfg(test)]\nmod tests {")
        .map(|start| &beam[start..])
        .expect("beam scheduler unit tests remain present");

    let allowed_spawn = ["direct_spawn_joins_activation_before_enqueuing_a_runnable_task"];
    let allowed_try_spawn = [
        "direct_admission_failpoints_leave_no_publication_residue",
        "boot_driver_preparation_rolls_back_before_publication",
        "direct_spawn_undefined_function_publishes_no_pid_or_task",
    ];
    for (marker, allowed) in [
        ([".", "spawn("].concat(), allowed_spawn.as_slice()),
        ([".", "try_spawn("].concat(), allowed_try_spawn.as_slice()),
    ] {
        for (position, _) in tests.match_indices(&marker) {
            let function = enclosing_function(tests, position);
            assert!(
                allowed.contains(&function),
                "beam unit {function} retains unclassified raw authority: {marker}"
            );
        }
    }

    for forbidden in [
        [".", "register_module("].concat(),
        [".", "try_register_module("].concat(),
        [".", "spawn_module_arc("].concat(),
        [".", "try_spawn_module_arc("].concat(),
    ] {
        assert!(
            !tests.contains(&forbidden),
            "beam unit tests retain raw authority: {forbidden}"
        );
    }
}

#[test]
fn unpublished_wrapper_rejection_is_the_only_raw_registration_test() {
    let root = workspace_root();
    let module_load = read(root.join("crates/dreamvm-sched/src/run_loop/module_load.rs"));
    let marker = [".", "register_module("].concat();
    let calls: Vec<_> = module_load.match_indices(&marker).collect();
    assert_eq!(
        calls.len(),
        1,
        "raw registration gained another test caller"
    );
    assert_eq!(
        enclosing_function(&module_load, calls[0].0),
        "dispatch_presence_does_not_bypass_an_uncommitted_module_nif_wrapper"
    );
    let raw_shared_spawn = [".", "spawn_module_arc("].concat();
    assert!(
        !module_load.contains(&raw_shared_spawn),
        "module-load tests must spawn only exact published owners"
    );
}

#[test]
fn run_loop_unit_fixtures_spawn_only_exact_published_owners() {
    let root = workspace_root();
    let run_loop = read(root.join("crates/dreamvm-sched/src/run_loop/mod.rs"));
    let test_tail = run_loop
        .find("#[cfg(all(test, feature = \"unsafe-arena\"))]\nmod hibernate_lifecycle_tests")
        .map(|start| &run_loop[start..])
        .expect("run-loop unit fixtures remain present");

    for forbidden in [
        [".", "register_module("].concat(),
        [".", "try_register_module("].concat(),
        [".", "spawn("].concat(),
        [".", "try_spawn("].concat(),
        [".", "spawn_module_arc("].concat(),
        [".", "try_spawn_module_arc("].concat(),
    ] {
        assert!(
            !test_tail.contains(&forbidden),
            "run-loop unit fixtures retain raw authority: {forbidden}"
        );
    }
}
