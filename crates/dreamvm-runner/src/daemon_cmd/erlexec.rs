//! The `erlexec` launcher grammar: args files, mode flags and compat-flag support.

use std::ffi::{OsStr, OsString};

use dreamvm_host_runtime::config::{
    FlagSupport, launcher_operand_count, launcher_operand_missing, vm_flag_support,
};

use super::*;

/// Print a launcher refusal with OTP's `error: ` prefix and return the
/// `erlexec` exit code it carries. Each refusal keeps its own source; this is
/// only the shared terminal projection.
fn report_launcher_error(error: DaemonError) -> u8 {
    eprintln!("error: {}", error.message);
    error.code
}

/// Read an `erl` command line with its environment sources, and refuse flags
/// DREAM does not support.
pub(crate) fn prepare_erlexec_args(
    tool: &str,
    command_line: Vec<OsString>,
) -> Result<LaunchText, std::process::ExitCode> {
    LaunchStream::read(command_line, |name| std::env::var_os(name))
        .and_then(LaunchStream::into_text)
        .and_then(|mut text| {
            text.tokens = normalize_erlexec_mode_flags(text.tokens).0;
            check_compat_flag_support(tool, &text.tokens)?;
            Ok(text)
        })
        .map_err(|error| std::process::ExitCode::from(report_launcher_error(error)))
}

/// Flag variables OTP reads before the command line, in order. The first is
/// reserved for OTP's own use and names the release.
const LEADING_FLAG_VARS: [&str; 2] = ["ERL_OTP29_FLAGS", "ERL_AFLAGS"];
/// Flag variables OTP reads after the command line, in order.
const TRAILING_FLAG_VARS: [&str; 2] = ["ERL_FLAGS", "ERL_ZFLAGS"];

/// An `erl` launch as `erlexec` orders it (`initial_argv_massage`), with every
/// argument's bytes intact.
#[derive(Default)]
pub(super) struct LaunchStream {
    /// Flags from every source. A `--` ends each source, so a flag at the end of
    /// one cannot take its operand from the next.
    ordinary: Vec<OsString>,
    /// What followed `-extra` in each source.
    extra: Vec<OsString>,
    /// What followed `-S` on the command line. `-S` in a flag variable or an
    /// args file is an ordinary flag.
    terminal_s: Option<Vec<OsString>>,
}

/// A [`LaunchStream`] as the text tokens DREAM's flag parsers read.
#[derive(Default)]
pub(crate) struct LaunchText {
    pub(super) tokens: Vec<String>,
    /// `-env` assignments that are not UTF-8.
    pub(super) native_env: Vec<(OsString, OsString)>,
}

impl LaunchStream {
    /// Combine `command_line` with the flag variables `variable` returns.
    pub(super) fn read(
        command_line: Vec<OsString>,
        variable: impl Fn(&str) -> Option<OsString>,
    ) -> Result<Self, DaemonError> {
        let mut stream = Self::default();
        let read_variables = |stream: &mut Self, names: [&str; 2]| {
            for name in names {
                if let Some(value) = variable(name) {
                    let tokens = native_tokens(value.as_encoded_bytes(), false)
                        .map_err(|error| DaemonError::usage(format!("{name} {error}")))?;
                    stream.push_source(tokens, false)?;
                }
            }
            Ok::<_, DaemonError>(())
        };
        read_variables(&mut stream, LEADING_FLAG_VARS)?;
        stream.push_source(command_line, true)?;
        read_variables(&mut stream, TRAILING_FLAG_VARS)?;
        Ok(stream)
    }

    /// The flags of an args file, and of those it names.
    pub(super) fn read_file(path: &Path) -> Result<Self, DaemonError> {
        let mut stream = Self::default();
        stream.push_args_file(path, &mut Vec::new())?;
        Ok(stream)
    }

    fn push_source(
        &mut self,
        tokens: Vec<OsString>,
        command_line: bool,
    ) -> Result<(), DaemonError> {
        if tokens.is_empty() {
            return Ok(());
        }
        let mut tokens = tokens.into_iter();
        while let Some(token) = tokens.next() {
            match token.to_str() {
                Some("-args_file") => {
                    let path = tokens.next().ok_or_else(|| {
                        DaemonError::usage("-args_file requires a filename in the same flag source")
                    })?;
                    self.push_args_file(Path::new(&path), &mut Vec::new())?;
                }
                Some("-extra") => self.extra.extend(tokens.by_ref()),
                Some("-S") if command_line => self.terminal_s = Some(tokens.by_ref().collect()),
                // A vector another launcher already ordered.
                Some("++S") if command_line => {
                    let literal = |token| if token == "\\--" { "--".into() } else { token };
                    self.terminal_s = Some(tokens.by_ref().map(literal).collect());
                }
                _ => self.ordinary.push(token),
            }
        }
        self.ordinary.push("--".into());
        Ok(())
    }

