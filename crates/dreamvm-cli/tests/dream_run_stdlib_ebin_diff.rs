//! Differential test: `dreamvm run` auto-discovers the OTP stdlib `ebin` on the
//! default code path (gap #182).
//!
//! ## The gap this locks down
//!
//! `dreamvm run <mod> <mfa>` used to build its default code path from
//! `--pa`/`--pz`/`ERL_LIBS`/`dream.toml` only. It never put the OTP stdlib /
//! kernel `ebin` dirs on the path, so a module that called a *pure-Erlang*
//! stdlib function -- one with no native BIF, e.g. `lists:foldl/3` or
//! `string:uppercase/1` -- raised `undef` unless the user passed
//! `--pa <otp>/lib/stdlib/ebin` by hand. The daemon / `erl` paths already
//! resolved the stdlib code path; only the single-shot `run` subcommand did not.
//!
//! `run` now reuses the daemon/`erl` OTP resolution
//! (`daemon_cmd::augment_run_code_path_with_otp_libs`, honouring
//! `DREAM_OTP_ROOT` + the embedded set) to append the stdlib/kernel ebins to the
//! default path, so those calls resolve with no `--pa`.
//!
//! Note the native higher-order BIFs (`lists:sort/2`, `usort/2`, `merge/3`,
//! `filtermap/2`, `zipwith/3`, ...) and the direct native `lists` BIFs
//! (`seq/2`, `duplicate/2`, `reverse/1`, ...) already dispatched without a
//! `.beam`; this fixture deliberately calls functions with NO native BIF so the
//! test actually exercises `.beam` resolution off the code path.
//!
//! ## Live OTP is the oracle
//!
//! Expected output is taken live from the `mise`-pinned OTP 29.0.1; DREAM must
//! match byte-for-byte. Skips (does not fail) when the pinned OTP is absent.

use std::path::{Path, PathBuf};
use std::process::Command;

/// The `mise`-pinned OTP install root. `None` when not installed (CI without
/// `mise install` skips rather than fails).
fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn otp_bin(otp_root: &Path, name: &str) -> PathBuf {
    otp_root.join("bin").join(name)
}

fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm missing: {bin:?}");
    bin
}

/// Each 0/1-arity export calls a pure-Erlang stdlib function that has NO native
/// BIF in DREAM, so the call can only succeed if `<stdlib>/ebin` is on the code
/// path. `foldl/3` + `foldr/3` + `mapfoldl/3` live in `lists.erl`;
/// `string:uppercase/1` proves it is the whole stdlib on the path, not just a
/// `lists` special-case.
const FIXTURE_SRC: &str = r#"-module(stdlib_ebin_probe).
-export([foldl_sum/1, foldr_cons/1, mapfoldl_tag/1, string_upper/0]).

foldl_sum(N) ->
    lists:foldl(fun(X, Acc) -> X + Acc end, 0, lists:seq(1, N)).

foldr_cons(N) ->
    lists:foldr(fun(X, Acc) -> [X * 2 | Acc] end, [], lists:seq(1, N)).

mapfoldl_tag(N) ->
    lists:mapfoldl(fun(X, Acc) -> {{tag, X}, Acc + X} end, 0, lists:seq(1, N)).

string_upper() ->
    string:uppercase("dream vm").
"#;

/// `(export, arg)` cases. Empty arg = 0-arity.
const CASES: &[(&str, &str)] = &[
    ("foldl_sum/1", "100"),
    ("foldr_cons/1", "5"),
    ("mapfoldl_tag/1", "4"),
    ("string_upper/0", ""),
];

struct Fixture {
    dir: PathBuf,
    beam: PathBuf,
    otp_root: PathBuf,
}

