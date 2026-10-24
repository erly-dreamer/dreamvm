//! Runs the example and checks the exact walkthrough it prints.
//!
//! The README quotes this output, and the guide quotes lines from the source,
//! so an API or behavior change surfaces here rather than in stale prose.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Resolve an installation root from its environment variable, falling back to
/// asking the installed toolchain where it lives.
fn installed_root(variable: &str, command: &str, arguments: &[&str]) -> PathBuf {
    if let Some(root) = std::env::var_os(variable).map(PathBuf::from)
        && root.is_dir()
    {
        return root;
    }

    let output = Command::new(command)
        .args(arguments)
        .output()
        .unwrap_or_else(|error| {
            panic!(
                "could not find {command} while resolving {variable}: {error}; run `mise install` or set {variable}"
            )
        });
    assert!(
        output.status.success(),
        "{command} could not resolve {variable}: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let reported = PathBuf::from(
        String::from_utf8(output.stdout)
            .expect("toolchain root output is UTF-8")
            .trim(),
    );
    // Elixir reports `<root>/lib/elixir`; Erlang reports its root directly.
    let root = if command == "elixir" {
        reported
            .parent()
            .and_then(Path::parent)
            .expect("Elixir reports <root>/lib/elixir")
            .to_path_buf()
    } else {
        reported
    };
    assert!(root.is_dir(), "{} is not a directory", root.display());
    root
}

const EXPECTED: &str = "\
1. call code you did not write
   erlang:is_atom(native_target) = true
   lists:seq(1, 5) = [1, 2, 3, 4, 5]
   Elixir.String.upcase(\"dream\") = \"DREAM\"
   Elixir.Enum.join([1,2,3], \"-\") = \"1-2-3\"
42
   Elixir.IO.inspect(42) wrote the line above and returned 42
2. call a module you compiled into this VM
   Orders.total(1000, 150) = Total { cents: 850 }
3. the same import from three process homes
   host thread      = Total { cents: 850 }
   async process    = Total { cents: 850 }
   scheduler fiber  = Total { cents: 850 }
   Node::eval_mfa   = Total { cents: 850 }
   process service call = 42, same pid = true
   serialized service action request = 42
   nested retained reply = session 7, opaque map size 41, retained fun = true
4. what failure looks like
   raised     -> ImportError::Raised(error)
   timed out  -> EvalError::Timeout
   bad name   -> EvalError::InvalidModuleName
   the Rust program is still running
shutdown: Drained
";

#[test]
fn the_walkthrough_prints_what_the_readme_promises() {
    let otp_root = installed_root(
        "DREAM_OTP_ROOT",
        "erl",
        &[
            "-noshell",
            "-boot",
            "no_dot_erlang",
            "-eval",
            r#"io:format("~s", [code:root_dir()]), halt(0)."#,
        ],
    );
    let elixir_root = installed_root(
        "DREAM_ELIXIR_ROOT",
        "elixir",
        &["-e", "IO.puts(:code.lib_dir(:elixir))"],
    );

    let output = Command::new(env!("CARGO_BIN_EXE_dreamvm-calling-beam-example"))
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("DREAM_ELIXIR_ROOT", &elixir_root)
        .output()
        .expect("run the calling-beam example");

    let stdout = String::from_utf8(output.stdout).expect("example output is UTF-8");
    assert!(
        output.status.success(),
        "example failed ({}):\n{stdout}{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(stdout, EXPECTED);
}
