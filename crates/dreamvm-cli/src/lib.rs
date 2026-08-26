//! Run BEAM code and assemble DREAM executables from the command line.
//!
//! `dreamvm run factorial.beam factorial:fact/1 20` prints
//! `2432902008176640000` and exits 0. The `dreamvm` binary also drives the
//! operator surface: the `daemon` node runner (erl-style flag parsing,
//! `sys.config` and `vm.args` ingestion, release-layout discovery,
//! distribution and TLS, signal handling), the `erl` interactive shell, the
//! `cluster` and `doctor` probes, `crashdump` decoding, and `argv[0]`-aware
//! dispatch for the OTP and Elixir tool entries (`erl`, `erlc`, `escript`,
//! `ct_run`, `dialyzer`, `typer`, `elixir`, `elixirc`, `iex`, `mix`).
//!
//! ```no_run
//! // Run an exported function from a .beam file and print the returned term:
//! // $ dreamvm run factorial.beam factorial:fact/1 20
//! // 2432902008176640000
//! let _ = dreamvm_cli::run;
//! ```
//!
//! Most application authors embed the VM through `dreamvm-native` rather than
//! this crate. The library target exists so that `dreamvm build` can generate
//! an application binary that links its own native crates and delegates
//! command parsing and process-level composition to the same entry points.
//!
//! # Main entry points
//!
//! - [`run`] runs the stock `dreamvm` executable.
//! - [`run_with_bundle`] runs with an explicit immutable runtime payload, the
//!   form a `dreamvm build` output binary calls.
//! - [`dispatch_compat_tool_with_bundle`] routes an OTP or Elixir tool selected
//!   by `argv[0]` when the executable is started through a compatibility entry.
//! - [`compiled_runtime_bundle`] binds a runtime profile to the OTP and Elixir
//!   archives compiled into this executable.
//! - [`register_build_info`] stamps build provenance for `dreamvm:build_info/0`.
//! - [`build_bif_table`] returns the BIF table the shipped binary runs.
//!
//! # Related crates
//!
//! Application authoring belongs in `dreamvm-native`; direct VM embedding
//! belongs in the `dreamvm` crate. Configuration parsing and precedence live
//! in `dreamvm-config`, and runtime archive handling lives in
//! `dreamvm-code-server`.
//!
//! # Runtime stance
//!
//! The library is pure glue: it owns argument parsing and process-level
//! composition and forwards VM work to the runtime crates. It declares no
//! unsafe code of its own; the unsafe arena, JIT, and global-allocator
//! features forward to their owning crates. `alloc-mimalloc` and
//! `alloc-jemalloc` are mutually exclusive global-allocator choices, and
//! enabling both is a compile error.

// The CLI is pure-safe glue over the runtime crates; no `unsafe` is permitted
// here (the Definition of Done in the scope doc requires this). `missing_docs`
// keeps the public surface documented as it grows.
#![forbid(unsafe_code)]
#![warn(missing_docs)]

// Global allocator selection. `alloc-mimalloc` and `alloc-jemalloc` are
// mutually exclusive; enabling both is a compile error. Each swaps the
// process-wide allocator for a per-thread pooling allocator without touching
// the term layer.
#[cfg(all(feature = "alloc-mimalloc", feature = "alloc-jemalloc"))]
compile_error!("enable at most one of `alloc-mimalloc` / `alloc-jemalloc`");

#[cfg(feature = "alloc-mimalloc")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[cfg(feature = "alloc-jemalloc")]
#[global_allocator]
static GLOBAL: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

use clap::{Parser, Subcommand};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

mod native_costs;
mod rustler_compatibility;

// Build-info stamping, re-exported so a `dreamvm build`-generated bin crate
// depends only on `dreamvm-cli` (not `dreamvm-resources` directly) to record
// its provenance before `run()`. See `build_cmd` + `docs/reference/rust-sdk/assembly.md`.
pub use dreamvm_code_server::{
    ApplicationBundle, EmbeddedApplication, RuntimeArchiveError, RuntimeBundle, RuntimeBundleError,
    RuntimeProfile,
};
pub use dreamvm_resources::{ApplicationBuildInfo, BuildInfo, NativeCrate};

/// Stamp the build provenance for `dreamvm:build_info/0`.
///
/// Called once by a `dreamvm build`-generated `main` before [`run`]; first
/// write wins. The plain `dreamvm` binary never calls it, so `build_info/0`
/// reports a non-generated build.
pub fn register_build_info(info: BuildInfo) {
    dreamvm_resources::set_build_info(info);
}

/// The BIF table the shipped binary runs: the VM library's first-party table.
///
/// Native crates belong to generated assembly binaries. `dreamvm build` emits
/// one that depends on `dreamvm-cli` plus the manifest's native crates, keeps
/// those crates linked with `use <crate> as _;`, stamps [`BuildInfo`], and calls
/// [`run`]. The stock CLI intentionally links none, matching its unstamped
/// `dreamvm:build_info/0` response.
pub fn build_bif_table() -> dreamvm_bif_erlang::BifTable {
    dreamvm::build_bif_table()
}

// ---------------------------------------------------------------------------
// argv[0]-aware OTP-compat dispatch
// ---------------------------------------------------------------------------

/// The set of binary names that trigger OTP-compat argument parsing.
///
/// When an entry such as `bin/erl` or `bin/iex` starts `dreamvm`, `argv[0]`
/// contains `"erl"` or `"iex"` as the basename. These names bypass clap
/// subcommand parsing and route to the bundle-aware OTP launcher, which feeds
/// the entire argv into the existing OTP-flag parser the `daemon` subcommand
/// uses for its `-- ERL_FLAGS...` trailing tokens.
///
/// `erl` is the only pure pass-through shim: its argv is OTP-flag-shaped
/// already, so it routes straight into the OTP-flag parser.
///
/// `erlc`, `escript`, `dialyzer`, `typer`, `elixir`, `iex`, and `mix` are NOT
/// in this set: each is a *launcher* that prepends a fixed flag prefix rather
/// than passing argv straight through. `erlc` prepends `-mode minimal -boot
/// no_dot_erlang -s erl_compile compile_cmdline -extra` ([`erlc_erl_flags`]);
/// `escript` prepends `-noshell -boot no_dot_erlang -run escript start -extra`
/// ([`escript_erl_flags`]); `elixir` prepends `-noshell -elixir_root <root>/lib
/// -pa <root>/lib/elixir/ebin -s elixir start_cli -extra` ([`elixir_erl_flags`]);
/// `iex` is `elixir` in interactive mode (`-user elixir +iex`,
/// [`iex_erl_flags`]); `mix` evaluates `Mix.CLI.main()` directly
/// ([`mix_erl_flags`]). Each dispatches via its flag assembler into the same
/// bundle-aware launcher.
const OTP_SHIM_NAMES: &[&str] = &["erl"];

/// Assemble the `erl_flags` vector for an `erlc` invocation, consuming OTP's
/// own `erl_compile.beam` rather than reimplementing the compiler.
///
/// OTP's `erlc` C front-end execs the emulator with a fixed prefix and the
/// user's `erlc` args after `-extra`:
///
/// ```c
/// PUSH("+sbtu"); PUSH("+A0");
/// PUSH2("+P", "65536"); PUSH2("+Q", "1024");
/// PUSH("-noinput");
/// PUSH2("-mode", "minimal");
/// PUSH2("-boot", "no_dot_erlang");
/// PUSH3("-s", "erl_compile", "compile_cmdline");
/// PUSH("-extra");
/// /* ... then every erlc arg (source files, -o/-I/-D/-W, +term) ... */
/// ```
///
/// DREAM drops the scheduler and memory `+`-tuning flags (`+sbtu`, `+A0`,
/// `+P`, `+Q`, and the `+S1` single-scheduler unshift). Those are
/// emulator-internal performance knobs the C BEAM passes for `make -j`-style
/// parallel builds, not part of the compile contract. `-mode minimal -boot
/// no_dot_erlang -s erl_compile compile_cmdline` is the prefix that matters:
/// it boots the compiler entry point with no `.erlang` evaluation, and
/// everything after `-extra` reaches `init:get_plain_arguments/0`, which
/// `erl_compile:compile_cmdline/0` reads.
///
/// `-noinput` (not `-noshell`): the C front-end pushes `-noinput`, which
/// suppresses both the shell and stdin, since a batch compile takes no
/// terminal input.
fn erlc_erl_flags(user_args: Vec<String>) -> Vec<String> {
    let mut flags = vec![
        "-noinput".to_string(),
        "-mode".to_string(),
        "minimal".to_string(),
        "-boot".to_string(),
        "no_dot_erlang".to_string(),
        "-s".to_string(),
        "erl_compile".to_string(),
        "compile_cmdline".to_string(),
        "-extra".to_string(),
    ];
    flags.extend(user_args);
    flags
}

/// Assemble the `erl_flags` vector for an `escript` invocation, consuming
/// OTP's own `escript.beam` rather than reimplementing the escript runtime.
///
/// OTP's `escript` C front-end execs the emulator with a fixed prefix and the
/// script name plus user args after `-extra`:
///
/// ```c
/// PUSH(emulator);
/// PUSH("+B");
/// PUSH("-noshell");
/// PUSH2("-boot", "$ROOT/no_dot_erlang");
/// append_shebang_args(scriptname);          /* the %%! emu_args row */
/// PUSH3("-run", "escript", "start");
/// /* ... any options before the script name, leading hyphens stripped ... */
/// PUSH("-extra");
/// PUSH(scriptname);
/// /* ... then every arg following the script name ... */
/// ```
///
/// DREAM reproduces the prefix that matters:
///
/// - `-noshell`: escript is non-interactive but DOES read stdin (a script may
///   read from `standard_io`), so it is `-noshell`, not `-noinput` (contrast
///   `erlc`, which is `-noinput`).
/// - `-boot no_dot_erlang`: boot the emulator with no `.erlang` evaluation.
///   The C front-end passes `$ROOT/no_dot_erlang`; DREAM passes the bare
///   basename because the named-boot resolver maps `no_dot_erlang` to
///   `$ROOT/bin/no_dot_erlang.boot`. Passing the bare name avoids depending
///   on a discoverable `$ROOT` when the script runs from a non-release CWD;
///   the resolution result is identical.
/// - `-run escript start`: invoke `escript:start/0`, the runtime entry point.
///   `start/0` reads `init:get_plain_arguments/0` to recover `[File | Args]`
///   from the `-extra` tail, classifies the script (source, precompiled
///   `.beam`, or archive), loads it, and calls `Module:main(Args)`.
/// - everything after `-extra` is the script name followed by the user's args,
///   reaching `init:get_plain_arguments/0` verbatim.
///
/// The `%%!` shebang-arg splice is reproduced: the args on the `%%!` row land
/// before `-run escript start`, so they reach the emulator and `init`.
/// `-escript main <Module>` on the `%%!` row is how an archive escript names
/// its main module: `escript:parse_archive/2` reads `init:get_argument(escript)`
/// for `{ok, [["main", M]]}` and falls back to the script basename otherwise.
/// Without the splice, `init` never sees that flag and an archive whose module
/// name differs from the script basename fails with
/// `undefined function <basename>:main/1`. The splice also carries any
/// emulator flags a script sets (`+S3`, `-pa ...`).
///
/// DREAM drops only `+B`, the C emulator's BREAK and signal-handling knob. It
/// governs Ctrl-C and Ctrl-G handling, which the DREAM daemon owns directly
/// and is not part of the escript contract.
fn escript_erl_flags(user_args: Vec<String>) -> Vec<String> {
    let split = split_escript_args(&user_args);
    let mut flags = vec![
        "-noshell".to_string(),
        "-boot".to_string(),
        "no_dot_erlang".to_string(),
    ];
    // Splice the `%%!` row's args (if any) before `-run escript start`,
    // matching `escript.c::append_shebang_args`. Leading options are not the
    // script path; the first non-option token is.
    if let Some((_, script_path, _)) = split.as_ref() {
        flags.extend(parse_shebang_args(std::path::Path::new(script_path)));
    }
    flags.extend([
        "-run".to_string(),
        "escript".to_string(),
        "start".to_string(),
    ]);
    if let Some((options, script_path, script_args)) = split {
        flags.extend(options);
        flags.push("-extra".to_string());
        flags.push(script_path);
        flags.extend(script_args);
    } else {
        flags.push("-extra".to_string());
    }
    flags
}

fn run_as_escript_with_native_text_plan(
    user_args: Vec<String>,
    bundle: RuntimeBundle,
    native_text_plan_input: Option<dreamvm_native_code::VmNativeTextPlanInput>,
) -> ExitCode {
    if split_escript_args(&user_args).is_none() {
        eprintln!("escript: Missing filename\n");
        return ExitCode::FAILURE;
    }
    daemon_cmd::run_as_erl_tool_with_bundle_and_native_text_plan(
        "escript",
        escript_erl_flags(user_args),
        bundle,
        native_text_plan_input,
    )
}

fn split_escript_args(user_args: &[String]) -> Option<(Vec<String>, String, Vec<String>)> {
    let mut options = Vec::new();
    let mut i = 0;
    while let Some(arg) = user_args.get(i)
        && arg.starts_with('-')
    {
        options.push(arg.strip_prefix('-').unwrap_or(arg).to_string());
        i += 1;
    }
    let script_path = user_args.get(i)?.clone();
    let script_args = user_args[i + 1..].to_vec();
    Some((options, script_path, script_args))
}

/// Parse the `%%!` emu-args row of an escript and return its whitespace-split
/// tokens, mirroring OTP's `append_shebang_args` in the `escript` C front-end.
///
/// OTP's C front-end reads the script's first line (the `#!` shebang), then
/// checks line 2 and line 3 for a leading `%%!`. The first such line found has
/// everything after the `%%!` split on spaces, each token pushed as an arg
/// before `-run escript start` (so the tokens reach the emulator and `init`).
/// A script with no `%%!` row yields no extra args.
///
/// Failure to open or read the script is non-fatal here (returns no args): the
/// downstream `escript:start/0` reports the missing or unreadable file with
/// OTP's own diagnostic, so a duplicate hard error in the launcher would only
/// diverge from OTP.
///
/// The header is read line-by-line from raw bytes rather than via
/// `read_to_string`: an archive escript is a binary ZIP after its text header,
/// so a UTF-8 decode of the whole file would fail and silently drop the `%%!`
/// row, which is the `-escript main <Module>` line archives depend on. Only
/// the first three lines are inspected (the shebang plus the two candidate
/// `%%!` rows), so the binary body is never decoded.
fn parse_shebang_args(script_path: &std::path::Path) -> Vec<String> {
    use std::io::BufRead;
    let Ok(file) = std::fs::File::open(script_path) else {
        return Vec::new();
    };
    let mut reader = std::io::BufReader::new(file);
    // The `%%!` row is line 2 or line 3 (after the `#!` shebang on line 1).
    for line_no in 0..3 {
        let mut buf = Vec::new();
        // read_until stops at the newline; a binary body with no newline yields
        // the rest of the chunk, which we simply fail to decode and skip.
        if reader.read_until(b'\n', &mut buf).unwrap_or(0) == 0 {
            break; // EOF
        }
        if line_no == 0 {
            continue; // line 1 is the `#!` shebang
        }
        let Ok(line) = std::str::from_utf8(&buf) else {
            break; // hit the binary body; no `%%!` row present
        };
        if let Some(args) = line.trim_end().strip_prefix("%%!") {
            return args.split_whitespace().map(String::from).collect();
        }
    }
    Vec::new()
}

/// Assemble the `erl_flags` vector for an `elixir` invocation, consuming
/// Elixir's own `.beam` set (`elixir.beam` plus the `eex`, `ex_unit`, `iex`,
/// `logger`, and `mix` app ebins) rather than reimplementing the Elixir
/// runtime.
///
/// Mirrors the `bin/elixir` shell launcher, whose `exec` line (verified via
/// `ELIXIR_CLI_DRY_RUN=1 elixir -e ...`) is:
///
/// ```text
/// erl -noshell -elixir_root <ROOT>/lib -pa <ROOT>/lib/elixir/ebin \
///     -s elixir start_cli -extra <user args>
/// ```
///
/// The pieces DREAM reproduces:
///
/// - `-noshell`: Elixir is non-interactive by default and drives its own IO;
///   the shim already classifies this as shell-suppressed
///   (`erl_shim_wants_shell`).
/// - `-elixir_root <ROOT>/lib`: read by `elixir:start/2` (the `:elixir` app
///   start callback) via `init:get_argument(elixir_root)`, which then
///   `code:add_pathsa/2`s the sibling app ebins (`eex`, `ex_unit`, `iex`,
///   `logger`, `mix`, `elixir`). DREAM honours the flag through the
///   `init:get_argument/1` intercept, and `application:ensure_all_started(elixir)`
///   (driven by `start_cli/0`) runs that callback, so the sibling ebins join
///   the path at boot without the launcher enumerating them.
/// - `-pa <ROOT>/lib/elixir/ebin`: the `:elixir` app's own ebin, needed before
///   `-s elixir start_cli` can resolve `elixir:start_cli/0`. DREAM's
///   `configure_code_path` consumes `-pa` from the forward-compat flag stream.
/// - `-s elixir start_cli`: `elixir:start_cli/0` does
///   `application:ensure_all_started(elixir)` then dispatches the post-`-extra`
///   argv (`-e`, `-r`, a script, ...).
/// - everything after `-extra` is the user's Elixir CLI args, reaching
///   `init:get_plain_arguments/0` which `:elixir`'s CLI parser reads.
///
/// `discover_elixir_root` resolves `<ROOT>` (`DREAM_ELIXIR_ROOT`, else the
/// `elixir`/`iex` on PATH walked to its install root). When no Elixir install
/// is found, the prefix is assembled without `-elixir_root`/`-pa` and the run
/// fails loudly at `elixir:start_cli/0` resolution, matching OTP's behaviour
/// when its own ebins are absent, with a diagnostic emitted by the resolver.
///
/// ## `-boot no_dot_erlang` (the application_controller prerequisite)
///
/// The `bin/elixir` shell launcher passes no `-boot`, relying on `erlexec`'s
/// default `start.boot` to bring kernel up. `start_cli/0`'s
/// `application:ensure_all_started(elixir)` then `gen_server:call`s the
/// `application_controller`. DREAM's no-`-boot` path does NOT start that
/// gen_server, so the call dies with `{noproc, ...}` before any Elixir code
/// runs. DREAM therefore injects `-boot no_dot_erlang`: its boot script starts
/// kernel (including `application_controller`) the same way `start.boot` does,
/// without `.erlang` evaluation (which Elixir does not want anyway). The
/// named-boot resolver maps the bare name to `$ROOT/bin/no_dot_erlang.boot`.
#[cfg(test)]
fn elixir_erl_flags(user_args: Vec<String>) -> Vec<String> {
    assemble_elixir_launcher(user_args, true)
}

fn elixir_erl_flags_for_bundle(user_args: Vec<String>, bundle: &RuntimeBundle) -> Vec<String> {
    assemble_elixir_launcher(user_args, bundle.has_elixir())
}

/// Assemble the `erl_flags` vector for an `elixirc` invocation, the
/// batch-compiler variant of `elixir`.
///
/// `bin/elixirc` is literally `exec elixir +elixirc "$@"`: the `+elixirc` mode
/// word switches `bin/elixir`'s `MODE` to the compiler, then the user's
/// compiler switches and `.ex` files follow. Verified against the real
/// launcher's `ELIXIR_CLI_DRY_RUN=1` output:
///
/// ```text
/// erl -noshell -elixir_root <ROOT>/lib -pa <ROOT>/lib/elixir/ebin \
///     -s elixir start_cli -extra +elixirc -o <dir> foo.ex
/// ```
///
/// So this is `elixir_erl_flags` with `+elixirc` prepended to the user args
/// (`+elixirc` lands after `-extra` as a plain arg the `:elixir` CLI reads;
/// the flag parser already classifies it as a mode word and copies it).
#[cfg(test)]
fn elixirc_erl_flags(user_args: Vec<String>) -> Vec<String> {
    let mut args = vec!["+elixirc".to_string()];
    args.extend(user_args);
    assemble_elixir_launcher(args, true)
}

fn elixirc_erl_flags_for_bundle(user_args: Vec<String>, bundle: &RuntimeBundle) -> Vec<String> {
    let mut args = vec!["+elixirc".to_string()];
    args.extend(user_args);
    assemble_elixir_launcher(args, bundle.has_elixir())
}

/// Assemble the `erl_flags` vector for an `iex` invocation, the
/// interactive-shell variant of `elixir`.
///
/// Mirrors `bin/iex`, which is literally `elixir --no-halt --erl "-user elixir"
/// +iex "$@"`. Because `+iex` sets the launcher's `MODE=iex`, the `bin/elixir`
/// script does NOT prepend `-s elixir start_cli`; instead the `-user elixir`
/// user process and the `+iex` plain arg drive IEx startup. The verified
/// dry-run `exec` line is:
///
/// ```text
/// erl -noshell -elixir_root <ROOT>/lib -pa <ROOT>/lib/elixir/ebin \
///     -user elixir -extra --no-halt +iex <user args>
/// ```
///
/// `-user elixir` installs Elixir's user process (so `iex` opens IEx, not the
/// Erlang shell); the shim classifies `-user <Mod>` as shell-suppressed, so the
/// Erlang shell stays off. `--no-halt` and `+iex` land after `-extra` as plain
/// args the `:elixir` CLI reads. IEx is genuinely interactive; a non-interactive
/// smoke uses `elixir -e`, not `iex`.
///
/// Like `elixir_erl_flags`, `-boot no_dot_erlang` is injected so the
/// `application_controller` is up before `application:ensure_all_started(elixir)`
/// runs (see `elixir_erl_flags` for the rationale).
#[cfg(test)]
fn iex_erl_flags(user_args: Vec<String>) -> Vec<String> {
    // `bin/iex` is literally `elixir --no-halt --erl "-user elixir" +iex "$@"`.
    // Expressing it as that exact launcher argv lets the shared parser do the
    // work: `--erl "-user elixir"` becomes the `-user elixir` pre-`-extra` pair,
    // `+iex` flips MODE (suppressing `-s elixir start_cli`), and `--no-halt`
    // plus `+iex` land after `-extra` -- all without a bespoke assembly path.
    let mut args = vec![
        "--no-halt".to_string(),
        "--erl".to_string(),
        "-user elixir".to_string(),
        "+iex".to_string(),
    ];
    args.extend(user_args);
    assemble_elixir_launcher(args, true)
}

fn iex_erl_flags_for_bundle(user_args: Vec<String>, bundle: &RuntimeBundle) -> Vec<String> {
    let mut args = vec![
        "--no-halt".to_string(),
        "--erl".to_string(),
        "-user elixir".to_string(),
        "+iex".to_string(),
    ];
    args.extend(user_args);
    assemble_elixir_launcher(args, bundle.has_elixir())
}

