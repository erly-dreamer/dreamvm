//! The `erlexec` launcher grammar: args files, mode flags and compat-flag support.

use super::*;

/// Print a launcher refusal with OTP's `error: ` prefix and return the
/// `erlexec` exit code it carries. Each refusal keeps its own source; this is
/// only the shared terminal projection.
fn report_launcher_error(error: DaemonError) -> u8 {
    eprintln!("error: {}", error.message);
    error.code
}

/// Apply the documented erlexec environment sources around one command line.
///
/// OTP builds one ordered stream from `ERL_AFLAGS`, the explicit command line,
/// `ERL_FLAGS`, and `ERL_ZFLAGS`. Each source has its own separator, so a flag
/// at the end of one source cannot consume a value from the next. `-extra`
/// tails from every source and args file are collected in encounter order and
/// appended once. Only command-line `-S` is terminal; environment and args-file
/// occurrences remain ordinary init actions.
pub(crate) fn prepare_erlexec_args(
    tool: &str,
    command_line: Vec<String>,
) -> Result<Vec<String>, std::process::ExitCode> {
    let environment = match erlexec_environment_sources() {
        Ok(environment) => environment,
        Err(error) => return Err(std::process::ExitCode::from(report_launcher_error(error))),
    };
    match massage_erlexec_args(command_line, environment) {
        Ok(massaged) => {
            let prepared = normalize_erlexec_mode_flags_inner(massaged, false).0;
            check_compat_flag_support(tool, &prepared)
                .map_err(report_launcher_error)
                .map_err(std::process::ExitCode::from)?;
            Ok(prepared)
        }
        Err(error) => Err(std::process::ExitCode::from(report_launcher_error(error))),
    }
}

pub(super) fn erlexec_environment_sources() -> Result<[Option<String>; 3], DaemonError> {
    fn read(name: &str) -> Result<Option<String>, DaemonError> {
        match std::env::var(name) {
            Ok(value) => Ok(Some(value)),
            Err(std::env::VarError::NotPresent) => Ok(None),
            Err(std::env::VarError::NotUnicode(_)) => Err(DaemonError::usage(format!(
                "{name} must contain valid UTF-8 launcher arguments"
            ))),
        }
    }

    Ok([read("ERL_AFLAGS")?, read("ERL_FLAGS")?, read("ERL_ZFLAGS")?])
}

#[derive(Debug)]
pub(super) struct ErlexecArgSource {
    tokens: Vec<String>,
    command_line: bool,
}

pub(super) fn massage_erlexec_args(
    command_line: Vec<String>,
    [aflags, flags, zflags]: [Option<String>; 3],
) -> Result<Vec<String>, DaemonError> {
    let mut sources = Vec::with_capacity(5);
    if let Some(source) = erlexec_environment_source(aflags) {
        sources.push(source);
    }
    if !command_line.is_empty() {
        sources.push(ErlexecArgSource {
            tokens: command_line,
            command_line: true,
        });
        // OTP represents the command-line boundary as its own source. A
        // command-line `-extra` or `-S` therefore leaves two adjacent
        // separators: one from the terminal and one from this boundary.
        sources.push(ErlexecArgSource {
            tokens: vec!["--".to_owned()],
            command_line: false,
        });
    }
    if let Some(source) = erlexec_environment_source(flags) {
        sources.push(source);
    }
    if let Some(source) = erlexec_environment_source(zflags) {
        sources.push(source);
    }

    let mut ordinary = Vec::new();
    let mut extra = Vec::new();
    let mut terminal_s = Vec::new();

    for source in sources {
        let mut index = 0;
        while index < source.tokens.len() {
            match source.tokens[index].as_str() {
                "-args_file" => {
                    let filename = source.tokens.get(index + 1).ok_or_else(|| {
                        DaemonError::usage("-args_file requires a filename in the same flag source")
                    })?;
                    let expanded = read_erlexec_args_file(Path::new(filename))?;
                    ordinary.extend(expanded.before_extra);
                    extra.extend(expanded.extra);
                    index += 2;
                }
                "-extra" => {
                    extra.extend(source.tokens[index + 1..].iter().cloned());
                    ordinary.push("--".to_owned());
                    break;
                }
                "-S" if source.command_line => {
                    terminal_s.push("++S".to_owned());
                    terminal_s.extend(source.tokens[index + 1..].iter().map(|token| {
                        if token == "--" {
                            "\\--".to_owned()
                        } else {
                            token.clone()
                        }
                    }));
                    ordinary.push("--".to_owned());
                    break;
                }
                _ => {
                    ordinary.push(source.tokens[index].clone());
                    index += 1;
                }
            }
        }
    }

    if !extra.is_empty() {
        ordinary.push("-extra".to_owned());
        ordinary.extend(extra);
    }
    ordinary.extend(terminal_s);
    Ok(ordinary)
}

