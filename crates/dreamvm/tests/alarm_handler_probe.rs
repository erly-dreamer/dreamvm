//! Probe: `alarm_handler` (the sasl default alarm store) over OTP's own
//! `alarm_handler.beam` running UNMODIFIED on DREAM's interpreter.
//!
//! ## What this proves
//!
//! `alarm_handler` is a `gen_event` handler whose state is a plain alarm list.
//! `set_alarm/1` prepends, `clear_alarm/1` does `lists:keydelete(Id, 1, Alarms)`
//! (removes the FIRST matching alarm -- i.e. the most-recently-set one, since the
//! list is LIFO), and `get_alarms/0` returns the list verbatim. The load-bearing
//! BEAM-compat facts (verified against `lib/sasl/src/alarm_handler.erl`):
//!
//! - `get_alarms()` on an empty store is `[]`.
//! - `set_alarm/1` prepends: after `set({a,X})` then `set({b,Y})`,
//!   `get_alarms()` is `[{b,Y}, {a,X}]`.
//! - `clear_alarm(Id)` is `keydelete(Id, 1, _)`: it removes the single
//!   most-recent alarm whose first element matches `Id`, leaving any older
//!   same-id alarm in place.
//!
//! This probe drives the exact sequence the OTP oracle (escript on the pinned
//! C BEAM 29.0.5) produces and asserts the identical `get_alarms` shapes. No
//! mocks: the real `dreamvm_sched::Scheduler` boots the OTP `gen_event` +
//! `alarm_handler.beam`.
//!
//! ## Toolchain requirement
//!
//! The test uses the OTP selected by `DREAM_OTP_ROOT` or the `erl` on `PATH`.
//! When neither source provides `erlc`, it prints a skip notice and exits.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_ir::{DreamModule, lower};
use dreamvm_sched::SchedulerExitReason;
use dreamvm_sched::{
    BootExecutor, EntryPoint, RunResult, Scheduler, SpawnOpts, kernel_app_keys_from_code_path,
    pack_app_descriptor_etf,
};
use dreamvm_test_toolchain::OtpInstallation;
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

fn otp_tools(test: &str) -> Option<(OtpInstallation, PathBuf)> {
    match OtpInstallation::discover().and_then(|otp| {
        let erlc = otp.executable("erlc")?;
        Ok((otp, erlc))
    }) {
        Ok(tools) => Some(tools),
        Err(error) => {
            eprintln!("SKIP {test}: {error}");
            None
        }
    }
}

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("ascii atom")
}

fn make_kernel_boot_script(packed_kernel: EtfTerm) -> BootScript {
    BootScript {
        name: "alarm_handler_probe_kernel_boot".into(),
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
    for _ in 0..1_000_000 {
        match sched.run_one() {
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if &pid == entry => {
                return dreamvm_etf::owned_to_etf(value).map_err(|error| error.to_string());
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
                    return Err("scheduler drained continuously (deadlock)".into());
                }
            }
            _ => consecutive_drains = 0,
        }
    }
    Err("entry did not complete within 1_000_000 slots".into())
}

fn list_elems(t: &EtfTerm) -> Option<&[EtfTerm]> {
    match t {
        EtfTerm::Nil => Some(&[]),
        EtfTerm::List { elements, tail } if matches!(tail.as_ref(), EtfTerm::Nil) => Some(elements),
        _ => None,
    }
}

fn atom_name(t: &EtfTerm) -> Option<String> {
    match t {
        EtfTerm::Atom(a) => Some(a.as_str().to_owned()),
        _ => None,
    }
}

/// Decode an `{Id, Desc}` alarm where both Id and Desc are atoms, into the
/// `(id, desc)` pair of atom names. (The probe uses atom descriptions so the
/// shape is trivially comparable without charlist handling.)
fn decode_alarm(t: &EtfTerm) -> Option<(String, String)> {
    let EtfTerm::Tuple(elems) = t else {
        return None;
    };
    if elems.len() != 2 {
        return None;
    }
    Some((atom_name(&elems[0])?, atom_name(&elems[1])?))
}

fn decode_alarms(t: &EtfTerm) -> Vec<(String, String)> {
    list_elems(t)
        .expect("alarm list")
        .iter()
        .map(|a| decode_alarm(a).expect("alarm {Id,Desc} shape"))
        .collect()
}