/// Assemble the `erl_flags` vector for a `mix` invocation.
///
/// Verified against the real Elixir `bin/mix` and `bin/elixir` launchers:
///
/// ```text
/// ELIXIR_CLI_DRY_RUN=1 elixir -e 'Mix.CLI.main()' -- --version
/// erl -noshell -elixir_root <ROOT>/lib -pa <ROOT>/lib/elixir/ebin \
///     -s elixir start_cli -extra -e 'Mix.CLI.main()' -- --version
/// ```
///
/// `bin/mix` itself is a one-line Elixir script: `Mix.CLI.main()`. DREAM calls
/// that entry point directly and puts the user's arguments after `--`, where
/// `System.argv/0` exposes them to Mix unchanged.
///
/// Deliberately do not use the superficially equivalent `elixir -S mix` form.
/// An installed DREAM distribution puts its compat shims first on `PATH`, so
/// `-S mix` finds `mix -> dreamvm`, reads the DREAM ELF as if it were an Elixir
/// source file, and fails in `Code.require_file/2` with invalid UTF-8. Direct
/// dispatch is also what the real `bin/mix` script ultimately does, without a
/// recursive path lookup.
#[cfg(test)]
fn mix_erl_flags(user_args: Vec<String>) -> Vec<String> {
    assemble_elixir_launcher(direct_mix_cli_args(user_args), true)
}

fn mix_erl_flags_for_bundle(user_args: Vec<String>, bundle: &RuntimeBundle) -> Vec<String> {
    assemble_elixir_launcher(direct_mix_cli_args(user_args), bundle.has_elixir())
}

/// Build the Elixir CLI tail that runs Mix without resolving its launcher on
/// `PATH`.
///
/// A normal Elixir installation implements `mix` as a one-line Elixir script
/// containing `Mix.CLI.main()`. DREAM's compatibility commands are names of a
/// single multi-call executable, so asking `Kernel.CLI` to find and require
/// that `mix` path would read the DREAM executable as Elixir source. Evaluating
/// the script body directly preserves Mix's `System.argv/0` contract without
/// depending on a loose launcher file.
fn direct_mix_cli_args(user_args: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut args = vec![
        "-e".to_string(),
        "Mix.CLI.main()".to_string(),
        "--".to_string(),
    ];
    args.extend(user_args);
    args
}

/// The two argument buckets the `bin/elixir` shell launcher's parse loop
/// produces from the user's CLI argv.
///
/// `bin/elixir` does not forward every argument verbatim past `-extra`: a fixed
/// set of *launcher* switches (`--name`, `--cookie`, `--erl`, ...) are
/// translated into Erlang *emulator* flags that must precede `-extra`, while the
/// rest (`-e`, `-r`, `+iex`, a script path, ...) are copied past `-extra` for
/// the `:elixir` CLI to read. Distribution flags live in the first bucket:
/// putting `--name X` past `-extra` is exactly the bug where `elixir --name X`
/// starts a `nonode@nohost` VM instead of a distributed node.
struct ElixirLauncherArgs {
    /// Emulator flags placed BEFORE `-extra`, in launcher order: the `--erl` /
    /// `--hidden` / `--logger-*` passthrough bucket (`$ERL`) first, then the
    /// `erl_set` bucket (`-name`, `-sname`, `-setcookie`, `-config`,
    /// `-args_file`, `-boot`, `-boot_var`).
    erl_pre: Vec<String>,
    /// Plain args placed AFTER `-extra` for the `:elixir` CLI parser.
    elixir_post: Vec<String>,
    /// `+iex` switched the launcher's `MODE` to `iex`, which suppresses the
    /// `-s elixir start_cli` dispatch (IEx is driven by `-user elixir` + `+iex`).
    iex_mode: bool,
}

/// A switch-for-switch port of the `bin/elixir` shell launcher's argument
/// parser (the `while` loop over `$@`), verified against the real launcher
/// via `ELIXIR_CLI_DRY_RUN=1`.
///
/// Three buckets, mirroring the shell's `C` (copy past `-extra`), `$ERL`
/// (raw erl passthrough, before `-extra`) and `erl_set` (translated erl flags,
/// before `-extra`) accumulation:
///
/// | launcher switch                       | becomes                              | bucket   |
/// |---------------------------------------|--------------------------------------|----------|
/// | `--name N` / `--sname N`              | `-name N` / `-sname N`               | erl_set  |
/// | `--cookie C`                          | `-setcookie C`                       | erl_set  |
/// | `--erl-config F`                      | `-config F`                          | erl_set  |
/// | `--vm-args F`                         | `-args_file F`                       | erl_set  |
/// | `--boot F`                            | `-boot F`                            | erl_set  |
/// | `--boot-var V D`                      | `-boot_var V D`                      | erl_set  |
/// | `--erl "SW..."`                       | `SW...` (whitespace-split)           | $ERL     |
/// | `--hidden`                            | `-hidden`                            | $ERL     |
/// | `--logger-otp-reports B`              | `-logger handle_otp_reports B`       | $ERL     |
/// | `--logger-sasl-reports B`             | `-logger handle_sasl_reports B`      | $ERL     |
/// | `+elixirc` / `+iex`                   | copied verbatim                      | post     |
/// | `-v --no-halt --color --no-color`     | copied verbatim                      | post     |
/// | `-e -r -pr -pa -pz --eval --remsh`    | flag + arg copied verbatim           | post     |
/// | `--dot-iex --dbg`                     | flag + arg copied verbatim           | post     |
/// | `--rpc-eval N C`                      | flag + 2 args copied verbatim        | post     |
///
/// `--logger-*` only emit when the value is exactly `true`/`false` (the shell
/// guards on it). The final `*` default case is the one that matters: the
/// first unrecognised token (a script path, a bare value, an unknown
/// `--flag`) terminates the loop and copies *all* remaining args past
/// `-extra`, so e.g. `elixir foo.exs --name x` leaves `--name x` as script
/// arguments, matching OTP exactly.
///
/// `--pipe-to` is consumed, validated, and removed by [`extract_pipe_to`]
/// before this parser runs. Seeing it here therefore means a caller bypassed
/// the public launcher path; leaving it to the ordinary post-`-extra` stream is
/// safer than silently applying detachment at the wrong layer.
fn parse_elixir_launcher_args(user_args: Vec<String>) -> ElixirLauncherArgs {
    let mut erl_passthrough: Vec<String> = Vec::new(); // $ERL bucket
    let mut erl_set: Vec<String> = Vec::new(); // translated erl flags
    let mut elixir_post: Vec<String> = Vec::new();
    let mut iex_mode = false;

    let mut i = 0;
    while i < user_args.len() {
        let arg = user_args[i].as_str();
        // How many of the *following* args this switch additionally owns.
        match arg {
            "+elixirc" | "-v" | "--no-halt" | "--color" | "--no-color" => {
                elixir_post.push(user_args[i].clone());
                i += 1;
            }
            "+iex" => {
                iex_mode = true;
                elixir_post.push(user_args[i].clone());
                i += 1;
            }
            "-e" | "-r" | "-pr" | "-pa" | "-pz" | "--eval" | "--remsh" | "--dot-iex" | "--dbg" => {
                // Copy the switch and its single operand verbatim past -extra.
                push_copy(&user_args, &mut i, &mut elixir_post, 2);
            }
            "--rpc-eval" => {
                push_copy(&user_args, &mut i, &mut elixir_post, 3);
            }
            "--hidden" => {
                erl_passthrough.push("-hidden".to_string());
                i += 1;
            }
            "--logger-otp-reports" | "--logger-sasl-reports" => {
                let handler = if arg == "--logger-otp-reports" {
                    "handle_otp_reports"
                } else {
                    "handle_sasl_reports"
                };
                if let Some(val) = user_args.get(i + 1)
                    && (val == "true" || val == "false")
                {
                    erl_passthrough.push("-logger".to_string());
                    erl_passthrough.push(handler.to_string());
                    erl_passthrough.push(val.clone());
                }
                i += 2;
            }
            "--erl" => {
                if let Some(switches) = user_args.get(i + 1) {
                    erl_passthrough.extend(switches.split_whitespace().map(str::to_string));
                }
                i += 2;
            }
            "--cookie" => {
                push_erl_set(&user_args, &mut i, &mut erl_set, "-setcookie", 1);
            }
            "--name" | "--sname" => {
                // `--name`/`--sname` -> `-name`/`-sname` (strip one leading dash).
                let flag = arg[1..].to_string();
                push_erl_set(&user_args, &mut i, &mut erl_set, &flag, 1);
            }
            "--erl-config" => {
                push_erl_set(&user_args, &mut i, &mut erl_set, "-config", 1);
            }
            "--vm-args" => {
                push_erl_set(&user_args, &mut i, &mut erl_set, "-args_file", 1);
            }
            "--boot" => {
                push_erl_set(&user_args, &mut i, &mut erl_set, "-boot", 1);
            }
            "--boot-var" => {
                push_erl_set(&user_args, &mut i, &mut erl_set, "-boot_var", 2);
            }
            // First unrecognised token: copy it and everything after it past
            // `-extra` and stop parsing (the launcher's `*` default case).
            //
            // One multi-call-executable adjustment is required. Upstream
            // `elixir -S mix ARGS` finds the installed `bin/mix` script and
            // requires its one-line `Mix.CLI.main()` body. DREAM's `mix` path
            // is instead an entry for this executable, so requiring it would
            // parse the ELF as Elixir source. Replace only a leading `-S mix`
            // script tail; a `-S mix` after `--` or a positional script remains
            // ordinary user argv, exactly as upstream treats it.
            _ => {
                if arg == "-S" && user_args.get(i + 1).is_some_and(|script| script == "mix") {
                    elixir_post.extend(direct_mix_cli_args(user_args[i + 2..].iter().cloned()));
                } else {
                    elixir_post.extend(user_args[i..].iter().cloned());
                }
                break;
            }
        }
    }

    // erl_pre = $ERL bucket first, then the erl_set bucket (launcher order).
    let mut erl_pre = erl_passthrough;
    erl_pre.extend(erl_set);

    ElixirLauncherArgs {
        erl_pre,
        elixir_post,
        iex_mode,
    }
}

/// Copy `count` tokens (the switch plus its operands) from `args[*i..]` into
/// `dst` verbatim, bounded by the end of the slice (the launcher's inner copy
/// loop is guarded the same way), and advance `*i` past them.
fn push_copy(args: &[String], i: &mut usize, dst: &mut Vec<String>, count: usize) {
    let end = (*i + count).min(args.len());
    dst.extend(args[*i..end].iter().cloned());
    *i = end;
}

/// Translate a launcher switch into an `erl_set` emulator flag: push `flag`
/// followed by `operands` of the switch's arguments, then advance past the
/// switch and its operands. Missing trailing operands are tolerated.
fn push_erl_set(
    args: &[String],
    i: &mut usize,
    dst: &mut Vec<String>,
    flag: &str,
    operands: usize,
) {
    dst.push(flag.to_string());
    let start = *i + 1;
    let end = (start + operands).min(args.len());
    dst.extend(args[start..end].iter().cloned());
    *i = start + operands;
}

/// Assemble the full `erl` flag vector for an Elixir-family launcher, mirroring
/// the `exec` line `bin/elixir` builds:
///
/// ```text
/// erl -noshell -elixir_root LIB -pa EBIN [-s elixir start_cli] <erl_pre> -extra <elixir_post>
/// ```
///
/// with two DREAM-specific adjustments:
///
/// - `-boot no_dot_erlang` is injected (right after `-noshell`) so the
///   `application_controller` is up before `application:ensure_all_started(elixir)`
///   runs. The real `bin/elixir` relies on `erlexec`'s default `start.boot`,
///   which DREAM's no-`-boot` path does not start (see `elixir_erl_flags`).
///   This injection *yields* to a user-supplied boot: when the parsed `erl_pre`
///   (from `--boot` or `--erl "-boot ..."`) already carries a `-boot`, DREAM
///   emits no default, matching OTP (which never adds its own `-boot` either).
/// - in `iex` MODE (`+iex` seen), `-s elixir start_cli` is omitted; IEx is driven
///   by the `-user elixir` pair (which arrives via `--erl "-user elixir"`).
fn assemble_elixir_launcher(user_args: Vec<String>, has_embedded_elixir: bool) -> Vec<String> {
    let parsed = parse_elixir_launcher_args(user_args);
    let user_supplied_boot = parsed.erl_pre.iter().any(|f| f == "-boot");

    let mut flags = vec!["-noshell".to_string()];
    if !user_supplied_boot {
        flags.push("-boot".to_string());
        flags.push("no_dot_erlang".to_string());
    }
    flags.extend(elixir_root_flags(has_embedded_elixir));
    // `bin/elixir` splices `$ELIXIR_ERL_OPTIONS` into the erl args right after the
    // `-pa <ebin>` prefix and BEFORE `-s elixir start_cli` (the arg-derived dist
    // flags in `erl_pre` land AFTER `start_cli`). Verified against the launcher's
    // `ELIXIR_CLI_DRY_RUN=1` output. Whitespace-split, like the `--erl` switch.
    flags.extend(elixir_erl_options_env());
    if !parsed.iex_mode {
        flags.push("-s".to_string());
        flags.push("elixir".to_string());
        flags.push("start_cli".to_string());
    }
    flags.extend(parsed.erl_pre);
    flags.push("-extra".to_string());
    flags.extend(parsed.elixir_post);
    flags
}

/// Start the Unix `run_erl`-style supervisor requested by Elixir's
/// `--pipe-to PIPEDIR LOGDIR` launcher option.
///
/// The option is launcher syntax only while it appears in `bin/elixir`'s
/// leading option scan. A `--pipe-to` after a script, `-S`, or `--` remains an
/// argument for that program and must not detach the VM.
fn maybe_launch_pipe_to(tool: &str, user_args: &[String]) -> Option<ExitCode> {
    let request = match extract_pipe_to(user_args) {
        Ok(request) => request?,
        Err(message) => {
            eprintln!("dream: {tool}: {message}");
            return Some(ExitCode::from(EXIT_USAGE));
        }
    };

    #[cfg(unix)]
    {
        Some(pipe_to::launch(
            tool,
            request.pipe_dir,
            request.log_dir,
            request.child_args,
        ))
    }
    #[cfg(not(unix))]
    {
        let _ = request;
        eprintln!("dream: {tool}: --pipe-to is only supported on Unix");
        Some(ExitCode::from(EXIT_USAGE))
    }
}

#[derive(Debug, Eq, PartialEq)]
struct PipeToRequest {
    pipe_dir: PathBuf,
    log_dir: PathBuf,
    child_args: Vec<String>,
}

/// Extract the last `--pipe-to` request from the launcher prefix and remove
/// each occurrence from the argv passed to the detached VM. Elixir's shell
/// launcher assigns the option on every occurrence, so the last one wins.
fn extract_pipe_to(user_args: &[String]) -> Result<Option<PipeToRequest>, &'static str> {
    let mut child_args = Vec::with_capacity(user_args.len());
    let mut pipe_dirs = None;
    let mut i = 0;

    while i < user_args.len() {
        let arg = user_args[i].as_str();
        let arity = match arg {
            "+elixirc" | "+iex" | "-v" | "--no-halt" | "--color" | "--no-color" | "--hidden" => 1,
            "-e"
            | "-r"
            | "-pr"
            | "-pa"
            | "-pz"
            | "--eval"
            | "--remsh"
            | "--dot-iex"
            | "--dbg"
            | "--logger-otp-reports"
            | "--logger-sasl-reports"
            | "--erl"
            | "--cookie"
            | "--sname"
            | "--name"
            | "--erl-config"
            | "--vm-args"
            | "--boot" => 2,
            "--rpc-eval" | "--boot-var" | "--pipe-to" => 3,
            _ => {
                child_args.extend_from_slice(&user_args[i..]);
                break;
            }
        };

        if arg == "--pipe-to" {
            let Some(pipe_dir) = user_args.get(i + 1) else {
                return Err("--pipe-to requires PIPEDIR and LOGDIR");
            };
            let Some(log_dir) = user_args.get(i + 2) else {
                return Err("--pipe-to requires PIPEDIR and LOGDIR");
            };
            if pipe_dir.starts_with('-') {
                return Err("--pipe-to PIPEDIR cannot be a switch");
            }
            if log_dir.starts_with('-') {
                return Err("--pipe-to LOGDIR cannot be a switch");
            }
            pipe_dirs = Some((PathBuf::from(pipe_dir), PathBuf::from(log_dir)));
        } else {
            let end = (i + arity).min(user_args.len());
            child_args.extend_from_slice(&user_args[i..end]);
        }
        i = (i + arity).min(user_args.len());
    }

    Ok(pipe_dirs.map(|(pipe_dir, log_dir)| PipeToRequest {
        pipe_dir,
        log_dir,
        child_args,
    }))
}

/// The `$ELIXIR_ERL_OPTIONS` env var, whitespace-split into erl flag tokens (the
/// real `bin/elixir` splices it into the emulator args verbatim). Empty/unset ->
/// no tokens. Mirrors the `--erl` switch's whitespace splitting; a value needing
/// embedded whitespace in a single token is not supported (neither does the
/// shell-word case arise in practice for emulator flags).
fn elixir_erl_options_env() -> Vec<String> {
    std::env::var("ELIXIR_ERL_OPTIONS")
        .ok()
        .into_iter()
        .flat_map(|v| v.split_whitespace().map(str::to_string).collect::<Vec<_>>())
        .collect()
}

/// Shared `-elixir_root <ROOT>/lib -pa <ROOT>/lib/elixir/ebin` prefix for the
/// `elixir`/`iex` launchers. Returns an empty vector (no `-elixir_root`/`-pa`)
/// when no Elixir install can be discovered; the resolver emits the diagnostic.
fn elixir_root_flags(has_embedded_elixir: bool) -> Vec<String> {
    if let Some(root) = discover_elixir_root() {
        let lib = elixir_root_lib(&root);
        return elixir_root_flag_pair(&lib);
    }

    // No on-disk Elixir: fall back to the build-time-embedded stdlib (mirrors
    // the embedded-OTP fallback). The blob is served under the virtual root, so
    // `-elixir_root <EMBEDDED_ELIXIR_ROOT>/lib` makes `elixir:start/2`
    // `code:add_pathsa` the sibling app ebins as `<root>/<app>/ebin` -- those
    // land under the virtual root and resolve from the in-memory archive
    // (registered on the code path in `daemon_cmd::configure_code_path`). The
    // embedded root uses no `bin/..` shim: archive entries are keyed `lib/...`,
    // which `Path::strip_prefix` matches only against a clean `<root>/lib`.
    if has_embedded_elixir {
        let lib = Path::new(dreamvm_code_server::EMBEDDED_ELIXIR_ROOT).join("lib");
        return elixir_root_flag_pair(&lib);
    }

    eprintln!(
        "dreamvm: no Elixir installation found (DREAM_ELIXIR_ROOT is unset, no \
         `elixir`/`iex`/`mix` with a lib/elixir/ebin is on PATH, and this build \
         carries no embedded Elixir). Set DREAM_ELIXIR_ROOT to an Elixir install \
         root."
    );
    Vec::new()
}

/// The `-elixir_root <lib> -pa <lib>/elixir/ebin` flag pair for an Elixir lib
/// dir (on-disk `<root>/bin/../lib` or the virtual `<root>/lib`).
fn elixir_root_flag_pair(lib: &Path) -> Vec<String> {
    let elixir_ebin = lib.join("elixir").join("ebin");
    vec![
        "-elixir_root".to_string(),
        lib.to_string_lossy().into_owned(),
        "-pa".to_string(),
        elixir_ebin.to_string_lossy().into_owned(),
    ]
}

/// The Elixir `-elixir_root` lib directory for an install root, in the EXACT
/// un-expanded `<root>/bin/../lib` shape the real `bin/elixir` launcher uses
/// (`SCRIPT_PATH=dirname(readlink_f bin/elixir)`, then `$SCRIPT_PATH/../lib`).
///
/// The `bin/..` prefix matters, it is not cosmetic. `elixir:start/2` adds the
/// sibling app ebins (`eex`, `ex_unit`, `iex`, `logger`, `mix`, `elixir`) to
/// the code path as `<elixir_root>/<app>/ebin`, so with this shape they are
/// stored verbatim as `.../bin/../lib/<app>/ebin`. Mix's `compile.all` prunes
/// "non builtin" paths via `Code.delete_paths/1`, which `Path.expand`s each
/// target to `.../lib/<app>/ebin` (collapsing the `..`) before
/// `code:del_path/1`. Because `code:del_path/1` matches a stored entry only
/// by exact string or by extracted app name, the expanded `.../lib/eex/ebin`
/// does NOT match the stored `.../bin/../lib/eex/ebin`, so `eex` (which is
/// not in Mix's builtin set) survives the prune, exactly as on C BEAM.
/// Collapsing the root to a bare `<root>/lib` here makes the stored and
/// expanded forms identical, so Mix's prune wrongly deletes `eex/ebin`,
/// breaking `mix release` (whose CLI template calls
/// `EEx.Engine.fetch_assign!/2`). Verified against
/// `ELIXIR_CLI_DRY_RUN=1 elixir -e ...`, whose `-elixir_root` is
/// `<root>/bin/../lib`.
fn elixir_root_lib(root: &Path) -> PathBuf {
    root.join("bin").join("..").join("lib")
}

/// Resolve the Elixir install root (the directory containing `lib/elixir/ebin`,
/// `lib/iex/ebin`, ...): `DREAM_ELIXIR_ROOT` if set, else each `elixir`,
/// `iex`, and `mix` candidate on PATH resolved to its real path and walked up
/// two levels (`<root>/bin/elixir` -> `<root>`).
///
/// Mirrors the `bin/elixir` launcher, which computes `SCRIPT_PATH` as
/// `dirname(readlink_f("$0"))` and uses `$SCRIPT_PATH/../lib`. DREAM walks the
/// resolved `bin/elixir` up to `<root>` and re-joins `lib` at use sites so the
/// `$ROOT`-shaped layout is explicit.
///
/// Returns `None` when no on-disk install is found, rather than guessing: a
/// wrong root would load a mismatched Elixir against the OTP. The "no Elixir
/// found" diagnostic is left to [`elixir_root_flags`], which prints it only
/// when the build also carries no embedded Elixir stdlib (an explicit but
/// invalid `DREAM_ELIXIR_ROOT` still warns here, since the user named a bad
/// root).
fn discover_elixir_root() -> Option<PathBuf> {
    if let Ok(root) = std::env::var("DREAM_ELIXIR_ROOT") {
        let p = PathBuf::from(root);
        if p.join("lib").join("elixir").join("ebin").is_dir() {
            return Some(p);
        }
        eprintln!(
            "dreamvm: DREAM_ELIXIR_ROOT is set but {}/lib/elixir/ebin is not a directory",
            p.display()
        );
        return None;
    }

    // The real `elixir`/`iex`/`mix` on PATH lives at `<root>/bin/<name>`.
    // Resolve links (mise shims, asdf), then walk `bin/<name>` -> `bin` ->
    // `<root>`. If a DREAM compatibility entry is first on PATH, keep scanning
    // so a drop-in PATH layout can still discover the backing Elixir install.
    for name in ["elixir", "iex", "mix"] {
        for bin in path_candidates(name) {
            let Ok(real) = bin.canonicalize() else {
                continue;
            };
            if let Some(root) = real.parent().and_then(Path::parent)
                && root.join("lib").join("elixir").join("ebin").is_dir()
            {
                return Some(root.to_path_buf());
            }
        }
    }

    None
}

