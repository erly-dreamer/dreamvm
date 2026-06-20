//! End-to-end probe: an asn1ct-compiled DER codec encodes a battery of
//! edge-case ASN.1 types byte-identically on DREAM vs C BEAM (OTP 29.0.1),
//! exercising the asn1 runtime + DER canonicalization the whole way down to
//! `dreamvm-bif-asn1`'s `encode_ber_tlv` primitive.
//!
//! ## What this proves
//!
//! The TLV-level differential battery (`dreamvm-bif-asn1/tests/
//! codec_differential.rs`) pins the encode/decode primitives. This probe goes
//! one layer up: it compiles a hand-written ASN.1 spec (`DEEP_CODEC_SPEC`)
//! with the pinned `erlc -bder +der`, loads the generated codec `.beam` onto
//! DREAM, and runs `encode/2` *on DREAM* through the real generated Erlang.
//!
//! That generated Erlang is where the DER canonicalization lives -- it is the
//! code asn1-backed PKI/protocol stacks (public_key, ssl, eldap, snmp,
//! diameter, megaco) actually run:
//!
//! - **SET OF DER sort** (`IntSet`): elements sorted by their encoded bytes
//!   (`lists:sort` in the generated `enc_IntSet`), not by Erlang term order.
//! - **OBJECT IDENTIFIER arc packing** (`Thing.oid`): the first two arcs
//!   collapse to `40*X + Y`, the rest base-128.
//! - **BIT STRING named-bits + unused-bits byte** (`Thing.bits`): `[a,c]`
//!   (bits 0 and 7 set) -> the leading unused-bits count + content octet.
//! - **Minimal + negative + bignum INTEGER** (`Thing.id/big/neg`).
//! - **ENUMERATED** (`Thing.color = blue` -> 255).
//! - **CHOICE** with EXPLICIT-tagged alternatives (`Choosy`).
//! - **AUTOMATIC TAGS** context-tagging of every SEQUENCE field.
//!
//! If DREAM's output is byte-for-byte the OTP reference, the asn1 runtime
//! reproduces OTP's DER exactly for these types, end to end.
//!
//! ## OTP reference
//!
//! Captured under `mise exec erlang -- escript` driving `DeepCodec:encode/2`
//! over the identical values (see `REFERENCE`). The spec is compiled fresh
//! here with the same pinned `erlc`, so the codec `.beam` DREAM runs is the
//! one OTP 29.0.1 emits.
//!
//! ## Skips when the pinned toolchain is not installed
//!
//! `mise install` provisions OTP 29.0.1 (with `erlc`/`asn1ct`). Without it the
//! test prints a skip line and exits clean.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};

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
// The ASN.1 spec under test. A SEQUENCE wiring up every edge-case type plus a
// DER-sorted SET OF and a tagged CHOICE.
// ---------------------------------------------------------------------------
const DEEP_CODEC_SPEC: &str = r#"DeepCodec DEFINITIONS AUTOMATIC TAGS ::= BEGIN

  Color ::= ENUMERATED { red(0), green(1), blue(255) }
  Flags ::= BIT STRING { a(0), b(1), c(7), d(8) }

  Thing ::= SEQUENCE {
    id        INTEGER,
    big       INTEGER,
    neg       INTEGER,
    name      UTF8String,
    printable PrintableString,
    ia5       IA5String,
    flag      BOOLEAN,
    color     Color,
    bits      Flags,
    oid       OBJECT IDENTIFIER,
    octets    OCTET STRING,
    nothing   NULL
  }

  IntSet ::= SET OF INTEGER

  Choosy ::= CHOICE {
    one  INTEGER,
    two  UTF8String,
    nest SEQUENCE { x INTEGER, y INTEGER }
  }

END
"#;

// The driver builds the identical values the OTP reference was captured from
// and returns the encoded DER as a flat binary.
const DRIVER_SRC: &str = r#"-module(deep_codec_probe).
-export([run/1]).

run(thing)       -> enc('Thing', thing());
run(intset)      -> enc('IntSet', [256,1,255,0,128,-1]);
run(choice_one)  -> enc('Choosy', {one, 42});
run(choice_two)  -> enc('Choosy', {two, "hi"});
run(choice_nest) -> enc('Choosy', {nest, {'Choosy_nest', 1, 2}}).

enc(Type, Val) -> {ok, B} = 'DeepCodec':encode(Type, Val), iolist_to_binary(B).

thing() ->
    {'Thing', 7, 123456789012345678901234567890, -300,
     "nai" ++ [16#EF] ++ "ve", "Hello", "abc", true, blue,
     [a,c], {1,2,840,113549,1,1,11}, <<1,2,3>>, 'NULL'}.
"#;

const REFERENCE: &[(&str, &str)] = &[
    (
        "thing",
        "3047800107810d018ee90ff6c373e0ee4e3f0ad28202fed483066e6169ef7665840548656c6c6f85036162638601ff870200ff8802008189092a864886f70d01010b8a030102038b00",
    ),
    ("intset", "31150201000201010201ff02020080020200ff02020100"),
    ("choice_one", "80012a"),
    ("choice_two", "81026869"),
    ("choice_nest", "a206800101810102"),
];

// ---------------------------------------------------------------------------
// Harness (same shape as eldap_ber_encode_probe.rs).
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

/// Serialize: each test boots a kernel; running them concurrently contends on
/// shared process-global tables. Mirrors `eldap_ber_encode_probe`'s guard.
fn test_guard() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: OnceLock<std::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| std::sync::Mutex::new(()))
        .lock()
        .unwrap_or_else(|p| p.into_inner())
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

