//! inets `httpd` DEEP request-pipeline differential (DREAM vs C BEAM).
//!
//! The companion to `httpd_serve_diff.rs` (static file serving). Where that test
//! proves `mod_get`/`mod_head`/`mod_dir`, this one drives the FULL mod chain
//! through one booted `httpd` instance and diffs every response byte-for-byte
//! against C BEAM (OTP 29.0.5):
//!
//! | Scenario          | Mod under test       | Contract                          |
//! |-------------------|----------------------|-----------------------------------|
//! | ALIAS_REWRITE     | `mod_alias`          | `{alias,_}` -> aliased doc, 200   |
//! | ESI_HELLO         | `mod_esi`            | dynamic handler, chunked 200      |
//! | ESI_INPUT         | `mod_esi`            | query-string Input echoed back    |
//! | ESI_STATUS_201    | `mod_esi`            | `status:` pseudo-header -> 201     |
//! | ESI_CRASH_500     | `mod_esi`/`httpd_response` | handler raises -> 500 page   |
//! | RANGE_206         | `mod_range`          | `Range:` -> 206 + Content-Range   |
//! | RANGE_SUFFIX_206  | `mod_range`          | `bytes=-N` suffix range -> 206    |
//! | RANGE_OPEN_206    | `mod_range`          | `bytes=N-` open range -> 206      |
//! | RANGE_MULTI_206   | `mod_range`          | multi-range -> multipart/byteranges |
//! | RANGE_UNSAT_416   | `mod_range`          | unsatisfiable range -> 416        |
//! | ESI_ENV           | `mod_esi`/`httpd_script_env` | stable ESI Env keys       |
//! | ESI_POST          | `mod_esi`            | POST entity body -> handler Input |
//! | IF_MODIFIED_304   | `mod_responsecontrol`| `If-Modified-Since:` -> 304        |
//! | AUTH_NO_CREDS_401 | `mod_auth`           | 401 + `WWW-Authenticate: Basic`   |
//! | AUTH_GOOD_200     | `mod_auth`           | valid Basic creds -> 200 + body   |
//! | AUTH_BAD_401      | `mod_auth`           | bad Basic creds -> 401            |
//! | AUTH_GROUP_200    | `mod_auth`           | `require_group` member -> 200     |
//! | AUTH_GROUP_DENIED_401 | `mod_auth`       | authed non-member -> 401          |
//! | DIR_LISTING       | `mod_dir`            | HTML index listing (dates folded) |
//!
//! ## Why this is a strong result
//!
//! Two `.beam` fixtures (`httpd_modchain_probe` + the `httpd_esi_callbacks` ESI
//! callback module) run on BOTH VMs. On each, the probe boots inets, starts
//! `httpd` on a loopback port with the deep mod chain wired up, and drives raw
//! `gen_tcp` HTTP/1.1 requests at its own server -- exercising URL rewriting,
//! dynamic Erlang handlers (with chunked transfer-encoding, `status:` overrides,
//! and crash-to-500), HTTP Range requests, conditional GET, and Basic auth
//! against an on-disk plain passwd file. The normalized response bytes
//! (Date/ETag/Last-Modified/Server folded to a token; everything else
//! byte-exact -- status lines, Content-Type, Content-Length/Content-Range,
//! WWW-Authenticate challenge, chunk framing, body) must match C BEAM exactly.
//!
//! No mocks: a real OTP `httpd`, real `mod_esi`/`mod_auth`, a real loopback
//! socket, real files. Readiness is the OS-bound port (no timing sleeps). The C
//! BEAM oracle is generated live from the IDENTICAL fixtures via the selected
//! `erl`.
//!
//! OTP discovery uses `DREAM_OTP_ROOT` or `erl` on `PATH`.

mod support;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_ir::DreamModule;
use dreamvm_sched::{
    BootExecutor, Scheduler, kernel_app_keys_from_code_path, pack_app_descriptor_etf,
};
use erly_symbols::Atom;