pub(super) fn erlexec_environment_source(value: Option<String>) -> Option<ErlexecArgSource> {
    let mut tokens = tokenize_erlexec_string(value.as_deref()?, false);
    if tokens.is_empty() {
        return None;
    }
    if !tokens.iter().any(|token| token == "-extra") {
        tokens.push("--".to_owned());
    }
    Some(ErlexecArgSource {
        tokens,
        command_line: false,
    })
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(in crate::daemon_cmd) struct ExpandedArgsFile {
    pub(in crate::daemon_cmd) before_extra: Vec<String>,
    pub(in crate::daemon_cmd) extra: Vec<String>,
}

pub(in crate::daemon_cmd) fn read_erlexec_args_file(
    path: &Path,
) -> Result<ExpandedArgsFile, DaemonError> {
    let mut visited = Vec::new();
    expand_erlexec_args_file(path, &mut visited)
}

pub(super) const MAX_ERLEXEC_ARGS_FILE_DEPTH: usize = 128;

pub(super) fn expand_erlexec_args_file(
    path: &Path,
    visited: &mut Vec<PathBuf>,
) -> Result<ExpandedArgsFile, DaemonError> {
    if visited.len() >= MAX_ERLEXEC_ARGS_FILE_DEPTH {
        return Err(DaemonError::usage(format!(
            "-args_file nesting exceeds {MAX_ERLEXEC_ARGS_FILE_DEPTH} files at {}",
            path.display()
        )));
    }
    let canonical = path
        .canonicalize()
        .map_err(|error| DaemonError::usage(format!("cannot open {}: {error}", path.display())))?;
    if visited.contains(&canonical) {
        return Err(DaemonError::usage(format!(
            "recursive -args_file include cycle detected at {}",
            path.display()
        )));
    }
    visited.push(canonical);

    let bytes = std::fs::read(path)
        .map_err(|error| DaemonError::usage(format!("cannot read {}: {error}", path.display())))?;
    let text = std::str::from_utf8(&bytes).map_err(|error| {
        DaemonError::usage(format!(
            "{} contains invalid UTF-8 at byte {}",
            path.display(),
            error.valid_up_to()
        ))
    })?;
    let tokens = tokenize_erlexec_string(text, true);

    let result = (|| {
        let mut out = ExpandedArgsFile::default();
        let mut saw_extra = false;
        let mut index = 0;
        while index < tokens.len() {
            match tokens[index].as_str() {
                "-args_file" => {
                    let filename = tokens.get(index + 1).ok_or_else(|| {
                        DaemonError::usage(format!(
                            "{}: missing filename for -args_file (-args_file requires a filename)",
                            path.display()
                        ))
                    })?;
                    // erlexec opens every nested filename relative to the
                    // launcher's current working directory, not its parent
                    // args file.
                    let nested = expand_erlexec_args_file(Path::new(filename), visited)?;
                    out.before_extra.extend(nested.before_extra);
                    out.extra.extend(nested.extra);
                    index += 2;
                }
                "-extra" => {
                    saw_extra = true;
                    out.extra.extend(tokens[index + 1..].iter().cloned());
                    break;
                }
                _ => {
                    out.before_extra.push(tokens[index].clone());
                    index += 1;
                }
            }
        }
        if !tokens.is_empty() && !saw_extra {
            out.before_extra.push("--".to_string());
        }
        Ok(out)
    })();
    visited.pop();
    result
}

/// Tokenize an erlexec environment string or args file.
///
/// Quotes are stripped and ASCII whitespace separates values. `#` begins a
/// comment only for args files; environment strings keep it as an ordinary
/// character. Outside quotes a backslash preserves the next character; inside
/// quotes every character is copied literally until the matching closing
/// quote.
pub(super) fn tokenize_erlexec_string(input: &str, allow_comments: bool) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut characters = input.chars().peekable();

    loop {
        while characters.peek().is_some_and(|character| {
            matches!(
                character,
                ' ' | '\n' | '\r' | '\t' | '\u{000b}' | '\u{000c}'
            )
        }) {
            characters.next();
        }
        if allow_comments && characters.peek() == Some(&'#') {
            for character in characters.by_ref() {
                if character == '\n' {
                    break;
                }
            }
            continue;
        }
        if characters.peek().is_none() {
            break;
        }

        let mut token = String::new();
        while let Some(&character) = characters.peek() {
            match character {
                ' ' | '\n' | '\r' | '\t' | '\u{000b}' | '\u{000c}' => break,
                '#' if allow_comments => break,
                '\'' | '"' => {
                    let quote = characters.next().expect("peeked quote");
                    for quoted in characters.by_ref() {
                        if quoted == quote {
                            break;
                        }
                        token.push(quoted);
                    }
                }
                '\\' => {
                    characters.next();
                    if let Some(escaped) = characters.next() {
                        token.push(escaped);
                    }
                }
                _ => {
                    token.push(character);
                    characters.next();
                }
            }
        }
        tokens.push(token);
    }

    tokens
}