/// Minimal PATH lookup (std has no `which`): executable files named `name` in
/// PATH order. Mirrors `daemon_cmd::path_candidates`.
fn path_candidates(name: &str) -> Vec<PathBuf> {
    let Some(path_var) = std::env::var_os("PATH") else {
        return Vec::new();
    };
    std::env::split_paths(&path_var)
        .map(|dir| dir.join(name))
        .filter(|candidate| candidate.is_file())
        .collect()
}

/// Assemble the `erl_flags` vector for a `ct_run` invocation, consuming OTP's
/// own `ct_run.beam` and the whole `common_test` OTP app (about 80 modules,
/// with `test_server*` folded in) rather than reimplementing common_test.
///
/// OTP's `ct_run` C front-end assembles an `erl` argv and `exec`s it. Unlike
/// the erlc, escript, dialyzer, and typer launchers it dispatches via `-s`
/// (not `-run`) and does NOT push `-boot no_dot_erlang`; it always boots a
/// distributed node (`-sname ct` by default). The NORMAL_MODE argv is:
///
/// ```text
/// erl -sname ct -s ct_run script_start -s erlang halt <translated user flags>
/// ```
///
/// The pieces DREAM reproduces:
///
/// - `-sname ct` (default) or `-name <n>`/`-sname <n>` if the user gave one.
///   `ct_run` always boots distributed, even for a local single-suite run.
///   DREAM's distribution self-node is already up, so the self-node is free.
/// - `-s ct_run script_start`: the entry point. With no trailing args this is
///   `apply(ct_run, script_start, [])`, i.e. `ct_run:script_start/0`, which
///   reads its flags from `init:get_arguments/0`.
/// - `-s erlang halt` appended in NORMAL_MODE as a redundant terminator
///   (`script_start/1` also halts itself with the exit-status code via
///   `halt(ExitStatus, [{flush,false}])`).
///
/// The flag-rename pass is the one place `ct_run` differs materially from the
/// erlc and dialyzer launchers. `ct_run` renames three user flags so they
/// reach `init` without colliding with `erl`'s own flags, consumes the
/// `-sname`/`-name` it already turned into the node flag, and passes
/// everything else through verbatim:
///
/// | User flag        | Pushed to erl as                        |
/// |------------------|-----------------------------------------|
/// | `-config <f>`    | `-ct_config <f>`                        |
/// | `-decrypt_key`   | `-ct_decrypt_key`                       |
/// | `-decrypt_file`  | `-ct_decrypt_file`                      |
/// | `-erl_args`      | `-ct_erl_args` (marker; rest stays raw) |
/// | `-sname`/`-name` | consumed into the node flag             |
/// | everything else  | passed through unchanged                |
///
/// The CT control flags (`-dir`, `-suite`, `-group`, `-case`, `-logdir`,
/// `-pa`, `-ct_config`, ...) land as ordinary `erl` flags (NOT after
/// `-extra`), so they reach `init:get_arguments/0`, where `script_start/0`
/// reads them. `-erl_args` is the split point: everything after the
/// `-ct_erl_args` marker is for the emulator, not CT, so the rename pass
/// stops at it.
///
/// This launcher implements only NORMAL_MODE. The non-normal modes
/// (`-shell`, `-vts`, `-ctmaster`, `-ctname`) are not implemented here.
fn ct_run_erl_flags(user_args: Vec<String>) -> Vec<String> {
    // First pass: consume any user-supplied `-name <n>` / `-sname <n>` into the
    // node flag (the user's choice overrides the default `-sname ct`,
    // `ct_run.c:211-220`). The remaining args are run through the rename pass.
    let mut node_flag: Vec<String> = vec!["-sname".to_string(), "ct".to_string()];
    let mut rest: Vec<String> = Vec::new();
    // `while let` (not `for`): the `-name`/`-sname` arm consumes the following
    // token as the node value, so we must advance the iterator inside the loop.
    let mut iter = user_args.into_iter();
    #[allow(clippy::while_let_on_iterator)]
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "-name" | "-sname" => {
                if let Some(value) = iter.next() {
                    node_flag = vec![arg, value];
                } else {
                    // Dangling `-name`/`-sname` with no value: keep the default
                    // node flag and forward the bare flag so CT/init reports it.
                    rest.push(arg);
                }
            }
            _ => rest.push(arg),
        }
    }

    // Second pass: the `ct_run.c` flag-rename pass. Translation stops at the
    // `-erl_args` marker -- everything after it is for the emulator, untouched.
    let mut translated: Vec<String> = Vec::new();
    let mut after_erl_args = false;
    for arg in rest {
        if after_erl_args {
            translated.push(arg);
            continue;
        }
        match arg.as_str() {
            "-erl_args" => {
                translated.push("-ct_erl_args".to_string());
                after_erl_args = true;
            }
            "-config" => translated.push("-ct_config".to_string()),
            "-decrypt_key" => translated.push("-ct_decrypt_key".to_string()),
            "-decrypt_file" => translated.push("-ct_decrypt_file".to_string()),
            _ => translated.push(arg),
        }
    }

    let mut flags = node_flag;
    flags.extend([
        "-s".to_string(),
        "ct_run".to_string(),
        "script_start".to_string(),
        "-s".to_string(),
        "erlang".to_string(),
        "halt".to_string(),
    ]);
    flags.extend(translated);
    flags
}

/// Assemble the `erl_flags` vector for a `dialyzer` invocation, consuming
/// OTP's own `dialyzer.beam` (and the roughly 25 modules of the `dialyzer`
/// app) rather than reimplementing the analyzer.
///
/// OTP's `dialyzer` C front-end execs the emulator with a fixed prefix and
/// the user's dialyzer args after `-extra`:
///
/// ```c
/// PUSH("+B");
/// PUSH2("-boot", "$ROOT/no_dot_erlang");
/// PUSH3("-run", "dialyzer", "plain_cl");
/// PUSH("-extra");
/// /* ... every arg except `--shell` ... */
/// if (!need_shell) UNSHIFT("-noinput");   /* `--shell` sets need_shell=1 */
/// ```
///
/// The prefix DREAM reproduces:
///
/// - `-boot no_dot_erlang`: boot with no `.erlang` evaluation. The bare
///   basename resolves to `$ROOT/bin/no_dot_erlang.boot` via the named-boot
///   fallback, identical to the `$ROOT/no_dot_erlang` the C front-end passes.
/// - `-run dialyzer plain_cl`: invoke `dialyzer:plain_cl/0`, the entry point
///   the C program uses. It reads the post-`-extra` argv via
///   `init:get_plain_arguments/0`, parses it (`dialyzer_cl_parse`), runs the
///   analysis, and `cl_halt`s with the fixed return code (0 clean, 2
///   discrepancies, 1 internal).
/// - `-noinput` unless `--shell`: dialyzer is non-interactive (it reads no
///   terminal input), so `-noinput` is prepended. The `--shell` flag, which
///   opts into an interactive session, is dropped from the args (it is an
///   emulator-level directive, not a dialyzer option) and suppresses the
///   `-noinput` prepend.
///
/// DREAM drops only `+B`, the C emulator's BREAK and signal-handling knob.
/// It is not part of the dialyzer contract; the DREAM daemon owns Ctrl-C
/// handling directly. This matches the `erlc` and `escript` launchers.
fn dialyzer_erl_flags(user_args: Vec<String>) -> Vec<String> {
    tool_run_erl_flags("dialyzer", "plain_cl", user_args)
}

/// Assemble the `erl_flags` vector for a `typer` invocation, consuming OTP's
/// own `typer.beam` and `typer_core.beam` (folded into the `dialyzer` app in
/// OTP 29) rather than reimplementing the type annotator.
///
/// Structurally identical to the `dialyzer` launcher but invoking
/// `typer:start/0`:
///
/// ```c
/// PUSH("+B");
/// PUSH2("-boot", "$ROOT/no_dot_erlang");
/// PUSH3("-run", "typer", "start");
/// PUSH("-extra");
/// /* ... every arg except `--shell` ... */
/// if (!need_shell) UNSHIFT("-noinput");
/// ```
///
/// `typer:start/0` reads `init:get_plain_arguments/0`, runs `typer_core`, and
/// `halt(0)`s. typer analyzes `.erl` source (its per-file path is
/// `dialyzer_utils:get_core_from_src/2`), so it pulls the full source-compile
/// surface. The launcher itself is identical in shape to dialyzer's.
fn typer_erl_flags(user_args: Vec<String>) -> Vec<String> {
    tool_run_erl_flags("typer", "start", user_args)
}

/// Shared assembler for the dialyzer and typer launchers. Both C front-ends
/// build the identical argv shape
/// `[-noinput?] -boot no_dot_erlang -run <module> <function> -extra <args>`,
/// where `-noinput` is prepended unless the user passed `--shell` (which is
/// itself dropped from the forwarded args).
fn tool_run_erl_flags(module: &str, function: &str, user_args: Vec<String>) -> Vec<String> {
    // `--shell` opts into an interactive session: it is consumed here (not
    // forwarded to the tool) and suppresses the `-noinput` prepend, matching
    // the `need_shell` branch in both C front-ends.
    let want_shell = user_args.iter().any(|a| a == "--shell");
    let forwarded: Vec<String> = user_args.into_iter().filter(|a| a != "--shell").collect();

    let mut flags = Vec::new();
    if !want_shell {
        flags.push("-noinput".to_string());
    }
    flags.extend([
        "-boot".to_string(),
        "no_dot_erlang".to_string(),
        "-run".to_string(),
        module.to_string(),
        function.to_string(),
        "-extra".to_string(),
    ]);
    flags.extend(forwarded);
    flags
}

/// Extract the basename (no path, no extension) from an argv[0] string.
fn argv0_basename(argv0: &str) -> &str {
    // Strip any directory prefix.
    let name = argv0
        .rsplit_once(['/', '\\'])
        .map(|(_, base)| base)
        .unwrap_or(argv0);
    // Strip any extension (e.g. ".exe" on Windows).
    name.rsplit_once('.').map(|(stem, _)| stem).unwrap_or(name)
}

/// The launcher's own name, as clap sees it: `-`-leading tokens that belong to
/// `dreamvm` itself and must never be read as emulator flags.
///
/// `Cli` declares no other top-level options -- every DREAM subcommand is a
/// bare word -- so this is the complete carve-out from
/// [`is_emulator_self_exec`].
const LAUNCHER_OWN_OPTIONS: &[&str] = &["-h", "--help", "-V", "--version"];

/// Recognise OTP re-executing this launcher AS THE EMULATOR.
///
/// OTP starts a child node by resolving `init:get_argument(progname)` on `PATH`
/// and running it with emulator flags. That contract only holds if the program
/// so named actually boots an emulator when handed them, which is why
/// `expose_self_tool_commands` publishes the launcher's own basename on the VM
/// `PATH` and why this gate exists: the child argv carries NO clap subcommand
/// token, so without routing it falls into clap parsing and dies with a usage
/// error. The child then never reports back and the caller ends in `timeout`.
///
/// Three upstream callers re-exec this way, and they do not agree on a marker
/// flag:
/// - `peer:command_line/2` (`lib/stdlib/src/peer.erl`) appends
///   `["-user", atom_to_list(peer)]` so the child installs peer's stdio control
///   user;
/// - `slave:mk_cmd/5` (`lib/stdlib/src/slave.erl`) builds
///   `<Prog> -detached -noinput -master <Node> -sname <Node> -s slave
///   slave_start ...` from `progname()`, with no `-user` at all;
/// - `ct_slave:get_cmd/2` (`lib/common_test/src/ct_slave.erl`) hardcodes the
///   literal `"erl "` instead of reading `progname`, so it arrives through the
///   `erl` compat basename and never reaches this gate.
///
/// So the gate is the argv's leading character, not a flag whitelist. OTP's own
/// launcher recognises exactly two flag sigils, and `erlexec.c`'s argument loop
/// (`erts/etc/common/erlexec.c`, `switch (argv[i][0])`) spells them out:
/// `case '-'` are the init and user flags, `case '+'` are the emulator flags
/// (rewritten to `-option` and appended to the emulator's own `Eargs`), and the
/// `default:` arm passes anything else through as a plain argument.
///
/// Both sigils must route. `peer:command_line/2` assembles
/// `PreArgs ++ NameArg ++ CmdOpts ++ StartCmd`, and `name_arg(error, error, _)`
/// returns `[]` when the caller named no node, so the caller's own `args` lead
/// the child argv: `peer:start(#{connection => standard_io, args => ["+S1:1"]})`
/// re-execs this launcher as `["+S1:1", "-user", "peer"]`. Keying on `-` alone
/// dropped that into clap and the child died in argument parsing -- the same
/// failure this gate exists to prevent.
///
/// Against DREAM's own CLI both sigils are safe, because every DREAM subcommand
/// is a bare word: `dreamvm daemon ... -name X`, `dreamvm ct_run -sname ct`, and
/// `dreamvm run ...` all lead with the subcommand, and clap generates no
/// `+`-leading options at all. The one class of sigil-leading argv that is
/// genuinely the launcher's own is [`LAUNCHER_OWN_OPTIONS`], which stays with
/// clap.
///
/// The bare word is the one place the two grammars genuinely overlap, and it is
/// not resolvable here: OTP hands a leading bare word to `init` as a plain
/// argument, DREAM reads it as a subcommand, and nothing in the token says
/// which was meant. DREAM keeps reading it as a subcommand. No upstream
/// re-exec builds such an argv -- all three callers below lead with a flag --
/// so the ambiguity has no live caller.
///
/// A whitelist of marker flags was the previous shape (`-user peer`) and it is
/// what left `slave:start/1,2,3` broken while `peer:start/1` worked: any
/// whitelist has to be extended for each new upstream caller, and the failure
/// mode when it is not is a silent child-boot timeout.
fn is_emulator_self_exec(args: &[String]) -> bool {
    args.first().is_some_and(|first| {
        first.starts_with(['-', '+']) && !LAUNCHER_OWN_OPTIONS.contains(&first.as_str())
    })
}

// The `crashdump` subcommand (v0.5 Z2). Self-contained so the Z1 CLI-growth
// chunk can absorb it; see `crashdump_cmd` for the one-line wiring seam.
mod crashdump_cmd;
// The `link` subcommand creates compatibility command entries for each
// argv[0] basename the dispatcher handles. See `link_cmd.rs`.
pub(crate) mod link_cmd;
// OTP release-directory auto-discovery (discovers sys.config + vm.args from a
// standard `mix release` / `rebar3 release` tree via `releases/start_erl.data`).
pub(crate) mod release_layout;

// The `build` native-assembly generator (E1): parses dream.build.toml and
// emits + compiles a thin bin crate linking the declared native crates.
mod build_cmd;
// Native Rust project starter. It reuses the source bundle carried for
// assembly so generated projects do not retain paths into this checkout.
mod new_cmd;
// The `lint` Tier-A footgun scanner (E6, docs/reference/native-lints.md): the
// syn-based DVM-L0xx catalog scanner behind `dreamvm lint` and the `dreamvm
// build` warn hook. `pub(crate)` so `build_cmd` can call the warn hook.
pub(crate) mod lint_cmd;
// The `cluster` operator-probe subcommand (v0.5 Z1).
mod cluster_cmd;
mod compat_help;
// The `heart` watchdog OTP's `heart.erl` starts as a port program.
mod heart_cmd;
// `erl_call`: run code on a running node over distribution and print the reply.
mod erl_call_cmd;
#[cfg(unix)]
mod pipe_to;
#[cfg(feature = "test-observability")]
mod runtime_observation;
// The `daemon` node-runner subcommand (v0.5 Z1): the long-lived process G1
// spawns x3 to form a cluster.
mod daemon_cmd;
// The `doctor` health-check subcommand (v0.6).
mod doctor_cmd;
// `dreamvm run` result pretty-printing: format the returned term through the VM's
// real `io_lib:format` so wide results line-wrap byte-identically to `erl`.
mod result_format;
// HTTP health probe server for k8s deployments (#77).
// Shared with `daemon_cmd` via the module path `crate::health_probe`.
pub(crate) mod health_probe;
// Build-time-embedded OTP set (the `embedded-otp` feature): lets the binary
// boot with no OTP install on disk. Shared with `daemon_cmd`.
pub(crate) mod embedded_otp;
// Build-time-embedded Elixir stdlib (the `embedded-elixir` feature): lets the
// binary run elixir/iex/mix with no Elixir install on disk. Shared with
// `daemon_cmd`.
pub(crate) mod embedded_elixir;

// ---------------------------------------------------------------------------
// Exit codes
// ---------------------------------------------------------------------------

/// Exit 0: success; result printed.
pub(crate) const EXIT_SUCCESS: u8 = 0;
/// Exit 1: runtime exception in the called function.
pub(crate) const EXIT_EXCEPTION: u8 = 1;
/// Exit 2: usage error (bad args, bad MFA syntax, missing file).
pub(crate) const EXIT_USAGE: u8 = 2;
/// Exit 3: load error (malformed .beam, missing module or export).
pub(crate) const EXIT_LOAD_ERROR: u8 = 3;
/// Exit 4: internal DREAM bug; structured diagnostic on stderr.
const EXIT_INTERNAL: u8 = 4;

// ---------------------------------------------------------------------------
// CLI structure
// ---------------------------------------------------------------------------

#[derive(Parser)]
#[command(
    name = "dreamvm",
    version,
    about = "Run BEAM code and native Rust services with DREAM"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Internal executable-specific native-cost measurement subject.
    #[command(name = "__native-cost-subject", hide = true)]
    NativeCostSubject {
        /// Exact JSON identity emitted by `inspect native-costs --json`.
        #[arg(long)]
        identity: String,
        /// Exact semantic entry fingerprint emitted by the census.
        #[arg(long)]
        fingerprint: String,
        /// Canonical ETF encoding of the complete BEAM argument list, as hex.
        #[arg(long = "args-etf-hex")]
        args_etf_hex: String,
        /// Number of measured invocations after the fixed warmup.
        #[arg(long)]
        iterations: u64,
        /// Run the target shim or the equal-arity raw-Term control.
        #[arg(long, value_parser = ["target", "control"])]
        mode: String,
    },
    /// Load a .beam file (or resolve a module on the code path) and call an
    /// exported function.
    Run {
        /// A `.beam` file path, OR a bare module name to resolve on the code
        /// search path (`-pa` / `-pz` / `ERL_LIBS`). If the argument names an
        /// existing file it is loaded directly; otherwise it is treated as a
        /// module name and resolved against the code path the way `erl` does.
        beam_file: PathBuf,
        /// MFA in `module:function/arity` form (e.g. `factorial:fact/1`).
        mfa: String,
        /// Erlang terms to pass to the function, such as `42`, `ok`,
        /// `[1,2,3]`, or `{ok,42}`.
        #[arg(num_args = 0..)]
        args: Vec<String>,
        /// Prepend a directory to the code search path (highest precedence).
        ///
        /// This is the `-pa` / `code:add_patha/1` behavior. Repeat to add more
        /// directories; their order is preserved.
        #[arg(long = "pa", value_name = "DIR")]
        pa: Vec<PathBuf>,
        /// Append a directory to the code search path (lowest precedence).
        ///
        /// This is the `-pz` / `code:add_pathz/1` behavior. Repeat to add more
        /// directories; their order is preserved.
        #[arg(long = "pz", value_name = "DIR")]
        pz: Vec<PathBuf>,
        /// Path to a `dream.toml` VM-config file. Its `[code] paths` join the
        /// code search path below `--pa` and `ERL_LIBS`; its `[logging]`
        /// settings configure logging. If omitted, `dream.toml` in the current
        /// directory is used when present, and built-in defaults apply
        /// otherwise, beneath environment variables and command-line options.
        #[arg(long = "config", value_name = "FILE")]
        config: Option<PathBuf>,
        /// Override the primary log level (`emergency`..`debug`, or
        /// `none`/`all`). Highest precedence: beats `DREAM_LOG_LEVEL` and the
        /// `dream.toml [logging] level`.
        #[arg(long = "log-level", value_name = "LEVEL")]
        log_level: Option<String>,
    },
    /// Inspect BEAM structure or metadata linked into this executable.
    Inspect {
        #[command(subcommand)]
        what: InspectWhat,
    },
    /// Read a DREAM CBOR crashdump and print it as JSON.
    Crashdump(crashdump_cmd::CrashdumpArgs),
    /// Run DREAM as a long-lived node.
    Daemon(daemon_cmd::DaemonArgs),
    /// Inspect or probe a DREAM cluster.
    Cluster(cluster_cmd::ClusterArgs),
    /// Check the local configuration and runtime prerequisites.
    Doctor(doctor_cmd::DoctorArgs),
    /// Start DREAM with an interactive Erlang shell.
    Erl(daemon_cmd::DaemonArgs),
    /// Compile Erlang source files.
    Erlc {
        /// Erlang compiler options and source files.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        args: Vec<String>,
    },
    /// Run an escript.
    Escript {
        /// The escript path followed by its arguments.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        args: Vec<String>,
    },
    /// Run Common Test suites.
    #[command(name = "ct_run")]
    CtRun {
        /// Common Test options, suite paths, groups, and cases.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        args: Vec<String>,
    },
    /// Find discrepancies in Erlang code with Dialyzer.
    Dialyzer {
        /// Dialyzer options, applications, source files, and BEAM files.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        args: Vec<String>,
    },
    /// Show or write inferred type specifications with TypEr.
    Typer {
        /// TypEr options and Erlang source files.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        args: Vec<String>,
    },
    /// Run Elixir code.
    Elixir {
        /// Elixir options, a script path, and script arguments.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        args: Vec<String>,
    },
    /// Compile Elixir source files.
    Elixirc {
        /// Elixir compiler options and source files.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        args: Vec<String>,
    },
    /// Start the interactive Elixir shell.
    Iex {
        /// IEx and Elixir options, such as `-S mix` or `--remsh NAME`.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        args: Vec<String>,
    },
    /// Run a Mix task.
    Mix {
        /// A Mix task followed by its options and arguments.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        args: Vec<String>,
    },
    /// Create Erlang and Elixir command entries for this executable.
    ///
    /// Creates entries for erl, erlc, escript, ct_run, dialyzer, typer,
    /// elixir, elixirc, iex, and mix in DIR. DIR defaults to the directory of
    /// the running binary.
    ///
    /// Unix uses relative symbolic links. Other platforms use suffixed
    /// executable entries, preferring hard links and falling back to copies.
    ///
    /// Existing correct entries are left untouched. `--force` replaces only
    /// stale entries whose DREAM ownership can be verified. Unowned files are
    /// never replaced.
    Link(link_cmd::LinkArgs),
    /// Build a self-contained DREAM executable from `dream.build.toml`.
    Build(build_cmd::BuildArgs),
    /// Create a native, Erlang, Elixir, or Gleam DREAM project.
    New(new_cmd::NewArgs),
    /// Check native Rust code for DREAM-specific mistakes.
    Lint(lint_cmd::LintArgs),
}

