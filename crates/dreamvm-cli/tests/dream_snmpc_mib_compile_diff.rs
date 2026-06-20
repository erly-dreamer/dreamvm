//! Differential test: the SNMP MIB compiler (`snmpc:compile/2`) emits a
//! byte-identical compiled `.bin` on DREAM (`dream escript`) vs OTP-29's own
//! `escript`.
//!
//! ## Why this is a deep snmp surface
//!
//! `snmpc` is the SNMP application's MIB compiler. `snmpc:compile/2` runs a
//! full pipeline: a leex-generated tokenizer (`snmpc_tok`), a yecc-generated
//! grammar (`snmpc_mib_gram`), semantic checks, and a MIB binary serializer
//! that writes the `.bin` consumed at agent run time. It exercises far more of
//! the snmp app than the `snmp_pdus` wire codec -- the parser-toolchain output
//! (leex/yecc) plus the MIB-to-binary encoder. A byte-identical `.bin` proves
//! the whole compile path matches C BEAM.
//!
//! The probe compiles a real standard MIB shipped in the pinned OTP tree
//! (`SNMP-FRAMEWORK-MIB`, which imports from `SNMPv2-*` resolved off the
//! `priv/mibs` `.bin` search path), reads the emitted `.bin`, and prints its
//! size + SHA-256. DREAM and OTP must print the same line.
//!
//! ## OTP source (pinned 29.0.1)
//!
//! - `lib/snmp/src/compile/snmpc.erl` -- `compile/2`.
//! - `lib/snmp/mibs/SNMP-FRAMEWORK-MIB.mib` -- the MIB under compile.
//! - `lib/snmp/priv/mibs/*.bin` -- the compiled imports search path.
//!
//! Skips clean when the pinned OTP toolchain (or the snmp app) is absent.

use std::path::{Path, PathBuf};
use std::process::Command;

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn otp_bin(otp_root: &Path, name: &str) -> PathBuf {
    otp_root.join("bin").join(name)
}

fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm-cli"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm-cli missing: {bin:?}");
    bin
}

/// `lib/snmp-*` (versioned) directory in the pinned tree.
fn snmp_app_dir(otp_root: &Path) -> Option<PathBuf> {
    let lib = otp_root.join("lib");
    std::fs::read_dir(&lib)
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("snmp-"))
        })
}

fn tempdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    p.push(format!("dream-snmpc-{tag}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&p).expect("create tempdir");
    p
}

/// The escript driver. Args: MibsDir, PrivMibsDir (compiled imports), OutDir.
/// Compiles `SNMP-FRAMEWORK-MIB`, then prints `OK <size> <sha256-hex>`.
const SNMPC_ESCRIPT: &str = r#"#!/usr/bin/env escript
%%! -noshell
main([MibsDir, PrivMibs, OutDir]) ->
    Src = filename:join(MibsDir, "SNMP-FRAMEWORK-MIB.mib"),
    R = snmpc:compile(Src, [{outdir, OutDir},
                            {i, [PrivMibs]},
                            {group_check, false},
                            {warnings, false}]),
    case R of
        {ok, BinFile} ->
            {ok, Bin} = file:read_file(BinFile),
            Hex = [io_lib:format("~2.16.0b", [B])
                   || <<B>> <= crypto:hash(sha256, Bin)],
            io:format("OK ~p ~s~n", [byte_size(Bin), lists:flatten(Hex)]);
        Err ->
            io:format("ERR ~p~n", [Err])
    end,
    halt(0).
"#;

struct Run {
    stdout: String,
    code: i32,
}

fn run_otp(otp_root: &Path, script: &Path, args: &[&str]) -> Run {
    let out = Command::new(otp_bin(otp_root, "escript"))
        .arg(script)
        .args(args)
        .output()
        .expect("spawn OTP escript");
    Run {
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        code: out.status.code().unwrap_or(-1),
    }
}

fn run_dream(otp_root: &Path, script: &Path, args: &[&str]) -> Run {
    let out = Command::new(dream_bin())
        .arg("escript")
        .arg(script)
        .args(args)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn dream escript");
    Run {
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        code: out.status.code().unwrap_or(-1),
    }
}

/// `snmpc:compile/2` on `SNMP-FRAMEWORK-MIB` emits a byte-identical compiled
/// `.bin` (same size + SHA-256) on DREAM and OTP-29 -- proving the full MIB
/// compile pipeline (leex tokenizer + yecc grammar + MIB serializer) matches.
#[test]
fn dream_snmpc_compiles_framework_mib_byte_identical_to_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skip: dream_snmpc_compiles_framework_mib_byte_identical_to_otp requires mise OTP 29.0.1"
        );
        return;
    };
    let Some(snmp_dir) = snmp_app_dir(&otp_root) else {
        eprintln!("skip: snmp app not found in the pinned OTP tree");
        return;
    };
    let mibs = snmp_dir.join("mibs");
    let priv_mibs = snmp_dir.join("priv/mibs");
    if !mibs.join("SNMP-FRAMEWORK-MIB.mib").is_file() {
        eprintln!("skip: SNMP-FRAMEWORK-MIB.mib not present");
        return;
    }

    let dir = tempdir("framework");
    let script = dir.join("snmpc_compile.escript");
    std::fs::write(&script, SNMPC_ESCRIPT).expect("write snmpc escript");

    let out_otp = tempdir("otp-out");
    let out_dream = tempdir("dream-out");
    let mibs_s = mibs.to_str().unwrap();
    let priv_s = priv_mibs.to_str().unwrap();

    let otp = run_otp(
        &otp_root,
        &script,
        &[mibs_s, priv_s, out_otp.to_str().unwrap()],
    );
    let dream = run_dream(
        &otp_root,
        &script,
        &[mibs_s, priv_s, out_dream.to_str().unwrap()],
    );

    assert!(
        otp.stdout.starts_with("OK "),
        "sanity: OTP snmpc:compile must succeed; got {:?}",
        otp.stdout
    );
    assert_eq!(
        dream.stdout, otp.stdout,
        "snmpc:compile(SNMP-FRAMEWORK-MIB) .bin diverged: dream={:?} otp={:?} \
         (the compiled MIB binary must be byte-identical to C BEAM)",
        dream.stdout, otp.stdout
    );
    assert_eq!(
        dream.code, otp.code,
        "snmpc escript exit code diverged: dream={} otp={}",
        dream.code, otp.code
    );
}