#[test]
fn alarm_handler_set_clear_get_match_c_beam() {
    // Construct, drive and retire the scheduler on its BEAM execution stack.
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .name("alarm-handler-beam".to_owned())
            .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
            .spawn_scoped(
                scope,
                alarm_handler_set_clear_get_match_c_beam_on_beam_stack,
            )
            .expect("start canonical BEAM test thread")
            .join()
            .unwrap_or_else(|incident| std::panic::resume_unwind(incident));
    });
}

fn alarm_handler_set_clear_get_match_c_beam_on_beam_stack() {
    let Some((otp, erlc)) = otp_tools("alarm_handler_probe") else {
        return;
    };
    let ebins = otp.ebin_dirs().unwrap_or_else(|error| panic!("{error}"));

    let dir = unique_tmpdir("alarm-handler-probe");

    // Driver replays the OTP-oracle alarm sequence and snapshots get_alarms()
    // after each step. Atom descriptions keep the comparison shape-trivial.
    let driver_src = "-module(alarm_handler_probe).\n\
         -export([run/0]).\n\
         run() ->\n\
             {ok, _} = alarm_handler:start_link(),\n\
             S0 = alarm_handler:get_alarms(),\n\
             ok = alarm_handler:set_alarm({disk_full, vol_a}),\n\
             ok = alarm_handler:set_alarm({cpu_high, host_a}),\n\
             S1 = alarm_handler:get_alarms(),\n\
             ok = alarm_handler:clear_alarm(disk_full),\n\
             S2 = alarm_handler:get_alarms(),\n\
             ok = alarm_handler:set_alarm({cpu_high, host_b}),\n\
             S3 = alarm_handler:get_alarms(),\n\
             ok = alarm_handler:clear_alarm(cpu_high),\n\
             S4 = alarm_handler:get_alarms(),\n\
             {S0, S1, S2, S3, S4}.\n";
    compile(&erlc, &dir, "alarm_handler_probe", driver_src);

    // Real kernel/logger I/O polls selected traps that use Tokio's blocking
    // worker and reactor. Keep that context alive throughout scheduler teardown.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("alarm-handler I/O runtime");
    let _runtime_guard = runtime.handle().enter();
    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table())
        .expect("qualified test VM clock");
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }
    sched.code_path_mut().add_pathz(dir.clone());

    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on code path");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms)
        .expect("pack the validated kernel application descriptor");
    drop(atoms);
    let script = make_kernel_boot_script(packed_kernel);
    BootExecutor::new(&mut sched)
        .run(&script)
        .expect("kernel boot must succeed before alarm_handler probe");

    let beam = std::fs::read(dir.join("alarm_handler_probe.beam")).expect("read driver .beam");
    let repr = dreamvm_loader::parse_beam(&beam).expect("parse driver .beam");
    let module: DreamModule =
        lower(&repr, &dreamvm::build_bif_table()).expect("lower driver module");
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

    let result = drive_to_exit(&mut sched, &entry)
        .unwrap_or_else(|e| panic!("alarm_handler driver failed: {e}"));

    let EtfTerm::Tuple(steps) = &result else {
        panic!("expected {{S0,S1,S2,S3,S4}}, got {result:?}");
    };
    assert_eq!(steps.len(), 5);

    // S0: empty store.
    assert!(
        decode_alarms(&steps[0]).is_empty(),
        "get_alarms() on empty store must be []"
    );
    // S1: set prepends -> [{cpu_high,host_a}, {disk_full,vol_a}].
    assert_eq!(
        decode_alarms(&steps[1]),
        vec![
            ("cpu_high".into(), "host_a".into()),
            ("disk_full".into(), "vol_a".into()),
        ],
        "set_alarm/1 must prepend (LIFO order)"
    );
    // S2: clear_alarm(disk_full) -> keydelete removes it -> [{cpu_high,host_a}].
    assert_eq!(
        decode_alarms(&steps[2]),
        vec![("cpu_high".into(), "host_a".into())],
        "clear_alarm/1 must remove the matching alarm"
    );
    // S3: set {cpu_high,host_b} prepends -> two cpu_high entries, newest first.
    assert_eq!(
        decode_alarms(&steps[3]),
        vec![
            ("cpu_high".into(), "host_b".into()),
            ("cpu_high".into(), "host_a".into()),
        ],
        "set_alarm/1 with a duplicate id prepends a second entry"
    );
    // S4: clear_alarm(cpu_high) -> keydelete removes ONLY the first (newest)
    // matching alarm, leaving the older one -> [{cpu_high,host_a}].
    assert_eq!(
        decode_alarms(&steps[4]),
        vec![("cpu_high".into(), "host_a".into())],
        "clear_alarm/1 is keydelete-first: removes only the most-recent same-id alarm"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