#[derive(Subcommand)]
enum InspectWhat {
    /// Report the native cost declarations linked into this executable.
    NativeCosts {
        /// Emit the versioned JSON document.
        #[arg(long)]
        json: bool,
    },
    /// Report the Rustler source-shim surface linked into this executable.
    RustlerCompatibility {
        /// Emit the versioned JSON document.
        #[arg(long)]
        json: bool,
    },
    /// List the IFF chunks in a .beam file.
    Chunks {
        /// Path to the .beam file.
        beam_file: PathBuf,
    },
    /// Dump the atom table for a .beam file.
    Atoms {
        /// Path to the .beam file.
        beam_file: PathBuf,
    },
    /// Dump the lowered DREAM IR for a function.
    Ir {
        /// Path to the .beam file.
        beam_file: PathBuf,
        /// MFA in `module:function/arity` form (e.g. `factorial:fact/1`).
        mfa: String,
    },
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

/// The `dreamvm` entry point: composition-root wiring, `argv[0]`-aware
/// OTP-compat dispatch, and clap subcommand routing.
///
/// The `dreamvm` binary is a three-line shim over this function; a `dreamvm
/// build` output is the same shim plus `use <native_crate> as _;` link lines
/// and a [`register_build_info`] stamp.
///
/// # Panics
///
/// Panics if [`compiled_runtime_bundle`] returns `Err`, which would mean the
/// `profile` selected from this build's `embedded-otp` / `embedded-elixir`
/// cargo features does not match the archives actually embedded in this
/// executable. The same feature flags gate both, so the two stay in sync by
/// construction; this only fires on a broken build configuration. Also
/// panics (with a distinct message) if `DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE`
/// is set, an embedded OTP boot image is found, but `bundle` was not built
/// with an OTP runtime profile (`with_otp_boot_image` requires one); this
/// path only runs under the internal boot-image comparison tooling.
pub fn run() -> ExitCode {
    if let Some(exit) = build_cmd::maybe_run_internal_producer_supervisor() {
        return exit;
    }

    let profile = if cfg!(feature = "embedded-elixir") {
        RuntimeProfile::Elixir
    } else if cfg!(feature = "embedded-otp") {
        RuntimeProfile::Otp
    } else {
        RuntimeProfile::Minimal
    };
    let mut bundle = compiled_runtime_bundle(profile, ApplicationBundle::empty())
        .expect("compiled runtime features must match their selected profile");
    if std::env::var_os("DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE").is_some()
        && let Some(image) = crate::embedded_otp::embedded_otp_boot_image()
    {
        bundle = bundle
            .with_otp_boot_image(image, dreamvm_interp::pinned_otp_version())
            .expect("the internal boot-image comparison requires an OTP runtime profile");
    }
    run_with_bundle(bundle)
}

/// Bind a profile to the runtime archives compiled into this executable.
///
/// The deterministic sibling BootImage is carried for maintainer comparison,
/// but production bundles use the raw-archive path and do not attach it
/// automatically.
///
/// # Errors
///
/// Returns a [`RuntimeBundleError`] when the selected profile, archive layout,
/// paths, or size bounds are rejected during bundle construction.
pub fn compiled_runtime_bundle(
    profile: RuntimeProfile,
    applications: ApplicationBundle,
) -> Result<RuntimeBundle, RuntimeBundleError> {
    let otp = match profile {
        RuntimeProfile::Minimal => None,
        RuntimeProfile::Otp | RuntimeProfile::Elixir => crate::embedded_otp::embedded_otp(),
    };
    let elixir = (profile == RuntimeProfile::Elixir)
        .then(crate::embedded_elixir::embedded_elixir)
        .flatten();
    RuntimeBundle::from_archives(profile, otp, elixir, applications)
}

/// Dispatch an Erlang or Elixir compatibility command selected by `argv[0]`.
///
/// Rust applications which expose `dreamvm_native::embed::ChildCommandPolicy`
/// call this before parsing their ordinary command line. When the executable
/// was started through a standard DREAM child-command entry point such as
/// `mix`, `elixir`, or `erl`, this runs that tool with `bundle` and returns its
/// exit status. Otherwise it returns `None` without consuming application
/// arguments.
///
/// Application-defined entries added with
/// `ChildCommandPolicy::with_current_executable` remain the application's
/// responsibility.
pub fn dispatch_compat_tool_with_bundle(bundle: &RuntimeBundle) -> Option<ExitCode> {
    dispatch_compat_tool_with_bundle_and_native_text_plan(bundle, None)
}

fn dispatch_compat_tool_with_bundle_and_native_text_plan(
    bundle: &RuntimeBundle,
    native_text_plan_input: Option<dreamvm_native_code::VmNativeTextPlanInput>,
) -> Option<ExitCode> {
    // A custom Rust application may expose compatibility entries by calling
    // this helper without using `run_with_bundle`. Its re-executed pipe
    // supervisor must therefore be recognized here, before argv[0] dispatch.
    #[cfg(unix)]
    if let Some(exit) = pipe_to::maybe_run_internal_supervisor() {
        return Some(exit);
    }

    let argv0 = std::env::args().next()?;
    let tool = argv0_basename(&argv0);
    if !link_cmd::COMPAT_BASENAMES.contains(&tool) {
        return None;
    }

    if let Some(exit) = compat_help::dispatch() {
        return Some(exit);
    }

    initialize_runtime_support();
    let user_args: Vec<String> = std::env::args().skip(1).collect();
    if matches!(tool, "elixir" | "elixirc" | "iex")
        && let Some(exit) = maybe_launch_pipe_to(tool, &user_args)
    {
        return Some(exit);
    }
    let exit = match tool {
        tool if OTP_SHIM_NAMES.contains(&tool) => {
            // Discovery uses the public `erl` name. Refuse to recurse if the
            // lookup resolved back to this multi-call executable.
            if std::env::var_os("DREAMVM_OTP_DISCOVERY").is_some() {
                eprintln!(
                    "dreamvm: erl on PATH resolves to dreamvm itself; cannot use it for OTP discovery"
                );
                ExitCode::FAILURE
            } else {
                daemon_cmd::run_as_erl_tool_with_bundle_and_native_text_plan(
                    "erl",
                    user_args,
                    bundle.clone(),
                    native_text_plan_input.clone(),
                )
            }
        }
        "erlc" => daemon_cmd::run_as_erl_tool_with_bundle_and_native_text_plan(
            "erlc",
            erlc_erl_flags(user_args),
            bundle.clone(),
            native_text_plan_input.clone(),
        ),
        "escript" => run_as_escript_with_native_text_plan(
            user_args,
            bundle.clone(),
            native_text_plan_input.clone(),
        ),
        "ct_run" => daemon_cmd::run_as_erl_tool_with_bundle_and_native_text_plan(
            "ct_run",
            ct_run_erl_flags(user_args),
            bundle.clone(),
            native_text_plan_input.clone(),
        ),
        "dialyzer" => daemon_cmd::run_as_erl_tool_with_bundle_and_native_text_plan(
            "dialyzer",
            dialyzer_erl_flags(user_args),
            bundle.clone(),
            native_text_plan_input.clone(),
        ),
        "typer" => daemon_cmd::run_as_erl_tool_with_bundle_and_native_text_plan(
            "typer",
            typer_erl_flags(user_args),
            bundle.clone(),
            native_text_plan_input.clone(),
        ),
        #[cfg(unix)]
        "run_erl" => pipe_to::run_run_erl(&user_args),
        #[cfg(unix)]
        "to_erl" => pipe_to::run_to_erl(&user_args),
        #[cfg(not(unix))]
        "run_erl" | "to_erl" => {
            eprintln!("dream: {tool}: this compatibility command is only supported on Unix");
            ExitCode::FAILURE
        }
        "heart" => heart_cmd::run(&user_args),
        // `erl_call` interpolates argv[0] into every usage line, so the entry
        // needs the name it was invoked by, not just its arguments.
        "erl_call" => erl_call_cmd::run(&argv0, &user_args),
        "elixir" => {
            let flags = elixir_erl_flags_for_bundle(user_args, bundle);
            daemon_cmd::run_as_erl_tool_with_bundle_and_native_text_plan(
                "elixir",
                flags,
                bundle.clone(),
                native_text_plan_input.clone(),
            )
        }
        "elixirc" => {
            let flags = elixirc_erl_flags_for_bundle(user_args, bundle);
            daemon_cmd::run_as_erl_tool_with_bundle_and_native_text_plan(
                "elixirc",
                flags,
                bundle.clone(),
                native_text_plan_input.clone(),
            )
        }
        "iex" => {
            let flags = iex_erl_flags_for_bundle(user_args, bundle);
            daemon_cmd::run_as_erl_tool_with_bundle_and_native_text_plan(
                "iex",
                flags,
                bundle.clone(),
                native_text_plan_input.clone(),
            )
        }
        "mix" => {
            let flags = mix_erl_flags_for_bundle(user_args, bundle);
            daemon_cmd::run_as_erl_tool_with_bundle_and_native_text_plan(
                "mix",
                flags,
                bundle.clone(),
                native_text_plan_input.clone(),
            )
        }
        _ => unreachable!("compatibility command set and dispatcher must agree"),
    };
    Some(exit)
}

fn initialize_runtime_support() {
    // The stock CLI and `dreamvm build` outputs own their process composition,
    // so Rust crates using the `log` facade should participate in the same
    // per-VM logging pipeline as BEAM code. Respect an embedding application
    // that installed a global logger before entering the CLI helpers: Rust's
    // `log` facade permits exactly one process-wide logger.
    static LOG_BRIDGE: std::sync::Once = std::sync::Once::new();
    LOG_BRIDGE.call_once(|| {
        if dreamvm_logging::install_log_bridge(dreamvm_logging::DreamLogBridge::for_current_vm())
            .is_err()
        {
            tracing::debug!("leaving the existing process-global Rust logger installed");
        }
    });

    // Arm the optional per-ref alias-reply timeline capture.
    dreamvm_resources::alias_trace::init_from_env();

    // Composition root for the optional S7 Cranelift leaf JIT (ADR 0009).
    #[cfg(feature = "unsafe-jit")]
    dreamvm_interp::register_leaf_jit_factory(dreamvm_jit_cranelift::leaf_jit_factory);
}

/// Install the retained AOT descriptors linked by a generated executable.
///
/// Structural validation runs before the immutable inventory becomes visible
/// to scheduler-local native hooks. This composition root fingerprints the
/// exact merged table returned by [`build_bif_table`]. Runtime admission still
/// reconciles the provider tuple, each hook's BIF inventory, and the committed
/// module generation before publication.
///
/// # Errors
///
/// Returns `BifInventory` when the executable's callable BIF table is not
/// dense; [`dreamvm_jit_cranelift::StaticCatalogInstallError::Validation`]
/// when a descriptor's embedded manifest, entries, or materials fail to
/// validate; `DuplicateArtifact` when exact-current artifact identity is
/// repeated; `DuplicateBeam` when two descriptors name the same raw BEAM
/// generation; or `AlreadyInstalled` when a different linked inventory or
/// provider tuple has already been installed in this process.
pub fn register_static_artifacts(
    registrations: &'static [&'static dreamvm_native_code::StaticArtifactRegistration],
    runtime: dreamvm_native_code::RuntimeIdentity,
) -> Result<(), dreamvm_jit_cranelift::StaticCatalogInstallError> {
    let bif_table = build_bif_table();
    dreamvm_jit_cranelift::install_linked_static_artifacts(registrations, runtime, &bif_table)
}

/// Run the command-line application with an immutable runtime payload.
///
/// Generated `dreamvm build` executables pass their bundle here by value. The
/// bundle is installed only into VMs created by this invocation; no
/// process-global bundle registry is used.
pub fn run_with_bundle(bundle: RuntimeBundle) -> ExitCode {
    run_with_bundle_inner(bundle, None)
}

/// Run a generated executable with its exact retained runtime expectation.
///
/// The live bundle supplies profile and archive provenance. Actual
/// capabilities, helpers, and the final BIF table are joined only when each VM
/// is assembled. An inexact join leaves that VM without a native-text plan.
#[doc(hidden)]
pub fn run_with_bundle_and_runtime_identity(
    bundle: RuntimeBundle,
    expected: dreamvm_native_code::RuntimeIdentity,
) -> ExitCode {
    let input = native_text_plan_input_for_bundle(&bundle, expected);
    run_with_bundle_inner(bundle, Some(input))
}

fn native_text_plan_input_for_bundle(
    bundle: &RuntimeBundle,
    expected: dreamvm_native_code::RuntimeIdentity,
) -> dreamvm_native_code::VmNativeTextPlanInput {
    let provenance = bundle.provenance();
    let runtime_archives = provenance
        .runtime_archives()
        .iter()
        .map(|(name, digest)| (name.clone(), dreamvm_native_code::Fingerprint::new(*digest)))
        .collect();
    dreamvm_native_code::VmNativeTextPlanExpectation::new(expected, native_text_runtime_features())
        .bind_runtime(
            dreamvm_interp::pinned_otp_version(),
            provenance.profile().as_str(),
            runtime_archives,
        )
}

fn native_text_runtime_features() -> std::collections::BTreeSet<String> {
    [
        ("alloc-jemalloc", cfg!(feature = "alloc-jemalloc")),
        ("alloc-mimalloc", cfg!(feature = "alloc-mimalloc")),
        ("embedded-elixir", cfg!(feature = "embedded-elixir")),
        ("embedded-otp", cfg!(feature = "embedded-otp")),
        (
            "term-heap-kernel-migration",
            cfg!(feature = "term-heap-kernel-migration"),
        ),
        ("test-observability", cfg!(feature = "test-observability")),
        ("unsafe-arena", cfg!(feature = "unsafe-arena")),
        ("unsafe-jit", cfg!(feature = "unsafe-jit")),
    ]
    .into_iter()
    .filter(|(_, enabled)| *enabled)
    .map(|(feature, _)| feature.to_owned())
    .collect()
}

fn run_with_bundle_inner(
    bundle: RuntimeBundle,
    native_text_plan_input: Option<dreamvm_native_code::VmNativeTextPlanInput>,
) -> ExitCode {
    // Generated applications enter this shared body with an exact runtime
    // expectation, so they need to recognize the same private
    // producer-supervisor mode as the stock binary.
    if let Some(exit) = build_cmd::maybe_run_internal_producer_supervisor() {
        return exit;
    }

    if let Some(exit) = dispatch_compat_tool_with_bundle_and_native_text_plan(
        &bundle,
        native_text_plan_input.clone(),
    ) {
        return exit;
    }

    if let Some(exit) = compat_help::dispatch() {
        return exit;
    }

    // Initialize the process-wide tracing and optional JIT hooks before a
    // normal CLI command can start BEAM work.
    initialize_runtime_support();

    // OTP re-executing this binary AS THE EMULATOR (argv[0] is `dreamvm`, not a
    // shim basename): `peer:exec/1` and `slave:mk_cmd/5` both resolve
    // `progname` on PATH and hand the result emulator flags. That argv has no
    // clap subcommand token, so without this it falls into clap parsing and
    // exits with a usage error -- the child never reports back and the caller
    // times out. Route it through the same bundle-aware OTP-flag parser the
    // `erl` shim uses, so the child sees the composed executable's application.
    // See `is_emulator_self_exec` for why the gate is inert for DREAM's own
    // subcommands and for `--help`/`--version`.
    {
        let args: Vec<String> = std::env::args().skip(1).collect();
        if is_emulator_self_exec(&args) {
            return daemon_cmd::run_as_erl_tool_with_bundle_and_native_text_plan(
                "erl",
                args,
                bundle.clone(),
                native_text_plan_input.clone(),
            );
        }
    }

    let cli = Cli::parse();
    match cli.command {
        Command::NativeCostSubject {
            identity,
            fingerprint,
            args_etf_hex,
            iterations,
            mode,
        } => match native_costs::run_subject(
            &identity,
            &fingerprint,
            &args_etf_hex,
            iterations,
            &mode,
        ) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("error: {error}");
                ExitCode::from(EXIT_INTERNAL)
            }
        },
        Command::Run {
            beam_file,
            mfa,
            args,
            pa,
            pz,
            config,
            log_level,
        } => cmd_run(
            beam_file,
            &mfa,
            &args,
            RunCodeSources {
                pa,
                pz,
                bundle: bundle.clone(),
            },
            config,
            log_level,
            native_text_plan_input.clone(),
        ),
        Command::Inspect { what } => cmd_inspect(what),
        Command::Crashdump(args) => crashdump_cmd::run(&args.file),
        Command::Daemon(args) => daemon_cmd::run_with_bundle_and_native_text_plan(
            args,
            bundle.clone(),
            native_text_plan_input.clone(),
        ),
        Command::Cluster(args) => cluster_cmd::run(args),
        Command::Doctor(args) => doctor_cmd::run(args, &bundle),
        Command::Erl(mut args) => {
            args.erl_flags = match daemon_cmd::prepare_erlexec_args("erl", args.erl_flags) {
                Ok(prepared) => prepared,
                Err(exit) => return exit,
            };
            args.erlexec_prepared = true;
            // Apply erlexec modes before deriving shell and boot behavior. The
            // basename launcher performs the same normalization in
            // `run_as_erl_tool_with_bundle`; the namespaced command reaches the
            // daemon composition directly.
            // `dreamvm erl` is a discoverable alias for `dreamvm daemon --shell`,
            // but the shell decision must respect OTP's shell-suppressor flags.
            // Bare `dreamvm erl` opens the REPL (`erl_shim_wants_shell([]) == true`);
            // `-noshell`/`-noinput`/`-nouser`/`-user` defer to the flag-derived
            // decision so the no-TTY `dreamvm_user_io` server (latin1 std_io)
            // is installed instead of the interactive UTF-8 `user_drv`. Without
            // this, `-noshell` printed UTF-8 where C BEAM down-codes to latin1.
            // See `docs/design/observability/interactive-erl-shell.md`.
            args.shell = args.shell || daemon_cmd::erl_shim_wants_shell(&args.erl_flags);
            // KA-5: a scripted `dreamvm erl -noshell -eval Expr` (or `-run`/`-s`)
            // must boot the real `application_controller`, exactly as OTP's
            // `erl` does via its default `.boot` script. The basename-`erl`
            // bundle-aware OTP-tool launcher already injects
            // `-boot no_dot_erlang`
            // for these; the `dreamvm erl` subcommand bypassed that path and ran
            // with no boot, so the AC never started and the script wedged on
            // `gen_server:call(application_controller, ...)` -> `{noproc, ...}`.
            // Mirror the launcher here. The injection is suppressed when a boot
            // is already in play via `--boot FILE` (clap) or a `-boot` token in
            // the trailing flags. After injecting, surface the boot value into
            // `args.boot` so `run_boot_script` drives it (clap `--boot` wins).
            //
            // .erlang: OTP's default `erl` boots `start.boot`, which runs
            // `c:erlangrc/0` (`$HOME/.erlang`). The auto-injected `no_dot_erlang`
            // omits that apply, so when we inject it (i.e. the user gave no
            // explicit boot) `dreamvm erl` stands in for `start.boot` and must
            // evaluate `.erlang` itself. An explicit user `-boot`/`--boot` owns
            // its own erlangrc decision, so leave the flag off there.
            //
            // Applies to BOTH the scripted (`-noshell`) and interactive REPL
            // paths, matching OTP -- whose `start.boot` runs `{apply,{c,erlangrc,
            // []}}` before the shell serves its first prompt, so an interactive
            // `erl` sees `.erlang`'s effects on the very first evaluated line.
            //
            // `read_erlang_startup_file` (in `run_inner`) dispatches `c:erlangrc/0`
            // synchronously via `BootExecutor::run` -- a `drive_until_exit`
            // `run_one` loop that runs the erlangrc apply to completion but never
            // polls the tokio reactor. The interactive `user_drv` reads stdin only
            // through that reactor's stdin-select subscription, which is driven
            // exclusively by the later `drive_scheduler_until_signal` serve loop.
            // So across the whole erlangrc window `user_drv` is spawned-but-parked
            // and cannot consume input: erlangrc's in-VM effects (code path,
            // persistent_term) are in place before the first line is evaluated,
            // exactly mirroring OTP's ordering. Pinned for both paths by
            // `dream_dot_erlang_startup_diff`.
            //
            // An explicit user `-boot`/`--boot` owns its own erlangrc decision, so
            // the flag stays off there (`user_supplied_boot`).
            let user_supplied_boot =
                args.boot.is_some() || daemon_cmd::extract_boot_flag(&args.erl_flags).is_some();
            args.eval_erlangrc = !user_supplied_boot;
            args.erl_flags = daemon_cmd::inject_scripted_boot(args.erl_flags, args.boot.is_some());
            if args.boot.is_none() {
                args.boot = daemon_cmd::extract_boot_flag(&args.erl_flags).map(PathBuf::from);
            }
            // `dreamvm erl` is a user-facing `erl`: stdout belongs to the program
            // (the REPL, or an `-eval` result), never the `dreamvm daemon: ...`
            // boot notes. Shell mode already demotes them via SHELL_MODE, but a
            // `-noshell` run (shell=false) must too -- otherwise the banner +
            // boot notes leak onto the `-eval` stdout contract. The OTP-tool
            // launcher sets this for the other launchers; the `erl` arm
            // bypasses it.
            daemon_cmd::mark_quiet_launcher();
            daemon_cmd::run_with_bundle_and_native_text_plan(
                args,
                bundle,
                native_text_plan_input.clone(),
            )
        }
        Command::Erlc { args } => daemon_cmd::run_as_erl_tool_with_bundle_and_native_text_plan(
            "erlc",
            erlc_erl_flags(args),
            bundle.clone(),
            native_text_plan_input.clone(),
        ),
        Command::Escript { args } => run_as_escript_with_native_text_plan(
            args,
            bundle.clone(),
            native_text_plan_input.clone(),
        ),
        Command::CtRun { args } => daemon_cmd::run_as_erl_tool_with_bundle_and_native_text_plan(
            "ct_run",
            ct_run_erl_flags(args),
            bundle.clone(),
            native_text_plan_input.clone(),
        ),
        Command::Dialyzer { args } => daemon_cmd::run_as_erl_tool_with_bundle_and_native_text_plan(
            "dialyzer",
            dialyzer_erl_flags(args),
            bundle.clone(),
            native_text_plan_input.clone(),
        ),
        Command::Typer { args } => daemon_cmd::run_as_erl_tool_with_bundle_and_native_text_plan(
            "typer",
            typer_erl_flags(args),
            bundle.clone(),
            native_text_plan_input.clone(),
        ),
        Command::Elixir { args } => {
            if let Some(exit) = maybe_launch_pipe_to("elixir", &args) {
                return exit;
            }
            daemon_cmd::run_as_erl_tool_with_bundle_and_native_text_plan(
                "elixir",
                elixir_erl_flags_for_bundle(args, &bundle),
                bundle.clone(),
                native_text_plan_input.clone(),
            )
        }
        Command::Elixirc { args } => {
            if let Some(exit) = maybe_launch_pipe_to("elixirc", &args) {
                return exit;
            }
            daemon_cmd::run_as_erl_tool_with_bundle_and_native_text_plan(
                "elixirc",
                elixirc_erl_flags_for_bundle(args, &bundle),
                bundle.clone(),
                native_text_plan_input.clone(),
            )
        }
        Command::Iex { args } => {
            if let Some(exit) = maybe_launch_pipe_to("iex", &args) {
                return exit;
            }
            daemon_cmd::run_as_erl_tool_with_bundle_and_native_text_plan(
                "iex",
                iex_erl_flags_for_bundle(args, &bundle),
                bundle.clone(),
                native_text_plan_input.clone(),
            )
        }
        Command::Mix { args } => daemon_cmd::run_as_erl_tool_with_bundle_and_native_text_plan(
            "mix",
            mix_erl_flags_for_bundle(args, &bundle),
            bundle.clone(),
            native_text_plan_input.clone(),
        ),
        Command::Link(args) => link_cmd::run(&args),
        Command::Build(args) => build_cmd::run(args),
        Command::New(args) => new_cmd::run(args),
        Command::Lint(args) => lint_cmd::run(args),
    }
}

