//! `rizer-explorer` binary entry point.
//!
//! A thin shim: collects argv, wires stdout/stderr, and delegates to
//! `rizer_explorer::cli::run`.

fn main() -> std::process::ExitCode {
    let argv: Vec<std::ffi::OsString> = std::env::args_os().collect();
    let stdout = std::io::stdout();
    let stderr = std::io::stderr();
    let code = rizer_explorer::cli::run(&argv, &mut stdout.lock(), &mut stderr.lock());
    std::process::ExitCode::from(code)
}
