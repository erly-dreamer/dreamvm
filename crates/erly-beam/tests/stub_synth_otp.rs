//! OTP 29 differential tests for companion `.beam` stub synthesis and spec stamping.

#![allow(missing_docs)]

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use dreamvm_test_toolchain::{OtpInstallation, output_bounded};
use erly_beam::{
    Atom, CompanionFnStub, CompanionStubSpec, CompanionSynthError, ParsedBeam, Term,
    is_spec_verified, stamp_spec_verified, synthesize_companion_stub,
};

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        // Create the directory exclusively: the derived name belongs to
        // this process the moment create_dir succeeds, so a pre-existing
        // directory (pid reuse debris) is never deleted, only skipped.
        for _ in 0..100 {
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "erly_beam_stub_test_{prefix}_{}_{id}",
                std::process::id()
            ));
            match fs::create_dir(&dir) {
                Ok(()) => return Self(dir),
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => panic!("create temp dir {}: {err}", dir.display()),
            }
        }
        panic!("could not create a unique temp dir for {prefix}");
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn otp_installation() -> OtpInstallation {
    let otp = OtpInstallation::discover().expect("pinned OTP installation");
    otp.require_canonical_beam()
        .expect("canonical C BEAM installation");
    otp
}

fn erl_cmd() -> Command {
    let erl = otp_installation()
        .executable("erl")
        .expect("resolve erl executable");
    Command::new(erl)
}

fn erlc_cmd() -> Command {
    let erlc = otp_installation()
        .executable("erlc")
        .expect("resolve erlc executable");
    Command::new(erlc)
}