// ---------------------------------------------------------------------------
// MFA parser
// ---------------------------------------------------------------------------

/// Parse a `module:function/arity` string.
///
/// Returns `(module, function, arity)` on success, or an error string
/// suitable for printing on stderr.
fn parse_mfa(mfa: &str) -> Result<(String, String, u32), String> {
    // Split on ':' to separate module from the rest.
    let colon_pos = mfa.find(':').ok_or_else(|| {
        format!("MFA {mfa:?}: missing ':' separator (expected module:function/arity)")
    })?;
    let module = &mfa[..colon_pos];
    let rest = &mfa[colon_pos + 1..];

    // Split the rest on '/' to separate function from arity.
    let slash_pos = rest
        .rfind('/')
        .ok_or_else(|| format!("MFA {mfa:?}: missing '/' separator (expected function/arity)"))?;
    let function = &rest[..slash_pos];
    let arity_str = &rest[slash_pos + 1..];

    if module.is_empty() {
        return Err(format!("MFA {mfa:?}: module name must not be empty"));
    }
    if function.is_empty() {
        return Err(format!("MFA {mfa:?}: function name must not be empty"));
    }

    let arity = arity_str.parse::<u32>().map_err(|_| {
        format!("MFA {mfa:?}: arity {arity_str:?} is not a valid non-negative integer")
    })?;

    Ok((module.to_string(), function.to_string(), arity))
}

// ---------------------------------------------------------------------------
// Term argument parser
// ---------------------------------------------------------------------------

/// Parse a CLI string argument as a `dreamvm::Term`.
///
/// Supported forms:
/// - Integers: `20`, `-1`, `0`
/// - Atoms: `ok`, `error`, `'My Atom'`
/// - Lists: `[1,2,3]`, `[]`
/// - Tuples: `{ok,42}`
///
/// `atom_table` is the shared table for this parse session; atoms minted
/// across multiple calls are interned into the same table so they share
/// identity. Callers create one `AtomTable` per command invocation and pass
/// it through the entire argument-parse loop.
///
/// Returns an error string on parse failure.
fn parse_term_arg(
    s: &str,
    atom_table: &dreamvm_atom_table::AtomTable,
) -> Result<dreamvm::Term, String> {
    let s = s.trim();
    // Try integer first.
    if let Ok(n) = s.parse::<i64>() {
        return Ok(dreamvm::Term::from(n));
    }
    // Nil / empty list.
    if s == "[]" {
        return Ok(dreamvm::Term::nil());
    }
    // List: `[elem, ...]`
    if s.starts_with('[') && s.ends_with(']') {
        let inner = &s[1..s.len() - 1];
        return parse_list(inner, atom_table);
    }
    // Tuple: `{elem, ...}`
    if s.starts_with('{') && s.ends_with('}') {
        let inner = &s[1..s.len() - 1];
        return parse_tuple(inner, atom_table);
    }
    // Quoted atom: `'...'`
    if s.starts_with('\'') && s.ends_with('\'') && s.len() >= 2 {
        let name = &s[1..s.len() - 1];
        return make_atom_term(name, atom_table);
    }
    // Unquoted atom: starts with lowercase letter or underscore.
    if s.chars()
        .next()
        .map(|c| c.is_lowercase() || c == '_')
        .unwrap_or(false)
        && s.chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '@')
    {
        return make_atom_term(s, atom_table);
    }
    Err(format!(
        "cannot parse {s:?} as a Term; supported: integers, atoms, lists, tuples"
    ))
}

/// Build an atom `Term` from a name string, interning into the shared table.
///
/// Callers pass the same `AtomTable` across the entire parse session so that
/// atoms minted in separate `parse_term_arg` calls share a common index
/// space. The atoms are re-interned by the `Vm` into its own canonical table
/// on invocation; the CLI-side table just needs to be consistent within one
/// command run.
fn make_atom_term(
    name: &str,
    atom_table: &dreamvm_atom_table::AtomTable,
) -> Result<dreamvm::Term, String> {
    let idx = atom_table
        .intern(name)
        .map_err(|e| format!("atom table cap exceeded for atom {name:?}: {e}"))?;
    Ok(dreamvm::Term::atom_indexed(idx))
}

/// Split a comma-separated element string respecting brackets/braces and
/// quoted atoms.
///
/// Commas inside `'quoted atoms'` are literal atom-name characters, not
/// element separators, so the splitter must skip them. OTP's term reader
/// treats a single-quoted region as opaque until the closing quote (with `\'`
/// as an escaped quote inside the atom). Tracking only bracket depth would
/// split `{'a,b'}` into `'a` and `b'`, rejecting a valid two-character atom
/// literal.
fn split_elements(s: &str) -> Vec<String> {
    let mut elems = Vec::new();
    let mut depth = 0i32;
    let mut start = 0;
    let mut in_quote = false;
    let mut prev_backslash = false;
    for (i, c) in s.char_indices() {
        if in_quote {
            // Inside a quoted atom: only an unescaped `'` closes it; brackets
            // and commas are literal atom-name characters.
            if c == '\'' && !prev_backslash {
                in_quote = false;
            }
            prev_backslash = c == '\\' && !prev_backslash;
            continue;
        }
        match c {
            '\'' => in_quote = true,
            '[' | '{' | '(' => depth += 1,
            ']' | '}' | ')' => depth -= 1,
            ',' if depth == 0 => {
                elems.push(s[start..i].to_string());
                start = i + 1;
            }
            _ => {}
        }
        prev_backslash = false;
    }
    // Last element.
    let tail = s[start..].trim();
    if !tail.is_empty() {
        elems.push(tail.to_string());
    }
    elems
}

/// Parse `inner` as the contents of `[inner]` into a list `Term`.
fn parse_list(
    inner: &str,
    atom_table: &dreamvm_atom_table::AtomTable,
) -> Result<dreamvm::Term, String> {
    let inner = inner.trim();
    if inner.is_empty() {
        return Ok(dreamvm::Term::nil());
    }
    let elems = split_elements(inner);
    // Build a proper list from back to front.
    let mut tail = dreamvm::Term::nil();
    for elem_str in elems.into_iter().rev() {
        let head = parse_term_arg(&elem_str, atom_table)?;
        tail = dreamvm::Term::cons(head, tail);
    }
    Ok(tail)
}

/// Parse `inner` as the contents of `{inner}` into a tuple `Term`.
fn parse_tuple(
    inner: &str,
    atom_table: &dreamvm_atom_table::AtomTable,
) -> Result<dreamvm::Term, String> {
    let inner = inner.trim();
    if inner.is_empty() {
        return Ok(dreamvm::Term::tuple(Vec::new()));
    }
    let elems = split_elements(inner);
    let terms: Result<Vec<_>, _> = elems
        .iter()
        .map(|s| parse_term_arg(s, atom_table))
        .collect();
    Ok(dreamvm::Term::tuple(terms?))
}

// ---------------------------------------------------------------------------
// Term display (now handled by `impl Display for Term` in dreamvm-term)
// ---------------------------------------------------------------------------

// The hand-rolled `format_term` / `format_atom_name` / `format_list` trio
// was removed at v0.4 G2-prep when `impl Display for Term` landed in
// `dreamvm-term`. `dreamvm::Term` now directly implements `Display` using
// OTP's `~p` term *grammar* (atom quoting, list / tuple / string rendering);
// callers use `{result}`. It is flat single-line output -- it does not
// reproduce `~p`'s column-80 line-wrap + structure indentation, which is the
// io_lib_pretty pretty-printer, not part of the term grammar.

// ---------------------------------------------------------------------------
// cmd_run
// ---------------------------------------------------------------------------

/// Build the `run` code path's non-`-pz` portion (`-pa`, `ERL_LIBS`, and
/// `dream.toml [code] paths`) from CLI flags, the environment, and the
/// resolved `dream.toml` config.
///
/// Precedence (highest first): `-pa` (prepend), then `ERL_LIBS`
/// (`<lib>/<app>/ebin`), then `dream.toml [code] paths`
/// (`VmConfig::code_paths`), then the `.boot {path}` directives (not parsed by
/// the single-shot `run` mode). `dreamvm-config` owns the `dream.toml` parse
/// and precedence; the CLI forwards the parsed path list into the one
/// code-server resolver, so every source lands in the same order.
///
/// `-pz` is deliberately NOT included here. The caller appends the OTP
/// kernel and stdlib ebins (`augment_run_code_path_with_otp_libs`) after this
/// returns, then appends `-pz` strictly last, matching OTP's
/// `code_server:add_pa_pz/3`, where `-pz` lands after every boot and lib ebin
/// so a `-pz` dir cannot shadow a kernel or stdlib module. Folding `-pz` in
/// here would place it ahead of the later-appended OTP ebins and let a `-pz`
/// stub shadow the real module.
fn build_code_path(
    pa: Vec<PathBuf>,
    dream_toml_paths: Vec<PathBuf>,
) -> dreamvm_code_server::CodePath {
    use dreamvm_code_server::{CodePath, CodePathSources};
    let sources = CodePathSources {
        pa,
        erl_libs: std::env::var_os("ERL_LIBS"),
        dream_toml_paths,
        ..Default::default()
    };
    CodePath::from_sources(&sources)
}

/// Resolve the VM configuration for this `run` invocation, applying the
/// precedence chain `CLI flag > env var > dream.toml > defaults` via
/// `dreamvm-config`, and configure the logging backend from the result.
///
/// `dreamvm-config` owns the mapping (this keeps the CLI a thin shell): the
/// CLI fills a `CliOverrides` from its flags, `dreamvm-config` reads the env
/// and parses the file, and `resolve` folds them. Returns the resolved
/// `VmConfig`, or an error string on a `dream.toml` parse failure.
fn resolve_vm_config(
    config: Option<&Path>,
    log_level: Option<String>,
) -> Result<dreamvm_config::VmConfig, String> {
    use dreamvm_config::{CliOverrides, DreamToml, EnvOverrides, VmFlags, resolve};

    // Discover `dream.toml` in the current directory when `--config` is
    // omitted, matching `dreamvm daemon`. Without this, `[code].paths` in a
    // project's `dream.toml` silently does nothing for `dreamvm run` while
    // working for `dreamvm daemon` in the same directory.
    let discovered = config.map(Path::to_path_buf).or_else(|| {
        let default = PathBuf::from("dream.toml");
        default.is_file().then_some(default)
    });
    let file = match discovered.as_deref() {
        Some(path) => {
            let text = std::fs::read_to_string(path)
                .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
            DreamToml::parse(&text).map_err(|e| format!("{}: {e}", path.display()))?
        }
        None => DreamToml::default(),
    };
    let cli = CliOverrides {
        log_level,
        ..CliOverrides::default()
    };
    let env = EnvOverrides::from_env().map_err(|error| error.to_string())?;
    let cfg = resolve(&cli, &env, &file, &VmFlags::default());
    if dreamvm_logging::Threshold::from_atom_name(&cfg.logging.level).is_none() {
        return Err(format!(
            "log level must be one of emergency|alert|critical|error|warning|notice|info|debug|all|none, got {:?}",
            cfg.logging.level
        ));
    }

    Ok(cfg)
}

/// Map the resolved `[logging]` config into a `dreamvm-logging` file target.
///
/// `dreamvm-config` owns the precedence fold (`DREAM_LOG_FILE` env >
/// `dream.toml [logging] file` > stderr) and the rotation knobs; this is the
/// thin-shell translation from the config types into the logging crate's
/// `FileTarget`. `None` means stderr (no file rung resolved).
pub(crate) fn logging_file_target(
    logging: &dreamvm_config::LoggingConfig,
) -> Option<dreamvm_logging::FileTarget> {
    logging
        .file
        .as_ref()
        .map(|path| dreamvm_logging::FileTarget {
            path: path.clone(),
            rotation: logging.rotation.map(|r| dreamvm_logging::Rotation {
                max_no_bytes: r.max_no_bytes,
                max_no_files: r.max_no_files,
            }),
        })
}

/// Resolve the `run` target to a concrete `.beam` file path.
///
/// If `arg` names an existing file, it is used directly. Otherwise `arg` is
/// treated as a module name and resolved against `path` the way
/// `code:which/1` does: the first `ebin` on the path holding `<module>.beam`
/// wins. Returns `None` if neither resolves.
fn resolve_run_target(
    arg: &Path,
    path: &dreamvm_code_server::CodePath,
) -> Option<(RunTarget, PathBuf)> {
    if arg.is_file() {
        return Some((RunTarget::File, arg.to_path_buf()));
    }
    // Treat the argument as a module name (its file stem, sans any extension).
    let module_name = arg.file_stem().and_then(|s| s.to_str())?;
    let atom = erly_symbols::Atom::from_utf8(module_name.as_bytes()).ok()?;
    let resolved = path.which(&atom)?;
    Some((RunTarget::Module(atom), resolved))
}

/// How `dreamvm run`'s positional argument resolved.
///
/// The module name is carried out of [`resolve_run_target`] rather than
/// re-derived from the path at the load site: the atom conversion can fail
/// (over-long or non-UTF-8 file stem) and there is exactly one place where
/// that failure is a clean miss.
enum RunTarget {
    /// The argument named a `.beam` file on disk.
    File,
    /// The argument named a module resolved through the code path; the
    /// resolved path may be virtual (inside an archive or an embedded set).
    Module(erly_symbols::Atom),
}

struct RunCodeSources {
    pa: Vec<PathBuf>,
    pz: Vec<PathBuf>,
    bundle: RuntimeBundle,
}

fn cmd_run(
    beam_file: PathBuf,
    mfa: &str,
    raw_args: &[String],
    code_sources: RunCodeSources,
    config: Option<PathBuf>,
    log_level: Option<String>,
    native_text_plan_input: Option<dreamvm_native_code::VmNativeTextPlanInput>,
) -> ExitCode {
    // 0. Resolve VM config (dream.toml + env + flags) and configure logging.
    //    The dream.toml [code] paths join the code search path below.
    let vm_config = match resolve_vm_config(config.as_deref(), log_level) {
        Ok(cfg) => cfg,
        Err(msg) => {
            eprintln!("error: {msg}");
            return ExitCode::from(EXIT_USAGE);
        }
    };

    // 0b. Install the tracing subscriber on the run path. Without this, the
    //     daemon path was the ONLY one that installed a subscriber, so
    //     `dreamvm run` dropped every Rust-side `tracing` event regardless of
    //     `DREAM_LOG` / `DREAM_LOG_FILE`. `init_with_target` is idempotent: a
    //     no-op if a global subscriber is already set (e.g. in tests). The
    //     file target + rotation come from the resolved `[logging]` config
    //     (env > dream.toml > stdout).
    {
        let format = if vm_config.logging.format.eq_ignore_ascii_case("json") {
            dreamvm_logging::Format::Json
        } else {
            dreamvm_logging::Format::Text
        };
        dreamvm_logging::init_with_target(
            format,
            &vm_config.logging.level,
            logging_file_target(&vm_config.logging),
        );
    }

    // 1. Parse MFA.
    let (module, function, arity) = match parse_mfa(mfa) {
        Ok(triple) => triple,
        Err(msg) => {
            eprintln!("error: {msg}");
            return ExitCode::from(EXIT_USAGE);
        }
    };

    // 2. Parse arguments.
    //
    // One AtomTable for the entire parse loop: atoms minted in separate
    // parse_term_arg calls share the same index space.  The Vm re-interns
    // them into its own canonical table on invocation; this table is ephemeral
    // to the command run.
    let arg_atom_table = dreamvm_atom_table::AtomTable::default();
    let mut args: Vec<dreamvm::Term> = Vec::with_capacity(raw_args.len());
    for raw in raw_args {
        match parse_term_arg(raw, &arg_atom_table) {
            Ok(term) => args.push(term),
            Err(msg) => {
                eprintln!("error: {msg}");
                return ExitCode::from(EXIT_USAGE);
            }
        }
    }

    // 3. Arity consistency check.
    if args.len() as u32 != arity {
        eprintln!(
            "error: MFA specifies arity {arity} but {} argument(s) provided",
            args.len()
        );
        return ExitCode::from(EXIT_USAGE);
    }

    // 4. Resolve the target to a concrete .beam file: an explicit path if it
    //    exists, otherwise a module name looked up on the code search path
    //    (`-pa` / `-pz` / `ERL_LIBS`), the way `erl` resolves modules.
    let mut code_path = build_code_path(code_sources.pa, vm_config.code_paths.clone());
    // `-pz` is appended strictly last (after the OTP boot ebins added by
    // `augment_run_code_path_with_otp_libs`), matching OTP's `add_pa_pz/3`.
    let pz = code_sources.pz;

    // Explicit user paths retain precedence. Bundled application ebins follow
    // them and precede the embedded OTP runtime appended below.
    code_sources
        .bundle
        .applications()
        .append_code_paths(&mut code_path);

    // Auto-discover the OTP stdlib/kernel `ebin` dirs and append them to the
    // default code path so a pure-Erlang stdlib call (`lists:foldl/3`,
    // `lists:duplicate/2`, ...) resolves through the scheduler's auto-load hook
    // WITHOUT an explicit `--pa <otp>/lib/stdlib/ebin`. The daemon / `erl`
    // paths already do this in `configure_code_path`; `run` reuses the same
    // `DREAM_OTP_ROOT` / embedded-OTP resolution rather than forking it. Native
    // higher-order BIFs (`lists:sort/2` &c.) already dispatched without a
    // `.beam`; the rest of stdlib needs its `.beam` on the path.
    daemon_cmd::augment_run_code_path_with_otp_libs(&mut code_path, &code_sources.bundle);
    // `-pz` appended strictly last, after the OTP kernel/stdlib ebins, so a
    // `-pz` dir cannot shadow a kernel/stdlib module (OTP `add_pa_pz/3`).
    // `add_paths` is OTP's `add_pathz` (append-last, keep-existing-position),
    // so a dir also given via `-pa` retains its earlier position.
    code_path.add_paths(pz);
    code_sources.bundle.register_archives(&mut code_path);

    let (run_target, resolved) = match resolve_run_target(&beam_file, &code_path) {
        Some(target) => target,
        None => {
            if beam_file.exists() {
                // Existed but is not a regular file (e.g. a directory).
                eprintln!("error: not a .beam file: {}", beam_file.display());
            } else {
                eprintln!(
                    "error: {} is neither a file nor a module resolvable on the \
                     code path ({} dir(s) searched)",
                    beam_file.display(),
                    code_path.len()
                );
            }
            return ExitCode::from(EXIT_LOAD_ERROR);
        }
    };

    // 5. Load and run.
    let mut vm = dreamvm::Vm::new();
    if let Some(input) = native_text_plan_input {
        vm.configure_native_code_service(
            input,
            dreamvm_jit_cranelift::native_code_service_factory(),
        );
    }
    if let Some(threshold) = dreamvm_logging::Threshold::from_atom_name(&vm_config.logging.level) {
        vm.configure_logging(vm_config.logging.ring_capacity, threshold);
    }

    let load_result = match &run_target {
        RunTarget::File => vm.load(&resolved),
        RunTarget::Module(target_module) => {
            let module_name = target_module.as_str();
            match code_path.resolve_module(target_module) {
                Ok(Some(resolved)) => vm.load_bytes(&resolved.bytes),
                Ok(None) => {
                    eprintln!("error: bundled module {module_name:?} disappeared during load");
                    return ExitCode::from(EXIT_LOAD_ERROR);
                }
                Err(error) => {
                    eprintln!("error: could not read bundled module {module_name:?}: {error}");
                    return ExitCode::from(EXIT_LOAD_ERROR);
                }
            }
        }
    };
    if let Err(e) = load_result {
        eprintln!("error: load failed for {}: {e}", resolved.display());
        return ExitCode::from(EXIT_LOAD_ERROR);
    }

    // Install the code search path so the scheduler's D1b auto-load hook can
    // resolve cross-module calls at runtime (e.g. g1_counter -> gen_server ->
    // gen -> proc_lib).  The path is already built above from --pa/--pz/
    // ERL_LIBS/dream.toml; wiring it here enables the same lazy loading the
    // daemon uses, without any structural changes to the boot path.
    vm.configure_code_path(code_path);

    // Use the scheduled path for all calls: it handles both single-process
    // functions (like factorial) and multi-process functions (like ring) that
    // use spawn/send/receive. The v0.1 `Vm::call()` synchronous path is still
    // available for embedding use but is not appropriate for the CLI's general
    // run subcommand, which must support process-bearing modules.
    match vm.run_scheduled(&module, &function, &args) {
        Ok(result) => {
            // Match `erl -noshell -eval 'io:format("~p~n",[T])'`: drive the VM's
            // real `io_lib:format` so a wide result line-wraps (io_lib_pretty)
            // byte-identically to C BEAM. The rendered string already carries the
            // trailing `~n`, so it is written raw. If io_lib is unavailable (no
            // embedded OTP) or the format call fails, fall back to the flat
            // single-line `Display` -- the prior behaviour.
            match result_format::pretty_format_result(
                &mut vm,
                &result,
                code_sources.bundle.otp_archive(),
            ) {
                Some(rendered) => print!("{rendered}"),
                None => println!("{result}"),
            }
            ExitCode::from(EXIT_SUCCESS)
        }
        Err(dreamvm::VmError::UnknownModule(name)) => {
            eprintln!("error: no module named {name:?} was loaded");
            ExitCode::from(EXIT_LOAD_ERROR)
        }
        Err(dreamvm::VmError::UnknownFunction {
            module,
            function,
            arity,
        }) => {
            eprintln!("error: {module}:{function}/{arity} is not exported");
            ExitCode::from(EXIT_LOAD_ERROR)
        }
        Err(dreamvm::VmError::CallError(interp_err)) => {
            use dreamvm_interp::InterpError;
            match interp_err {
                InterpError::Exception(exc) => {
                    eprintln!("error: runtime exception: {exc:?}");
                    ExitCode::from(EXIT_EXCEPTION)
                }
                other => {
                    eprintln!("error: interpreter fault: {other}");
                    ExitCode::from(EXIT_INTERNAL)
                }
            }
        }
        Err(dreamvm::VmError::LoadError(e)) => {
            eprintln!("error: load error: {e}");
            ExitCode::from(EXIT_LOAD_ERROR)
        }
        Err(dreamvm::VmError::IrError(e)) => {
            eprintln!("error: IR lowering error: {e}");
            ExitCode::from(EXIT_INTERNAL)
        }
        Err(dreamvm::VmError::SchedulerError(msg)) => {
            eprintln!("error: scheduler fault: {msg}");
            ExitCode::from(EXIT_INTERNAL)
        }
        Err(dreamvm::VmError::AtomTableError(e)) => {
            eprintln!("error: {e}");
            ExitCode::from(EXIT_INTERNAL)
        }
    }
}