    /// Append the flags of the args file at `path`. `open` holds the files being
    /// read. Every filename is relative to the launcher's working directory.
    fn push_args_file(&mut self, path: &Path, open: &mut Vec<PathBuf>) -> Result<(), DaemonError> {
        let shown = path.display();
        if open.len() >= MAX_ERLEXEC_ARGS_FILE_DEPTH {
            return Err(DaemonError::usage(format!(
                "-args_file nesting exceeds {MAX_ERLEXEC_ARGS_FILE_DEPTH} files at {shown}"
            )));
        }
        let canonical = path
            .canonicalize()
            .map_err(|error| DaemonError::usage(format!("cannot open {shown}: {error}")))?;
        if open.contains(&canonical) {
            return Err(DaemonError::usage(format!(
                "recursive -args_file include cycle detected at {shown}"
            )));
        }
        open.push(canonical);
        let bytes = std::fs::read(path)
            .map_err(|error| DaemonError::usage(format!("cannot read {shown}: {error}")))?;
        let tokens = native_tokens(&bytes, true)
            .map_err(|error| DaemonError::usage(format!("{shown} {error}")))?;

        let mut ends_source = !tokens.is_empty();
        let mut tokens = tokens.into_iter();
        while let Some(token) = tokens.next() {
            if token == "-args_file" {
                let nested = tokens.next().ok_or_else(|| {
                    DaemonError::usage(format!(
                        "{shown}: missing filename for -args_file (-args_file requires a filename)"
                    ))
                })?;
                self.push_args_file(Path::new(&nested), open)?;
            } else if token == "-extra" {
                self.extra.extend(tokens.by_ref());
                ends_source = false;
            } else {
                self.ordinary.push(token);
            }
        }
        if ends_source {
            self.ordinary.push("--".into());
        }
        open.pop();
        Ok(())
    }

    /// The stream as one vector of text: the flags, `-extra` and its arguments,
    /// then `++S` and its arguments. `init` reads `\--` there as a literal `--`.
    ///
    /// The guest boots from text, so an argument of the program that is not UTF-8
    /// keeps its valid parts. A flag's value has to be exact: one that is not
    /// UTF-8 is an error, except for `-env`, which the host applies itself.
    pub(super) fn into_text(self) -> Result<LaunchText, DaemonError> {
        let lossy = |token: OsString| token.to_string_lossy().into_owned();
        let shown: Vec<String> = self.ordinary.iter().cloned().map(lossy).collect();
        let mut text = LaunchText::default();
        let mut flag = "erl";
        let mut at = 0;
        while at < shown.len() {
            let end = at + 1 + launcher_operand_count(&shown, at);
            let exact = self.ordinary[at..end].iter().all(|t| t.to_str().is_some());
            if let ("-env", [name, value]) = (shown[at].as_str(), &self.ordinary[at + 1..end]) {
                validate_env_assignment(name, value)?;
                text.native_env.retain(|(earlier, _)| earlier != name);
                if !exact {
                    text.native_env.push((name.clone(), value.clone()));
                    at = end;
                    continue;
                }
            }
            if self.ordinary[at].to_str().is_some_and(is_erl_flag_token) {
                flag = &shown[at];
            }
            if !exact {
                return Err(DaemonError::usage(format!(
                    "an argument after '{flag}' is not valid UTF-8"
                )));
            }
            text.tokens.extend_from_slice(&shown[at..end]);
            at = end;
        }
        if !self.extra.is_empty() {
            text.tokens.push("-extra".to_owned());
            text.tokens.extend(self.extra.into_iter().map(lossy));
        }
        if let Some(arguments) = self.terminal_s {
            text.tokens.push("++S".to_owned());
            text.tokens.extend(arguments.into_iter().map(|argument| {
                if argument == "--" {
                    "\\--".to_owned()
                } else {
                    lossy(argument)
                }
            }));
        }
        Ok(text)
    }
}

/// Split flag text into arguments without changing their bytes.
fn native_tokens(
    bytes: &[u8],
    allow_comments: bool,
) -> Result<Vec<OsString>, erly_release::config::VmArgsError> {
    #[cfg(unix)]
    let native = <OsString as std::os::unix::ffi::OsStringExt>::from_vec;
    // Windows arguments are UTF-16, which a flag file cannot hold.
    #[cfg(not(unix))]
    let native = |token: Vec<u8>| OsString::from(String::from_utf8_lossy(&token).into_owned());
    let tokens = erly_release::config::tokenize_erlexec_bytes(bytes, allow_comments)?;
    Ok(tokens.into_iter().map(native).collect())
}

const MAX_ERLEXEC_ARGS_FILE_DEPTH: usize = 128;

fn validate_env_assignment(name: &OsStr, value: &OsStr) -> Result<(), DaemonError> {
    let name = name.as_encoded_bytes();
    if name.is_empty() || name.contains(&b'=') || name.contains(&0) {
        return Err(DaemonError::usage(
            "-env requires a non-empty environment name without '=' or NUL",
        ));
    }
    if value.as_encoded_bytes().contains(&0) {
        return Err(DaemonError::usage("-env value cannot contain a NUL byte"));
    }
    Ok(())
}

/// Apply the erlexec front-end options that select process state before boot.
///
/// The real launcher consumes `-env`, `-emu_type`, `-emu_flavor`, and `-epmd`
/// before starting the emulator; they are not visible through
/// `init:get_arguments/0`. `-start_epmd` is also consumed there, but its
/// original tokens are forwarded to the emulator and appear as the
/// `start_epmd` argument of `init:get_arguments/0`. Preserve every other
/// token and stop interpreting options at `-extra`, where values belong to
/// the program.
pub(super) struct ErlexecFrontend {
    pub(super) flags: Vec<String>,
    pub(super) environment: Vec<String>,
    pub(super) epmd_mode: Option<&'static str>,
    pub(super) epmd_start_command: Option<String>,
}

