//! inets `httpd` HTTP SERVER file-serving differential (DREAM vs C BEAM).
//!
//! This is the server-side complement to `inets_probe.rs` (which proved httpd
//! boots + listens + a single httpc round-trip). Here the FULL server response
//! contract is verified byte-for-byte against C BEAM:
//!
//! | Scenario        | What it checks                                        |
//! |-----------------|-------------------------------------------------------|
//! | GET_FILE_200    | `mod_get` serves a static .html: 200 + body + headers |
//! | GET_TXT_200     | mime-type mapping (.txt -> text/plain) + Content-Length |
//! | GET_MISSING_404 | `httpd_response` 404 Object Not Found + error page    |
//! | HEAD_FILE       | `mod_head`: 200 headers, NO body                      |
//! | GET_DIR         | `mod_dir`/`mod_get` 403 Forbidden for a bare dir GET  |
//!
//! ## Why this is a strong result
//!
//! The same `.beam` fixture (`httpd_serve_probe`) runs on BOTH VMs. On each it
//! boots inets, starts `httpd` on a loopback port serving a hermetic tempdir,
//! and drives RAW `gen_tcp` HTTP/1.1 requests at its own server -- exercising
//! the entire server socket stack end to end: `gen_tcp:listen/2` + the httpd
//! acceptor loop + `{packet, http}` request parsing + `mod_get`/`mod_head`/
//! `mod_dir` + `file:open`/`file:read` serving + the in-VM `gen_tcp` CLIENT.
//! The normalized response bytes (Date/ETag/Last-Modified/Server folded to a
//! token; everything else byte-exact) must match C BEAM exactly.
//!
//! No mocks: a real OTP `httpd`, a real loopback socket, real files. Readiness
//! is the OS-bound port (no timing sleeps). The C BEAM oracle is generated live
//! from the IDENTICAL fixture via the mise-pinned `erl`.
//!
//! Skips cleanly when OTP 29.0.1 is not installed (`mise install` provisions it).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_ir::{AtomLowerer, DreamModule};
use dreamvm_sched::{
    BootExecutor, Scheduler, kernel_app_keys_from_code_path, pack_app_descriptor_etf,
};
use erly_symbols::Atom;

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn collect_otp_ebin_dirs(otp_root: &Path) -> Vec<PathBuf> {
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

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("ascii atom")
}

fn preload_bytes(sched: &mut Scheduler, label: &str, bytes: &[u8]) {
    struct L<'a>(&'a AtomTable);
    impl AtomLowerer for L<'_> {
        fn lower_atom(&self, a: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
            self.0.intern(a.as_str()).expect("atom table cap")
        }
    }
    let repr = dreamvm_loader::parse_beam(bytes)
        .unwrap_or_else(|e| panic!("{label}.beam: parse failed: {e:?}"));
    let module: DreamModule = dreamvm_ir::lower(&repr, &L(sched.atom_table()), &BifTable::new())
        .unwrap_or_else(|e| panic!("{label}.beam: lower failed: {e:?}"));
    sched.register_module(Arc::new(module));
}

