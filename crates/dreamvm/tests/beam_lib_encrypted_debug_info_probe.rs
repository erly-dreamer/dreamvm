//! Probe: the encrypted-`debug_info` round trip through `compile` + `beam_lib`.
//!
//! ## What this proves
//!
//! `compile:file(_, [debug_info, {debug_info_key, {des3_cbc, Key}}])` writes an
//! encrypted `Dbgi` chunk, and `beam_lib:chunks(_, [debug_info])` decrypts it
//! back once the key fun is registered. Both directions bottom out in
//! `crypto:crypto_one_time(des_ede3_cbc, Key, IVec, Bin, Flag)`:
//!
//! - encrypt: `lib/compiler/src/compile.erl` `encrypt_debug_info/3`;
//! - decrypt: `lib/stdlib/src/beam_lib.erl:1412` `decrypt_chunk/5`.
//!
//! 3-key Triple-DES CBC (`des_ede3_cbc`) was the single divergence the
//! compile/beam_lib differential sweep surfaced: DREAM's crypto crate did not
//! advertise or implement it, so the compile step returned `error` and any read
//! of an encrypted chunk could never round-trip. This probe is the end-to-end
//! consumer test for the fix (the byte-level KAT lives in
//! `dreamvm-bif-crypto/tests/cipher_oracle.rs`).
//!
//! ## Green-state contract
//!
//! The in-VM runner performs, entirely on DREAM's interpreter:
//!
//! 1. `compile:forms(Forms, [binary, debug_info, {debug_info_key, {des3_cbc,
//!    Key}}])` -> `{ok, enc_subject, Bin}`;
//! 2. `beam_lib:chunks(Bin, [debug_info])` *without* the key ->
//!    `{error, beam_lib, {key_missing_or_invalid, _, _}}` (encrypted, no key);
//! 3. register the key fun, then `beam_lib:chunks(Bin, [debug_info])` ->
//!    `{ok, {enc_subject, [{debug_info, {debug_info_v1, erl_abstract_code, _}}]}}`.
//!
//! The runner returns the atom `ok` only when all three steps match; any
//! deviation returns a diagnostic tuple that the assertion prints loud.
//!
//! ## Skips when the pinned toolchain is not installed
//!
//! `mise install` provisions OTP 29.0.1. Without it the test prints a skip line
//! and exits clean (same pattern as the sibling beam_lib / compile probes).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_process::ExitReason;
use dreamvm_sched::{
    BootExecutor, EntryPoint, RunResult, Scheduler, SpawnOpts, kernel_app_keys_from_code_path,
    pack_app_descriptor_etf,
};
use dreamvm_term::{ReprView, Term};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers (same shape as beam_lib_chunks_probe.rs)
// ---------------------------------------------------------------------------

struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("ascii atom")
}

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn otp_ebin_dirs(otp_root: &Path) -> Vec<PathBuf> {
    let lib_dir = otp_root.join("lib");
    let Ok(read) = std::fs::read_dir(&lib_dir) else {
        return Vec::new();
    };
    let mut ebins: Vec<PathBuf> = read
        .filter_map(|e| e.ok())
        .map(|e| e.path().join("ebin"))
        .filter(|p| p.is_dir())
        .collect();
    ebins.sort();
    ebins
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

fn compile(erlc: &Path, dir: &Path, name: &str, src: &str) {
    let erl = dir.join(format!("{name}.erl"));
    std::fs::write(&erl, src).expect("write .erl source");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&erl)
        .status()
        .expect("spawn erlc");
    assert!(status.success(), "erlc compilation of {name}.erl failed");
}

fn make_kernel_boot_script(packed_kernel: EtfTerm) -> BootScript {
    BootScript {
        name: "beam_lib_enc_dbg_probe_kernel_boot".into(),
        version: "1.0".into(),
        instructions: vec![
            BootInstruction::KernelProcess(KernelProcessEntry {
                name: atom("application_controller"),
                module: atom("application_controller"),
                function: atom("start"),
                args: vec![packed_kernel],
            }),
            BootInstruction::KernelProcess(KernelProcessEntry {
                name: atom("logger"),
                module: atom("logger_server"),
                function: atom("start_link"),
                args: vec![],
            }),
            BootInstruction::Apply(ApplyEntry {
                module: atom("application"),
                function: atom("ensure_all_started"),
                args: vec![EtfTerm::Atom(atom("kernel"))],
            }),
            // `compile`'s `encrypt_debug_info/3` and `beam_lib`'s `decrypt_chunk/5`
            // both call `application:start(crypto)` before touching the cipher, so
            // the crypto application must be startable. DREAM serves `crypto:*` as
            // native BIFs, but the OTP `crypto` app still owns the supervisor the
            // start call expects.
            BootInstruction::Apply(ApplyEntry {
                module: atom("application"),
                function: atom("ensure_all_started"),
                args: vec![EtfTerm::Atom(atom("crypto"))],
            }),
        ],
    }
}