pub(super) fn extract_erlexec_frontend_flags(
    tokens: Vec<String>,
) -> Result<ErlexecFrontend, DaemonError> {
    validate_emulator_selection(&tokens).map_err(DaemonError::usage)?;
    let epmd_mode = parse_start_epmd(&tokens).map_err(DaemonError::usage)?;
    let epmd_start_command = parse_epmd_start_command(&tokens).map_err(DaemonError::usage)?;

    let mut flags = Vec::with_capacity(tokens.len());
    let mut assignments = Vec::new();
    let mut i = 0;

    while i < tokens.len() {
        if tokens[i] == "-extra" {
            flags.extend(tokens[i..].iter().cloned());
            break;
        }
        if tokens[i] == "++S" {
            // Keep the internal spelling until init-action collection. A
            // literal `-S` from ERL_AFLAGS/ERL_FLAGS/ERL_ZFLAGS or an args
            // file is separated by `--` and remains an ordinary init flag.
            flags.push("++S".to_owned());
            flags.extend(tokens[i + 1..].iter().cloned());
            break;
        }
        if tokens[i] == "-env" {
            let (Some(name), Some(value)) = (
                erlexec_operand(&tokens, i + 1),
                erlexec_operand(&tokens, i + 2),
            ) else {
                return Err(DaemonError::usage("-env requires NAME and VALUE"));
            };
            validate_env_assignment(name.as_ref(), value.as_ref())?;
            assignments.push(format!("{name}={value}"));
            i += 3;
            continue;
        }
        if matches!(tokens[i].as_str(), "-emu_type" | "-emu_flavor") {
            // Validation above proved that the positional value exists and
            // names DREAM's sole emulator variant.
            i += 2;
            continue;
        }
        if tokens[i] == "-epmd" {
            // Parsing above proved that the positional command exists. Like
            // erlexec, consume it at the launcher boundary rather than
            // exposing it through init:get_arguments/0.
            i += 2;
            continue;
        }

        let end = i + 1 + launcher_operand_count(&tokens, i);
        flags.extend(tokens[i..end].iter().cloned());
        i = end;
    }

    Ok(ErlexecFrontend {
        flags,
        environment: assignments,
        epmd_mode,
        epmd_start_command,
    })
}

/// Return the last custom EPMD startup command selected before `-extra`.
///
/// OTP passes this string to `system(3)` on Unix when a named node needs EPMD.
/// It is intentionally one positional value: callers that need arguments or
/// shell operators quote the complete command as one launcher argument.
pub(super) fn parse_epmd_start_command(tokens: &[String]) -> Result<Option<String>, String> {
    let mut command = None;
    let mut i = 0;

    while i < tokens.len() {
        let token = tokens[i].as_str();
        if matches!(token, "-extra" | "++S") {
            break;
        }
        if token == "-epmd" {
            let value = erlexec_operand(tokens, i + 1)
                .ok_or_else(|| "flag '-epmd' requires a command".to_owned())?;
            command = Some(value.clone());
        }
        i += 1 + launcher_operand_count(tokens, i);
    }

    Ok(command)
}

/// Translate erlexec's daemon-start switch to DREAM's EPMD ownership policy.
///
/// `true` keeps the normal first-node-starts behavior (`auto`); `false`
/// requires an already-running external daemon. As in OTP, the last occurrence
/// wins and the spelling is a lowercase boolean.
pub(super) fn parse_start_epmd(tokens: &[String]) -> Result<Option<&'static str>, String> {
    let mut mode = None;
    let mut i = 0;

    while i < tokens.len() {
        let token = tokens[i].as_str();
        if matches!(token, "-extra" | "++S") {
            break;
        }
        if token == "-start_epmd" {
            mode = Some(match erlexec_operand(tokens, i + 1).map(String::as_str) {
                Some("true") => "auto",
                Some("false") => "external",
                Some(value) => {
                    return Err(format!(
                        "flag '-start_epmd' expects true or false, got '{value}'"
                    ));
                }
                None => return Err("flag '-start_epmd' requires true or false".to_owned()),
            });
        }
        i += 1 + launcher_operand_count(tokens, i);
    }

    Ok(mode)
}

/// Validate the erlexec executable-selection pair against DREAM's current
/// emulator.
///
/// OTP appends these values to the `beam` executable name. The pinned release
/// ships `beam.smp`, with `opt` represented by the absence of a type suffix.
/// DREAM has one SMP-capable executable per Cargo build. Its type is `debug`
/// when Rust assertions are compiled in and `opt` otherwise, matching the
/// value that executable reports through `system_info(emu_type)`. Other values
/// must stay loud because they request a different executable.
pub(super) fn validate_emulator_selection(tokens: &[String]) -> Result<(), String> {
    let mut emu_type = dreamvm_host_runtime::config::compiled_emulator_type();
    let mut emu_flavor = "smp";
    let mut i = 0;

    while i < tokens.len() {
        let token = tokens[i].as_str();
        if matches!(token, "-extra" | "++S") {
            break;
        }
        if matches!(token, "-emu_type" | "-emu_flavor") {
            let Some(value) = erlexec_operand(tokens, i + 1) else {
                return Err(format!("flag '{token}' requires a value"));
            };
            if token == "-emu_type" {
                emu_type = value;
            } else {
                emu_flavor = value;
            }
        }
        i += 1 + launcher_operand_count(tokens, i);
    }

    let current_type = dreamvm_host_runtime::config::compiled_emulator_type();
    if emu_type == current_type && emu_flavor == "smp" {
        Ok(())
    } else {
        Err(format!(
            "emulator variant '-emu_type {emu_type} -emu_flavor {emu_flavor}' is unavailable; \
             DREAM provides '-emu_type {current_type} -emu_flavor smp'"
        ))
    }
}

pub(super) fn is_erl_flag_token(t: &str) -> bool {
    t.starts_with('-') || t.starts_with('+')
}

pub(super) fn init_shell_value_count(erl_flags: &[String], flag_index: usize) -> usize {
    erl_flags[flag_index + 1..]
        .iter()
        .take_while(|t| !is_erl_flag_token(t))
        .count()
}

