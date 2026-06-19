//! Deep differential probe of the `httpc` HTTP client surface.
//!
//! Where `inets_probe.rs` proves a single GET round-trip against the OTP
//! `httpd` (and only checks `200 <= Code < 500`), this test drives `httpc`
//! through the full request surface against a hand-rolled in-process
//! `gen_tcp` HTTP/1.1 responder that the fixture fully controls -- so every
//! response is deterministic and every result can be matched byte-for-byte
//! against what C BEAM produces.
//!
//! ## What it exercises (all asserted EXACT inside the fixture)
//!
//! | Case | Surface |
//! |------|---------|
//! | GET 200 | `{{Version, Code, Reason}, Headers, Body}` shape; default body_format=string (list body); parsed headers |
//! | body_format=binary | body surfaced as a binary |
//! | HEAD | empty body, content-length header preserved |
//! | POST | `{Url, Headers, ContentType, Body}` request form; 201 Created |
//! | DELETE | 204 No Content, empty body |
//! | full_result=false | `{ok, {StatusCode, Body}}` two-tuple shape |
//! | chunked | transfer-encoding dechunk + header strip |
//! | 404 | non-2xx still `{ok, ...}` with the error body |
//! | async {sync,false} | `{ok, RequestId}` + `{http, {Id, Result}}` message (binary body) |
//! | connection refused | `{error, {failed_connect, _}}` shape |
//!
//! ## Differential discipline (ADR 0008)
//!
//! `sources/httpc_surface.erl` is the oracle: every assertion is a pattern
//! match against the exact value C BEAM yields, verified by running the same
//! `.beam` under the mise-pinned `erl` before committing. If DREAM diverges on
//! any case, the in-fixture match fails, `run/0` crashes, and `BootExecutor`
//! reports the apply as failed -- panicking this test. A pass is proof DREAM's
//! `httpc` (and the `gen_tcp` layer beneath it) matches C BEAM on the surface.
//!
//! Skips cleanly when OTP 29.0.1 is not installed (`mise install` provisions it).
//!
//! Run: `cargo test -p dreamvm --test httpc_surface -- --nocapture`

use std::path::{Path, PathBuf};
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

/// Drives the full httpc surface fixture and asserts the boot apply succeeds.
#[test]
fn httpc_surface_matches_c_beam() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skipping httpc_surface: mise OTP 29.0.1 not installed. \
             Run `mise install` to provision the pinned toolchain."
        );
        return;
    };

    let otp_ebins = collect_otp_ebin_dirs(&otp_root);
    assert!(
        !otp_ebins.is_empty(),
        "expected ebin dirs under {}/lib",
        otp_root.display()
    );

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in &otp_ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }

    let probe_bytes = dreamvm_test_fixtures::fixture_bytes("httpc_surface");
    preload_bytes(&mut sched, "httpc_surface", probe_bytes);

    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on the code path for the httpc surface probe");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms);

    let script = BootScript {
        name: "httpc_surface".into(),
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
                module: atom("httpc_surface"),
                function: atom("run"),
                args: vec![],
            }),
        ],
    };

    // gen_tcp:listen / connect / accept spawn async driver tasks via the tokio
    // current handle; enter a runtime on this thread first (same contract as
    // inets_probe.rs).
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime for httpc_surface");
    let _guard = runtime.handle().enter();

    // The surface fixture runs ten httpc round-trips through the full OTP
    // gen_server message-passing chain (httpc_manager -> httpc_handler ->
    // responder -> back). The default 1M slot budget is too tight; 100M matches
    // inets_probe.rs and completes well under a minute in debug.
    let outcome = BootExecutor::new(&mut sched)
        .with_apply_slot_budget(100_000_000)
        .run(&script);

    if let Err(e) = outcome {
        panic!(
            "httpc_surface_matches_c_beam: a request diverged from C BEAM.\n\
             The fixture asserts every httpc result against the exact value OTP \
             29.0.1 produces; the first mismatch crashed run/0.\n\
             First failure:\n  {e}\n\n\
             Hint: DREAMVM_TRACE_DISPATCH=1 for a dispatch trace; the fixture \
             source (crates/dreamvm-test-fixtures/sources/httpc_surface.erl) names \
             each assertion. Re-run the .beam under `erl` to confirm the oracle."
        );
    }
}