fn compile_fixture(otp_root: &Path) -> Fixture {
    let dir = std::env::temp_dir().join(format!(
        "dream-run-stdlib-ebin-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let src = dir.join("stdlib_ebin_probe.erl");
    std::fs::write(&src, FIXTURE_SRC).expect("write fixture source");

    let erlc = Command::new(otp_bin(otp_root, "erlc"))
        .current_dir(&dir)
        .arg("stdlib_ebin_probe.erl")
        .output()
        .expect("spawn erlc");
    assert!(
        erlc.status.success(),
        "erlc failed: {}",
        String::from_utf8_lossy(&erlc.stderr)
    );
    let beam = dir.join("stdlib_ebin_probe.beam");
    assert!(beam.exists(), "erlc produced no .beam");
    Fixture {
        dir,
        beam,
        otp_root: otp_root.to_path_buf(),
    }
}

fn otp_oracle(fx: &Fixture, mfa: &str, arg: &str) -> String {
    let export = mfa.split('/').next().unwrap();
    let call = if arg.is_empty() {
        format!("stdlib_ebin_probe:{export}()")
    } else {
        format!("stdlib_ebin_probe:{export}({arg})")
    };
    let eval = format!("io:format(\"~p~n\",[{call}])");
    let out = Command::new(otp_bin(&fx.otp_root, "erl"))
        .current_dir(&fx.dir)
        .args(["-noshell", "-pa", ".", "-eval", &eval, "-s", "init", "stop"])
        .output()
        .expect("spawn erl oracle");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Run `dreamvm run <beam> stdlib_ebin_probe:<mfa> [arg]` with the supplied extra
/// args (e.g. `--pa <dir>`), returning stdout.
fn dream_run(fx: &Fixture, mfa: &str, arg: &str, extra: &[&str]) -> String {
    let mut cli_args: Vec<String> = vec!["run".into()];
    cli_args.extend(extra.iter().map(|s| s.to_string()));
    cli_args.push(fx.beam.to_str().unwrap().to_string());
    cli_args.push(format!("stdlib_ebin_probe:{mfa}"));
    if !arg.is_empty() {
        cli_args.push(arg.to_string());
    }
    let out = Command::new(dream_bin())
        .current_dir(&fx.dir)
        .args(&cli_args)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn dreamvm run");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// `dreamvm run` resolves a pure-Erlang stdlib call byte-identically to `erl`
/// WITHOUT any `--pa`: the stdlib/kernel ebins are auto-discovered onto the
/// default code path.
#[test]
fn dream_run_resolves_stdlib_without_pa() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_run_resolves_stdlib_without_pa requires mise OTP 29.0.1");
        return;
    };
    let fx = compile_fixture(&otp_root);

    for (mfa, arg) in CASES {
        let otp = otp_oracle(&fx, mfa, arg);
        let dream = dream_run(&fx, mfa, arg, &[]);
        assert_eq!(
            dream, otp,
            "case {mfa}({arg}): `dreamvm run` (no --pa) diverged from OTP 29.0.1 -- \
             stdlib ebin not auto-discovered on the default code path\n\
             DREAM:\n{dream}\n--- OTP:\n{otp}"
        );
        assert!(
            !dream.is_empty(),
            "case {mfa}({arg}): `dreamvm run` produced no stdout (undef?)"
        );
    }

    let _ = std::fs::remove_dir_all(&fx.dir);
}

/// An explicit `--pa <stdlib>/ebin` still works and still matches OTP: the
/// auto-discovery must not regress or double-count the user-supplied path.
#[test]
fn dream_run_explicit_pa_stdlib_still_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_run_explicit_pa_stdlib_still_matches_otp requires mise OTP 29.0.1");
        return;
    };
    let fx = compile_fixture(&otp_root);

    // The on-disk stdlib ebin (glob the versioned dir).
    let stdlib_ebin = std::fs::read_dir(otp_root.join("lib"))
        .expect("read otp lib")
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("stdlib-"))
        })
        .map(|p| p.join("ebin"))
        .expect("locate stdlib ebin");
    let pa = stdlib_ebin.to_str().unwrap();

    let (mfa, arg) = CASES[0];
    let otp = otp_oracle(&fx, mfa, arg);
    let dream = dream_run(&fx, mfa, arg, &["--pa", pa]);
    assert_eq!(
        dream, otp,
        "explicit --pa {pa}: `dreamvm run` diverged from OTP 29.0.1\n\
         DREAM:\n{dream}\n--- OTP:\n{otp}"
    );

    let _ = std::fs::remove_dir_all(&fx.dir);
}