/// Expand erlexec's high-level modes into the init actions seen by the VM.
///
/// OTP rewrites `-compile` at the option's position to
/// `-noshell -noinput -s c lc_batch` and continues scanning. It rewrites
/// `-make` to `-noshell -noinput -s make all_or_nothing`, ignores every later
/// command-line token, and appends `-s erlang halt`. Command-line `-S` injects
/// `-noshell` and makes every remaining token an argument to its terminal MFA.
/// `-configfd 0` injects `-noshell -noinput`, as standard input then carries the
/// configuration.
/// Keeping those transformations at the launcher boundary lets boot selection,
/// shell selection, `.erlang`, and `init:get_arguments/0` all observe the same
/// effective flags as OTP.
///
/// The boolean reports whether a rewrite occurred, in which case `dreamvm
/// daemon --shell` starts no shell either.
pub(super) fn normalize_erlexec_mode_flags(tokens: Vec<String>) -> (Vec<String>, bool) {
    let mut flags = Vec::with_capacity(tokens.len() + 7);
    let mut rewritten = false;
    let mut i = 0;
    while i < tokens.len() {
        if tokens[i] == "-extra" {
            flags.extend(tokens[i..].iter().cloned());
            return (flags, rewritten);
        }
        if tokens[i] == "-compile" {
            flags.extend(["-noshell", "-noinput", "-s", "c", "lc_batch"].map(str::to_owned));
            rewritten = true;
            i += 1;
            continue;
        }
        if tokens[i] == "++S" {
            flags.push("-noshell".to_owned());
            flags.extend(tokens[i..].iter().cloned());
            return (flags, true);
        }
        if tokens[i] == "-configfd" && erlexec_operand(&tokens, i + 1).is_some_and(|fd| fd == "0") {
            flags.extend(["-noshell", "-noinput"].map(str::to_owned));
            rewritten = true;
        }
        if tokens[i] == "-make" {
            flags.extend(
                [
                    "-noshell",
                    "-noinput",
                    "-s",
                    "make",
                    "all_or_nothing",
                    "-s",
                    "erlang",
                    "halt",
                ]
                .map(str::to_owned),
            );
            return (flags, true);
        }
        if tokens[i] == "-man" {
            // Unix erlexec replaces itself with `man` as soon as this mode is
            // reached. Its remaining tokens belong to that external command,
            // so later launcher-looking values must not be rewritten.
            flags.extend(tokens[i..].iter().cloned());
            return (flags, rewritten);
        }
        let end = i + 1 + launcher_operand_count(&tokens, i);
        flags.extend(tokens[i..end].iter().cloned());
        i = end;
    }
    (flags, rewritten)
}

/// Run OTP's `erl -man` launcher mode before constructing a VM.
///
/// On Unix, erlexec sets `MANPATH` to the launcher's own `$ROOTDIR/man` and
/// calls `execvp("man", ...)`. Replacing this process matters: the external
/// viewer or its pager owns the terminal, signals, streams, and exit status.
/// A token beginning with `--` terminates the forwarded argv, matching the
/// pinned erlexec's two-byte separator check.
pub(super) fn dispatch_erlexec_man(
    tokens: &[String],
    native_env: &[(OsString, OsString)],
) -> Option<u8> {
    #[cfg(not(unix))]
    let _ = native_env;
    if let Some(i) = erlexec_man_index(tokens) {
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;

            let environment = match erlexec_man_environment(tokens, i) {
                Ok(environment) => environment,
                Err(DaemonError { code, message, .. }) => {
                    eprintln!("error: {message}");
                    return Some(code);
                }
            };
            let args = tokens[i + 1..]
                .iter()
                .take_while(|arg| !arg.starts_with("--"));
            // `exec` never returns on success; its return value is the OS
            // refusal to replace this process. Pinned OTP prints the fixed
            // launcher line without the operating-system cause, and the
            // byte-exact man differential holds that shape.
            let _ = std::process::Command::new("man")
                .args(args)
                .envs(environment)
                .envs(native_env.iter().map(|(name, value)| (name, value)))
                .env("MANPATH", erlexec_man_root().join("man"))
                .exec();
            eprintln!("erlexec: Could not execute the 'man' command.");
            return Some(1);
        }
        #[cfg(not(unix))]
        {
            eprintln!("erlexec: -man not supported on Windows");
            return Some(1);
        }
    }
    None
}

/// Collect erlexec `-env NAME VALUE` assignments that occur before `-man`.
/// They configure the replacement process just as they would have configured
/// the emulator; values after `-man` remain ordinary manual-viewer arguments.
#[cfg(unix)]
pub(super) fn erlexec_man_environment(
    tokens: &[String],
    man_index: usize,
) -> Result<Vec<(String, String)>, DaemonError> {
    let mut assignments = Vec::new();
    let mut i = 0;
    while i < man_index {
        if tokens[i] == "-env" {
            let (Some(name), Some(value)) = (
                erlexec_operand(tokens, i + 1),
                erlexec_operand(tokens, i + 2),
            ) else {
                return Err(DaemonError::usage("-env requires NAME and VALUE"));
            };
            validate_env_assignment(name.as_ref(), value.as_ref())?;
            assignments.push((name.clone(), value.clone()));
            i += 3;
        } else {
            i += 1 + launcher_operand_count(tokens, i);
        }
    }
    Ok(assignments)
}

/// Locate a real `-man` mode while respecting positional launcher values and
/// the terminals beyond which erlexec no longer interprets flags.
pub(super) fn erlexec_man_index(tokens: &[String]) -> Option<usize> {
    let mut i = 0;
    while i < tokens.len() {
        match tokens[i].as_str() {
            "-extra" | "++S" | "-make" => return None,
            "-man" => return Some(i),
            _ => i += 1 + launcher_operand_count(tokens, i),
        }
    }
    None
}

