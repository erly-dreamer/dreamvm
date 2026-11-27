use std::path::{Path, PathBuf};
use std::process::{Command, Output};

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

fn run(mode: &str, otp_root: &Path, elixir_root: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_dreamvm-embedded-elixir-example"))
        .arg(mode)
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("DREAMVM_ELIXIR_ROOT", elixir_root)
        .output()
        .unwrap_or_else(|error| panic!("run the {mode} runtime example: {error}"))
}

#[test]
fn elixir_reload_calls_rust_with_owned_and_lent_runtimes() {
    let otp_root = installed_root(
        "DREAMVM_OTP_ROOT",
        "erl",
        &[
            "-noshell",
            "-boot",
            "no_dot_erlang",
            "-eval",
            "io:format(\"~s\", [code:root_dir()]), halt(0).",
        ],
    );
    let elixir_root = installed_root(
        "DREAMVM_ELIXIR_ROOT",
        "elixir",
        &["-e", "IO.write(:code.lib_dir(:elixir))"],
    );

    for mode in ["owned", "lent"] {
        let output = run(mode, &otp_root, &elixir_root);
        assert!(
            output.status.success(),
            "{mode} example failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8(output.stdout).expect("example output is UTF-8"),
            format!(
                "mode: {mode}\nsys inspection: true\nbefore reload: 43\nafter reload: 47\nshutdown: Drained\n"
            )
        );
    }
}