fn otp_root() -> Option<PathBuf> {
    support::otp_root(file!())
}

fn collect_otp_ebin_dirs(otp_root: &Path) -> Vec<PathBuf> {
    support::otp_ebin_dirs(otp_root)
}

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("ascii atom")
}

fn preload_bytes(sched: &mut Scheduler, label: &str, bytes: &[u8]) {
    let repr = dreamvm_loader::parse_beam(bytes)
        .unwrap_or_else(|e| panic!("{label}.beam: parse failed: {e:?}"));
    let module: DreamModule = dreamvm_ir::lower(&repr, &BifTable::new())
        .unwrap_or_else(|e| panic!("{label}.beam: lower failed: {e:?}"));
    let _module = sched
        .activate_portable_module(Arc::new(module))
        .expect("portable test module activates");
}

/// A unique, fresh, empty directory under the system tempdir.
fn fresh_tempdir(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "httpd_modchain_{tag}_{}_{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("mkdir tempdir");
    dir
}

/// Generate the C BEAM oracle: run the IDENTICAL `httpd_modchain_probe:run/1`
/// fixture (with the ESI callback module on the path) on the selected OTP.
fn otp_oracle(otp_root: &Path, fixtures_dir: &Path) -> String {
    let root = fresh_tempdir("otp_root");
    let out_file = fresh_tempdir("otp_out").join("responses.txt");

    let status = Command::new(support::otp_executable(otp_root, "erl"))
        .arg("-noshell")
        // The shared fixture directory also contains reduced OTP-module
        // fixtures. Keep it behind the reference VM's own code path so those
        // fixtures cannot shadow modules such as `global` during kernel boot.
        .arg("-pz")
        .arg(fixtures_dir)
        .arg("-eval")
        .arg(format!(
            "httpd_modchain_probe:run([\"{}\", \"{}\"]), halt().",
            root.display(),
            out_file.display(),
        ))
        .status()
        .expect("run httpd_modchain_probe on C BEAM via erl");
    assert!(
        status.success(),
        "the C BEAM oracle (httpd_modchain_probe:run/1 on erl) did not run cleanly"
    );

    let bytes = std::fs::read_to_string(&out_file).expect("read C BEAM oracle response file");
    let _ = std::fs::remove_dir_all(&root);
    bytes
}