/// Find the disk installation root whose optional `man/` tree belongs to this
/// executable. Runtime archives intentionally contain VM code rather than
/// host manual files, so this must never discover an OTP source or toolchain
/// checkout. Release launchers may provide the same root variables as OTP;
/// otherwise a binary in `ROOT/bin/` uses `ROOT`, and a standalone binary uses
/// its containing directory.
#[cfg(unix)]
pub(super) fn erlexec_man_root() -> PathBuf {
    for name in ["ERL_ROOTDIR", "ROOTDIR", "DREAMVM_RELEASE_ROOT"] {
        if let Some(root) = std::env::var_os(name).filter(|value| !value.is_empty()) {
            return PathBuf::from(root);
        }
    }

    let executable = std::env::current_exe().ok();
    let directory = executable.as_deref().and_then(Path::parent);
    match directory {
        Some(bin) if bin.file_name().is_some_and(|name| name == "bin") => {
            bin.parent().unwrap_or(bin).to_path_buf()
        }
        Some(directory) => directory.to_path_buf(),
        None => PathBuf::from("."),
    }
}

pub(super) fn terminal_s_missing_module(tokens: &[String]) -> bool {
    let mut i = 0;
    while i < tokens.len() {
        if tokens[i] == "-extra" {
            return false;
        }
        if tokens[i] == "++S" {
            return i + 1 == tokens.len();
        }
        i += 1 + launcher_operand_count(tokens, i);
    }
    false
}

/// Return the positional operand at `index`, or `None` when it is absent or is
/// the `--` that separates independent flag sources. erlexec's
/// `NEXT_ARG_CHECK` refuses that separator as a consumed value, so an operand
/// can never be borrowed from the next source.
pub(super) fn erlexec_operand(tokens: &[String], index: usize) -> Option<&String> {
    tokens.get(index).filter(|value| value.as_str() != "--")
}

pub(super) fn erl_shim_sees_flag(erl_flags: &[String], needle: &str) -> bool {
    let mut i = 0;
    while i < erl_flags.len() {
        let tok = erl_flags[i].as_str();
        if matches!(tok, "-extra" | "++S") {
            break;
        }
        if tok == needle {
            return true;
        }
        i += 1 + launcher_operand_count(erl_flags, i);
    }
    false
}

/// Decide whether an argv[0]=`erl` shim invocation boots the interactive
/// shell. OTP's `erl` defaults to a shell; the decision is a fold over the
/// flag list in `user_sup:check_flags/3` -- **last match wins**, and each
/// clause matches only at its exact arity (`{noshell, []}` does not match
/// a `-noshell` that picked up a value token). Verified empirically
/// against OTP 29: `erl -noshell foo`, `erl -noshell -oldshell`, bare
/// `erl -user`, and `erl -extra -noshell` all open a shell.
///
/// Suppressors, after [`normalize_erlexec_mode_flags`] has replaced the modes
/// that `erlexec.c` rewrites into `-noshell`:
///
/// - `-noshell` / `-noinput` (zero values) -- shell suppressed; noinput
///   also disables stdin
/// - `-nouser` (zero values) -- no user process at all
/// - `-user Mod` / `-master Node` (exactly one value) -- custom user
///   program (Elixir's `iex` passes `-user elixir`) / relay to a master
/// - `-oldshell` (zero values) -- re-selects an interactive shell, except
///   when `-detached` appears anywhere (the `keymember(detached, ...)`
///   gate in `user_sup:get_user/1`)
/// - `-detached` -- erlexec injects `-noshell -noinput`
///
/// Scanning stops at `-extra` or the internal terminal `++S` marker: everything
/// after either belongs to the program, not the launcher flag set.
pub(crate) fn erl_shim_wants_shell(erl_flags: &[String]) -> bool {
    let detached = erl_shim_sees_flag(erl_flags, "-detached");
    let mut wants = true;
    let mut i = 0;
    while i < erl_flags.len() {
        let tok = erl_flags[i].as_str();
        if matches!(tok, "-extra" | "++S") {
            break;
        }
        // user_sup matches flag arity after init groups plain values, while
        // erlexec skips known launcher flags positionally before init sees
        // them. Keep those two decisions separate.
        let values = init_shell_value_count(erl_flags, i);
        match (tok, values) {
            ("-noshell" | "-noinput" | "-nouser", 0) => wants = false,
            ("-oldshell", 0) if !detached => wants = true,
            ("-user" | "-master", 1) => wants = false,
            ("-detached", _) => wants = false,
            _ => {}
        }
        i += 1 + launcher_operand_count(erl_flags, i);
    }
    wants
}

/// Whether the ordered init actions explicitly halt before `user_sup` may
/// expose a shell. OTP runs `-s`/`-run` actions during init and only releases
/// the shell after they return; the canonical launcher case is ct_run's
/// `-s ct_run script_start -s erlang halt`. Starting DREAM's shell eagerly in
/// that case leaks an Eshell banner and prompt before the tool output.
pub(super) fn erl_shim_halts_before_shell(erl_flags: &[String]) -> bool {
    erl_flags[..erl_flags
        .iter()
        .position(|token| matches!(token.as_str(), "-extra" | "++S"))
        .unwrap_or(erl_flags.len())]
        .windows(3)
        .any(|tokens| tokens[0] == "-s" && tokens[1] == "erlang" && tokens[2] == "halt")
}