/// Expand `-args_file <path>` tokens appearing directly in the `erl_flags`
/// command-line token stream.
///
/// OTP's `erlexec.c::initial_argv_massage` splices a command-line `-args_file`
/// at the token's position before any other processing: the file's flags replace
/// the `-args_file <path>` pair, preserving the surrounding command-line flags in
/// source order. Nested `-args_file` directives inside the referenced file chain
/// via the same recursive reader (`read_erlexec_args_file` with cycle and depth
/// enforcement).
///
/// ## Splice semantics (as OTP splices them)
///
/// Given `["-name", "n@h", "-args_file", "foo.args", "-mode", "embedded"]` and
/// `foo.args` containing `-noshell`, the result is
/// `["-name", "n@h", "-noshell", "-mode", "embedded"]`.
///
/// A missing file, a missing path argument, or a detected cycle is a loud
/// `DaemonError::usage` -- the same class as the existing vm.args reader.
///
/// ## Relative paths
///
/// Command-line and nested `-args_file` paths are resolved from the process
/// working directory at invocation time (OTP `erlexec.c` uses `open()` relative
/// to the inherited CWD).
///
/// Reference: `erts/etc/common/erlexec.c::initial_argv_massage` (the
/// `strcmp(av[ix], "-args_file") == 0` branch calls `get_file_args`, which
/// processes flags and follows nested `-args_file` recursively).
pub(super) fn expand_args_file_in_erl_flags(
    tokens: Vec<String>,
) -> Result<Vec<String>, DaemonError> {
    let mut out: Vec<String> = Vec::with_capacity(tokens.len());
    let mut extra: Vec<String> = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        if tokens[i] == "-extra" {
            extra.extend(tokens[i + 1..].iter().cloned());
            break;
        } else if tokens[i] == "-args_file" {
            i += 1;
            let path_str = tokens.get(i).ok_or_else(|| {
                DaemonError::usage("-args_file on the command line requires a path argument")
            })?;
            i += 1;
            // The file's trailing `--` stays: it ends that source, so an
            // option inside the file cannot take a value from what follows.
            let expanded = read_erlexec_args_file(Path::new(path_str))?;
            out.extend(expanded.before_extra);
            extra.extend(expanded.extra);
        } else {
            out.push(tokens[i].clone());
            i += 1;
        }
    }
    if !extra.is_empty() {
        out.push("-extra".to_string());
        out.extend(extra);
    }
    Ok(out)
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
            if name.is_empty() || name.contains('=') || name.contains('\0') {
                return Err(DaemonError::usage(
                    "-env requires a non-empty environment name without '=' or NUL",
                ));
            }
            if value.contains('\0') {
                return Err(DaemonError::usage("-env value cannot contain a NUL byte"));
            }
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

        let end = (i + 1 + erlexec_value_skip(&tokens, i)).min(tokens.len());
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
        i += 1 + erlexec_value_skip(tokens, i);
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
            mode = Some(match tokens.get(i + 1).map(String::as_str) {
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
        i += 1 + erlexec_value_skip(tokens, i);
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
            let Some(value) = tokens.get(i + 1) else {
                return Err(format!("flag '{token}' requires a value"));
            };
            if token == "-emu_type" {
                emu_type = value;
            } else {
                emu_flavor = value;
            }
        }
        i += 1 + erlexec_value_skip(tokens, i);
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

pub(super) fn erlexec_value_skip(erl_flags: &[String], flag_index: usize) -> usize {
    let tok = erl_flags[flag_index].as_str();
    let rest = &erl_flags[flag_index + 1..];

    match tok {
        "-env" => fixed_erlexec_value_skip(rest, 2),
        "-name" | "-sname" | "-proto_dist" | "-epmd" | "-start_epmd" | "-emu_type"
        | "-emu_flavor" | "-boot" => fixed_erlexec_value_skip(rest, 1),
        "-config" | "-configfd" => rest.iter().take_while(|t| !is_erl_flag_token(t)).count(),
        // `-smp` consumes ONE following token only when it is a mode word
        // (`auto`/`enable`/`disable`); any other token is left for the next
        // flag. Mirrors erlexec.c's pre-scan, which `i++`s only on those three
        // literals (erlexec.c:498-519) -- the same conditional-consume shape as
        // `+B`'s break-mode check.
        "-smp" => rest
            .first()
            .is_some_and(|value| matches!(value.as_str(), "auto" | "enable" | "disable"))
            as usize,
        "+B" => {
            rest.first()
                .is_some_and(|value| matches!(value.as_str(), "c" | "d" | "i")) as usize
        }
        _ => plus_erlexec_fixed_arity(tok)
            .map(|arity| fixed_erlexec_value_skip(rest, arity))
            .unwrap_or(0),
    }
}

/// Expand erlexec's high-level modes into the init actions seen by the VM.
///
/// OTP rewrites `-compile` at the option's position to
/// `-noshell -noinput -s c lc_batch` and continues scanning. It rewrites
/// `-make` to `-noshell -noinput -s make all_or_nothing`, ignores every later
/// command-line token, and appends `-s erlang halt`. Command-line `-S` injects
/// `-noshell` and makes every remaining token an argument to its terminal MFA.
/// Keeping those transformations at the launcher boundary lets boot selection,
/// shell selection, `.erlang`, and `init:get_arguments/0` all observe the same
/// effective flags as OTP.
///
/// The boolean reports whether a rewrite occurred. `run_inner` uses it to
/// suppress the shell for any batch rewrite in the unprepared daemon stream
/// (a late-expanded `-args_file` occurrence included); ordinary Erlang
/// launcher paths normalize before constructing `DaemonArgs`.
pub(crate) fn normalize_erlexec_mode_flags(tokens: Vec<String>) -> (Vec<String>, bool) {
    normalize_erlexec_mode_flags_inner(tokens, true)
}

pub(super) fn normalize_erlexec_mode_flags_inner(
    tokens: Vec<String>,
    command_line_s_is_raw: bool,
) -> (Vec<String>, bool) {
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
        if command_line_s_is_raw && tokens[i] == "-S" {
            // OTP uses ++S internally so a second erlexec pass can distinguish
            // this command-line terminal mode from a literal flag source.
            flags.extend(["-noshell", "++S"].map(str::to_owned));
            flags.extend(tokens[i + 1..].iter().cloned());
            return (flags, true);
        }
        if tokens[i] == "++S" {
            if !command_line_s_is_raw {
                flags.push("-noshell".to_owned());
                rewritten = true;
            }
            flags.extend(tokens[i..].iter().cloned());
            return (flags, rewritten);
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
        let end = (i + 1 + erlexec_value_skip(&tokens, i)).min(tokens.len());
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
pub(super) fn dispatch_erlexec_man(tokens: &[String]) -> Option<u8> {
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
            if name.is_empty() || name.contains('=') || name.contains('\0') {
                return Err(DaemonError::usage(
                    "-env requires a non-empty environment name without '=' or NUL",
                ));
            }
            if value.contains('\0') {
                return Err(DaemonError::usage("-env value cannot contain a NUL byte"));
            }
            assignments.push((name.clone(), value.clone()));
            i += 3;
        } else {
            i += 1 + erlexec_value_skip(tokens, i);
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
            _ => i += 1 + erlexec_value_skip(tokens, i),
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
        i += 1 + erlexec_value_skip(tokens, i);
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

pub(super) fn fixed_erlexec_value_skip(rest: &[String], arity: usize) -> usize {
    rest.iter()
        .take(arity)
        .take_while(|t| t.as_str() != "--")
        .count()
}

pub(super) fn plus_erlexec_fixed_arity(tok: &str) -> Option<usize> {
    match tok {
        "+Di" | "+IOt" | "+IOp" | "+IOPt" | "+IOPp" | "+IOs" | "+J" | "+S" | "+SP" | "+SDcpu"
        | "+SDPcpu" | "+SDio" | "+sbt" | "+stbt" | "+pc" | "+JPcover" => Some(1),
        _ if tok.len() == 2
            && tok.starts_with('+')
            && matches!(
                tok.as_bytes()[1],
                b'a' | b'A'
                    | b'C'
                    | b'e'
                    | b'i'
                    | b'n'
                    | b'P'
                    | b'Q'
                    | b't'
                    | b'T'
                    | b'R'
                    | b'W'
                    | b'K'
            ) =>
        {
            Some(1)
        }
        _ => None,
    }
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
        i += 1 + erlexec_value_skip(erl_flags, i);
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
/// Suppressors (matching `check_flags/3` plus the flags `erlexec.c`
/// rewrites into `-noshell` before init ever sees them):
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
/// - `-make` / `-compile` / `-S script` -- erlexec injects `-noshell`;
///   `-S` also ends erlexec's own flag scan, so scanning stops there
/// - `-configfd 0` -- config arrives on stdin; erlexec injects
///   `-noshell -noinput` (other fds do not suppress)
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
            ("-detached" | "-make" | "-compile", _) => wants = false,
            ("-S", _) if !erl_flags[i + 1..].iter().any(|token| token == "--") => {
                return false;
            }
            ("-configfd", _) if erl_flags.get(i + 1).is_some_and(|v| v == "0") => wants = false,
            _ => {}
        }
        i += 1 + erlexec_value_skip(erl_flags, i);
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CompatFlagSupport {
    Supported,
    Passthrough,
    RaiseNotYet,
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
        // `-smp disable` is the two-token spelling of `-smpdisable`; OTP 29
        // rejects both ("Argument '-smp disable' not supported. Use \"+S 1\"
        // instead.", erlexec.c:521). The per-token classifier sees `-smp`
        // (passthrough) + `disable` (its consumed mode word), so the
        // pair must be caught here to stay faithful. Report it under the
        // OTP-visible `-smp disable` name.
        if tok == "-smp" && launcher_flags.get(i + 1).is_some_and(|v| v == "disable") {
            record_compat_flag_gap(tool, "-smp disable");
            return Err(DaemonError::usage(format!(
                "dreamvm: {tool}: flag '-smp disable' not yet supported"
            )));
        }
        if compat_flag_support(tok) == Some(CompatFlagSupport::RaiseNotYet) {
            record_compat_flag_gap(tool, tok);
            return Err(DaemonError::usage(format!(
                "dreamvm: {tool}: flag '{tok}' not yet supported"
            )));
        }
        i += 1 + erlexec_value_skip(launcher_flags, i);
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
        i += 1 + erlexec_value_skip(tokens, i);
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

pub(super) fn compat_flag_support(tok: &str) -> Option<CompatFlagSupport> {
    use CompatFlagSupport::{Passthrough, RaiseNotYet, Supported};

    let support = match tok {
        // VM/runtime flags DREAM applies or deliberately accepts today.
        "+P" | "+Q" | "+S" | "+t" | "+A" | "+e" | "+zdbbl" | "+Bd" | "+Bi" | "+Bc" | "+B" | "+D"
        | "+W" | "+K" | "+stbt" | "+sbt" | "+pc" | "+C" | "+JPcover" | "+SP" | "+SDcpu"
        | "+SDPcpu" | "+SDio" => Supported,
        t if t.starts_with("+zdntgc") => Supported,
        t if t.starts_with("+JPcover") => Supported,
        t if is_supported_glued_scheduler_bind_type(t) => Supported,
        t if is_supported_glued_numeric_vm_flag(t) => Supported,
        t if is_supported_glued_enum_vm_flag(t) => Supported,
        t if is_supported_filename_encoding_flag(t) => Supported,
        // A glued operand of a recognized topology family (`+SDio16`,
        // `+SDiogarbage`) reaches the checked validator, which refuses a
        // malformed value with the emulator-flag exit class. Classifying it
        // as unsupported here would exit 2 before that validator runs;
        // pinned OTP forwards the operand and exits 1 through `erts_usage`.
        t if is_topology_glued_operand(t) => Supported,

        // OTP/erlexec `+` flags recognised by the launcher but not implemented
        // by DREAM's VM flag parser. Leave unknown `+ZZ...` pass-through so
        // typo handling stays on the existing warn/strict path.
        "+a" | "+i" | "+n" | "+T" | "+R" | "+Di" | "+IOt" | "+IOp" | "+IOPt" | "+IOPp" | "+IOs"
        | "+J" => RaiseNotYet,
        t if is_unsupported_glued_plus_flag(t) => RaiseNotYet,

        // Init / boot flags that are either applied by the daemon or made
        // visible to OTP code through init:get_argument/1.
        "-boot" | "-boot_var" | "-config" | "-mode" | "-noshell" | "-noinput" | "-nouser" | "-oldshell"
        | "-user" | "-extra" | "-s" | "-run" | "-eval" | "-name" | "-sname" | "-setcookie"
        | "-proto_dist" | "-pa" | "-pz" | "-path" | "-root" | "-bindir" | "-progname" | "-home"
        | "-remsh" | "-hidden" | "-dist_listen" | "-connect_all" | "-kernel" | "-stdlib" | "-elixir_root"
        | "-heart" | "-env" | "-emu_type" | "-emu_flavor" | "-start_epmd" | "-make"
        | "-compile" | "-S" | "-master" | "-no_epmd" | "-origin"
        // Recognised erlexec flags that are no-ops on a modern always-SMP VM:
        // `-smp`/`-smpenable`/`-smpauto` (erlexec.c:498-519 -- accepted, no
        // emulator effect) and `-nohup` (erlexec.c:788 -- forwarded to init).
        // Classifying them keeps the discovery surface complete -- a recognised
        // flag must land in a class, not silently fall through as "unknown".
        //
        // `-detached` (erlexec.c -- run the VM in the background, detached from
        // the controlling terminal, injecting `-noshell -noinput`). DREAM owns
        // its own process lifecycle and already honours the no-shell intent via
        // `erl_shim_wants_shell` (the `-detached` arm forces no-shell/no-input).
        // The peer-node default-distribution path spawns the child with
        // `-detached -peer_detached`; the origin manages the spawn_executable
        // port and the child connects back over Erlang distribution, so faithful
        // behaviour is to accept the flag and run without a shell or input.
        | "-smp" | "-smpenable" | "-smpauto" | "-nohup" | "-detached" => Passthrough,

        // POSIX inherited descriptors are consumed and closed before boot.
        // Other targets keep the flag loud until they have an equivalent
        // ownership-preserving descriptor API.
        "-configfd" if cfg!(unix) => Supported,

        // POSIX erlexec passes the one command string to `system(3)`. DREAM
        // mirrors that launcher boundary on Unix. Other targets stay loud
        // until their native process-creation contract is reproduced.
        "-epmd" if cfg!(unix) => Supported,

        // Recognised erlexec/front-end flags whose OTP behaviour DREAM does
        // not yet reproduce. Failing loud is the CB-4f discovery discipline.
        "-configfd"
        | "-epmd"
        | "-version"
        | "-emu_args"
        | "-emu_args_exit"
        | "-emu_name_exit"
        | "-emu_qouted_cmd_exit"
        // `-smpdisable` (and `-smp disable`) is a recognised flag OTP 29 itself
        // rejects with `usage_notsup` ("Use \"+S 1\" instead.", erlexec.c:521).
        // DREAM is always SMP, so the faithful response is the same loud refusal
        // -- raise-and-record, not a silent accept.
        | "-smpdisable" => RaiseNotYet,

        // erlexec replaces itself with the host manual viewer before the VM
        // starts. DREAM reproduces that process contract without a host `erl`.
        "-man" => Supported,

        _ => return None,
    };
    Some(support)
}

pub(super) fn is_unsupported_glued_plus_flag(tok: &str) -> bool {
    if let Some(rest) = tok.strip_prefix("+stbt") {
        return !rest.is_empty() && !is_scheduler_bind_type_value(rest);
    }
    if let Some(rest) = tok.strip_prefix("+sbt") {
        return !rest.is_empty() && !is_scheduler_bind_type_value(rest);
    }

    ["+P", "+Q", "+S", "+t", "+A", "+e", "+W", "+K"]
        .iter()
        .any(|prefix| tok.starts_with(prefix) && tok.len() > prefix.len())
}

pub(super) fn is_supported_glued_scheduler_bind_type(tok: &str) -> bool {
    tok.strip_prefix("+stbt")
        .filter(|rest| !rest.is_empty())
        .or_else(|| tok.strip_prefix("+sbt").filter(|rest| !rest.is_empty()))
        .is_some_and(is_scheduler_bind_type_value)
}

pub(super) fn is_scheduler_bind_type_value(value: &str) -> bool {
    matches!(
        value,
        "u" | "db" | "s" | "ps" | "ts" | "tnnps" | "nnps" | "nnts" | "ns"
    )
}

pub(super) fn is_supported_glued_numeric_vm_flag(tok: &str) -> bool {
    glued_numeric_vm_flag_value(tok).is_some_and(|(prefix, value)| match prefix {
        "+P" | "+Q" | "+t" | "+zdbbl" => value.parse::<u64>().is_ok(),
        "+S" | "+SDcpu" => dreamvm_host_runtime::config::parse_scheduler_arg(value).is_some(),
        "+SP" | "+SDPcpu" => {
            dreamvm_host_runtime::config::parse_scheduler_percentage_arg(value).is_some()
        }
        "+SDio" => value
            .parse::<usize>()
            .is_ok_and(|n| (1..=1024).contains(&n)),
        "+A" | "+e" => value.parse::<u32>().is_ok(),
        _ => false,
    })
}

pub(super) fn glued_numeric_vm_flag_value(tok: &str) -> Option<(&'static str, &str)> {
    for prefix in [
        "+SDPcpu", "+SDcpu", "+SDio", "+SP", "+zdbbl", "+P", "+Q", "+S", "+t", "+A", "+e",
    ] {
        if let Some(value) = tok.strip_prefix(prefix)
            && !value.is_empty()
        {
            return Some((prefix, value));
        }
    }
    None
}

/// Whether the token glues an operand onto one of the topology families the
/// checked validator owns (`+S`, `+SDio`, `+SP`, `+SDcpu`, `+SDPcpu`), valid
/// or not.
pub(super) fn is_topology_glued_operand(tok: &str) -> bool {
    glued_numeric_vm_flag_value(tok)
        .is_some_and(|(prefix, _)| matches!(prefix, "+S" | "+SDio" | "+SP" | "+SDcpu" | "+SDPcpu"))
}

pub(super) fn is_supported_glued_enum_vm_flag(tok: &str) -> bool {
    matches!(
        tok,
        "+Ww"
            | "+We"
            | "+Wi"
            | "+pclatin1"
            | "+pcunicode"
            | "+Cno_time_warp"
            | "+Csingle_time_warp"
            | "+Cmulti_time_warp"
    )
}

pub(super) fn is_supported_filename_encoding_flag(tok: &str) -> bool {
    matches!(
        tok,
        "+fnl" | "+fnu" | "+fnuw" | "+fnui" | "+fnue" | "+fna" | "+fnaw" | "+fnai" | "+fnae"
    )
}

/// Classify the Elixir/`iex`/`mix` user-facing CLI flag surface (the
/// `-e`/`-r`/`-S`/`--erl`/`--no-halt`/... flags the `:elixir` CLI consumes),
/// raising the uniform `dream: <tool>: flag X not yet supported` for any
/// recognised-but-unimplemented Elixir flag and recording the gap (CB-4f's
/// discovery discipline, extended past the erlexec-arity classifier's scope).
///
/// ## Why this is a separate classifier from `check_compat_flag_support`
///
/// The erlexec-arity classifier stops at `-extra` -- that is correct for the
/// `erl`/`erlc`/`escript` flag surface, but the Elixir family's user flags are
/// consumed by the `:elixir` CLI *past* `-extra` (the `*_erl_flags` assemblers
/// place the user args after `-extra`, where `init:get_plain_arguments/0` hands
/// them to `elixir:start_cli/0`). So they never reach the erlexec classifier.
/// This pass runs on the post-`-extra` slice of the assembled flags (the exact
/// tokens the `:elixir` CLI receives via `init:get_plain_arguments/0`) and
/// mirrors the `bin/elixir` launcher's own argument grouping. For `iex` that
/// slice begins with the assembler's injected `--no-halt +iex` (both
/// passthrough). The dedicated Mix launcher, and the `elixir`/`iex -S mix`
/// compatibility path, evaluate `Mix.CLI.main()` followed by `--`; the
/// separator ends this scan before any task arguments.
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
///
/// ## Support classes
///
/// - `passthrough`: forwarded to the `:elixir` CLI `.beam` DREAM consumes
///   (ADR 0012), which interprets it unchanged (`-e`, `-r`, `--no-halt`,
///   `--rpc-eval`, `+iex`, ...). The `--logger-*` switches translate to an erl
///   `-logger ...` pair forwarded to `init`.
/// - `supported`: translates to an `erl` flag DREAM honours directly or is
///   consumed by launcher composition before this classifier
///   (`--name`/`--sname`/`--cookie`/`--erl`/`--hidden`/`--erl-config`/
///   `--vm-args`/`--boot`/`--boot-var`/`--pipe-to`).
///
/// An unrecognised token ends the scan (the `*)` break) -- it is the script /
/// `-S` tail, never a gap, exactly as `bin/elixir` treats it.
pub(super) fn check_elixir_cli_flag_support(
    tool: &str,
    user_args: &[String],
) -> Result<(), DaemonError> {
    let mut i = 0;
    while i < user_args.len() {
        let tok = user_args[i].as_str();
        let Some((class, arity)) = elixir_cli_flag_class(tok) else {
            // The `*)` branch in bin/elixir: the first unrecognised token is the
            // script name / `-S` tail. Stop -- the rest is the Elixir CLI's job.
            break;
        };
        if class == CompatFlagSupport::RaiseNotYet {
            record_compat_flag_gap(tool, tok);
            return Err(DaemonError::usage(format!(
                "dreamvm: {tool}: flag '{tok}' not yet supported"
            )));
        }
        // Consume the flag's value tokens positionally, the bin/elixir C/S model.
        // Clamp to the remaining args so a truncated final flag does not panic;
        // bin/elixir likewise just stops at end-of-argv.
        i += 1 + (arity - 1).min(user_args.len().saturating_sub(i + 1));
    }
    Ok(())
}

/// The support class and total token arity (the flag plus its values) for a
/// recognised Elixir/`iex`/`mix` CLI flag, or `None` for any other token (which
/// ends the Elixir-level scan -- the script / `-S` tail). The arities are the
/// `C`/`S` counts from `bin/elixir`'s argument scanner; see
/// [`check_elixir_cli_flag_support`] for the full table and citations.
pub(super) fn elixir_cli_flag_class(tok: &str) -> Option<(CompatFlagSupport, usize)> {
    use CompatFlagSupport::{Passthrough, Supported};

    let entry = match tok {
        // C=1: copied verbatim into the Elixir CLI arg stream.
        "+elixirc" | "+iex" | "-v" | "--no-halt" | "--color" | "--no-color" => (Passthrough, 1),
        // C=2: flag + one value, copied verbatim.
        "-e" | "-r" | "-pr" | "-pa" | "-pz" | "--eval" | "--remsh" | "--dot-iex" | "--dbg" => {
            (Passthrough, 2)
        }
        // C=3: flag + two values (`NODE COMMAND`), copied verbatim.
        "--rpc-eval" => (Passthrough, 3),
        // S=2: translates to `erl -logger handle_*_reports BOOL`, forwarded to init.
        "--logger-otp-reports" | "--logger-sasl-reports" => (Passthrough, 2),
        // S=1: translates to `erl -hidden`, which DREAM honours.
        "--hidden" => (Supported, 1),
        // S=2: translate to an `erl` flag DREAM honours directly.
        "--erl" | "--cookie" | "--sname" | "--name" | "--erl-config" | "--vm-args" | "--boot" => {
            (Supported, 2)
        }
        // S=3: `--boot-var VAR VALUE` -> `erl -boot_var VAR VALUE`.
        "--boot-var" => (Supported, 3),
        // S=3: consumed by the Unix detached supervisor before VM assembly.
        // Keeping it supported here makes the classifier honest if a caller
        // presents the original launcher stream directly.
        "--pipe-to" => (Supported, 3),
        _ => return None,
    };
    Some(entry)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toks(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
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
        assert_eq!(plus_erlexec_fixed_arity("xa"), None);
        assert_eq!(plus_erlexec_fixed_arity("-a"), None);
        assert_eq!(plus_erlexec_fixed_arity("+a"), Some(1));
    }
}
