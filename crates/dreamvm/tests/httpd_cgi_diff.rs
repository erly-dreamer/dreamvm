//! inets `httpd` `mod_cgi` differential (DREAM vs C BEAM).
//!
//! The companion to `httpd_modchain_diff.rs` (which proves the in-VM Erlang
//! handler path, `mod_esi`). This one proves `mod_cgi`: an external EXECUTABLE
//! CGI script run by httpd via a PORT.
//!
//! `mod_cgi` maps a `{script_alias, {"/cgi-bin/", Dir}}` URL onto an on-disk
//! executable and runs it with:
//!
//! ```erlang
//! open_port({spawn, Script}, [binary, stream, {cd, Dir}, {env, Env}])
//! ```
//!
//! passing the CGI environment variables on the child's environment (the
//! `{env, Env}` port option), the request entity body on the child's stdin
//! (`port_command/2`), and parsing the script's stdout (a CGI response: a
//! header block, a blank line, then the body) into the HTTP response.
//!
//! | Scenario        | Contract under test                                   |
//! |-----------------|-------------------------------------------------------|
//! | CGI_GET         | CGI env-var passing: REQUEST_METHOD, QUERY_STRING,    |
//! |                 | SCRIPT_NAME, GATEWAY_INTERFACE, SERVER_PROTOCOL, the  |
//! |                 | HTTP_* request headers -> the `{env, Env}` port option |
//! | CGI_POST        | the request entity body on the script's stdin         |
//! |                 | (`port_command/2`) + CONTENT_LENGTH                    |
//! | CGI_STATUS_201  | a `Status: 201 Created` CGI header -> HTTP 201         |
//! | CGI_HEAD        | a HEAD request: headers only, no body                 |
//!
//! No mocks: a real OTP `httpd`, real `mod_cgi`, a real `/bin/sh` CGI script on
//! disk, a real loopback socket, a real `open_port({spawn, ...})` exec. The C
//! BEAM oracle is generated live from the IDENTICAL fixture via the selected
//! `erl`. The normalized response bytes (Date/Server folded to a token;
//! everything else byte-exact -- status lines, Content-Type, the echoed CGI
//! env, the stdin body) must match C BEAM exactly.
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
    let dir = std::env::temp_dir().join(format!("httpd_cgi_{tag}_{}_{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("mkdir tempdir");
    dir
}

/// Generate the C BEAM oracle: run the IDENTICAL `httpd_cgi_probe:run/1`
/// fixture on the selected OTP.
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
            "httpd_cgi_probe:run([\"{}\", \"{}\"]), halt().",
            root.display(),
            out_file.display(),
        ))
        .status()
        .expect("run httpd_cgi_probe on C BEAM via erl");
    assert!(
        status.success(),
        "the C BEAM oracle (httpd_cgi_probe:run/1 on erl) did not run cleanly"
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
    sched.code_path_mut().add_pathz(fixtures_dir.to_path_buf());

    preload_bytes(
        &mut sched,
        "httpd_cgi_probe",
        dreamvm_test_fixtures::fixture_bytes("httpd_cgi_probe"),
    );

    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on the code path");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms)
        .expect("pack the validated kernel application descriptor");

    // run([Root, OutFile]) as an ETF arg list (a proper list of two strings).
    let arg_list = erly_etf::Term::List {
        elements: vec![
            string_term(&root.to_string_lossy()),
            string_term(&out_file.to_string_lossy()),
        ],
        tail: Box::new(erly_etf::Term::Nil),
    };

    let script = BootScript {
        name: "httpd_cgi_probe".into(),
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
                module: atom("httpd_cgi_probe"),
                function: atom("run"),
                args: vec![arg_list],
            }),
        ],
    };

    // gen_tcp:listen/connect AND open_port({spawn, ...}) spawn async driver
    // tasks via Handle::try_current().
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime for httpd_cgi_diff");
    let _guard = runtime.handle().enter();

    // The script driver inherits its group leader at admission. Bootstrap
    // the shipped init relay and kernel I/O before publishing the driver,
    // matching embedded application startup and OTP's initial init process.
    let io_bootstrap = BootScript {
        name: "httpd_cgi_kernel_io".into(),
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
            "httpd_cgi_diff: DREAM probe failed.\n\
             Chain: kernel boot -> ensure_all_started(inets) -> inets:start(httpd) -> \
             raw gen_tcp request -> mod_cgi open_port({{spawn, Script}}, [{{env, Env}}]) -> \
             script stdout parsed as the HTTP response.\n\
             First failure:\n  {e}\n"
        );
    }

    let bytes = std::fs::read_to_string(&out_file)
        .expect("DREAM probe did not write the response file (httpd mod_cgi failed)");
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
fn httpd_mod_cgi_matches_c_beam() {
    let Some(otp_root) = otp_root() else {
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
    // Every scenario block must be present, so a future regression that drops a
    // scenario (rather than diverging within one) still fails this test loudly.
    for marker in [
        "===BEGIN CGI_GET===",
        "===BEGIN CGI_POST===",
        "===BEGIN CGI_STATUS_201===",
        "===BEGIN CGI_HEAD===",
    ] {
        assert!(
            oracle.contains(marker),
            "oracle missing scenario block {marker}:\n{oracle}"
        );
    }
    // The env-var passing contract: the GET block must carry the echoed CGI env.
    assert!(
        oracle.contains("REQUEST_METHOD=GET") && oracle.contains("HTTP_X_DREAM=hello"),
        "oracle missing the echoed CGI env (env-var passing broke):\n{oracle}"
    );
    // The stdin request-body contract: the POST block must echo the body.
    assert!(
        oracle.contains("STDIN=key=value"),
        "oracle missing the stdin entity body echo:\n{oracle}"
    );

    // DREAM run.
    let dream = dream_run(&otp_ebins, &fixtures_dir);

    if dream != oracle {
        panic!(
            "httpd mod_cgi response bytes DIVERGE from C BEAM.\n\n\
             ===== C BEAM (oracle) =====\n{oracle}\n\
             ===== DREAM =====\n{dream}\n"
        );
    }
}