pub(super) fn check_compat_flag_support(
    tool: &str,
    erl_flags: &[String],
) -> Result<(), DaemonError> {
    // Once erlexec reaches `-man`, every remaining token belongs to the
    // external viewer. Do not reject a man option merely because its spelling
    // resembles an unsupported VM flag.
    let launcher_flags = erlexec_man_index(erl_flags)
        .map(|index| &erl_flags[..=index])
        .unwrap_or(erl_flags);
    validate_emulator_selection(launcher_flags)
        .map_err(|message| DaemonError::usage(format!("dreamvm: {tool}: {message}")))?;
    parse_start_epmd(launcher_flags)
        .map_err(|message| DaemonError::usage(format!("dreamvm: {tool}: {message}")))?;
    parse_epmd_start_command(launcher_flags)
        .map_err(|message| DaemonError::usage(format!("dreamvm: {tool}: {message}")))?;
    validate_no_epmd_mode(launcher_flags)
        .map_err(|message| DaemonError::usage(format!("dreamvm: {tool}: {message}")))?;

    let mut i = 0;
    while i < launcher_flags.len() {
        let tok = launcher_flags[i].as_str();
        if matches!(tok, "-extra" | "++S") {
            break;
        }
        // OTP 29 itself refuses `-smp disable` and its one-token spelling
        // `-smpdisable` ("Argument '-smp disable' not supported. Use \"+S 1\"
        // instead.", erlexec.c:512). This is the same refusal, not a DREAM
        // gap, so it is not recorded as one, and it exits 1 like erlexec's
        // `usage_aux`. The per-token classifier sees `-smp` (passthrough) +
        // `disable` (its consumed mode word), so the pair must be caught here.
        if tok == "-smpdisable"
            || (tok == "-smp"
                && erlexec_operand(launcher_flags, i + 1).is_some_and(|v| v == "disable"))
        {
            return Err(DaemonError::exception(format!(
                "dreamvm: {tool}: argument '-smp disable' not supported. Use \"+S 1\" instead."
            )));
        }
        if vm_flag_support(tok) == Some(FlagSupport::Unsupported) {
            record_compat_flag_gap(tool, tok);
            return Err(DaemonError::usage(format!(
                "dreamvm: {tool}: flag '{tok}' not yet supported"
            )));
        }
        if (tok.starts_with('+') || matches!(tok, "-name" | "-sname"))
            && launcher_operand_missing(launcher_flags, i)
        {
            return Err(DaemonError::emulator_flag(format!(
                "dreamvm: {tool}: missing argument(s) for '{tok}'"
            )));
        }
        i += 1 + launcher_operand_count(launcher_flags, i);
    }
    Ok(())
}

/// Preserve erlexec's contract for the EPMD-less launcher mode.
///
/// `-no_epmd` is meaningful to OTP even before distribution starts: erlexec
/// requires an explicit `-proto_dist`, forwards both flags to init, and starts
/// an otherwise unnamed VM normally. DREAM supports that path and keeps the
/// flags visible through `init:get_arguments/0`.
///
/// A statically named node or `-remsh` client would make DREAM's EPMD-backed
/// native transport authoritative. Accepting the flag there would silently do
/// the opposite of what the operator requested, so that combination stays a
/// clear error until DREAM has an alternative carrier.
pub(super) fn validate_no_epmd_mode(tokens: &[String]) -> Result<(), String> {
    let mut no_epmd = false;
    let mut proto_dist = false;
    let mut starts_distribution = false;
    let mut i = 0;

    while i < tokens.len() {
        let token = tokens[i].as_str();
        if matches!(token, "-extra" | "++S") {
            break;
        }
        no_epmd |= token == "-no_epmd";
        starts_distribution |= matches!(token, "-name" | "-sname" | "-remsh");
        if token == "-proto_dist" {
            if erlexec_operand(tokens, i + 1).is_none() {
                return Err("flag '-proto_dist' requires a protocol".to_owned());
            }
            proto_dist = true;
        }
        i += 1 + launcher_operand_count(tokens, i);
    }

    if !no_epmd {
        return Ok(());
    }
    if !proto_dist {
        return Err("flag '-no_epmd' requires '-proto_dist PROTOCOL'".to_owned());
    }
    if starts_distribution {
        return Err(
            "flag '-no_epmd' for a named node requires an alternative distribution carrier; \
             DREAM's native distribution currently uses EPMD"
                .to_owned(),
        );
    }
    Ok(())
}

pub(super) fn record_compat_flag_gap(tool: &str, flag: &str) {
    tracing::warn!(
        target: "dreamvm_cli::compat",
        tool,
        flag,
        support = "raise-not-yet",
        "compat flag not yet supported"
    );

    if let Some(path) = std::env::var_os("DREAMVM_COMPAT_REPORT") {
        let line = format!("tool={tool}\tflag={flag}\tsupport=raise-not-yet\n");
        if let Err(e) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .and_then(|mut f| {
                use std::io::Write;
                f.write_all(line.as_bytes())
            })
        {
            eprintln!(
                "dreamvm: compat report write failed for {}: {e}",
                std::path::Path::new(&path).display()
            );
        }
    }
}

