//! inets `httpd` over HTTPS (essl socket_type) differential (DREAM vs C BEAM).
//!
//! This is the TLS-over-httpd complement to `httpd_serve_diff.rs` (which serves
//! over plain TCP). It targets the INTEGRATION of the inets `httpd` server with
//! the `ssl` subsystem: an httpd listening on a TLS socket (the
//! `{socket_type, {essl, SslOpts}}` config) and serving over it.
//!
//! | Scenario   | What it checks                                              |
//! |------------|-------------------------------------------------------------|
//! | INFO       | `httpd:info/2` reports the essl socket_type (`{ssl, _}`)     |
//! | GET_STATIC | a static .html GET over HTTPS: 200 + body + headers         |
//! | GET_ESI    | a mod_esi dynamic response over HTTPS (chunked)             |
//! | GET_MISSING| 404 Object Not Found over TLS                              |
//! | KEEPALIVE  | two GETs over ONE TLS session (HTTP/1.1 keep-alive)        |
//! | LARGE      | a ~40 KiB static response over TLS (ssl record chunking)   |
//!
//! ## Why this is a strong result
//!
//! The same `.beam` fixture (`httpd_https_probe` + its `httpd_https_esi`
//! mod_esi callback) runs on BOTH VMs. On each it boots inets, starts `httpd`
//! with `{socket_type, {essl, [{certfile,_},{keyfile,_}]}}` on a loopback TLS
//! socket serving a hermetic tempdir, and drives RAW `ssl:connect` HTTP/1.1
//! requests at its own server -- exercising the whole TLS-over-httpd stack end
//! to end: `ssl:listen/2` (httpd's listen socket) + the httpd acceptor's
//! `ssl:transport_accept/2` + `ssl:handshake/2` (negotiate) +
//! `ssl:controlling_process/2` + `ssl:setopts/2` + `ssl:recv`/`ssl:send` +
//! `ssl:close`, plus the in-VM `ssl` CLIENT. The normalized response bytes
//! (Date/ETag/Last-Modified/Server folded to a token; everything else
//! byte-exact) must match C BEAM exactly.
//!
//! No mocks: a real OTP `httpd`, a real loopback TLS socket, a real self-signed
//! cert (generated per run via `rcgen`), real files. Readiness is the OS-bound
//! port (no timing sleeps). The C BEAM oracle is generated live from the
//! IDENTICAL fixture via the mise-pinned `erl`, loading the SAME cert/key files
//! so both VMs negotiate against an identical PKI.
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
use rcgen::{CertificateParams, DnType, KeyPair, PKCS_ECDSA_P256_SHA256, SanType};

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

/// A unique, fresh, empty directory under the system tempdir.
fn fresh_tempdir(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "httpd_https_diff_{tag}_{}_{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("mkdir tempdir");
    dir
}

/// A self-signed cert + key pair, written as PEM files, carrying the loopback
/// SAN (`localhost` DNS + `127.0.0.1` IP) so a `127.0.0.1` connect verifies if
/// a client ever turns verification on. Generated once per run and shared by
/// BOTH the DREAM run and the C BEAM oracle so the two negotiate against an
/// identical PKI. Returns (cert_pem_path, key_pem_path).
fn write_self_signed_pem(dir: &Path) -> (PathBuf, PathBuf) {
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("leaf key");
    let mut params = CertificateParams::new(vec!["localhost".to_owned()]).expect("leaf params");
    params
        .distinguished_name
        .push(DnType::CommonName, "dream-httpd-https-probe");
    params
        .subject_alt_names
        .push(SanType::IpAddress("127.0.0.1".parse().expect("valid IP")));
    let cert = params.self_signed(&key).expect("self-sign cert");

    let cert_pem = dir.join("cert.pem");
    let key_pem = dir.join("key.pem");
    std::fs::write(&cert_pem, cert.pem()).expect("write cert pem");
    std::fs::write(&key_pem, key.serialize_pem()).expect("write key pem");
    (cert_pem, key_pem)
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

/// The `run/1` argument list: [Root, CertFile, KeyFile, OutFile].
fn arg_list(root: &Path, cert: &Path, key: &Path, out_file: &Path) -> erly_etf::Term {
    erly_etf::Term::List {
        elements: vec![
            string_term(&root.to_string_lossy()),
            string_term(&cert.to_string_lossy()),
            string_term(&key.to_string_lossy()),
            string_term(&out_file.to_string_lossy()),
        ],
        tail: Box::new(erly_etf::Term::Nil),
    }
}

/// Generate the C BEAM oracle: run the IDENTICAL `httpd_https_probe:run/1`
/// fixture on the mise-pinned OTP, serving its own tempdir over TLS with the
/// shared cert/key, and return the normalized response bytes.
fn otp_oracle(otp_root: &Path, fixtures_dir: &Path, cert: &Path, key: &Path) -> String {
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
            "httpd_https_probe:run([\"{}\", \"{}\", \"{}\", \"{}\"]), halt().",
            root.display(),
            cert.display(),
            key.display(),
            out_file.display(),
        ))
        .status()
        .expect("run httpd_https_probe on C BEAM via erl");
    assert!(
        status.success(),
        "the C BEAM oracle (httpd_https_probe:run/1 on erl) did not run cleanly"
    );

    let bytes = std::fs::read_to_string(&out_file).expect("read C BEAM oracle response file");
    let _ = std::fs::remove_dir_all(&root);
    bytes
}