#[test]
fn synthesized_companion_stub_loads_and_executes_on_pinned_otp() {
    let spec = CompanionStubSpec {
        module: Atom::known("my_rust_math"),
        exports: vec![
            CompanionFnStub {
                name: Atom::known("add"),
                arity: 2,
                drmt_spec: Some(b"add(integer(), integer()) -> integer()".to_vec()),
            },
            CompanionFnStub {
                name: Atom::known("hash"),
                arity: 1,
                drmt_spec: None,
            },
        ],
        vsn: None,
        spec_verified: true,
        extra_attributes: vec![(
            Atom::known("rust_crate"),
            Term::Atom(Atom::known("my_rust_math_nif")),
        )],
    };

    let bytes = synthesize_companion_stub(&spec).expect("synthesize stub");
    assert_eq!(
        bytes,
        synthesize_companion_stub(&spec).expect("deterministic synthesis")
    );

    let parsed = ParsedBeam::parse(&bytes).expect("parse synthesized beam");
    assert!(is_spec_verified(&bytes).expect("spec verified check"));
    let exports = parsed.exports().expect("exports");
    assert!(
        exports
            .iter()
            .any(|e| e.name.as_str() == "add" && e.arity == 2)
    );
    assert!(
        exports
            .iter()
            .any(|e| e.name.as_str() == "hash" && e.arity == 1)
    );
    assert!(
        exports
            .iter()
            .any(|e| e.name.as_str() == "module_info" && e.arity == 0)
    );
    assert!(
        exports
            .iter()
            .any(|e| e.name.as_str() == "module_info" && e.arity == 1)
    );
    assert!(parsed.chunk(b"DrmT").is_some());

    #[cfg(feature = "disasm")]
    {
        let dis = erly_beam::disasm::disassemble(&parsed).expect("disassemble synthesized stub");
        assert_eq!(dis.module.as_str(), "my_rust_math");
    }

    // Write .beam to temp dir and load + invoke directly inside pinned OTP BEAM!
    let dir = TempDirGuard::new("otp_load");
    let beam_path = dir.0.join("my_rust_math.beam");
    fs::write(&beam_path, &bytes).expect("write beam");

    let eval = r#"
        {ok, Bin} = file:read_file(os:getenv("STUB_BEAM")),
        {module, my_rust_math} = code:load_binary(my_rust_math, "my_rust_math.beam", Bin),
        {ok, {my_rust_math, [
            {attributes, Attrs},
            {compile_info, CInf},
            {exports, Exps}
        ]}} = beam_lib:chunks(Bin, [attributes, compile_info, exports]),
        true = ([true] =:= proplists:get_value(dreamvm_companion, Attrs)),
        true = ([true] =:= proplists:get_value(dreamvm_spec_verified, Attrs)),
        true = ("dreamvm-companion" =:= proplists:get_value(version, CInf)),
        true = lists:member({add, 2}, Exps),
        true = lists:member({hash, 1}, Exps),
        true = lists:member({module_info, 0}, Exps),
        true = lists:member({module_info, 1}, Exps),
        ExportsFromMod = my_rust_math:module_info(exports),
        true = lists:member({add, 2}, ExportsFromMod),
        true = erlang:function_exported(my_rust_math, add, 2),
        {'EXIT', {companion_stub, _}} = (catch my_rust_math:add(1, 2)),
        {'EXIT', {companion_stub, _}} = (catch my_rust_math:hash(<<"abc">>)),
        io:format("OTP_STUB_OK~n"),
        halt().
    "#;

    let mut cmd = erl_cmd();
    cmd.arg("-noshell")
        .arg("-eval")
        .arg(eval)
        .env("STUB_BEAM", &beam_path);
    let out = output_bounded(&mut cmd, Duration::from_secs(15));
    assert!(
        out.status.success(),
        "erl failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("OTP_STUB_OK"));
}

#[test]
fn stamp_spec_verified_preserves_erlc_beam_execution_on_otp() {
    let dir = TempDirGuard::new("stamp_erlc");
    let erl_path = dir.0.join("sample_erlc_mod.erl");
    fs::write(
        &erl_path,
        "-module(sample_erlc_mod).\n-export([double/1]).\ndouble(X) -> X * 2.\n",
    )
    .expect("write erl");

    let mut compile_cmd = erlc_cmd();
    compile_cmd
        .arg("+debug_info")
        .arg("-o")
        .arg(&dir.0)
        .arg(&erl_path);
    let compile_out = output_bounded(&mut compile_cmd, Duration::from_secs(15));
    assert!(
        compile_out.status.success(),
        "erlc failed: {}",
        String::from_utf8_lossy(&compile_out.stderr)
    );

    let beam_path = dir.0.join("sample_erlc_mod.beam");
    let original = fs::read(&beam_path).expect("read erlc beam");
    assert!(!is_spec_verified(&original).expect("initially unverified"));

    let stamped = stamp_spec_verified(&original, true).expect("stamp true");
    assert!(is_spec_verified(&stamped).expect("now verified"));

    let unstamped = stamp_spec_verified(&stamped, false).expect("stamp false");
    assert!(!is_spec_verified(&unstamped).expect("unstamped"));

    let stamped_path = dir.0.join("sample_erlc_mod_stamped.beam");
    fs::write(&stamped_path, &stamped).expect("write stamped beam");

    let eval = r#"
        {ok, Bin} = file:read_file(os:getenv("STAMPED_BEAM")),
        {module, sample_erlc_mod} = code:load_binary(sample_erlc_mod, "sample_erlc_mod.beam", Bin),
        42 = sample_erlc_mod:double(21),
        Attrs = sample_erlc_mod:module_info(attributes),
        true = ([true] =:= proplists:get_value(dreamvm_spec_verified, Attrs)),
        io:format("OTP_STAMP_OK~n"),
        halt().
    "#;
    let mut run_cmd = erl_cmd();
    run_cmd
        .arg("-noshell")
        .arg("-eval")
        .arg(eval)
        .env("STAMPED_BEAM", &stamped_path);
    let run_out = output_bounded(&mut run_cmd, Duration::from_secs(15));
    assert!(
        run_out.status.success(),
        "erl failed: stdout={} stderr={}",
        String::from_utf8_lossy(&run_out.stdout),
        String::from_utf8_lossy(&run_out.stderr)
    );
    assert!(String::from_utf8_lossy(&run_out.stdout).contains("OTP_STAMP_OK"));
}

#[test]
fn stub_synth_handles_high_arity_compact_encoding_and_rejects_duplicate_exports() {
    let dup_spec = CompanionStubSpec {
        module: Atom::known("dup_mod"),
        exports: vec![
            CompanionFnStub {
                name: Atom::known("foo"),
                arity: 2,
                drmt_spec: None,
            },
            CompanionFnStub {
                name: Atom::known("foo"),
                arity: 2,
                drmt_spec: None,
            },
        ],
        vsn: None,
        spec_verified: false,
        extra_attributes: Vec::new(),
    };
    let err = synthesize_companion_stub(&dup_spec).expect_err("duplicate export must error");
    assert!(matches!(
        err,
        CompanionSynthError::DuplicateExport { ref name, arity: 2 } if name.as_str() == "foo"
    ));

    // Arity >= 16 exercises 2-byte BEAM compact operand encoding (`val >= 16`).
    let wide_spec = CompanionStubSpec {
        module: Atom::known("wide_arity_stub"),
        exports: vec![CompanionFnStub {
            name: Atom::known("call_twenty"),
            arity: 20,
            drmt_spec: None,
        }],
        vsn: Some(7),
        spec_verified: true,
        extra_attributes: Vec::new(),
    };
    let bytes = synthesize_companion_stub(&wide_spec).expect("synthesize arity-20 stub");
    let dir = TempDirGuard::new("wide_arity");
    let beam_path = dir.0.join("wide_arity_stub.beam");
    fs::write(&beam_path, &bytes).expect("write wide stub");

    let eval = r#"
        {ok, Bin} = file:read_file(os:getenv("WIDE_BEAM")),
        {module, wide_arity_stub} = code:load_binary(wide_arity_stub, "wide_arity_stub.beam", Bin),
        true = erlang:function_exported(wide_arity_stub, call_twenty, 20),
        Args = lists:seq(1, 20),
        {'EXIT', {companion_stub, _}} = (catch apply(wide_arity_stub, call_twenty, Args)),
        io:format("OTP_WIDE_OK~n"),
        halt().
    "#;
    let mut cmd = erl_cmd();
    cmd.arg("-noshell")
        .arg("-eval")
        .arg(eval)
        .env("WIDE_BEAM", &beam_path);
    let out = output_bounded(&mut cmd, Duration::from_secs(15));
    assert!(
        out.status.success(),
        "erl failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("OTP_WIDE_OK"));
}
