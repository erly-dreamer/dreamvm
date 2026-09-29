//! Real BEAM differential for the selected portable hash BIFs.
//!
//! OTP 29.0.5 `erts/emulator/test/hash_SUITE.erl::basic_test/0` pins the
//! legacy `phash/2` value for `{a,b,c}`. The same loaded module exercises
//! the default and full-width `phash2` forms and the legacy range bounds.

mod support;

use std::path::Path;
use std::process::Command;

const PROBE: &str = r#"-module(dream_portable_hash_probe).
-export([main/0, id/1]).
-compile({no_inline, [id/1]}).

id(X) -> X.

main() ->
    Term = id({a,b,c}),
    Full = id(1 bsl 32),
    io:format("phash2_default|~p~n", [erlang:phash2(Term)]),
    io:format("phash2_full|~p~n", [erlang:phash2(Term, Full)]),
    io:format("phash2_big|~p~n", [erlang:phash2(id(1 bsl 59))]),
    io:format("phash_full|~p~n", [erlang:phash(Term, Full)]),
    io:format("phash_ten|~p~n", [erlang:phash(Term, id(10))]),
    Bad = try erlang:phash(Term, id(0)) of
              _ -> accepted
          catch error:badarg -> badarg
          end,
    io:format("phash_bad_zero|~p~n", [Bad]),
    halt(0).
"#;

fn run(binary: &Path, dream: bool, otp_root: &Path, code_dir: &Path) -> String {
    let mut command = Command::new(binary);
    if dream {
        command.arg("erl");
    }
    let output = command
        .args(["-noshell", "-pa"])
        .arg(code_dir)
        .args(["-eval", "dream_portable_hash_probe:main()."])
        .env("DREAM_OTP_ROOT", otp_root)
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off")
        .output()
        .expect("run portable hash probe");
    assert!(
        output.status.success(),
        "portable hash probe failed: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| line.starts_with("phash"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn selected_portable_hash_matches_pinned_otp() {
    let Some(otp_root) = support::otp_root() else {
        return;
    };
    let code_dir = support::tempdir("portable-hash");
    let source = code_dir.join("dream_portable_hash_probe.erl");
    std::fs::write(&source, PROBE).expect("write portable hash probe");
    let compilation = Command::new(otp_root.join("bin/erlc"))
        .arg("-o")
        .arg(&*code_dir)
        .arg(&source)
        .output()
        .expect("compile portable hash probe with pinned OTP");
    assert!(
        compilation.status.success(),
        "pinned erlc failed: {}",
        String::from_utf8_lossy(&compilation.stderr)
    );

    let oracle = run(&otp_root.join("bin/erl"), false, &otp_root, &code_dir);
    assert_eq!(
        oracle,
        "phash2_default|113425870\nphash2_full|113425870\nphash2_big|26969617\nphash_full|685556714\nphash_ten|4\nphash_bad_zero|badarg"
    );
    let dream = run(&support::dream_bin(), true, &otp_root, &code_dir);
    assert_eq!(dream, oracle);
}