/// Run the probe on DREAM through the BootExecutor and return the normalized
/// response bytes the fixture writes to `out_file`.
fn dream_run(otp_ebins: &[PathBuf], fixtures_dir: &Path, cert: &Path, key: &Path) -> String {
    let root = fresh_tempdir("dream_root");
    let out_file = fresh_tempdir("dream_out").join("responses.txt");

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in otp_ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }
    // Put the fixtures dir on the code path so `code:which(httpd_https_esi)`
    // resolves to the committed .beam: mod_esi's `{erl_script_alias, _}` config
    // validation rejects the alias unless the callback module is resolvable via
    // code:which (httpd_util.erl:770). Same pattern as httpd_modchain_diff.rs.
    sched.code_path_mut().add_pathz(fixtures_dir.to_path_buf());

    preload_bytes(
        &mut sched,
        "httpd_https_probe",
        dreamvm_test_fixtures::fixture_bytes("httpd_https_probe"),
    );
    preload_bytes(
        &mut sched,
        "httpd_https_esi",
        dreamvm_test_fixtures::fixture_bytes("httpd_https_esi"),
    );

    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on the code path");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms);

    let script = BootScript {
        name: "httpd_https_probe".into(),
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
                module: atom("httpd_https_probe"),
                function: atom("run"),
                args: vec![arg_list(&root, cert, key, &out_file)],
            }),
        ],
    };

    // ssl:listen/connect spawn async driver tasks via Handle::try_current().
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime for httpd_https_diff");
    let _guard = runtime.handle().enter();

    let outcome = BootExecutor::new(&mut sched)
        .with_apply_slot_budget(200_000_000)
        .run(&script);

    if let Err(e) = outcome {
        panic!(
            "httpd_https_diff: DREAM probe failed.\n\
             Chain: kernel boot -> ensure_all_started(inets/ssl) -> \
             inets:start(httpd, {{socket_type, {{essl, _}}}}) -> ssl:connect requests \
             -> write responses.\nFirst failure:\n  {e}\n"
        );
    }

    let bytes = std::fs::read_to_string(&out_file).expect(
        "DREAM probe did not write the response file (httpd over essl/TLS failed to serve)",
    );
    let _ = std::fs::remove_dir_all(&root);
    bytes
}

#[test]
fn httpd_serves_over_https_matching_c_beam() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skipping httpd_https_diff: mise OTP 29.0.1 not installed. \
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

    // One PKI for both runs: a self-signed cert/key the httpd loads on each VM.
    let pki_dir = fresh_tempdir("pki");
    let (cert, key) = write_self_signed_pem(&pki_dir);

    // C BEAM oracle (live, from the identical fixture + identical cert).
    let oracle = otp_oracle(&otp_root, &fixtures_dir, &cert, &key);
    assert!(
        oracle.contains("===BEGIN GET_STATIC==="),
        "oracle output malformed:\n{oracle}"
    );

    // DREAM run.
    let dream = dream_run(&otp_ebins, &fixtures_dir, &cert, &key);

    let _ = std::fs::remove_dir_all(&pki_dir);

    if dream != oracle {
        panic!(
            "httpd-over-HTTPS response bytes DIVERGE from C BEAM.\n\n\
             ===== C BEAM (oracle) =====\n{oracle}\n\
             ===== DREAM =====\n{dream}\n"
        );
    }
}