fn make_kernel_boot_script(packed_kernel: EtfTerm) -> BootScript {
    BootScript {
        name: "deep_codec_probe_kernel_boot".into(),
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

fn drive_to_exit(sched: &mut Scheduler, entry: &erly_symbols::Pid) -> Result<Term, String> {
    let mut consecutive_drains = 0;
    for _ in 0..2_000_000 {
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
                if consecutive_drains > 50 {
                    return Err("scheduler drained repeatedly; encode did not complete".into());
                }
            }
            _ => consecutive_drains = 0,
        }
    }
    Err("entry process did not reach a terminal state in 2000000 slots".into())
}

fn encode(sched: &mut Scheduler, module: &DreamModule, selector: &str) -> Result<Vec<u8>, String> {
    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let sel_atom = sched
        .atom_table()
        .intern(selector)
        .expect("intern selector");
    let entry = sched.spawn(
        module.clone(),
        EntryPoint {
            function: run_fn,
            args: vec![Term::atom_indexed(sel_atom)],
        },
        SpawnOpts::default(),
    );
    let result = drive_to_exit(sched, &entry)?;
    match result.view() {
        ReprView::Binary(bytes) => Ok(bytes.to_vec()),
        other => Err(format!(
            "run({selector}) must return a binary; got {other:?}"
        )),
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

// ---------------------------------------------------------------------------
// Test
// ---------------------------------------------------------------------------

/// The asn1ct DER codec encodes every edge-case type byte-identically to
/// OTP 29.0.1 while running on DREAM.
#[test]
fn deep_der_codec_encodes_byte_identical_to_otp() {
    let _guard = test_guard();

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

    let dir = unique_tmpdir("asn1-der");

    // Compile the ASN.1 spec to a DER codec with the pinned erlc/asn1ct.
    let spec_path = dir.join("DeepCodec.asn1");
    std::fs::write(&spec_path, DEEP_CODEC_SPEC).expect("write .asn1 spec");
    let status = Command::new(&erlc)
        .arg("-bder")
        .arg("+der")
        .arg("-o")
        .arg(&dir)
        .arg(&spec_path)
        .status()
        .expect("spawn erlc for asn1 compile");
    assert!(
        status.success(),
        "asn1ct compilation of DeepCodec.asn1 failed"
    );
    assert!(
        dir.join("DeepCodec.beam").is_file(),
        "asn1ct did not emit DeepCodec.beam"
    );

    // Compile the driver against the generated .hrl (in the same dir).
    let driver_path = dir.join("deep_codec_probe.erl");
    std::fs::write(&driver_path, DRIVER_SRC).expect("write driver .erl");
    let status = Command::new(&erlc)
        .arg("-o")
        .arg(&dir)
        .arg(&driver_path)
        .status()
        .expect("spawn erlc for driver");
    assert!(status.success(), "driver compilation failed");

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
        .expect("kernel boot must succeed before asn1 probe");

    // Load the generated codec + the driver onto DREAM.
    for name in ["DeepCodec", "deep_codec_probe"] {
        let beam = std::fs::read(dir.join(format!("{name}.beam")))
            .unwrap_or_else(|e| panic!("read {name}.beam: {e}"));
        let repr = dreamvm_loader::parse_beam(&beam)
            .unwrap_or_else(|e| panic!("parse {name}.beam: {e:?}"));
        let module: DreamModule = lower(
            &repr,
            &TableLowerer(sched.atom_table()),
            &dreamvm::build_bif_table(),
        )
        .unwrap_or_else(|e| panic!("lower {name}: {e:?}"));
        sched.register_module(Arc::new(module));
    }

    // The driver module is the entry point for spawns.
    let driver_beam = std::fs::read(dir.join("deep_codec_probe.beam")).expect("read driver beam");
    let driver_repr = dreamvm_loader::parse_beam(&driver_beam).expect("parse driver beam");
    let driver: DreamModule = lower(
        &driver_repr,
        &TableLowerer(sched.atom_table()),
        &dreamvm::build_bif_table(),
    )
    .expect("lower driver");

    let mut failures = Vec::new();
    for (selector, expected_hex) in REFERENCE {
        match encode(&mut sched, &driver, selector) {
            Ok(bytes) => {
                let got = hex(&bytes);
                if got.as_str() != *expected_hex {
                    failures.push(format!(
                        "  {selector}:\n    DREAM: {got}\n    OTP:   {expected_hex}"
                    ));
                }
            }
            Err(e) => failures.push(format!("  {selector}: encode failed: {e}")),
        }
    }

    assert!(
        failures.is_empty(),
        "DeepCodec DER encode diverged from OTP 29.0.1:\n{}",
        failures.join("\n")
    );
}