// ---------------------------------------------------------------------------
// cmd_inspect
// ---------------------------------------------------------------------------

fn cmd_inspect(what: InspectWhat) -> ExitCode {
    match what {
        InspectWhat::NativeCosts { json } => match native_costs::write_report(json) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("error: {error}");
                ExitCode::from(EXIT_INTERNAL)
            }
        },
        InspectWhat::RustlerCompatibility { json } => {
            match rustler_compatibility::write_report(json) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("error: {error}");
                    ExitCode::from(EXIT_INTERNAL)
                }
            }
        }
        InspectWhat::Chunks { beam_file } => cmd_inspect_chunks(beam_file),
        InspectWhat::Atoms { beam_file } => cmd_inspect_atoms(beam_file),
        InspectWhat::Ir { beam_file, mfa } => cmd_inspect_ir(beam_file, &mfa),
    }
}

fn cmd_inspect_chunks(beam_file: PathBuf) -> ExitCode {
    if !beam_file.exists() {
        eprintln!("error: file not found: {}", beam_file.display());
        return ExitCode::from(EXIT_LOAD_ERROR);
    }
    match dreamvm_loader::load_beam(&beam_file) {
        Ok(module_repr) => {
            println!("Module: {}", module_repr.name.as_str());
            println!("Atoms: {} atoms (AtU8/Atom chunk)", module_repr.atoms.len());
            println!("Code: {} functions", module_repr.functions.len());
            println!("ExpT: {} exports", module_repr.exports.len());
            println!("ImpT: {} imports", module_repr.imports.len());
            if !module_repr.locals.is_empty() {
                println!("LocT: {} locals", module_repr.locals.len());
            }
            if !module_repr.literal_image.is_empty() {
                println!("LitT: {} literals", module_repr.literal_image.len());
            }
            if module_repr.line_table.is_some() {
                println!("Line: present");
            }
            if module_repr.attributes.is_some() {
                println!("Attr: present");
            }
            println!(
                "MD5: {}",
                module_repr
                    .md5
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>()
            );
            ExitCode::from(EXIT_SUCCESS)
        }
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::from(EXIT_LOAD_ERROR)
        }
    }
}

fn cmd_inspect_atoms(beam_file: PathBuf) -> ExitCode {
    if !beam_file.exists() {
        eprintln!("error: file not found: {}", beam_file.display());
        return ExitCode::from(EXIT_LOAD_ERROR);
    }
    match dreamvm_loader::load_beam(&beam_file) {
        Ok(module_repr) => {
            for (i, atom) in module_repr.atoms.iter().enumerate() {
                // Wire index is 1-based.
                println!("{}: {}", i + 1, atom.as_str());
            }
            ExitCode::from(EXIT_SUCCESS)
        }
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::from(EXIT_LOAD_ERROR)
        }
    }
}

/// `AtomLowerer` adapter used in `inspect ir`.
struct IrAtomLowerer<'a>(&'a dreamvm_atom_table::AtomTable);

impl<'a> dreamvm_ir::AtomLowerer for IrAtomLowerer<'a> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        // The lowerer only references atoms drawn from the loaded module's atom
        // table, which `cmd_inspect_ir` pre-interns before lowering. Every call
        // here is therefore an idempotent lookup of an already-present atom that
        // cannot exceed the cap. The `AtomLowerer` trait is infallible by
        // contract; this invariant keeps it total without a panic on bad input.
        self.0
            .intern(atom.as_str())
            .expect("atom pre-interned by cmd_inspect_ir cannot exceed the cap")
    }

    // The IR-lowering pass (`dreamvm_ir::lower`) uses *only* this method.
    // `cmd_inspect_ir` pre-interns the module's declared atoms, but a malformed
    // `.beam` is a format boundary: an atom whose name exceeds OTP's
    // 255-codepoint limit, or an atom table that overflows the cap, must degrade
    // to a typed `IrError::AtomLowering` (which `cmd_inspect_ir` renders as a
    // clean load error) rather than panic deep inside the default `lower_atom`.
    // Mirrors `SchedAtomLowerer` (dreamvm-sched) and `TableLowerer` (dreamvm).
    // See `docs/stewardship/resilience.md`.
    fn try_lower_atom(
        &self,
        atom: &erly_symbols::Atom,
    ) -> Result<dreamvm_term::AtomIndex, dreamvm_ir::IrError> {
        self.0
            .intern(atom.as_str())
            .map_err(|e| dreamvm_ir::IrError::AtomLowering {
                atom: atom.as_str().to_string(),
                reason: e.to_string(),
            })
    }
}

fn cmd_inspect_ir(beam_file: PathBuf, mfa: &str) -> ExitCode {
    if !beam_file.exists() {
        eprintln!("error: file not found: {}", beam_file.display());
        return ExitCode::from(EXIT_LOAD_ERROR);
    }

    let (module_name, function_name, arity) = match parse_mfa(mfa) {
        Ok(triple) => triple,
        Err(msg) => {
            eprintln!("error: {msg}");
            return ExitCode::from(EXIT_USAGE);
        }
    };

    let module_repr = match dreamvm_loader::load_beam(&beam_file) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::from(EXIT_LOAD_ERROR);
        }
    };

    // Inspect helper -- one-shot diagnostic; atoms are scoped to this call and
    // never shared with any scheduler. No need to thread the canonical table.
    let atom_table = dreamvm_atom_table::AtomTable::default();

    // Pre-intern every atom the module declares. A `.beam` may declare more
    // distinct atoms than the table cap (the atom count is an unbounded u32 in
    // the chunk); interning them up front surfaces that as a clean load error
    // instead of a panic deep inside the infallible `AtomLowerer`. After this
    // succeeds, every `lower_atom` call is an idempotent lookup that cannot
    // exceed the cap.
    for atom in &module_repr.atoms {
        if let Err(e) = atom_table.intern(atom.as_str()) {
            eprintln!(
                "error: {}: {e} (the module declares more atoms than the table holds)",
                beam_file.display()
            );
            return ExitCode::from(EXIT_LOAD_ERROR);
        }
    }

    // Use the full merged BIF table so IR lowering recognises every native BIF,
    // not just the built-in `erlang:*` set. Mirrors the daemon-path BIF table.
    let bif_table = build_bif_table();

    let dream_module =
        match dreamvm_ir::lower(&module_repr, &IrAtomLowerer(&atom_table), &bif_table) {
            Ok(m) => m,
            Err(e) => {
                eprintln!("error: IR lowering failed: {e}");
                return ExitCode::from(EXIT_INTERNAL);
            }
        };

    let func_atom = match atom_table.intern(&function_name) {
        Ok(idx) => idx,
        Err(e) => {
            eprintln!("error: {}: {e}", beam_file.display());
            return ExitCode::from(EXIT_LOAD_ERROR);
        }
    };

    let func_ir = dream_module
        .functions
        .iter()
        .find(|f| f.name == func_atom && f.arity == arity);

    let func_ir = match func_ir {
        Some(f) => f,
        None => {
            eprintln!(
                "error: {module_name}:{function_name}/{arity} not found in {}",
                beam_file.display()
            );
            return ExitCode::from(EXIT_LOAD_ERROR);
        }
    };

    println!("{module_name}:{function_name}/{arity}:");

    let entry_offset = dream_module
        .label_offsets
        .get(&func_ir.entry)
        .copied()
        .unwrap_or(0);

    // Print until the next function's entry or end of instructions.
    let next_func_offset = dream_module
        .functions
        .iter()
        .filter_map(|f| {
            if f.entry != func_ir.entry {
                dream_module.label_offsets.get(&f.entry).copied()
            } else {
                None
            }
        })
        .filter(|&off| off > entry_offset)
        .min()
        .unwrap_or(dream_module.instructions.len());

    for (i, instr) in dream_module.instructions[entry_offset..next_func_offset]
        .iter()
        .enumerate()
    {
        println!("  {:4}: {instr:?}", entry_offset + i);
    }

    ExitCode::from(EXIT_SUCCESS)
}

// ---------------------------------------------------------------------------
// Unit tests for the arg parser and argv[0] dispatch helpers
// ---------------------------------------------------------------------------

#[cfg(test)]
mod unit_tests {
    use super::*;
    // The library body routes construction through `Term::*`; the remaining
    // `ReprView` sites are test-only match patterns. Keep the import scoped to
    // tests so the module's production surface stays representation-free.
    use dreamvm_term::ReprView;

    #[test]
    fn compiled_runtime_uses_raw_archives_for_every_profile() {
        let profile = if cfg!(feature = "embedded-elixir") {
            RuntimeProfile::Elixir
        } else if cfg!(feature = "embedded-otp") {
            RuntimeProfile::Otp
        } else {
            RuntimeProfile::Minimal
        };
        let bundle = compiled_runtime_bundle(profile, ApplicationBundle::empty()).unwrap();
        assert!(!bundle.has_otp_boot_image());

        let minimal =
            compiled_runtime_bundle(RuntimeProfile::Minimal, ApplicationBundle::empty()).unwrap();
        assert!(!minimal.has_otp());
        assert!(!minimal.has_elixir());
        assert!(!minimal.has_otp_boot_image());
    }

    #[test]
    fn generated_native_text_input_joins_bundle_and_actual_bif_provenance() {
        let bundle = RuntimeBundle::minimal(ApplicationBundle::empty());
        let table = build_bif_table();
        let expected = dreamvm_native_code::RuntimeIdentity {
            otp_release: dreamvm_interp::pinned_otp_version().to_owned(),
            runtime_profile: "minimal".to_owned(),
            runtime_archives: std::collections::BTreeMap::new(),
            features: native_text_runtime_features(),
            capabilities: std::collections::BTreeSet::new(),
            helper_abi: dreamvm_native_code::helper_abi_fingerprint(),
            bif_abi: dreamvm_native_code::Fingerprint::new(
                *table
                    .abi_fingerprint()
                    .expect("assembled CLI BIF table is dense")
                    .as_bytes(),
            ),
        };
        let input = native_text_plan_input_for_bundle(&bundle, expected.clone());
        let plan = input
            .finalize(
                std::collections::BTreeSet::new(),
                dreamvm_native_code::helper_abi_fingerprint(),
                expected.bif_abi,
            )
            .expect("exact bundle and actual ABI facts finalize");

        assert_eq!(plan.runtime(), &expected);
        assert_eq!(
            plan.limits(),
            dreamvm_native_code::VmNativeTextLimits::production()
        );

        let mut inexact = expected;
        inexact.runtime_profile = "otp".to_owned();
        let error = native_text_plan_input_for_bundle(&bundle, inexact)
            .finalize(
                std::collections::BTreeSet::new(),
                dreamvm_native_code::helper_abi_fingerprint(),
                plan.runtime().bif_abi,
            )
            .expect_err("inexact generated profile leaves no plan");
        assert_eq!(
            error,
            dreamvm_native_code::VmNativeTextPlanError::RuntimeMismatch {
                dimension: dreamvm_native_code::ArtifactDimensionKind::RuntimeProfile,
            }
        );

        let mut inexact = plan.runtime().clone();
        inexact
            .features
            .insert("fabricated-generated-feature".to_owned());
        let error = native_text_plan_input_for_bundle(&bundle, inexact)
            .finalize(
                std::collections::BTreeSet::new(),
                dreamvm_native_code::helper_abi_fingerprint(),
                plan.runtime().bif_abi,
            )
            .expect_err("generated features are compared with live compile facts");
        assert_eq!(
            error,
            dreamvm_native_code::VmNativeTextPlanError::RuntimeMismatch {
                dimension: dreamvm_native_code::ArtifactDimensionKind::RuntimeFeatures,
            }
        );
    }

    #[test]
    fn stock_cli_links_only_platform_native_services() {
        let table = build_bif_table();
        assert!(
            table.lookup("Elixir.ExTokenize", "version", 0).is_none(),
            "the Tokenboard demo BIFs belong to an explicit native assembly"
        );

        // Inventory is link-unit-wide. This unit-test binary deliberately
        // registers `boot_action_fiber` in daemon_cmd's test module to prove
        // synchronous boot can drive a native fiber. That registration is
        // behind `cfg(test)` and cannot enter the stock executable.
        let mut native_types: Vec<_> =
            dreamvm_host_runtime::inventory::iter::<dreamvm_host_runtime::NativeChildType>()
                .map(|registration| registration.name)
                .collect();
        native_types.sort_unstable();
        assert_eq!(
            native_types,
            [
                "boot_action_fiber",
                "dreamvm_os_mon_cpu_sup",
                "dreamvm_os_mon_disksup",
                "dreamvm_os_mon_memsup",
            ],
            "the stock CLI may link platform services, but not application-specific child types"
        );
        assert!(
            dreamvm_resources::build_info().is_none(),
            "an unstamped stock CLI reports a non-generated build with no natives"
        );
    }

    // -- argv[0] basename extraction --

    #[test]
    fn argv0_basename_plain_name() {
        assert_eq!(argv0_basename("erl"), "erl");
    }

    #[test]
    fn argv0_basename_absolute_path() {
        assert_eq!(argv0_basename("/usr/local/bin/erl"), "erl");
    }

    #[test]
    fn argv0_basename_relative_path() {
        assert_eq!(argv0_basename("../bin/erl"), "erl");
    }

    #[test]
    fn argv0_basename_with_extension() {
        assert_eq!(argv0_basename("erl.exe"), "erl");
    }

    #[test]
    fn argv0_basename_windows_path_with_extension() {
        assert_eq!(argv0_basename(r"C:\Program Files\DREAM\mix.exe"), "mix");
    }

    #[test]
    fn argv0_basename_dreamvm() {
        assert_eq!(argv0_basename("dreamvm"), "dreamvm");
    }

    // -- OTP-shim name recognition --

    #[test]
    fn is_otp_shim_name_erl() {
        assert!(OTP_SHIM_NAMES.contains(&"erl"));
    }

    #[test]
    fn iex_is_not_a_passthrough_shim_name() {
        // CB-3: `iex` dispatches via a dedicated launcher (`iex_erl_flags`),
        // not the pass-through `OTP_SHIM_NAMES` set -- it prepends the Elixir
        // flag prefix (`-noshell -boot no_dot_erlang -user elixir +iex`).
        assert!(!OTP_SHIM_NAMES.contains(&"iex"));
    }

    #[test]
    fn elixir_is_not_a_passthrough_shim_name() {
        // CB-3: `elixir` dispatches via a dedicated launcher
        // (`elixir_erl_flags`), not the pass-through `OTP_SHIM_NAMES` set.
        assert!(!OTP_SHIM_NAMES.contains(&"elixir"));
    }

    #[test]
    fn is_not_otp_shim_name_dreamvm() {
        // The canonical binary name `dreamvm` is not a pass-through OTP shim.
        assert!(!OTP_SHIM_NAMES.contains(&"dreamvm"));
    }

    #[test]
    fn erlc_is_not_a_passthrough_shim_name() {
        // `erlc` dispatches via a dedicated launcher (`erlc_erl_flags`), not
        // the pass-through `OTP_SHIM_NAMES` set -- it prepends a flag prefix.
        assert!(!OTP_SHIM_NAMES.contains(&"erlc"));
    }

    // -- emulator self-exec routing --