/// A unique, fresh, empty directory under the system tempdir. The probe seeds
/// its own files into it; we only need it to exist and be unique per run.
fn fresh_tempdir(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("httpd_diff_{tag}_{}_{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("mkdir tempdir");
    dir
}

/// Generate the C BEAM oracle: run the IDENTICAL `httpd_serve_probe:run/1`
/// fixture on the mise-pinned OTP, serving its own tempdir, and return the
/// normalized response bytes it writes to the out-file.
fn otp_oracle(otp_root: &Path, fixtures_dir: &Path) -> String {
    let root = fresh_tempdir("otp_root");
    let out_file = fresh_tempdir("otp_out").join("responses.txt");

    let status = Command::new(otp_root.join("bin/erl"))
        .arg("-noshell")
        // The shared fixture directory also contains reduced OTP-module
        // fixtures. Keep it behind the reference VM's own code path so those
        // fixtures cannot shadow modules such as `global` during kernel boot.
        .arg("-pz")
        .arg(fixtures_dir)
        .arg("-eval")
        .arg(format!(
            "httpd_serve_probe:run([\"{}\", \"{}\"]), halt().",
            root.display(),
            out_file.display(),
        ))
        .status()
        .expect("run httpd_serve_probe on C BEAM via erl");
    assert!(
        status.success(),
        "the C BEAM oracle (httpd_serve_probe:run/1 on erl) did not run cleanly"
    );

    let bytes = std::fs::read_to_string(&out_file).expect("read C BEAM oracle response file");
    let _ = std::fs::remove_dir_all(&root);
    bytes
}

/// Run the probe on DREAM through the BootExecutor and return the normalized
/// response bytes the fixture writes to `out_file`.
fn dream_run(otp_ebins: &[PathBuf]) -> String {
    let root = fresh_tempdir("dream_root");
    let out_file = fresh_tempdir("dream_out").join("responses.txt");

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in otp_ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }

    let probe_bytes = dreamvm_test_fixtures::fixture_bytes("httpd_serve_probe");
    preload_bytes(&mut sched, "httpd_serve_probe", probe_bytes);

    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on the code path");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms);

    // run([Root, OutFile]) as an ETF arg list (a proper list of two strings).
    let arg_list = erly_etf::Term::List {
        elements: vec![
            string_term(&root.to_string_lossy()),
            string_term(&out_file.to_string_lossy()),
        ],
        tail: Box::new(erly_etf::Term::Nil),
    };

    let script = BootScript {
        name: "httpd_serve_probe".into(),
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
                args: vec![erly_etf::Term::Atom(atom("kernel"))],
            }),
            BootInstruction::Apply(ApplyEntry {
                module: atom("httpd_serve_probe"),
                function: atom("run"),
                args: vec![arg_list],
            }),
        ],
    };

    // gen_tcp:listen/connect spawn async driver tasks via Handle::try_current().
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime for httpd_serve_diff");
    let _guard = runtime.handle().enter();

    let outcome = BootExecutor::new(&mut sched)
        .with_apply_slot_budget(100_000_000)
        .run(&script);

    if let Err(e) = outcome {
        panic!(
            "httpd_serve_diff: DREAM probe failed.\n\
             Chain: kernel boot -> ensure_all_started(inets) -> inets:start(httpd) -> \
             raw gen_tcp requests -> write responses.\nFirst failure:\n  {e}\n"
        );
    }

    let bytes = std::fs::read_to_string(&out_file)
        .expect("DREAM probe did not write the response file (httpd serve failed)");
    let _ = std::fs::remove_dir_all(&root);
    bytes
}

/// A charlist ETF term (list of byte values) for an Erlang string argument.
fn string_term(s: &str) -> erly_etf::Term {
    erly_etf::Term::List {
        elements: s
            .as_bytes()
            .iter()
            .map(|&b| erly_etf::Term::SmallInteger(b))
            .collect(),
        tail: Box::new(erly_etf::Term::Nil),
    }
}

#[test]
fn httpd_serves_files_matching_c_beam() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skipping httpd_serve_diff: mise OTP 29.0.1 not installed. \
             Run `mise install` to provision the pinned toolchain."
        );
        return;
    };

    let otp_ebins = collect_otp_ebin_dirs(&otp_root);
    assert!(!otp_ebins.is_empty(), "expected ebin dirs under OTP lib");

    let fixtures_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../dreamvm-test-fixtures/fixtures")
        .canonicalize()
        .expect("fixtures dir resolves");

    // C BEAM oracle (live, from the identical fixture).
    let oracle = otp_oracle(&otp_root, &fixtures_dir);
    assert!(
        oracle.contains("===BEGIN GET_FILE_200==="),
        "oracle output malformed:\n{oracle}"
    );

    // DREAM run.
    let dream = dream_run(&otp_ebins);

    if dream != oracle {
        panic!(
            "httpd response bytes DIVERGE from C BEAM.\n\n\
             ===== C BEAM (oracle) =====\n{oracle}\n\
             ===== DREAM =====\n{dream}\n"
        );
    }
}
