//! N3 regression guard: `ssl_pem_cache:init/1` must not badarg under the
//! tagged-`Term` rep.
//!
//! The phase5 Phoenix-boot acceptance test regressed at the N3 commit (the
//! `Term` -> tagged `u64` flip, ADR 0013): `application:ensure_all_started(ssl)`
//! failed because `ssl_pem_cache:init/1` raised `badarg`.
//!
//! `ssl_pem_cache:init/1` (OTP 29.0.1, `lib/ssl/src/ssl_pem_cache.erl`) ends
//! with `erlang:convert_time_unit(os:system_time(), native, second)`.
//! `os:system_time()` returns native-unit (nanosecond) wall-clock time --
//! ~1.78e18 as of 2025. Under the tagged rep an `i64` outside the i61 immediate
//! range (`> 1 << 60`, ~1.15e18) is stored as a boxed bignum and viewed as
//! `ReprView::BigInt`, not `ReprView::Int`. `erlang:convert_time_unit/3` matched
//! only `ReprView::Int` on its `Time` argument, so it badarg'd on the boxed
//! native-time value. The fix accepts an i64-range bignum there
//! (`stdlib.rs::time_int_arg`), per the same ADR-0013 pattern already used by
//! `counters.rs::int_arg`.
//!
//! These probes compile real OTP-targeted `.beam` bytes via the selected
//! `erlc` and run them on a booted scheduler (ADR 0008). They skip cleanly when
//! the pinned OTP toolchain is absent.

mod support;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SpawnOpts};
use dreamvm_term::{ReprView, Term};

struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

fn otp_root() -> Option<PathBuf> {
    support::otp_root(file!())
}

fn collect_otp_ebin_dirs(otp_root: &Path) -> Vec<PathBuf> {
    support::otp_ebin_dirs(otp_root)
}

fn unique_tmpdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "dreamvm-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&p).expect("mkdir tmpdir");
    p
}

fn compile_erl(erlc: &Path, dir: &Path, name: &str, src: &str) {
    let erl = dir.join(format!("{name}.erl"));
    std::fs::write(&erl, src).expect("write .erl source");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&erl)
        .status()
        .expect("spawn erlc");
    assert!(status.success(), "erlc compilation failed for {name}");
}

fn drive_entry(sched: &mut Scheduler, entry: &erly_symbols::Pid, max_slots: usize) -> Term {
    let mut idle_parks = 0;
    for _ in 0..max_slots {
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if &pid == entry => return value,
            RunResult::Exception(pid, exc) if &pid == entry => {
                panic!("probe process raised an exception: {exc:?}")
            }
            RunResult::Drained => {
                sched.park_for_io_public(10);
                idle_parks += 1;
                assert!(idle_parks <= 500, "scheduler stayed idle for five seconds");
            }
            _ => idle_parks = 0,
        }
    }
    panic!("probe process did not reach a terminal state in {max_slots} slots")
}

/// Boot a bare scheduler (OTP code path, no AC), load `src` as `name`, run
/// `name:run/0`, and return its terminal value as a printable string.
fn run_probe(name: &str, src: &str) -> String {
    let otp_root = otp_root().expect("selected OTP installation");
    let erlc = support::otp_executable(&otp_root, "erlc");
    let ebins = collect_otp_ebin_dirs(&otp_root);

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }

    let dir = unique_tmpdir(name);
    compile_erl(&erlc, &dir, name, src);
    sched.code_path_mut().add_pathz(dir.clone());

    let beam_bytes = std::fs::read(dir.join(format!("{name}.beam"))).expect("read probe .beam");
    let repr = dreamvm_loader::parse_beam(&beam_bytes).expect("parse probe .beam");
    let module: DreamModule = lower(
        &repr,
        &TableLowerer(sched.atom_table()),
        &dreamvm::build_bif_table(),
    )
    .expect("lower probe .beam");
    sched.register_module(Arc::new(module.clone()));

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let result = drive_entry(&mut sched, &entry, 2_000_000);
    let out = match result.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        other => format!("{other:?}"),
    };
    let _ = std::fs::remove_dir_all(&dir);
    out
}