    fn v(args: &[&str]) -> Vec<String> {
        args.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn peer_self_spawn_standard_io_routes() {
        // `peer:start(#{connection => standard_io})` with no name: the child
        // argv is exactly `["-user", "peer"]` (peer.erl command_line/2,
        // standard_io clause).
        assert!(is_emulator_self_exec(&v(&["-user", "peer"])));
    }

    #[test]
    fn peer_self_spawn_with_sname_routes() {
        // Named peer over standard_io: `-sname <N>` precedes the `-user peer`
        // pair (NameArg ++ StartCmd).
        assert!(is_emulator_self_exec(&v(&[
            "-sname", "peer42", "-user", "peer"
        ])));
    }

    #[test]
    fn peer_self_spawn_distribution_clause_routes() {
        // The TCP/dist clauses append `-origin ...` after the pair.
        assert!(is_emulator_self_exec(&v(&[
            "-name",
            "peer42@host",
            "-user",
            "peer",
            "-origin",
            "g2g...",
        ])));
    }

    #[test]
    fn slave_mk_cmd_vector_routes() {
        // `slave:mk_cmd/5` (lib/stdlib/src/slave.erl) after `progname()`
        // resolved to this launcher. No `-user` flag anywhere, which is why a
        // `-user peer` whitelist left `slave:start/1,2,3` failing with
        // `{error, timeout}` while `peer:start/1` worked.
        assert!(is_emulator_self_exec(&v(&[
            "-detached",
            "-noinput",
            "-master",
            "master@host",
            "-sname",
            "slave@host",
            "-s",
            "slave",
            "slave_start",
            "master@host",
            "slave_waiter_0",
        ])));
    }

    #[test]
    fn peer_self_spawn_leading_emulator_flag_routes() {
        // `peer:command_line/2` is `PreArgs ++ NameArg ++ CmdOpts ++ StartCmd`,
        // and `name_arg(error, error, _) -> []` (lib/stdlib/src/peer.erl), so an
        // unnamed peer puts the caller's own `args` FIRST. Emulator flags carry
        // OTP's other sigil: `erlexec.c`'s `switch (argv[i][0])` has a `case '+'`
        // beside its `case '-'`. Keying on `-` alone left
        // `peer:start(#{connection => standard_io, args => ["+S1:1"]})` dying in
        // clap with `unrecognized subcommand '+S1:1'`, which peer reports as
        // `{boot_failed, {exit_status, 2}}` (and as a plain timeout on the
        // connection modes that cannot observe the child's status).
        assert!(is_emulator_self_exec(&v(&["+S1:1", "-user", "peer"])));
    }

    #[test]
    fn leading_emulator_flags_of_every_shape_route() {
        // The `+` family spans single-letter valued flags, clustered forms, and
        // the `++S` escape erlexec spells out; all are emulator argv, none is a
        // DREAM subcommand.
        for first in ["+S", "+P", "+K", "+A", "+t", "+MBas", "++S"] {
            assert!(
                is_emulator_self_exec(&v(&[first, "true"])),
                "{first} is an emulator flag and must route to the erl tool"
            );
        }
    }

    #[test]
    fn daemon_forward_compat_name_does_not_route() {
        // `dreamvm daemon --name X -- -name Y` carries bare `-name` flags but
        // leads with the `daemon` subcommand word.
        assert!(!is_emulator_self_exec(&v(&[
            "daemon",
            "--name",
            "dream_explicit@127.0.0.1",
            "--",
            "-name",
            "dream_fromargs@127.0.0.1",
        ])));
    }

    #[test]
    fn ct_run_vector_does_not_route() {
        // ct_run boots distributed with `-sname ct`, but leads with the
        // `ct_run` subcommand word.
        assert!(!is_emulator_self_exec(&v(&[
            "ct_run",
            "-sname",
            "ct",
            "-s",
            "ct_run",
            "script_start",
            "-s",
            "erlang",
            "halt",
        ])));
    }

    #[test]
    fn launcher_own_options_do_not_route() {
        // `Cli` declares `version` and clap supplies `help`, so these four are
        // the launcher's own sigil-leading tokens and must reach clap.
        // Everything else that leads with `-` or `+` is an emulator flag.
        for own in LAUNCHER_OWN_OPTIONS {
            assert!(
                !is_emulator_self_exec(&v(&[own])),
                "{own} belongs to the launcher's own CLI, not to the emulator"
            );
        }
    }

    #[test]
    fn elixir_user_flag_routes() {
        // Reaching this gate at all means argv[0] was the launcher's own name
        // rather than the `iex`/`elixir` shim basename, so these ARE emulator
        // flags handed to a re-exec. Routing them to the `erl` tool is the
        // whole point; only the shim basename path is dispatched earlier.
        assert!(is_emulator_self_exec(&v(&["-user", "elixir", "+iex"])));
    }

    #[test]
    fn empty_args_do_not_route() {
        assert!(!is_emulator_self_exec(&[]));
    }

    #[test]
    fn a_leading_bare_word_stays_a_subcommand() {
        // The deliberate residual: `erlexec.c`'s `default:` arm hands a leading
        // bare word to `init` as a plain argument, while DREAM reads it as a
        // subcommand, and the token itself cannot say which was meant. DREAM
        // keeps the subcommand reading; no upstream re-exec builds this argv.
        assert!(!is_emulator_self_exec(&v(&["daemon"])));
        assert!(!is_emulator_self_exec(&v(&["not_a_subcommand"])));
    }

    // Cluster probe parser.

    fn parsed_cluster_probe_epmd(subcommand: &str) -> Option<String> {
        let cli = Cli::try_parse_from([
            "dreamvm",
            "cluster",
            subcommand,
            "peer@127.0.0.1",
            "--name",
            "probe@127.0.0.1",
            "--cookie",
            "cookie",
            "--epmd-address",
            "127.0.0.1:54321",
        ])
        .expect("cluster probe args must parse");

        let Command::Cluster(args) = cli.command else {
            panic!("expected cluster command");
        };
        match args.what {
            cluster_cmd::ClusterWhat::Ping(p)
            | cluster_cmd::ClusterWhat::Nodes(p)
            | cluster_cmd::ClusterWhat::Status(p) => p.epmd_address,
            other => panic!("expected probe subcommand, got {other:?}"),
        }
    }

    #[test]
    fn cluster_ping_accepts_epmd_address() {
        assert_eq!(
            parsed_cluster_probe_epmd("ping").as_deref(),
            Some("127.0.0.1:54321")
        );
    }

    #[test]
    fn cluster_nodes_accepts_epmd_address() {
        assert_eq!(
            parsed_cluster_probe_epmd("nodes").as_deref(),
            Some("127.0.0.1:54321")
        );
    }

    #[test]
    fn cluster_status_accepts_epmd_address() {
        assert_eq!(
            parsed_cluster_probe_epmd("status").as_deref(),
            Some("127.0.0.1:54321")
        );
    }

    // -- CB-1: erlc launcher flag assembly --

    #[test]
    fn erlc_erl_flags_carries_otp_prefix_then_user_args() {
        // Mirrors erlc.c:307-311: the load-bearing prefix is
        // `-mode minimal -boot no_dot_erlang -s erl_compile compile_cmdline
        // -extra`, with the user's compile args after `-extra`.
        let flags = erlc_erl_flags(vec!["-o".into(), "out/".into(), "foo.erl".into()]);
        assert_eq!(
            flags,
            vec![
                "-noinput",
                "-mode",
                "minimal",
                "-boot",
                "no_dot_erlang",
                "-s",
                "erl_compile",
                "compile_cmdline",
                "-extra",
                "-o",
                "out/",
                "foo.erl",
            ]
        );
    }

    #[test]
    fn erlc_erl_flags_boots_no_dot_erlang() {
        // The named boot (resolved by CB-0's get_boot/2 search) must be
        // `no_dot_erlang` -- erlc never evaluates `.erlang`.
        let flags = erlc_erl_flags(vec!["foo.erl".into()]);
        let boot_pos = flags.iter().position(|f| f == "-boot").unwrap();
        assert_eq!(flags[boot_pos + 1], "no_dot_erlang");
    }

    #[test]
    fn erlc_erl_flags_user_args_after_extra_unmangled() {
        // Everything after `-extra` reaches init:get_plain_arguments/0
        // verbatim, including `+term` and hyphenated flags.
        let flags = erlc_erl_flags(vec!["+debug_info".into(), "-I".into(), "inc/".into()]);
        let extra = flags.iter().position(|f| f == "-extra").unwrap();
        assert_eq!(&flags[extra + 1..], &["+debug_info", "-I", "inc/"]);
    }

    #[test]
    fn erlc_erl_flags_empty_user_args() {
        // Bare `erlc` (no source) still assembles the full prefix.
        let flags = erlc_erl_flags(vec![]);
        assert_eq!(flags.last().map(String::as_str), Some("-extra"));
    }

    // -- CB-2: escript launcher flag assembly --

    #[test]
    fn escript_is_not_a_passthrough_shim_name() {
        // `escript`, like `erlc`, is a dedicated launcher (prepends a prefix),
        // not a member of the pass-through `OTP_SHIM_NAMES` set.
        assert!(!OTP_SHIM_NAMES.contains(&"escript"));
    }

    #[test]
    fn escript_erl_flags_carries_otp_prefix_then_script_and_args() {
        // Mirrors escript.c: `-noshell -boot no_dot_erlang -run escript start
        // -extra <script> <args>`. The script path here does not exist, so the
        // `%%!`-row splice contributes nothing (the common case for a script
        // with no emu_args row).
        let flags = escript_erl_flags(vec![
            "/no/such/hello.escript".into(),
            "alpha".into(),
            "beta".into(),
        ]);
        assert_eq!(
            flags,
            vec![
                "-noshell",
                "-boot",
                "no_dot_erlang",
                "-run",
                "escript",
                "start",
                "-extra",
                "/no/such/hello.escript",
                "alpha",
                "beta",
            ]
        );
    }

    #[test]
    fn escript_erl_flags_strips_pre_script_options() {
        // escript.c pushes options before the script as arguments to
        // escript:start/1, with one leading hyphen stripped, then puts the
        // first non-option token after `-extra` as the script path.
        let flags = escript_erl_flags(vec![
            "-s".into(),
            "--emu".into(),
            "hello.escript".into(),
            "alpha".into(),
        ]);
        let run = flags.iter().position(|f| f == "-run").unwrap();
        let extra = flags.iter().position(|f| f == "-extra").unwrap();
        assert_eq!(
            &flags[run..extra],
            &["-run", "escript", "start", "s", "-emu"]
        );
        assert_eq!(&flags[extra + 1..], &["hello.escript", "alpha"]);
    }

    #[test]
    fn split_escript_args_missing_when_only_options() {
        assert!(split_escript_args(&["-h".to_string()]).is_none());
    }

    #[test]
    fn escript_erl_flags_boots_no_dot_erlang_not_noinput() {
        // escript is `-noshell` (a script may read stdin), NOT `-noinput`, and
        // boots `no_dot_erlang` (no `.erlang` eval).
        let flags = escript_erl_flags(vec!["/no/such/x.escript".into()]);
        assert!(flags.contains(&"-noshell".to_string()));
        assert!(!flags.contains(&"-noinput".to_string()));
        let boot_pos = flags.iter().position(|f| f == "-boot").unwrap();
        assert_eq!(flags[boot_pos + 1], "no_dot_erlang");
    }

    #[test]
    fn escript_erl_flags_empty_user_args() {
        // Bare `escript` (no script) assembles the prefix and stops at `-extra`.
        let flags = escript_erl_flags(vec![]);
        assert_eq!(flags.last().map(String::as_str), Some("-extra"));
    }

    #[test]
    fn parse_shebang_args_extracts_emu_args_row() {
        // The `%%!` row on line 2 (after the shebang) is split on whitespace and
        // returned verbatim -- this is how an archive escript names its main
        // module via `-escript main <Module>`.
        let dir = tempfile::tempdir().expect("tempdir");
        let script = dir.path().join("a.escript");
        std::fs::write(
            &script,
            "#!/usr/bin/env escript\n%%!-escript main real_main +S3\nmain(_) -> ok.\n",
        )
        .unwrap();
        assert_eq!(
            parse_shebang_args(&script),
            vec!["-escript", "main", "real_main", "+S3"]
        );
    }

    #[test]
    fn parse_shebang_args_none_when_no_emu_row() {
        // A script with no `%%!` row contributes no extra args.
        let dir = tempfile::tempdir().expect("tempdir");
        let script = dir.path().join("b.escript");
        std::fs::write(&script, "#!/usr/bin/env escript\nmain(_) -> ok.\n").unwrap();
        assert!(parse_shebang_args(&script).is_empty());
    }

    #[test]
    fn parse_shebang_args_missing_file_is_empty_not_panic() {
        // An unreadable/missing script is non-fatal here -- escript:start/0
        // reports it with OTP's own diagnostic downstream.
        assert!(parse_shebang_args(std::path::Path::new("/no/such/file.escript")).is_empty());
    }

    // -- DT-CT-1: ct_run launcher flag assembly --

    #[test]
    fn ct_run_is_not_a_passthrough_shim_name() {
        // `ct_run`, like `erlc`/`escript`/`dialyzer`, is a dedicated launcher
        // (prepends a flag prefix + applies the rename pass), not a member of
        // the pass-through `OTP_SHIM_NAMES` set.
        assert!(!OTP_SHIM_NAMES.contains(&"ct_run"));
    }

    #[test]
    fn ct_run_erl_flags_default_node_and_normal_mode_prefix() {
        // NORMAL_MODE (ct_run.c:267-278): `-sname ct -s ct_run script_start
        // -s erlang halt` followed by the translated user flags. The CT control
        // flags are ordinary `erl` flags (NOT after `-extra`) so they reach
        // init:get_arguments/0 where script_start/0 reads them.
        let flags = ct_run_erl_flags(vec![
            "-dir".into(),
            "suites".into(),
            "-suite".into(),
            "trivial_SUITE".into(),
            "-no_auto_compile".into(),
        ]);
        assert_eq!(
            flags,
            vec![
                "-sname",
                "ct",
                "-s",
                "ct_run",
                "script_start",
                "-s",
                "erlang",
                "halt",
                "-dir",
                "suites",
                "-suite",
                "trivial_SUITE",
                "-no_auto_compile",
            ]
        );
    }

    #[test]
    fn ct_run_erl_flags_renames_config_to_ct_config() {
        // ct_run.c:289-290: `-config <f>` -> `-ct_config <f>` so it does not
        // collide with `erl`'s own `-config` flag.
        let flags = ct_run_erl_flags(vec!["-config".into(), "test.cfg".into()]);
        let pos = flags.iter().position(|f| f == "-ct_config").unwrap();
        assert_eq!(flags[pos + 1], "test.cfg");
        assert!(!flags.iter().any(|f| f == "-config"));
    }

    #[test]
    fn ct_run_erl_flags_renames_decrypt_flags() {
        // ct_run.c:291-294: `-decrypt_key`/`-decrypt_file` -> `-ct_decrypt_*`.
        let flags = ct_run_erl_flags(vec![
            "-decrypt_key".into(),
            "secret".into(),
            "-decrypt_file".into(),
            "key.pem".into(),
        ]);
        assert!(flags.iter().any(|f| f == "-ct_decrypt_key"));
        assert!(flags.iter().any(|f| f == "-ct_decrypt_file"));
        assert!(
            !flags
                .iter()
                .any(|f| f == "-decrypt_key" || f == "-decrypt_file")
        );
    }

    #[test]
    fn ct_run_erl_flags_user_sname_overrides_default() {
        // ct_run.c:211-220: a user `-sname`/`-name` overrides the default
        // `-sname ct` and is consumed into the node flag (not forwarded to CT).
        let flags = ct_run_erl_flags(vec![
            "-sname".into(),
            "myct".into(),
            "-suite".into(),
            "foo_SUITE".into(),
        ]);
        assert_eq!(&flags[0], "-sname");
        assert_eq!(&flags[1], "myct");
        // exactly one `-sname` (the default `ct` was replaced, not appended).
        assert_eq!(flags.iter().filter(|f| *f == "-sname").count(), 1);
        assert!(!flags.iter().any(|f| f == "ct"));
    }

    #[test]
    fn ct_run_erl_flags_user_name_overrides_default() {
        let flags = ct_run_erl_flags(vec!["-name".into(), "ct@host".into()]);
        assert_eq!(&flags[0], "-name");
        assert_eq!(&flags[1], "ct@host");
        assert!(!flags.iter().any(|f| f == "-sname"));
    }

    #[test]
    fn ct_run_erl_flags_erl_args_marker_stops_translation() {
        // ct_run.c:282-283: `-erl_args` -> `-ct_erl_args` marker; everything
        // after it is for the emulator and must NOT be rename-translated (a
        // post-marker `-config` stays `-config`).
        let flags = ct_run_erl_flags(vec![
            "-suite".into(),
            "foo_SUITE".into(),
            "-erl_args".into(),
            "-config".into(),
            "emu.cfg".into(),
        ]);
        assert!(flags.iter().any(|f| f == "-ct_erl_args"));
        // The post-marker `-config` is untouched (emulator flag, not CT's).
        assert!(flags.iter().any(|f| f == "-config"));
        assert!(!flags.iter().any(|f| f == "-ct_config"));
    }

    #[test]
    fn ct_run_erl_flags_no_boot_no_dot_erlang() {
        // Unlike erlc/escript/dialyzer, ct_run.c does NOT push `-boot
        // no_dot_erlang`; it relies on the default distributed boot.
        let flags = ct_run_erl_flags(vec!["-suite".into(), "foo_SUITE".into()]);
        assert!(!flags.iter().any(|f| f == "-boot"));
    }

    #[test]
    fn ct_run_erl_flags_empty_user_args_still_boots_and_halts() {
        // `ct_run` with no args still assembles the full NORMAL_MODE prefix
        // (script_start/0 will report the empty arg set; the run-failed exit
        // code is CT's contract, asserted in the differential test).
        let flags = ct_run_erl_flags(vec![]);
        assert_eq!(
            flags,
            vec![
                "-sname",
                "ct",
                "-s",
                "ct_run",
                "script_start",
                "-s",
                "erlang",
                "halt",
            ]
        );
    }

    // -- DT-1: dialyzer / typer launcher flag assembly --

    #[test]
    fn dialyzer_is_not_a_passthrough_shim_name() {
        // `dialyzer`, like `erlc`/`escript`, is a dedicated launcher (prepends a
        // flag prefix), not a member of the pass-through `OTP_SHIM_NAMES` set.
        assert!(!OTP_SHIM_NAMES.contains(&"dialyzer"));
    }

    #[test]
    fn typer_is_not_a_passthrough_shim_name() {
        assert!(!OTP_SHIM_NAMES.contains(&"typer"));
    }

    #[test]
    fn dialyzer_erl_flags_carries_otp_prefix_then_user_args() {
        // Mirrors dialyzer.c:254-274: `-noinput -boot no_dot_erlang -run
        // dialyzer plain_cl -extra <args>`, with the user's args after `-extra`.
        let flags =
            dialyzer_erl_flags(vec!["--plt".into(), "dt.plt".into(), "subject.beam".into()]);
        assert_eq!(
            flags,
            vec![
                "-noinput",
                "-boot",
                "no_dot_erlang",
                "-run",
                "dialyzer",
                "plain_cl",
                "-extra",
                "--plt",
                "dt.plt",
                "subject.beam",
            ]
        );
    }

    #[test]
    fn typer_erl_flags_carries_otp_prefix_then_user_args() {
        // Mirrors typer.c:181-200: same shape as dialyzer but `-run typer start`.
        let flags = typer_erl_flags(vec!["mod.erl".into()]);
        assert_eq!(
            flags,
            vec![
                "-noinput",
                "-boot",
                "no_dot_erlang",
                "-run",
                "typer",
                "start",
                "-extra",
                "mod.erl",
            ]
        );
    }

    #[test]
    fn dialyzer_shell_flag_drops_noinput_and_is_consumed() {
        // `--shell` opts into an interactive session: `-noinput` is suppressed
        // and the flag itself is NOT forwarded to dialyzer (dialyzer.c:263-274).
        let flags = dialyzer_erl_flags(vec!["--shell".into(), "subject.beam".into()]);
        assert!(!flags.contains(&"-noinput".to_string()));
        assert!(!flags.contains(&"--shell".to_string()));
        let extra = flags.iter().position(|f| f == "-extra").unwrap();
        assert_eq!(&flags[extra + 1..], &["subject.beam"]);
    }

    #[test]
    fn typer_shell_flag_drops_noinput_and_is_consumed() {
        let flags = typer_erl_flags(vec!["--shell".into(), "mod.erl".into()]);
        assert!(!flags.contains(&"-noinput".to_string()));
        assert!(!flags.contains(&"--shell".to_string()));
    }

    #[test]
    fn dialyzer_erl_flags_boots_no_dot_erlang() {
        let flags = dialyzer_erl_flags(vec!["subject.beam".into()]);
        let boot_pos = flags.iter().position(|f| f == "-boot").unwrap();
        assert_eq!(flags[boot_pos + 1], "no_dot_erlang");
    }

    #[test]
    fn dialyzer_erl_flags_user_args_after_extra_unmangled() {
        // Hyphenated dialyzer options reach init:get_plain_arguments/0 verbatim.
        let flags =
            dialyzer_erl_flags(vec!["--build_plt".into(), "--apps".into(), "stdlib".into()]);
        let extra = flags.iter().position(|f| f == "-extra").unwrap();
        assert_eq!(&flags[extra + 1..], &["--build_plt", "--apps", "stdlib"]);
    }

    #[test]
    fn dialyzer_erl_flags_empty_user_args() {
        // Bare `dialyzer` (no args) assembles the prefix and stops at `-extra`.
        let flags = dialyzer_erl_flags(vec![]);
        assert_eq!(flags.last().map(String::as_str), Some("-extra"));
    }

    // -- CB-3: elixir / iex launcher flag assembly --
    //
    // These assert the LAUNCHER's load-bearing structure (the fixed prefix and
    // the post-`-extra` tail), independent of whether an Elixir install is
    // discoverable in the test environment. The `-elixir_root`/`-pa` pair is
    // present only when `discover_elixir_root` finds an install, so the tests
    // anchor on the install-independent invariants: the `-noshell -boot
    // no_dot_erlang` head, the `-s elixir start_cli` (elixir) / `-user elixir`
    // (iex) dispatch, and the user args reaching `init:get_plain_arguments/0`
    // verbatim after `-extra`.

    #[test]
    fn elixir_root_lib_keeps_the_bin_dotdot_lib_shape() {
        // The `bin/..` prefix is load-bearing: it makes the sibling-app ebins
        // (`eex`, `ex_unit`, ...) join the code path as `.../bin/../lib/<app>/ebin`,
        // so Mix's `compile.all` prune -- `Code.delete_paths/1`, which `Path.expand`s
        // each target to `.../lib/<app>/ebin` before `code:del_path/1` -- cannot
        // string-match and delete `eex` (not in Mix's builtin set), exactly as on
        // C BEAM. A bare `<root>/lib` here collapses the stored and expanded forms
        // together, letting Mix wrongly prune `eex/ebin` and break `mix release`.
        // Regression guard for the `mix release` -> `EEx.Engine` divergence.
        let lib = elixir_root_lib(Path::new("/opt/elixir"));
        assert_eq!(
            lib,
            Path::new("/opt/elixir/bin/../lib"),
            "elixir_root_lib must mirror bin/elixir's $SCRIPT_PATH/../lib; the \
             un-expanded `bin/..` is what keeps eex on the path under Mix's prune"
        );
        // Specifically NOT the expanded form -- that is the bug shape.
        assert_ne!(lib, Path::new("/opt/elixir/lib"));
    }

    #[test]
    fn elixir_erl_flags_head_is_noshell_no_dot_erlang_boot() {
        // The application_controller prerequisite: `-boot no_dot_erlang` brings
        // kernel up before `application:ensure_all_started(elixir)` runs.
        let flags = elixir_erl_flags(vec!["-e".into(), "IO.puts(:ok)".into()]);
        assert_eq!(flags[0], "-noshell");
        assert_eq!(flags[1], "-boot");
        assert_eq!(flags[2], "no_dot_erlang");
    }

    #[test]
    fn explicit_minimal_bundle_never_emits_the_compiled_elixir_root() {
        assert!(crate::embedded_elixir::embedded_elixir().is_some());
        let flags = elixir_erl_flags_for_bundle(
            vec!["-e".into(), "IO.puts(:should_not_run)".into()],
            &RuntimeBundle::minimal(ApplicationBundle::empty()),
        );
        assert!(
            flags
                .iter()
                .all(|flag| !flag.contains(dreamvm_code_server::EMBEDDED_ELIXIR_ROOT)),
            "minimal launcher leaked the compiled Elixir archive: {flags:?}"
        );
    }

    #[test]
    fn elixir_erl_flags_dispatches_start_cli() {
        let flags = elixir_erl_flags(vec![]);
        // `-s elixir start_cli` must immediately precede `-extra`.
        let extra = flags.iter().position(|f| f == "-extra").unwrap();
        assert_eq!(&flags[extra - 3..extra], &["-s", "elixir", "start_cli"]);
    }

    #[test]
    fn elixir_erl_flags_user_args_after_extra_unmangled() {
        // Elixir CLI args (incl. hyphenated) reach init:get_plain_arguments/0
        // verbatim -- they are NOT interpreted as emulator flags.
        let flags = elixir_erl_flags(vec!["-e".into(), "IO.puts(:ok)".into()]);
        let extra = flags.iter().position(|f| f == "-extra").unwrap();
        assert_eq!(&flags[extra + 1..], &["-e", "IO.puts(:ok)"]);
    }

    #[test]
    fn pipe_to_is_extracted_only_from_the_elixir_launcher_prefix() {
        let args = v(&[
            "--name",
            "node@host",
            "--pipe-to",
            "/pipes",
            "/logs",
            "-e",
            "IO.puts(:ok)",
        ]);
        assert_eq!(
            extract_pipe_to(&args).unwrap(),
            Some(PipeToRequest {
                pipe_dir: PathBuf::from("/pipes"),
                log_dir: PathBuf::from("/logs"),
                child_args: v(&["--name", "node@host", "-e", "IO.puts(:ok)"]),
            })
        );

        let script_args = v(&["script.exs", "--pipe-to", "/pipes", "/logs"]);
        assert_eq!(extract_pipe_to(&script_args).unwrap(), None);
        let task_args = v(&["-S", "mix", "--pipe-to", "/pipes", "/logs"]);
        assert_eq!(extract_pipe_to(&task_args).unwrap(), None);
    }

    #[test]
    fn last_pipe_to_request_wins_and_all_launcher_occurrences_are_removed() {
        let args = v(&[
            "--pipe-to",
            "/old-pipes",
            "/old-logs",
            "--pipe-to",
            "/pipes",
            "/logs",
            "--no-halt",
        ]);
        let request = extract_pipe_to(&args).unwrap().unwrap();
        assert_eq!(request.pipe_dir, Path::new("/pipes"));
        assert_eq!(request.log_dir, Path::new("/logs"));
        assert_eq!(request.child_args, v(&["--no-halt"]));
    }

    #[test]
    fn pipe_to_directory_operands_cannot_be_switches() {
        assert_eq!(
            extract_pipe_to(&v(&["--pipe-to", "--bad", "/logs"])),
            Err("--pipe-to PIPEDIR cannot be a switch")
        );
        assert_eq!(
            extract_pipe_to(&v(&["--pipe-to", "/pipes", "--bad"])),
            Err("--pipe-to LOGDIR cannot be a switch")
        );
    }

    #[test]
    fn elixirc_erl_flags_prepends_elixirc_mode_word_after_extra() {
        // `bin/elixirc` is `elixir +elixirc "$@"`: the `+elixirc` mode word is the
        // first plain arg past `-extra`, ahead of the user's compiler switches.
        // Verified against `ELIXIR_CLI_DRY_RUN=1 elixirc -o /tmp/out foo.ex`:
        //   ... -s elixir start_cli -extra +elixirc -o /tmp/out foo.ex
        let flags = elixirc_erl_flags(vec!["-o".into(), "ebin".into(), "foo.ex".into()]);
        // Same emulator prefix as `elixir` (it IS `elixir +elixirc`).
        assert_eq!(flags[0], "-noshell");
        assert_eq!(flags[1], "-boot");
        assert_eq!(flags[2], "no_dot_erlang");
        let extra = flags.iter().position(|f| f == "-extra").unwrap();
        assert_eq!(&flags[extra - 3..extra], &["-s", "elixir", "start_cli"]);
        assert_eq!(&flags[extra + 1..], &["+elixirc", "-o", "ebin", "foo.ex"]);
    }

    #[test]
    fn elixirc_erl_flags_is_elixir_flags_with_elixirc_prepended() {
        // The canonical definition: `elixirc <args>` == `elixir +elixirc <args>`.
        let args = vec!["-o".into(), "ebin".into(), "foo.ex".into()];
        let via_elixirc = elixirc_erl_flags(args.clone());
        let mut elixir_args = vec!["+elixirc".to_string()];
        elixir_args.extend(args);
        let via_elixir = elixir_erl_flags(elixir_args);
        assert_eq!(via_elixirc, via_elixir);
    }

    #[test]
    fn iex_erl_flags_uses_user_elixir_not_start_cli() {
        // iex installs Elixir's user process (`-user elixir`) and drives IEx via
        // the `+iex` plain-arg; it does NOT prepend `-s elixir start_cli` (that
        // is the non-interactive `elixir` path).
        let flags = iex_erl_flags(vec![]);
        assert!(flags.windows(2).any(|w| w == ["-user", "elixir"]));
        assert!(
            !flags.windows(3).any(|w| w == ["-s", "elixir", "start_cli"]),
            "iex must not use the start_cli dispatch"
        );
        // `--no-halt +iex` land after `-extra` as plain args the CLI reads.
        let extra = flags.iter().position(|f| f == "-extra").unwrap();
        assert_eq!(&flags[extra + 1..extra + 3], &["--no-halt", "+iex"]);
    }

    #[test]
    fn iex_erl_flags_head_is_noshell_no_dot_erlang_boot() {
        let flags = iex_erl_flags(vec![]);
        assert_eq!(flags[0], "-noshell");
        assert_eq!(flags[1], "-boot");
        assert_eq!(flags[2], "no_dot_erlang");
    }

    // -- mix launcher flag assembly --
    //
    // `mix` evaluates the one-line `bin/mix` body directly and forwards the
    // user arguments after `--`. It must not recursively search PATH for mix.

    #[test]
    fn mix_is_not_a_passthrough_shim_name() {
        // `mix` dispatches via a dedicated launcher (`mix_erl_flags`), not the
        // pass-through `OTP_SHIM_NAMES` set -- it prepends the elixir flag
        // prefix with the Mix.CLI entry point ahead of the user's args.
        assert!(!OTP_SHIM_NAMES.contains(&"mix"));
    }

    #[test]
    fn mix_erl_flags_head_is_noshell_no_dot_erlang_boot() {
        // `mix` inherits the elixir head: `-noshell -boot no_dot_erlang`.
        let flags = mix_erl_flags(vec!["test".into()]);
        assert_eq!(flags[0], "-noshell");
        assert_eq!(flags[1], "-boot");
        assert_eq!(flags[2], "no_dot_erlang");
    }

    #[test]
    fn mix_erl_flags_dispatches_start_cli() {
        // `mix` uses `start_cli` (not `-user elixir`).
        let flags = mix_erl_flags(vec![]);
        let extra = flags.iter().position(|f| f == "-extra").unwrap();
        assert_eq!(&flags[extra - 3..extra], &["-s", "elixir", "start_cli"]);
    }

    #[test]
    fn mix_erl_flags_injects_mix_cli_before_user_args() {
        // The direct entry point and separator appear immediately after
        // `-extra` and before the user's Mix subcommand.
        let flags = mix_erl_flags(vec!["test".into()]);
        let extra = flags.iter().position(|f| f == "-extra").unwrap();
        assert_eq!(
            &flags[extra + 1..extra + 4],
            &["-e", "Mix.CLI.main()", "--"]
        );
        assert_eq!(flags[extra + 4], "test");
    }

    #[test]
    fn mix_erl_flags_user_args_forwarded_verbatim() {
        // The user's Mix args reach `init:get_plain_arguments/0` unchanged after
        // the injected direct entry point and separator.
        let flags = mix_erl_flags(vec!["deps.get".into(), "--force".into()]);
        let extra = flags.iter().position(|f| f == "-extra").unwrap();
        assert_eq!(
            &flags[extra + 1..],
            &["-e", "Mix.CLI.main()", "--", "deps.get", "--force"]
        );
    }

    #[test]
    fn mix_erl_flags_empty_user_args() {
        // Bare `mix` calls Mix.CLI with an empty System.argv list.
        let flags = mix_erl_flags(vec![]);
        let extra = flags.iter().position(|f| f == "-extra").unwrap();
        assert_eq!(&flags[extra + 1..], &["-e", "Mix.CLI.main()", "--"]);
    }

    #[test]
    fn mix_erl_flags_matches_elixir_eval_of_mix_cli() {
        // `mix_erl_flags(args)` must be byte-equivalent to
        // `elixir_erl_flags(["-e", "Mix.CLI.main()", "--"] + args)`.
        let user_args = vec!["compile".to_string(), "--warnings-as-errors".to_string()];
        let via_mix = mix_erl_flags(user_args.clone());
        let mut elixir_args = vec![
            "-e".to_string(),
            "Mix.CLI.main()".to_string(),
            "--".to_string(),
        ];
        elixir_args.extend(user_args);
        let via_elixir = elixir_erl_flags(elixir_args);
        assert_eq!(via_mix, via_elixir);
    }

    // -- CB-3: bin/elixir launcher distribution-flag translation --
    //
    // The `bin/elixir` shell launcher translates `--name`/`--sname`/`--cookie`/
    // `--erl`/... into Erlang emulator flags emitted BEFORE `-extra`; the rest
    // of the user's args stay after `-extra`. Every expectation below is the
    // exact `ELIXIR_CLI_DRY_RUN=1 elixir ...` output (sans the `erl -noshell
    // -elixir_root .. -pa ..` prefix), verified against the real launcher.

    /// The slice between `-extra`'s predecessors and `-extra` itself: every erl
    /// flag the launcher emitted before `-extra`, with the fixed
    /// `-s elixir start_cli` dispatch (when present) stripped so a test can
    /// assert purely on the *translated* flags.
    fn erl_pre_of(flags: &[String]) -> Vec<String> {
        let extra = flags.iter().position(|f| f == "-extra").unwrap();
        let dispatch = flags
            .windows(3)
            .position(|w| w == ["-s", "elixir", "start_cli"]);
        let start = match dispatch {
            Some(p) => p + 3,
            None => {
                // iex MODE: pre-flags begin right after the `-user elixir` pair.
                flags
                    .windows(2)
                    .position(|w| w == ["-user", "elixir"])
                    .map(|p| p + 2)
                    .unwrap_or(0)
            }
        };
        flags[start..extra].to_vec()
    }

    fn elixir_post_of(flags: &[String]) -> Vec<String> {
        let extra = flags.iter().position(|f| f == "-extra").unwrap();
        flags[extra + 1..].to_vec()
    }

    #[test]
    fn elixir_name_cookie_translate_to_erl_flags_before_extra() {
        // ELIXIR_CLI_DRY_RUN: --name X --cookie C  ->  -name X -setcookie C
        // BEFORE -extra; the -e payload stays after.
        let flags = elixir_erl_flags(vec![
            "--name".into(),
            "x@127.0.0.1".into(),
            "--cookie".into(),
            "ck".into(),
            "-e".into(),
            "code".into(),
        ]);
        assert_eq!(
            erl_pre_of(&flags),
            vec!["-name", "x@127.0.0.1", "-setcookie", "ck"]
        );
        assert_eq!(elixir_post_of(&flags), vec!["-e", "code"]);
    }

    #[test]
    fn elixir_sname_translates_and_strips_one_dash() {
        // --sname bar -> -sname bar
        let flags = elixir_erl_flags(vec![
            "--sname".into(),
            "bar".into(),
            "-e".into(),
            "x".into(),
        ]);
        assert_eq!(erl_pre_of(&flags), vec!["-sname", "bar"]);
        assert_eq!(elixir_post_of(&flags), vec!["-e", "x"]);
    }

    #[test]
    fn elixir_erl_passthrough_precedes_erl_set_bucket() {
        // --erl "FLAGS" splices verbatim and, per the launcher, the $ERL bucket
        // precedes the erl_set (-name/...) bucket regardless of CLI order.
        // ELIXIR_CLI_DRY_RUN: --name X --erl "-proto_dist inet_tcp"
        //   -> -proto_dist inet_tcp -name X
        let flags = elixir_erl_flags(vec![
            "--name".into(),
            "x@h".into(),
            "--erl".into(),
            "-proto_dist inet_tcp".into(),
            "-e".into(),
            "x".into(),
        ]);
        assert_eq!(
            erl_pre_of(&flags),
            vec!["-proto_dist", "inet_tcp", "-name", "x@h"]
        );
    }

    #[test]
    fn elixir_hidden_vmargs_erlconfig_boot_translate() {
        // ELIXIR_CLI_DRY_RUN: --hidden --vm-args vm.args --erl-config sys.config
        //   --boot myboot  ->  -hidden -args_file vm.args -config sys.config -boot myboot
        let flags = elixir_erl_flags(vec![
            "--hidden".into(),
            "--vm-args".into(),
            "vm.args".into(),
            "--erl-config".into(),
            "sys.config".into(),
            "--boot".into(),
            "myboot".into(),
            "-e".into(),
            "x".into(),
        ]);
        assert_eq!(
            erl_pre_of(&flags),
            vec![
                "-hidden",
                "-args_file",
                "vm.args",
                "-config",
                "sys.config",
                "-boot",
                "myboot"
            ]
        );
    }

    #[test]
    fn elixir_boot_var_translates_with_two_operands() {
        // --boot-var FOO /bar -> -boot_var FOO /bar
        let flags = elixir_erl_flags(vec![
            "--boot-var".into(),
            "FOO".into(),
            "/bar".into(),
            "-e".into(),
            "x".into(),
        ]);
        assert_eq!(erl_pre_of(&flags), vec!["-boot_var", "FOO", "/bar"]);
    }

    #[test]
    fn elixir_logger_reports_translate_only_for_bool() {
        // --logger-otp-reports true --logger-sasl-reports false
        //   -> -logger handle_otp_reports true -logger handle_sasl_reports false
        let flags = elixir_erl_flags(vec![
            "--logger-otp-reports".into(),
            "true".into(),
            "--logger-sasl-reports".into(),
            "false".into(),
            "-e".into(),
            "x".into(),
        ]);
        assert_eq!(
            erl_pre_of(&flags),
            vec![
                "-logger",
                "handle_otp_reports",
                "true",
                "-logger",
                "handle_sasl_reports",
                "false"
            ]
        );
        // A non-bool value emits nothing (the shell guards on true/false).
        let flags2 = elixir_erl_flags(vec![
            "--logger-otp-reports".into(),
            "maybe".into(),
            "-e".into(),
            "x".into(),
        ]);
        assert!(erl_pre_of(&flags2).is_empty());
    }

    #[test]
    fn elixir_pa_pz_stay_after_extra_not_erl_flags() {
        // -pa/-pz are Elixir-side code-path switches (C=2), NOT erl -pa flags:
        // they must land after -extra verbatim.
        let flags = elixir_erl_flags(vec![
            "-pa".into(),
            "/p1".into(),
            "-pz".into(),
            "/p2".into(),
            "script.exs".into(),
        ]);
        assert!(erl_pre_of(&flags).is_empty());
        assert_eq!(
            elixir_post_of(&flags),
            vec!["-pa", "/p1", "-pz", "/p2", "script.exs"]
        );
    }

    #[test]
    fn elixir_positional_first_keeps_trailing_flags_after_extra() {
        // The launcher's `*` default: the first unrecognised token (a script
        // path) terminates parsing -- a trailing --name is then a script arg,
        // NOT a distribution flag. ELIXIR_CLI_DRY_RUN confirms:
        //   foo.exs --name x  ->  -extra foo.exs --name x
        let flags = elixir_erl_flags(vec!["foo.exs".into(), "--name".into(), "x".into()]);
        assert!(erl_pre_of(&flags).is_empty());
        assert_eq!(elixir_post_of(&flags), vec!["foo.exs", "--name", "x"]);
    }

    #[test]
    fn elixir_user_boot_yields_default_no_dot_erlang() {
        // A user --boot suppresses DREAM's injected `-boot no_dot_erlang` so the
        // emulator sees a single boot script (matching OTP, which injects none).
        let flags = elixir_erl_flags(vec![
            "--boot".into(),
            "myboot".into(),
            "-e".into(),
            "x".into(),
        ]);
        let boots: Vec<&String> = flags
            .iter()
            .enumerate()
            .filter(|(i, f)| *f == "-boot" && i + 1 < flags.len())
            .map(|(i, _)| &flags[i + 1])
            .collect();
        assert_eq!(boots, vec!["myboot"], "exactly one -boot, the user's");
        assert!(!flags.iter().any(|f| f == "no_dot_erlang"));
    }

    #[test]
    fn elixir_erl_boot_also_yields_default_no_dot_erlang() {
        // The same yield via --erl "-boot ...".
        let flags = elixir_erl_flags(vec![
            "--erl".into(),
            "-boot mystart".into(),
            "-e".into(),
            "x".into(),
        ]);
        assert!(!flags.iter().any(|f| f == "no_dot_erlang"));
        assert!(flags.windows(2).any(|w| w == ["-boot", "mystart"]));
    }

    #[test]
    fn elixir_no_dist_flags_still_injects_default_boot() {
        // The common case is unchanged: no user boot -> `-boot no_dot_erlang`.
        let flags = elixir_erl_flags(vec!["-e".into(), "x".into()]);
        assert_eq!(&flags[0..3], &["-noshell", "-boot", "no_dot_erlang"]);
    }

    #[test]
    fn iex_sname_translates_before_extra_keeps_iex_tail() {
        // iex --sname x --cookie ck -S mix
        //   -> -user elixir -sname x -setcookie ck -extra
        //      --no-halt +iex -e Mix.CLI.main() --
        let flags = iex_erl_flags(vec![
            "--sname".into(),
            "x".into(),
            "--cookie".into(),
            "ck".into(),
            "-S".into(),
            "mix".into(),
        ]);
        // iex MODE: no start_cli, -user elixir installed, dist flags before -extra.
        assert!(!flags.windows(3).any(|w| w == ["-s", "elixir", "start_cli"]));
        assert!(flags.windows(2).any(|w| w == ["-user", "elixir"]));
        assert_eq!(erl_pre_of(&flags), vec!["-sname", "x", "-setcookie", "ck"]);
        assert_eq!(
            elixir_post_of(&flags),
            vec!["--no-halt", "+iex", "-e", "Mix.CLI.main()", "--"]
        );
    }

    #[test]
    fn elixir_s_mix_runs_the_embedded_mix_entry_point() {
        let flags = elixir_erl_flags(vec![
            "--name".into(),
            "build@host".into(),
            "-S".into(),
            "mix".into(),
            "test".into(),
            "--trace".into(),
        ]);

        assert_eq!(erl_pre_of(&flags), vec!["-name", "build@host"]);
        assert_eq!(
            elixir_post_of(&flags),
            vec!["-e", "Mix.CLI.main()", "--", "test", "--trace"]
        );
    }

    #[test]
    fn elixir_s_only_rewrites_the_bare_mix_launcher() {
        let other_script = elixir_erl_flags(vec!["-S".into(), "project_tool".into(), "arg".into()]);
        assert_eq!(
            elixir_post_of(&other_script),
            vec!["-S", "project_tool", "arg"]
        );

        let after_separator =
            elixir_erl_flags(vec!["--".into(), "-S".into(), "mix".into(), "arg".into()]);
        assert_eq!(
            elixir_post_of(&after_separator),
            vec!["--", "-S", "mix", "arg"]
        );

        let script_argument = elixir_erl_flags(vec![
            "program.exs".into(),
            "-S".into(),
            "mix".into(),
            "arg".into(),
        ]);
        assert_eq!(
            elixir_post_of(&script_argument),
            vec!["program.exs", "-S", "mix", "arg"]
        );
    }

    #[test]
    fn mix_arguments_are_not_reparsed_as_elixir_launcher_flags() {
        // The `--` separator keeps every Mix argument after -extra. A
        // `mix --name x` therefore reaches Mix rather than becoming an
        // emulator distribution flag.
        let flags = mix_erl_flags(vec!["--name".into(), "x".into(), "compile".into()]);
        assert!(erl_pre_of(&flags).is_empty());
        assert_eq!(
            elixir_post_of(&flags),
            vec!["-e", "Mix.CLI.main()", "--", "--name", "x", "compile"]
        );

        // The realistic distributed-mix invocation does translate --name.
        let flags2 = elixir_erl_flags(vec![
            "--name".into(),
            "foo@h".into(),
            "-S".into(),
            "mix".into(),
            "compile".into(),
        ]);
        assert_eq!(erl_pre_of(&flags2), vec!["-name", "foo@h"]);
        assert_eq!(
            elixir_post_of(&flags2),
            vec!["-e", "Mix.CLI.main()", "--", "compile"]
        );
    }

    #[test]
    fn elixirc_name_translates_keeps_elixirc_mode_word() {
        // elixirc --name X foo.ex -> -name X before -extra; +elixirc foo.ex after.
        let flags = elixirc_erl_flags(vec!["--name".into(), "x@h".into(), "foo.ex".into()]);
        assert_eq!(erl_pre_of(&flags), vec!["-name", "x@h"]);
        assert_eq!(elixir_post_of(&flags), vec!["+elixirc", "foo.ex"]);
    }

    // -- arg parser (pre-existing tests) --

    use dreamvm::Term;
    use dreamvm_atom_table::AtomTable;

    /// Convenience: parse a single term arg with a one-off table.
    ///
    /// Tests that exercise a single term in isolation can use this; tests that
    /// verify cross-call atom sharing must create their own shared table and
    /// call `parse_term_arg` directly.
    fn parse_one(s: &str) -> Result<Term, String> {
        parse_term_arg(s, &AtomTable::default())
    }

    #[test]
    fn parse_integer_positive() {
        let t = parse_one("42").unwrap();
        assert_eq!(t, Term::from(42i64));
    }

    #[test]
    fn parse_integer_negative() {
        let t = parse_one("-1").unwrap();
        assert_eq!(t, Term::from(-1i64));
    }

    #[test]
    fn parse_integer_zero() {
        let t = parse_one("0").unwrap();
        assert_eq!(t, Term::from(0i64));
    }

    #[test]
    fn parse_nil() {
        let t = parse_one("[]").unwrap();
        assert_eq!(t, Term::nil());
    }

    #[test]
    fn parse_list_of_integers() {
        let t = parse_one("[1,2,3]").unwrap();
        let expected = Term::cons(
            Term::from(1i64),
            Term::cons(Term::from(2i64), Term::cons(Term::from(3i64), Term::nil())),
        );
        assert_eq!(t, expected);
    }

    #[test]
    fn parse_empty_tuple() {
        let t = parse_one("{}").unwrap();
        assert_eq!(t, Term::tuple(Vec::new()));
    }

    #[test]
    fn parse_tuple_with_elements() {
        let t = parse_one("{1,2}").unwrap();
        assert_eq!(t, Term::tuple(vec![Term::from(1i64), Term::from(2i64)]));
    }

    /// Regression: a comma inside a quoted atom is part of the atom name, not
    /// an element separator. `{'a,b'}` is a 1-tuple holding the atom `'a,b'`.
    ///
    /// Before the fix, `split_elements` tracked only bracket depth and split
    /// on the inner comma, producing the fragments `'a` and `b'` -- both of
    /// which fail to parse as terms, so the whole literal was rejected.
    #[test]
    fn parse_tuple_with_quoted_atom_containing_comma() {
        let table = AtomTable::default();
        let t = parse_term_arg("{'a,b'}", &table).unwrap();
        let expected_atom = table.intern("a,b").unwrap();
        assert_eq!(t, Term::tuple(vec![Term::atom_indexed(expected_atom)]));
    }

    /// A quoted atom holding a comma sits correctly alongside other elements:
    /// `['a,b', ok]` is a two-element list, not three fragments.
    #[test]
    fn parse_list_with_quoted_atom_containing_comma() {
        let table = AtomTable::default();
        let t = parse_term_arg("['a,b', ok]", &table).unwrap();
        let comma_atom = table.intern("a,b").unwrap();
        let ok_atom = table.intern("ok").unwrap();
        let expected = Term::cons(
            Term::atom_indexed(comma_atom),
            Term::cons(Term::atom_indexed(ok_atom), Term::nil()),
        );
        assert_eq!(t, expected);
    }

    #[test]
    fn parse_mfa_valid() {
        let (m, f, a) = parse_mfa("factorial:fact/1").unwrap();
        assert_eq!(m, "factorial");
        assert_eq!(f, "fact");
        assert_eq!(a, 1);
    }

    #[test]
    fn parse_mfa_missing_colon() {
        assert!(parse_mfa("factorialfact/1").is_err());
    }

    #[test]
    fn parse_mfa_missing_slash() {
        assert!(parse_mfa("factorial:fact").is_err());
    }

    #[test]
    fn parse_mfa_bad_arity() {
        assert!(parse_mfa("factorial:fact/xyz").is_err());
    }

    #[test]
    fn parse_unquoted_atom_ok() {
        let t = parse_one("ok").unwrap();
        assert!(matches!(t.view(), ReprView::Atom(_)));
    }

    #[test]
    fn parse_quoted_atom() {
        let t = parse_one("'My Atom'").unwrap();
        assert!(matches!(t.view(), ReprView::Atom(_)));
    }

    /// Regression: atoms minted across separate `parse_term_arg` calls on a
    /// shared table must produce the same `AtomIndex` for the same name.
    ///
    /// Before the fix, `make_atom_term` created a fresh `AtomTable` on every
    /// call, so the index for `ok` in call A was from a different table than
    /// the index for `ok` in call B -- they appeared unequal even though they
    /// represented the same atom.  With the shared-table fix, both calls hit
    /// the same intern map and return an identical index.
    #[test]
    fn shared_atom_table_atoms_equal_across_calls() {
        let table = AtomTable::default();
        let ok_a = parse_term_arg("ok", &table).unwrap();
        let ok_b = parse_term_arg("ok", &table).unwrap();
        // Same atom name through the same table: indices must be identical.
        assert_eq!(
            ok_a, ok_b,
            "atom `ok` minted in two parse_term_arg calls must have the same index \
             when both calls share the same AtomTable"
        );
    }

    // -- IrAtomLowerer malformed-input handling (L6) --

    /// `IrAtomLowerer::try_lower_atom` returns a typed `IrError::AtomLowering`
    /// (not a panic) when the backing atom table is at its cap. The IR-lowering
    /// pass calls only `try_lower_atom`, so `cmd_inspect_ir` degrades a
    /// pathological `.beam` to a clean load error instead of crashing.
    ///
    /// resilience.md: the loader / user-bytecode path is a format boundary --
    /// a typed error beats a panic.
    #[test]
    fn ir_atom_lowerer_try_lower_atom_caps_to_typed_error() {
        use dreamvm_ir::{AtomLowerer, IrError};

        // A cap of 1 holds exactly one atom; the second distinct atom overflows.
        let table = AtomTable::new(1);
        let lowerer = IrAtomLowerer(&table);

        let first = erly_symbols::Atom::from_utf8(b"first").expect("valid atom");
        assert!(
            lowerer.try_lower_atom(&first).is_ok(),
            "first atom must intern within the cap"
        );

        let second = erly_symbols::Atom::from_utf8(b"second").expect("valid atom");
        let err = lowerer
            .try_lower_atom(&second)
            .expect_err("a distinct atom past the cap must error, not panic");
        assert!(
            matches!(err, IrError::AtomLowering { .. }),
            "overflow must surface as IrError::AtomLowering, got {err:?}"
        );
    }
}
