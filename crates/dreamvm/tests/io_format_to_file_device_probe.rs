//! Probe: `io:format/3` (and `io:put_chars/2`, `io:write/2`) to a non-raw
//! `file:open(File, [write])` device pid writes to the FILE, not stdout.
//!
//! ## The bug this gates
//!
//! `file:open(File, [write])` without the `raw` flag returns a
//! `file_io_server` Pid (not a raw `#file_descriptor{}`). DREAM's `io:format/3`
//! / `io:put_chars/2` BIFs classified a Pid device as `Device::Stdout`, so the
//! formatted bytes went to the host's stdout and the file was left EMPTY.
//! `release_handler:do_write_release/3` hit this during the R4 release arc.
//!
//! ## The fix
//!
//! A Pid device speaks the OTP io_protocol. The BIF now renders the output and
//! sends `{io_request, From, ReplyAs, {put_chars, unicode, Binary}}` to the
//! device pid, trapping for `{io_reply, ReplyAs, ok}` -- exactly what OTP's
//! `io:request(Pid, ...)` -> `execute_request/3` does. `file_io_server`'s
//! `io_request({put_chars, Enc, Chars}, State)` writes it to the open handle.
//!
//! ## OTP references
//!
//! - `lib/stdlib/src/io.erl` `format(Io, Format, Args) -> o_request(...)`,
//!   `request(Pid, Request, ErrorTag) when is_pid(Pid)`, `io_request(Pid, ...)`.
//! - `lib/kernel/src/file_io_server.erl` `io_request({put_chars, Enc, Chars}, _)`.
//!
//! ## BEAM-compat (ADR 0008)
//!
//! The file content after `io:format(Fd, "~p~n", [Term])` must be the SAME
//! bytes C BEAM produces. The probe writes a term via `~p~n`, a string via
//! `io:put_chars/2`, and a term via `io:write/2`, then reads the file back and
//! asserts the exact bytes -- the same rendering OTP's `io_lib:format`/
//! `io_lib:write` produce.
//!
//! The test uses the OTP selected by `DREAM_OTP_ROOT` or the `erl` on `PATH`,
//! and skips when neither source provides `erlc`.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_ir::{DreamModule, lower};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_process::ExitReason;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_sched::SchedulerExitReason;
use dreamvm_sched::{
    BootExecutor, EntryPoint, RunResult, Scheduler, SpawnOpts, kernel_app_keys_from_code_path,
    pack_app_descriptor_etf,
};
use dreamvm_test_toolchain::OtpInstallation;
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers (mirror file_io_server_probe.rs)
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("ascii atom")
}

fn make_kernel_boot_script(packed_kernel: EtfTerm) -> BootScript {
    BootScript {
        name: "io_format_to_file_device_probe_kernel_boot".into(),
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
        ],
    }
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

fn drive_to_exit(sched: &mut Scheduler, entry: &dreamvm_term::Pid) -> Result<EtfTerm, String> {
    let mut consecutive_drains = 0;
    for _ in 0..500_000 {
        match sched.run_one() {
            #[cfg(feature = "term-heap-kernel-migration")]
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if &pid == entry => {
                return dreamvm_etf::owned_to_etf(value).map_err(|error| error.to_string());
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            RunResult::Exited(pid, ExitReason::Normal, value) if &pid == entry => {
                return dreamvm_etf::dream_to_etf(&value).map_err(|error| error.to_string());
            }
            RunResult::Exited(pid, reason, _) if &pid == entry => {
                return Err(format!("entry exited abnormally: {reason:?}"));
            }
            RunResult::Exception(pid, exc) if &pid == entry => {
                return Err(format!("entry raised: {exc:?}"));
            }
            RunResult::Drained => {
                sched.park_for_io_public(10);
                consecutive_drains += 1;
                if consecutive_drains > 500 {
                    return Err("scheduler stayed drained for five seconds: deadlock".to_string());
                }
            }
            _ => {
                consecutive_drains = 0;
            }
        }
    }
    Err("entry did not complete within 500_000 slots".into())
}

// ---------------------------------------------------------------------------
// Test
// ---------------------------------------------------------------------------

/// `io:format/3` + `io:put_chars/2` + `io:write/2` to a non-raw write device
/// land in the FILE (the mis-routed-to-stdout regression).
#[test]
fn io_format_to_write_device_lands_in_file() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("build tokio multi-thread runtime");
    rt.block_on(async { io_format_to_write_device_lands_in_file_inner() });
}

fn io_format_to_write_device_lands_in_file_inner() {
    let (otp, erlc) = match OtpInstallation::discover().and_then(|otp| {
        let erlc = otp.executable("erlc")?;
        Ok((otp, erlc))
    }) {
        Ok(tools) => tools,
        Err(error) => {
            eprintln!("SKIP io_format_to_file_device_probe: {error}");
            return;
        }
    };
    let ebins = otp.ebin_dirs().unwrap_or_else(|error| panic!("{error}"));

    let dir = unique_tmpdir("io-format-to-file-device");
    let out_file = dir.join("out.txt");
    let out_path_erlang = out_file.to_string_lossy().into_owned();

    // The probe opens the file for WRITE (non-raw -> file_io_server Pid), writes
    // via three io paths, closes, and returns ok. The Rust side reads the file
    // back and asserts the exact bytes against the OTP rendering.
    //
    //   io:format(Fd, "~p~n", [{tag, 1}])  -> "{tag,1}\n"
    //   io:put_chars(Fd, "plain\n")         -> "plain\n"
    //   io:write(Fd, [a, b])                -> "[a,b]"   (no newline; ~w form)
    let probe_src = format!(
        "-module(io_format_to_file_device_probe).\n\
         -export([run/0]).\n\
         run() ->\n\
             {{ok, Fd}} = file:open(\"{path}\", [write]),\n\
             true = is_pid(Fd),\n\
             ok = io:format(Fd, \"~p~n\", [{{tag, 1}}]),\n\
             ok = io:put_chars(Fd, \"plain\\n\"),\n\
             ok = io:write(Fd, [a, b]),\n\
             ok = file:close(Fd),\n\
             ok.\n",
        path = out_path_erlang.replace('\\', "\\\\").replace('"', "\\\"")
    );
    compile(&erlc, &dir, "io_format_to_file_device_probe", &probe_src);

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
        .expect("kernel boot must succeed");

    let beam_bytes =
        std::fs::read(dir.join("io_format_to_file_device_probe.beam")).expect("read probe .beam");
    let repr = dreamvm_loader::parse_beam(&beam_bytes).expect("parse .beam");
    let module: DreamModule =
        lower(&repr, &dreamvm::build_bif_table()).expect("lower probe module");
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("portable test module activates");

    let run_atom = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: run_atom,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let result = drive_to_exit(&mut sched, &entry).expect("probe must complete successfully");
    assert!(
        matches!(&result, EtfTerm::Atom(a) if a.as_str() == "ok"),
        "probe must return ok, got {result:?}"
    );

    // The whole point: the bytes are IN THE FILE, not on stdout.
    let contents = std::fs::read_to_string(&out_file).expect("read back out.txt");
    assert_eq!(
        contents, "{tag,1}\nplain\n[a,b]",
        "io:format/3 (~p~n) + io:put_chars/2 + io:write/2 to a file_io_server \
         device pid must write OTP-rendered bytes to the FILE, not stdout. \
         Empty/short content means the device pid was mis-routed to stdout."
    );

    let _ = std::fs::remove_dir_all(&dir);
}