/// Regression guard for the N3 root cause: `erlang:convert_time_unit/3` with a
/// `Time` argument above the i61 immediate boundary (boxed as a bignum) must
/// convert, not badarg. `1 bsl 61` (~2.3e18) is comfortably above `1 bsl 60`
/// (the small-int ceiling) yet well within i64 range -- exactly the shape of an
/// `os:system_time()` native-time value.
///
/// Pre-fix (`ReprView::Int`-only match) this raises `badarg` and the probe
/// returns the `badarg` atom; post-fix it returns `pass`.
#[test]
fn n3_convert_time_unit_accepts_large_native_time() {
    if otp_root().is_none() {
        eprintln!(
            "SKIP n3_convert_time_unit_accepts_large_native_time: OTP installation unavailable"
        );
        return;
    }

    // Big = 1 bsl 61 nanoseconds; convert native -> second = Big div 1_000_000_000.
    // erlc folds none of this away because Big is computed at runtime via bsl.
    let src = "-module(convert_big_time).\n\
        -export([run/0]).\n\
        run() ->\n\
            Big = 1 bsl 61,\n\
            true = Big > (1 bsl 60),\n\
            Secs = erlang:convert_time_unit(Big, native, second),\n\
            Expected = Big div 1000000000,\n\
            Expected = Secs,\n\
            %% the real ssl_pem_cache:init/1 tail, end to end:\n\
            _ = erlang:convert_time_unit(os:system_time(), native, second),\n\
            pass.\n";

    let out = run_probe("convert_big_time", src);
    assert_eq!(
        out, "pass",
        "convert_time_unit/3 with a native-time Time arg above the i61 boundary \
         must convert, not badarg (N3 / ADR 0013 regression). got: {out}"
    );
}

/// End-to-end guard: walk every `ssl_pem_cache:init/1` primitive in order and
/// confirm none badargs. This is the exact sequence
/// (`put` / `process_flag` / `ets:new` / `application:get_env` /
/// `erlang:send_after` / `erlang:system_time` /
/// `erlang:convert_time_unit(os:system_time(), ...)`) that the ssl admin
/// supervisor runs at boot. Returns the first failing primitive's tag, or
/// `all_pass`.
#[test]
fn n3_ssl_pem_cache_init_primitive_walk() {
    if otp_root().is_none() {
        eprintln!("SKIP n3_ssl_pem_cache_init_primitive_walk: OTP installation unavailable");
        return;
    }

    let src = "-module(pem_walk).\n\
        -export([run/0]).\n\
        step(Tag, F) ->\n\
            try F() of _ -> ok\n\
            catch error:badarg -> throw(Tag) end.\n\
        run() ->\n\
            try\n\
                step(put, fun() -> put(ssl_pem_cache, ssl_pem_cache) end),\n\
                step(process_flag, fun() -> process_flag(trap_exit, true) end),\n\
                step(ets_new, fun() -> ets:new(ssl_pem_cache, [named_table, set, protected]) end),\n\
                step(get_env, fun() -> application:get_env(ssl, ssl_pem_cache_clean) end),\n\
                step(send_after, fun() -> erlang:send_after(120000, self(), clear_pem_cache) end),\n\
                step(system_time, fun() -> erlang:system_time(second) end),\n\
                step(convert_time, fun() -> erlang:convert_time_unit(os:system_time(), native, second) end),\n\
                all_pass\n\
            catch throw:Tag -> Tag end.\n";

    let out = run_probe("pem_walk", src);
    assert_eq!(
        out, "all_pass",
        "a ssl_pem_cache:init/1 primitive badarg'd under the tagged-Term rep; \
         first failure: {out}"
    );
}