/// Drive the scheduler until `entry` exits. The budget covers the full compiler
/// pass pipeline (encrypting the debug_info) plus the beam_lib decrypt path and
/// the `beam_lib__crypto_key_server` gen_server round-trips.
fn drive_to_exit(sched: &mut Scheduler, entry: &erly_symbols::Pid) -> Result<Term, String> {
    let mut consecutive_drains = 0;
    for _ in 0..3_000_000 {
        match sched.run_one() {
            RunResult::Exited(pid, ExitReason::Normal, value) if &pid == entry => {
                return Ok(value);
            }
            RunResult::Exited(pid, reason, _) if &pid == entry => {
                return Err(format!("entry exited abnormally: {reason:?}"));
            }
            RunResult::Exception(pid, exc) if &pid == entry => {
                return Err(format!("entry raised: {exc:?}"));
            }
            RunResult::Drained => {
                consecutive_drains += 1;
                if consecutive_drains > 100 {
                    return Err("scheduler drained repeatedly: the encrypted-debug-info \
                                round trip did not complete"
                        .into());
                }
            }
            _ => consecutive_drains = 0,
        }
    }
    Err("entry process did not reach a terminal state in 3000000 slots".into())
}

// ---------------------------------------------------------------------------
// Test
// ---------------------------------------------------------------------------

/// `compile` encrypts `debug_info` with `des_ede3_cbc` and `beam_lib` decrypts
/// it back, end to end on DREAM's interpreter.
#[test]
fn beam_lib_encrypted_debug_info_round_trips() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("SKIP: mise OTP 29.0.1 not installed");
        return;
    };
    let erlc = otp_root.join("bin/erlc");
    if !erlc.is_file() {
        eprintln!("SKIP: erlc not found at {}", erlc.display());
        return;
    }
    let ebins = otp_ebin_dirs(&otp_root);
    if ebins.is_empty() {
        eprintln!("SKIP: mise OTP 29.0.1 lib dir not found");
        return;
    }

    let dir = unique_tmpdir("beam-lib-enc-dbg");

    // The in-VM runner does the whole round trip and returns `ok` on success or
    // a diagnostic tuple otherwise. It is compiled by the host erlc so DREAM can
    // load its .beam, but everything inside `run/0` executes on DREAM.
    compile(
        &erlc,
        &dir,
        "enc_dbg_runner",
        "-module(enc_dbg_runner).\n\
         -export([run/0]).\n\
         run() ->\n\
             Key = \"abcdefghijklmnop\",\n\
             Forms = [{attribute,1,module,enc_subject},\n\
                      {attribute,2,export,[{v,0}]},\n\
                      {function,3,v,0,[{clause,3,[],[],[{integer,3,7}]}]}],\n\
             case compile:forms(Forms, [binary, debug_info,\n\
                                        {debug_info_key, {des3_cbc, Key}}]) of\n\
                 {ok, enc_subject, Bin} ->\n\
                     NoKey = beam_lib:chunks(Bin, [debug_info]),\n\
                     beam_lib:clear_crypto_key_fun(),\n\
                     ok = beam_lib:crypto_key_fun(\n\
                            fun(init) -> ok;\n\
                               ({debug_info, des3_cbc, _M, _}) -> Key end),\n\
                     WithKey = beam_lib:chunks(Bin, [debug_info]),\n\
                     beam_lib:clear_crypto_key_fun(),\n\
                     check(NoKey, WithKey);\n\
                 Other ->\n\
                     {compile_failed, Other}\n\
             end.\n\
         \n\
         check({error, beam_lib, {key_missing_or_invalid, _, _}},\n\
               {ok, {enc_subject, [{debug_info, {debug_info_v1, erl_abstract_code, _}}]}}) ->\n\
             ok;\n\
         check(NoKey, WithKey) ->\n\
             {mismatch, NoKey, WithKey}.\n",
    );

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }
    sched.code_path_mut().add_pathz(dir.clone());

    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on code path");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms);
    drop(atoms);
    let script = make_kernel_boot_script(packed_kernel);
    BootExecutor::new(&mut sched)
        .run(&script)
        .expect("kernel boot must succeed before the encrypted-debug-info probe");

    let runner_bytes =
        std::fs::read(dir.join("enc_dbg_runner.beam")).expect("read enc_dbg_runner.beam");
    let repr = dreamvm_loader::parse_beam(&runner_bytes).expect("parse enc_dbg_runner.beam");
    let module: DreamModule = lower(
        &repr,
        &TableLowerer(sched.atom_table()),
        &dreamvm::build_bif_table(),
    )
    .expect("lower enc_dbg_runner module");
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

    let result = drive_to_exit(&mut sched, &entry)
        .expect("the encrypted-debug-info round trip must complete on DREAM");

    match result.view() {
        ReprView::Atom(a) if a.atom().as_str() == "ok" => {}
        other => panic!(
            "encrypted-debug-info round trip must return ok; got {other:?}. \
             A `compile_failed` tuple means compile:forms could not encrypt \
             (des_ede3_cbc missing); a `mismatch` tuple means beam_lib could \
             not decrypt the chunk back. Full result: {result:?}"
        ),
    }

    let _ = std::fs::remove_dir_all(&dir);
}