/// The total token arity (the flag plus its values) of a recognised
/// Elixir/`iex`/`mix` CLI flag, or `None` for any other token, which ends the
/// Elixir-level scan (the script / `-S` tail).
///
/// The launcher's prescans share this table to step over flag values: the
/// detached `--pipe-to` extraction and the Elixir CLI startup eligibility
/// check. Every recognised flag is supported, either forwarded to the
/// `:elixir` CLI unchanged or translated into an `erl` flag DREAM honours.
///
/// ## Authority -- the `bin/elixir` argument scanner
///
/// `bin/elixir` (Elixir 1.19) groups each recognised flag by two counts, the
/// `C` (copy verbatim into the Elixir CLI arg stream) and `S` (shift: consume +
/// translate into an `erl` flag) accounting in its `while` loop:
///
/// ```text
///   +elixirc | +iex                                   C=1   (mode word, copied)
///   -v | --no-halt | --color | --no-color             C=1
///   -e -r -pr -pa -pz --eval --remsh --dot-iex --dbg  C=2   (flag + 1 value)
///   --rpc-eval                                         C=3   (flag + 2 values)
///   --hidden                                           S=1   -> erl -hidden
///   --logger-otp-reports | --logger-sasl-reports      S=2   -> erl -logger ...
///   --erl                                             S=2   -> erl <switches>
///   --cookie                                          S=2   -> erl -setcookie
///   --sname | --name                                  S=2   -> erl -sname/-name
///   --erl-config                                      S=2   -> erl -config
///   --vm-args                                         S=2   -> erl -args_file
///   --boot                                            S=2   -> erl -boot
///   --boot-var                                        S=3   -> erl -boot_var
///   --pipe-to                                         S=3   -> run_erl wrapper
///   *  (any other token)                              break -- script/`-S`
///                                                              tail, copied
///                                                              verbatim
/// ```
///
/// The `-S SCRIPT` form is NOT in `bin/elixir`'s case list: it falls to the `*)`
/// branch, which **breaks** the scan and copies the rest verbatim. `Kernel.CLI`
/// then matches `[~c"-S", h | t]` (`lib/elixir/lib/kernel/cli.ex:238`) and runs
/// the rest as the script + its args. So `-S` (and any script path) ends the
/// Elixir-level classification: everything after is task/script territory, the
/// Elixir analogue of `-extra`.
///
/// `iex` is `elixir --no-halt --erl "-user elixir" +iex "$@"` (`bin/iex`), so its
/// user flags (`--dot-iex`/`--remsh`/`--dbg`) are already in this table. `mix` is
/// an Elixir script whose body calls `Mix.CLI.main()`. DREAM evaluates that body
/// directly because every compatibility name points to one executable;
/// per-task Mix flags follow `--` and are out of scope here.
pub(crate) fn elixir_cli_flag_arity(tok: &str) -> Option<usize> {
    let arity = match tok {
        // C=1: copied verbatim into the Elixir CLI arg stream.
        "+elixirc" | "+iex" | "-v" | "--no-halt" | "--color" | "--no-color" => 1,
        // C=2: flag + one value, copied verbatim.
        "-e" | "-r" | "-pr" | "-pa" | "-pz" | "--eval" | "--remsh" | "--dot-iex" | "--dbg" => 2,
        // C=3: flag + two values (`NODE COMMAND`), copied verbatim.
        "--rpc-eval" => 3,
        // S=2: translates to `erl -logger handle_*_reports BOOL`, forwarded to init.
        "--logger-otp-reports" | "--logger-sasl-reports" => 2,
        // S=1: translates to `erl -hidden`.
        "--hidden" => 1,
        // S=2: translate to an `erl` flag DREAM honours directly.
        "--erl" | "--cookie" | "--sname" | "--name" | "--erl-config" | "--vm-args" | "--boot" => 2,
        // S=3: `--boot-var VAR VALUE` -> `erl -boot_var VAR VALUE`.
        "--boot-var" => 3,
        // S=3: consumed by the Unix detached supervisor before VM assembly.
        "--pipe-to" => 3,
        _ => return None,
    };
    Some(arity)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toks(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn smp_disable_is_refused_with_otps_message_in_both_spellings() {
        for flags in [toks(&["-smp", "disable"]), toks(&["-smpdisable"])] {
            let error = check_compat_flag_support("erl", &flags).unwrap_err();
            assert_eq!(error.exit_code(), 1, "OTP's erlexec exits 1");
            assert!(
                error
                    .message
                    .contains("argument '-smp disable' not supported. Use \"+S 1\" instead."),
                "{}",
                error.message
            );
        }
        assert!(check_compat_flag_support("erl", &toks(&["-smp", "enable"])).is_ok());
    }

    #[test]
    fn extract_erlexec_frontend_flags_preserves_start_epmd_for_init() {
        let frontend = extract_erlexec_frontend_flags(toks(&[
            "-start_epmd",
            "false",
            "-noshell",
            "-env",
            "FOO",
            "bar",
            "-epmd",
            "/bin/true",
            "-extra",
            "-start_epmd",
            "bogus",
        ]))
        .expect("valid frontend flags");

        assert_eq!(frontend.epmd_mode, Some("external"));
        assert_eq!(frontend.epmd_start_command.as_deref(), Some("/bin/true"));
        assert_eq!(frontend.environment, vec!["FOO=bar".to_owned()]);
        assert_eq!(
            frontend.flags,
            toks(&[
                "-start_epmd",
                "false",
                "-noshell",
                "-extra",
                "-start_epmd",
                "bogus",
            ])
        );
    }

    #[test]
    fn extract_erlexec_frontend_flags_preserves_repeated_start_epmd_in_order() {
        let frontend =
            extract_erlexec_frontend_flags(toks(&["-start_epmd", "true", "-start_epmd", "false"]))
                .expect("valid repeated start_epmd");

        assert_eq!(frontend.epmd_mode, Some("external"));
        assert_eq!(
            frontend.flags,
            toks(&["-start_epmd", "true", "-start_epmd", "false"])
        );
    }

    #[test]
    fn positional_operands_never_consume_a_source_separator() {
        for tokens in [
            toks(&["-env", "--", "value"]),
            toks(&["-env", "NAME", "--", "-noshell"]),
            toks(&["-env", "NAME"]),
        ] {
            let Err(error) = extract_erlexec_frontend_flags(tokens.clone()) else {
                panic!("an -env operand cannot be the source separator: {tokens:?}");
            };
            assert_eq!(error.message, "-env requires NAME and VALUE", "{tokens:?}");
        }
        assert_eq!(
            parse_epmd_start_command(&toks(&["-epmd", "--", "-noshell"])),
            Err("flag '-epmd' requires a command".to_owned())
        );
        assert_eq!(
            parse_epmd_start_command(&toks(&["-epmd", "/bin/epmd -daemon", "--"])),
            Ok(Some("/bin/epmd -daemon".to_owned()))
        );
    }

    #[test]
    fn two_letter_plain_values_do_not_reserve_an_operand() {
        // `xa` is a module name here, not `+a`, so it must not hide the
        // following launcher flag from the frontend scanners.
        let tokens = toks(&["-s", "xa", "-start_epmd", "false"]);
        assert_eq!(parse_start_epmd(&tokens), Ok(Some("external")));
    }

    fn launch(
        command_line: &[&str],
        variables: &[(&str, &str)],
    ) -> Result<LaunchStream, DaemonError> {
        LaunchStream::read(command_line.iter().map(OsString::from).collect(), |name| {
            let (_, value) = variables.iter().find(|(known, _)| *known == name)?;
            Some(OsString::from(value))
        })
    }

    #[test]
    fn launch_sources_keep_otps_order_and_end_with_a_separator() {
        let text = launch(
            &["-a", "-extra", "x"],
            &[
                ("ERL_ZFLAGS", "-z -S not_terminal"),
                ("ERL_FLAGS", "-f -extra y"),
                ("ERL_AFLAGS", "-af 'two words'"),
                ("ERL_OTP29_FLAGS", "-o"),
            ],
        )
        .unwrap()
        .into_text()
        .unwrap();
        assert_eq!(
            text.tokens,
            [
                "-o",
                "--",
                "-af",
                "two words",
                "--",
                "-a",
                "--",
                "-f",
                "--",
                "-z",
                "-S",
                "not_terminal",
                "--",
                "-extra",
                "x",
                "y"
            ]
        );
    }

    #[test]
    fn a_terminal_s_ends_the_command_line_and_keeps_a_literal_separator() {
        let variables = [("ERL_FLAGS", "-later 1")];
        for command_line in [
            ["-foo", "-S", "mod", "--", "-args_file"],
            ["-foo", "++S", "mod", "\\--", "-args_file"],
        ] {
            let stream = launch(&command_line, &variables).unwrap();
            assert_eq!(stream.ordinary, ["-foo", "--", "-later", "1", "--"]);
            assert_eq!(
                stream.terminal_s.as_deref().unwrap(),
                ["mod", "--", "-args_file"]
            );
            let (tokens, rewritten) =
                normalize_erlexec_mode_flags(stream.into_text().unwrap().tokens);
            assert!(rewritten);
            assert_eq!(
                tokens[5..],
                ["-noshell", "++S", "mod", "\\--", "-args_file"]
            );
        }
    }

    #[test]
    fn operands_stop_at_the_end_of_their_source() {
        for (last, problem) in [
            ("-start_epmd", "requires true or false"),
            ("-emu_type", "requires a value"),
            ("+K", "missing argument(s) for '+K'"),
            ("-sname", "missing argument(s) for '-sname'"),
        ] {
            let tokens = launch(&[last], &[("ERL_FLAGS", "true")])
                .unwrap()
                .into_text()
                .unwrap()
                .tokens;
            let error = check_compat_flag_support("erl", &tokens).unwrap_err();
            assert!(error.message.contains(problem), "{}", error.message);
        }
    }

    #[test]
    fn config_on_standard_input_suppresses_the_shell() {
        let normalized = |tokens: &[&str]| normalize_erlexec_mode_flags(toks(tokens));
        let (tokens, rewritten) = normalized(&["-configfd", "0"]);
        assert!(rewritten);
        assert_eq!(tokens, ["-noshell", "-noinput", "-configfd", "0"]);
        assert!(!erl_shim_wants_shell(&tokens));
        let (tokens, rewritten) = normalized(&["-configfd", "3"]);
        assert!(!rewritten);
        assert!(erl_shim_wants_shell(&tokens));
    }

    #[test]
    fn nul_bytes_are_refused_without_quoting_the_source() {
        let error = launch(&[], &[("ERL_FLAGS", "-setcookie hunter2\0")])
            .err()
            .unwrap();
        assert!(error.message.contains("ERL_FLAGS"), "{}", error.message);
        assert!(error.message.contains("NUL"), "{}", error.message);
        assert!(!error.message.contains("hunter2"), "{}", error.message);
    }

    #[cfg(unix)]
    #[test]
    fn bytes_that_are_not_utf8_are_exact_or_refused() {
        use std::os::unix::ffi::OsStrExt as _;

        let bytes = |bytes: &'static [u8]| OsStr::from_bytes(bytes).to_owned();
        let read = |command_line: Vec<OsString>| {
            LaunchStream::read(command_line, |_| None).and_then(LaunchStream::into_text)
        };
        let text = read(vec![
            "-env".into(),
            "A".into(),
            "text".into(),
            "-env".into(),
            "A".into(),
            bytes(b"\xff"),
            "-env".into(),
            "B".into(),
            bytes(b"\xff"),
            "-env".into(),
            "B".into(),
            "later".into(),
            "-extra".into(),
            bytes(b"p\xff"),
        ])
        .unwrap();
        assert_eq!(text.native_env, [("A".into(), bytes(b"\xff"))]);
        assert_eq!(
            text.tokens,
            [
                "-env",
                "A",
                "text",
                "-env",
                "B",
                "later",
                "--",
                "-extra",
                "p\u{fffd}"
            ]
        );

        let error = read(vec!["-setcookie".into(), bytes(b"hunter2\xff")])
            .err()
            .unwrap();
        assert_eq!(
            error.message,
            "an argument after '-setcookie' is not valid UTF-8"
        );
    }
}
