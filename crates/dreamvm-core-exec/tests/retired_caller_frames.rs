//! A stacktrace leaves out a continuation into a module version that is gone,
//! instead of naming that position in the running module.

#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dreamvm_core_actor::DetachedTerm;
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_code::{CodeLoadError, CodeServer};
use dreamvm_core_exec::{CodeOnLoadFailure, MultiSchedulerPool};
use dreamvm_core_word::{AtomTable, RawWord};
use dreamvm_test_toolchain::output_bounded;

const CRATE_DIR: &str = env!("CARGO_MANIFEST_DIR");

/// The caller parks inside the callee through a body call, so its
/// continuation names the caller's version.
fn caller_src(version: u32) -> String {
    format!(
        "-module(stk_caller).\n-export([run/0, version/0]).\n\
         run() -> R = stk_callee:wait(), [R].\n\
         version() -> {version}.\n"
    )
}

/// Large enough that the caller's call position also falls inside one of its
/// functions. The process exits with `ok_frames` when no frame after the top
/// one names the callee.
const CALLEE_SRC: &str = r#"-module(stk_callee).
-export([wait/0, pad/1]).

wait() ->
    receive go -> ok end,
    Stack = try erlang:error(boom) catch error:boom:S -> S end,
    [{stk_callee, wait, 0, _} | Rest] = Stack,
    case [F || {stk_callee, _, _, _} = F <- Rest] of
        [] -> exit(ok_frames);
        Spurious -> exit({spurious, Spurious})
    end.

pad(N) when N > 100 -> {N, N + 1, N + 2};
pad(N) when N > 50 -> [N, N * 2, N * 3];
pad(N) when N > 10 -> <<N:8, (N + 1):8>>;
pad(N) when N > 5 -> #{n => N};
pad(N) -> N - 1.
"#;

fn compile(dir: &Path, module: &str, src: &str) -> Vec<u8> {
    let erl = dir.join(format!("{module}.erl"));
    std::fs::write(&erl, src).unwrap();
    let output = output_bounded(
        Command::new("mise")
            .current_dir(CRATE_DIR)
            .args(["exec", "--", "erlc", "+deterministic", "-o"])
            .arg(dir)
            .arg(&erl)
            .env("ERL_CRASH_DUMP", "/dev/null"),
        Duration::from_secs(5),
    );
    assert!(output.status.success(), "{output:?}");
    std::fs::read(dir.join(format!("{module}.beam"))).unwrap()
}

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("dreamvm_{tag}_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn stacktrace_omits_a_continuation_into_a_retired_caller() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let caller: Vec<Vec<u8>> = (1..=3)
        .map(|v| compile(&scratch(&format!("stk_v{v}")), "stk_caller", &caller_src(v)))
        .collect();
    let callee = compile(&scratch("stk_callee"), "stk_callee", CALLEE_SRC);

    let mut cs = CodeServer::new();
    cs.register_module(load_beam_module(&caller[0], &atoms).unwrap());
    cs.register_module(load_beam_module(&callee, &atoms).unwrap());
    let mut pool = MultiSchedulerPool::new(2, Arc::new(cs), Arc::clone(&atoms), 16);
    let pid = pool.spawn_beam_mfa("stk_caller", "run", &[]);
    // Let the process reach its receive inside the callee.
    std::thread::sleep(Duration::from_millis(200));

    // Version 2 makes version 1 old. Version 3 cannot replace it while `pid` still holds a
    // continuation into it, so the test retires it by force.
    let load = |bytes: &[u8]| {
        let module = load_beam_module(bytes, &atoms).unwrap();
        pool.load_beam_module(module, Duration::from_secs(5))
    };
    load(&caller[1]).expect("load a new caller version");
    let refused = load(&caller[2]);
    assert!(
        matches!(
            refused,
            Err(CodeOnLoadFailure::Load(CodeLoadError::NotPurged))
        ),
        "{:?}",
        refused.err()
    );
    let name = atoms.intern("stk_caller");
    pool.mutate_code_server(|cs| cs.purge(name, |_| 0));
    load(&caller[2]).expect("load over the retired version");
    assert!(pool.send_external(
        pid,
        DetachedTerm::immediate(RawWord::atom(atoms.intern("go")))
    ));

    let deadline = Instant::now() + Duration::from_secs(5);
    let record = loop {
        if let Some(record) = pool.completed_record(pid) {
            break record;
        }
        assert!(Instant::now() < deadline, "the callee must exit");
        std::thread::sleep(Duration::from_millis(5));
    };
    pool.shutdown_and_join();
    let ok_frames = RawWord::atom(atoms.intern("ok_frames"));
    assert!(
        matches!(record.exit_reason, DetachedTerm::Immediate(w) if w == ok_frames),
        "no frame may name the callee at the retired caller's position: {record:?}"
    );
}