/// Run the probe on DREAM through the BootExecutor and return the normalized
/// response bytes the fixture writes to `out_file`.
fn dream_run(otp_ebins: &[PathBuf], fixtures_dir: &Path) -> String {
    let root = fresh_tempdir("dream_root");
    let out_file = fresh_tempdir("dream_out").join("responses.txt");

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table())
        .expect("qualified test VM clock");
    for ebin in otp_ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }
    // Put the fixtures dir on the code path so `code:which(httpd_esi_callbacks)`
    // resolves the ESI callback module's on-disk `.beam` -- exactly as C BEAM's
    // `-pa fixtures` does. mod_esi's store/2 calls httpd_util:module_validate/1,
    // which rejects the {erl_script_alias, ...} config unless the callback
    // module is resolvable via code:which (httpd_util.erl:770). This mirrors a
    // real deployment where the ESI handler is a `.beam` on the code path.
    sched.code_path_mut().add_pathz(fixtures_dir.to_path_buf());

    // Both the probe AND the ESI callback module it dispatches to must be
    // loaded: mod_esi resolves the callback via list_to_existing_atom +
    // code:ensure_loaded, so the module has to be in the code table.
    preload_bytes(
        &mut sched,
        "httpd_modchain_probe",
        dreamvm_test_fixtures::fixture_bytes("httpd_modchain_probe"),
    );
    preload_bytes(
        &mut sched,
        "httpd_esi_callbacks",
        dreamvm_test_fixtures::fixture_bytes("httpd_esi_callbacks"),
    );

    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on the code path");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms)
        .expect("pack validated kernel application descriptor");

    // run([Root, OutFile]) as an ETF arg list (a proper list of two strings).
    let arg_list = erly_etf::Term::List {
        elements: vec![
            string_term(&root.to_string_lossy()),
            string_term(&out_file.to_string_lossy()),
        ],
        tail: Box::new(erly_etf::Term::Nil),
    };

    let script = BootScript {
        name: "httpd_modchain_probe".into(),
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
                module: atom("httpd_modchain_probe"),
                function: atom("run"),
                args: vec![arg_list],
            }),
        ],
    };

    // gen_tcp:listen/connect spawn async driver tasks via Handle::try_current().
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime for httpd_modchain_diff");
    let _guard = runtime.handle().enter();

    // The boot driver inherits its group leader when it is admitted. Prepare
    // the shipped init relay and kernel I/O before starting the kernel script;
    // kernel user_sup remains responsible for registering user.
    let io_bootstrap = BootScript {
        name: "httpd_modchain_diff_kernel_io".into(),
        version: "1.0".into(),
        instructions: vec![
            BootInstruction::Apply(ApplyEntry {
                module: atom("dreamvm_user_io"),
                function: atom("ensure_init_relay"),
                args: vec![],
            }),
            BootInstruction::Apply(ApplyEntry {
                module: atom("dreamvm_user_io"),
                function: atom("ensure_kernel_io_no_user"),
                args: vec![],
            }),
        ],
    };
    BootExecutor::new(&mut sched)
        .run(&io_bootstrap)
        .expect("canonical init relay and kernel I/O bootstrap");
    dreamvm_sched::controllers::boot_executor::admit_boot_init_identity(&mut sched)
        .expect("original boot owner admits its init relay");

    let outcome = BootExecutor::new(&mut sched)
        .with_apply_slot_budget(100_000_000)
        .run(&script);

    if let Err(e) = outcome {
        panic!(
            "httpd_modchain_diff: DREAM probe failed.\n\
             Chain: kernel boot -> ensure_all_started(inets) -> inets:start(httpd) -> \
             raw gen_tcp requests through the deep mod chain -> write responses.\n\
             First failure:\n  {e}\n"
        );
    }

    let bytes = std::fs::read_to_string(&out_file)
        .expect("DREAM probe did not write the response file (httpd mod chain failed)");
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
fn httpd_mod_chain_matches_c_beam() {
    let Some(otp_root) = otp_root() else {
        return;
    };

    let otp_ebins = collect_otp_ebin_dirs(&otp_root);
    assert!(!otp_ebins.is_empty(), "expected ebin dirs under OTP lib");

    let fixtures_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../dreamvm-test-fixtures/fixtures")
        .canonicalize()
        .expect("fixtures dir resolves");

    // C BEAM oracle (live, from the identical fixtures).
    let oracle = otp_oracle(&otp_root, &fixtures_dir);
    // Every scenario block must be present, so a future regression that drops a
    // scenario (rather than diverging within one) still fails this test loudly.
    for marker in [
        "===BEGIN ALIAS_REWRITE===",
        "===BEGIN ESI_HELLO===",
        "===BEGIN AUTH_GOOD_200===",
        "===BEGIN RANGE_SUFFIX_206===",
        "===BEGIN RANGE_OPEN_206===",
        "===BEGIN RANGE_MULTI_206===",
        "===BEGIN RANGE_UNSAT_416===",
        "===BEGIN ESI_ENV===",
        "===BEGIN ESI_POST===",
        "===BEGIN AUTH_GROUP_200===",
        "===BEGIN AUTH_GROUP_DENIED_401===",
        "===BEGIN DIR_LISTING===",
    ] {
        assert!(
            oracle.contains(marker),
            "oracle missing scenario block {marker}:\n{oracle}"
        );
    }

    // DREAM run.
    let dream = dream_run(&otp_ebins, &fixtures_dir);

    if dream != oracle {
        panic!(
            "httpd mod-chain response bytes DIVERGE from C BEAM.\n\n\
             ===== C BEAM (oracle) =====\n{oracle}\n\
             ===== DREAM =====\n{dream}\n"
        );
    }
}
