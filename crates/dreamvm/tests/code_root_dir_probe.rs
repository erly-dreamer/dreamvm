//! Probe: `code:root_dir/0` returns a non-empty charlist.
//!
//! Drives `code:root_dir/0` and `code:lib_dir/0` through the full
//! `dispatch_code_bif` intercept path in `dreamvm-interp`.  Compiled
//! against the `mise.toml`-pinned OTP so the test exercises real BIF dispatch,
//! not a stub.
//!
//! Acceptance criteria:
//! - `code:root_dir/0` -> a non-empty proper list (charlist).
//! - `code:lib_dir/0`  -> the same charlist with "/lib" appended.
//! - No `{error, _}` tuple or atom `error` in either return value.
//!
//! The installation is selected through `DREAM_OTP_ROOT` or the `erl` on
//! `PATH`. Release preflight requires the pinned version; an ordinary local
//! test reports and skips an unavailable external toolchain.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SpawnOpts};
use dreamvm_test_toolchain::OtpInstallation;
use erly_etf::Term as EtfTerm;

// ---------------------------------------------------------------------------
// Helpers shared with other probe tests in this suite
// ---------------------------------------------------------------------------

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
    assert!(status.success(), "erlc compilation failed for {name}");
}

/// Spin the scheduler until the entry process exits; return its exit value.
fn drive(sched: &mut Scheduler, entry: &dreamvm_term::Pid) -> EtfTerm {
    for _ in 0..8_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if &pid == entry => {
                return dreamvm_etf::owned_to_etf(value).expect("portable code path result");
            }
            RunResult::Exception(pid, exc) if &pid == entry => {
                panic!("entry process raised: {exc:?}")
            }
            RunResult::Drained => panic!("scheduler drained without entry process exiting"),
            _ => {}
        }
    }
    panic!("entry process did not reach a terminal state in 8000 slots")
}

/// Decode a proper charlist to a Rust String for assertion messages.
fn charlist_to_string(term: &EtfTerm) -> Option<String> {
    let mut buf = String::new();
    let elements = match term {
        EtfTerm::Nil => return Some(buf),
        EtfTerm::List { elements, tail } if matches!(tail.as_ref(), EtfTerm::Nil) => elements,
        _ => return None,
    };
    for element in elements {
        let codepoint = match element {
            EtfTerm::SmallInteger(value) => u32::from(*value),
            EtfTerm::Integer(value) => u32::try_from(*value).ok()?,
            _ => return None,
        };
        buf.push(char::from_u32(codepoint)?);
    }
    Some(buf)
}

// ---------------------------------------------------------------------------
// Test
// ---------------------------------------------------------------------------

/// `code:root_dir/0` returns a non-empty charlist whose "/lib" suffix equals
/// `code:lib_dir/0`.
///
/// Drives both BIFs through the full interp dispatch path over a scheduler
/// that has the pinned OTP code path set, so `derive_otp_root_from_code_path`
/// can identify the root from an OTP-layout `<root>/lib/<app>/ebin` entry.
#[test]
fn code_root_dir_returns_non_empty_charlist() {
    let installation = match OtpInstallation::discover() {
        Ok(installation) => installation,
        Err(error) => {
            eprintln!("SKIP code_root_dir_returns_non_empty_charlist: {error}");
            return;
        }
    };
    let erlc = match installation.executable("erlc") {
        Ok(erlc) => erlc,
        Err(error) => {
            eprintln!("SKIP code_root_dir_returns_non_empty_charlist: {error}");
            return;
        }
    };
    let ebins = match installation.ebin_dirs() {
        Ok(ebins) => ebins,
        Err(error) => {
            eprintln!("SKIP code_root_dir_returns_non_empty_charlist: {error}");
            return;
        }
    };

    let dir = unique_tmpdir("code-root-dir");

    compile(
        &erlc,
        &dir,
        "code_root_dir_caller",
        "-module(code_root_dir_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             Root = code:root_dir(),\n\
             Lib  = code:lib_dir(),\n\
             %% Both must be non-empty proper lists (charlists).\n\
             true = is_list(Root),\n\
             true = length(Root) > 0,\n\
             true = is_list(Lib),\n\
             %% lib_dir/0 must equal root_dir() ++ \"/lib\".\n\
             true = (Lib =:= Root ++ \"/lib\"),\n\
             {ok, Root, Lib}.\n",
    );

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table())
        .expect("qualified test VM clock");

    // Populate the code path with all OTP ebin dirs so
    // `derive_otp_root_from_code_path` finds an OTP-layout entry and can
    // return the real install root rather than the CWD fallback.
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }
    sched.code_path_mut().add_pathz(dir.clone());

    let bytes = std::fs::read(dir.join("code_root_dir_caller.beam"))
        .expect("read code_root_dir_caller.beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse .beam");
    let module: DreamModule = lower(&repr, &dreamvm::build_bif_table()).expect("lower module");
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("portable test module activates");

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let result = drive(&mut sched, &entry);

    // Expected: {ok, Root, Lib} where both are non-empty charlists.
    match &result {
        EtfTerm::Tuple(elems) if elems.len() == 3 => {
            match &elems[0] {
                EtfTerm::Atom(a) => assert_eq!(a.as_str(), "ok"),
                other => panic!("expected ok atom in first position, got {other:?}"),
            }
            let root_str = charlist_to_string(&elems[1]).expect(
                "code:root_dir/0 must return a proper charlist, not an error tuple or atom",
            );
            let lib_str = charlist_to_string(&elems[2])
                .expect("code:lib_dir/0 must return a proper charlist, not an error tuple or atom");
            assert!(
                !root_str.is_empty(),
                "code:root_dir/0 returned an empty charlist"
            );
            assert_eq!(
                lib_str,
                format!("{root_str}/lib"),
                "code:lib_dir/0 must equal code:root_dir() ++ \"/lib\""
            );
        }
        other => panic!("expected {{ok, Root, Lib}} tuple, got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}
