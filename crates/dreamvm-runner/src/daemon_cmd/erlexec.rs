//! The `erlexec` launcher grammar: args files, mode flags and compat-flag support.

use std::ffi::{OsStr, OsString};

use dreamvm_host_runtime::config::{
    FlagSupport, flag_operands_are_text, is_flag_token, launcher_operand_count,
    launcher_operand_missing, vm_flag_support,
};

use super::*;

/// Flag variables OTP reads before the command line, in order. The first is
/// reserved for OTP's own use and names the release.
const LEADING_FLAG_VARS: [&str; 2] = ["ERL_OTP29_FLAGS", "ERL_AFLAGS"];
/// Flag variables OTP reads after the command line, in order.
const TRAILING_FLAG_VARS: [&str; 2] = ["ERL_FLAGS", "ERL_ZFLAGS"];

/// An `erl` launch as `erlexec` orders it (`initial_argv_massage`), with every
/// argument's bytes intact.
#[derive(Default)]
pub(crate) struct LaunchStream {
    /// Flags from every source. A `--` ends each source, so a flag at the end of
    /// one cannot take its operand from the next.
    pub(super) ordinary: Vec<OsString>,
    /// What followed `-extra` in each source.
    pub(super) extra: Vec<OsString>,
    /// What followed `-S` on the command line. `-S` in a flag variable or an
    /// args file is an ordinary flag.
    pub(super) terminal_s: Option<Vec<OsString>>,
}

impl LaunchStream {
    /// Combine `vm_args`, read as a leading `-args_file`, with `command_line` and
    /// the flag variables `variable` returns.
    pub(super) fn read(
        vm_args: Option<&Path>,
        command_line: Vec<OsString>,
        variable: impl Fn(&str) -> Option<OsString>,
    ) -> Result<Self, DaemonError> {
        let mut stream = Self::default();
        if let Some(path) = vm_args {
            stream.push_source(vec!["-args_file".into(), path.into()], false)?;
        }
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
    ///
    /// OTP follows a file that includes itself until it crashes; here an include
    /// cycle is an error.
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

    /// Expand erlexec's high-level modes into the init actions seen by the VM.
    ///
    /// OTP rewrites `-compile` at the option's position to
    /// `-noshell -noinput -s c lc_batch` and continues scanning. It rewrites
    /// `-make` to `-noshell -noinput -s make all_or_nothing`, ignores every later
    /// argument, and appends `-s erlang halt`. `-configfd 0` injects
    /// `-noshell -noinput`, as standard input then carries the configuration. A
    /// command-line `-S` injects `-noshell`, unless `-extra` arguments exist:
    /// `init` then reads `-S` as one more of them.
    ///
    /// Keeping those transformations at the launcher boundary lets boot
    /// selection, shell selection, `.erlang`, and `init:get_arguments/0` all
    /// observe the same effective flags as OTP.
    ///
    /// Returns whether a rewrite occurred, in which case `dreamvm daemon --shell`
    /// starts no shell either.
    pub(super) fn normalize_modes(&mut self) -> bool {
        const NO_SHELL: [&str; 2] = ["-noshell", "-noinput"];
        let tokens = std::mem::take(&mut self.ordinary);
        let flags = &mut self.ordinary;
        let mut rewritten = false;
        let mut i = 0;
        while i < tokens.len() {
            match tokens[i].to_str() {
                Some("-compile") => {
                    flags.extend(NO_SHELL.map(OsString::from));
                    flags.extend(["-s", "c", "lc_batch"].map(OsString::from));
                    rewritten = true;
                    i += 1;
                    continue;
                }
                Some("-make") => {
                    flags.extend(NO_SHELL.map(OsString::from));
                    flags.extend(
                        ["-s", "make", "all_or_nothing", "-s", "erlang", "halt"]
                            .map(OsString::from),
                    );
                    self.extra.clear();
                    self.terminal_s = None;
                    return true;
                }
                // Unix erlexec replaces itself with `man` as soon as it reaches
                // this mode. The remaining tokens belong to that command.
                Some("-man") => {
                    flags.extend_from_slice(&tokens[i..]);
                    return rewritten;
                }
                Some("-configfd") if erlexec_operand(&tokens, i + 1) == Some("0".as_ref()) => {
                    flags.extend(NO_SHELL.map(OsString::from));
                    rewritten = true;
                }
                _ => {}
            }
            let end = i + 1 + launcher_operand_count(&tokens, i);
            flags.extend_from_slice(&tokens[i..end]);
            i = end;
        }
        if self.terminal_s.is_some() && self.extra.is_empty() {
            flags.push("-noshell".into());
            rewritten = true;
        }
        rewritten
    }

    /// Refuse an argument DREAM reads as text when it is not UTF-8. The error
    /// names the flag and not the argument, which may be a secret.
    pub(super) fn check_text(&self) -> Result<(), DaemonError> {
        let end = erlexec_man_index(&self.ordinary).unwrap_or(self.ordinary.len());
        let tokens = &self.ordinary[..end];
        let mut owner = "";
        let mut i = 0;
        while i < end {
            let next = (i + 1 + launcher_operand_count(tokens, i)).min(end);
            let (flag, operands) = if tokens[i] == "--" {
                ("", &tokens[i..i])
            } else if !is_flag_token(&tokens[i]) {
                (owner, &tokens[i..next])
            } else if let Some(flag) = tokens[i].to_str() {
                (flag, &tokens[i + 1..next])
            } else {
                return Err(DaemonError::usage("a flag name is not valid UTF-8"));
            };
            // The words after a `+` flag's own operands belong to the `-` flag
            // before it.
            if !flag.starts_with('+') {
                owner = flag;
            }
            if flag_operands_are_text(flag) && operands.iter().any(|word| word.to_str().is_none()) {
                return Err(DaemonError::usage(format!(
                    "an argument after '{flag}' is not valid UTF-8"
                )));
            }
            i = next;
        }
        Ok(())
    }

    /// Whether a command-line `-S` that would run names no module.
    pub(super) fn terminal_s_missing_module(&self) -> bool {
        self.extra.is_empty() && self.terminal_s.as_ref().is_some_and(Vec::is_empty)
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

/// The `NAME VALUE` operands of the `-env` at `tokens[index]`.
fn env_assignment(tokens: &[OsString], index: usize) -> Result<(&OsStr, &OsStr), DaemonError> {
    let (Some(name), Some(value)) = (
        erlexec_operand(tokens, index + 1),
        erlexec_operand(tokens, index + 2),
    ) else {
        return Err(DaemonError::usage("-env requires NAME and VALUE"));
    };
    let bytes = name.as_encoded_bytes();
    if bytes.is_empty() || bytes.contains(&b'=') || bytes.contains(&0) {
        return Err(DaemonError::usage(
            "-env requires a non-empty environment name without '=' or NUL",
        ));
    }
    if value.as_encoded_bytes().contains(&0) {
        return Err(DaemonError::usage("-env value cannot contain a NUL byte"));
    }
    Ok((name, value))
}

/// Apply the erlexec front-end options that select process state before boot.
///
/// The real launcher consumes `-env`, `-emu_type`, `-emu_flavor`, and `-epmd`
/// before starting the emulator; they are not visible through
/// `init:get_arguments/0`. `-start_epmd` is also consumed there, but its
/// original tokens are forwarded to the emulator and appear as the
/// `start_epmd` argument of `init:get_arguments/0`. Every other token is kept.
pub(super) struct ErlexecFrontend {
    pub(super) flags: Vec<OsString>,
    /// `NAME=VALUE` assignments in order.
    pub(super) environment: Vec<OsString>,
    pub(super) epmd_mode: Option<&'static str>,
    pub(super) epmd_start_command: Option<String>,
}

pub(super) fn extract_erlexec_frontend_flags(
    tokens: &[OsString],
) -> Result<ErlexecFrontend, DaemonError> {
    validate_emulator_selection(tokens).map_err(DaemonError::usage)?;
    let epmd_mode = parse_start_epmd(tokens).map_err(DaemonError::usage)?;
    let epmd_start_command = parse_epmd_start_command(tokens).map_err(DaemonError::usage)?;

    let mut flags = Vec::with_capacity(tokens.len());
    let mut environment = Vec::new();
    for (index, flag) in launcher_flags(tokens) {
        match flag {
            "-env" => {
                let (name, value) = env_assignment(tokens, index)?;
                environment.push(assignment(name, value));
            }
            // Parsed above.
            "-emu_type" | "-emu_flavor" | "-epmd" => {}
            _ => {
                let end = index + 1 + launcher_operand_count(tokens, index);
                flags.extend_from_slice(&tokens[index..end]);
            }
        }
    }

    Ok(ErlexecFrontend {
        flags,
        environment,
        epmd_mode,
        epmd_start_command,
    })
}

/// The position and text of each token that is not an operand `erlexec`
/// consumes. A token that is not UTF-8 reads as empty text.
fn launcher_flags(tokens: &[OsString]) -> impl Iterator<Item = (usize, &str)> {
    let mut next = 0;
    std::iter::from_fn(move || {
        let index = next;
        let token = tokens.get(index)?;
        next += 1 + launcher_operand_count(tokens, index);
        Some((index, token.to_str().unwrap_or_default()))
    })
}

/// [`erlexec_operand`] for a flag whose operand is text.
fn text_operand(tokens: &[OsString], index: usize) -> Option<&str> {
    erlexec_operand(tokens, index).and_then(OsStr::to_str)
}

/// Return the last custom EPMD startup command.
///
/// OTP passes this string to `system(3)` on Unix when a named node needs EPMD.
/// It is intentionally one positional value: callers that need arguments or
/// shell operators quote the complete command as one launcher argument.
pub(super) fn parse_epmd_start_command(tokens: &[OsString]) -> Result<Option<String>, String> {
    let mut command = None;
    for (index, flag) in launcher_flags(tokens) {
        if flag == "-epmd" {
            let value = text_operand(tokens, index + 1)
                .ok_or_else(|| "flag '-epmd' requires a command".to_owned())?;
            command = Some(value.to_owned());
        }
    }
    Ok(command)
}

/// Translate erlexec's daemon-start switch to DREAM's EPMD ownership policy.
///
/// `true` keeps the normal first-node-starts behavior (`auto`); `false`
/// requires an already-running external daemon. As in OTP, the last occurrence
/// wins and the spelling is a lowercase boolean.
pub(super) fn parse_start_epmd(tokens: &[OsString]) -> Result<Option<&'static str>, String> {
    let mut mode = None;
    for (index, flag) in launcher_flags(tokens) {
        if flag == "-start_epmd" {
            mode = Some(match text_operand(tokens, index + 1) {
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
pub(super) fn validate_emulator_selection(tokens: &[OsString]) -> Result<(), String> {
    let current_type = dreamvm_host_runtime::config::compiled_emulator_type();
    let mut emu_type = current_type;
    let mut emu_flavor = "smp";
    for (index, flag) in launcher_flags(tokens) {
        let selected = match flag {
            "-emu_type" => &mut emu_type,
            "-emu_flavor" => &mut emu_flavor,
            _ => continue,
        };
        *selected = text_operand(tokens, index + 1)
            .ok_or_else(|| format!("flag '{flag}' requires a value"))?;
    }
    if emu_type == current_type && emu_flavor == "smp" {
        Ok(())
    } else {
        Err(format!(
            "emulator variant '-emu_type {emu_type} -emu_flavor {emu_flavor}' is unavailable; \
             DREAM provides '-emu_type {current_type} -emu_flavor smp'"
        ))
    }
}

/// Run OTP's `erl -man` launcher mode before constructing a VM.
///
/// On Unix, erlexec sets `MANPATH` to the launcher's own `$ROOTDIR/man` and
/// calls `execvp("man", ...)`. Replacing this process matters: the external
/// viewer or its pager owns the terminal, signals, streams, and exit status.
/// A token beginning with `--` terminates the forwarded argv, matching the
/// pinned erlexec's two-byte separator check.
pub(super) fn dispatch_erlexec_man(tokens: &[OsString]) -> Option<u8> {
    let man = erlexec_man_index(tokens)?;
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;

        let mut command = std::process::Command::new("man");
        command.args(
            tokens[man + 1..]
                .iter()
                .take_while(|arg| !arg.as_encoded_bytes().starts_with(b"--")),
        );
        // `-env` configures the replacement process just as it would have
        // configured the emulator.
        for (index, flag) in launcher_flags(&tokens[..man]) {
            if flag == "-env" {
                match env_assignment(&tokens[..man], index) {
                    Ok((name, value)) => command.env(name, value),
                    Err(DaemonError { code, message }) => {
                        eprintln!("error: {message}");
                        return Some(code);
                    }
                };
            }
        }
        // `exec` never returns on success; its return value is the OS
        // refusal to replace this process. Pinned OTP prints the fixed
        // launcher line without the operating-system cause, and the
        // byte-exact man differential holds that shape.
        let _ = command
            .env("MANPATH", erlexec_man_root().join("man"))
            .exec();
        eprintln!("erlexec: Could not execute the 'man' command.");
    }
    #[cfg(not(unix))]
    {
        let _ = man;
        eprintln!("erlexec: -man not supported on Windows");
    }
    Some(1)
}

/// Locate a real `-man` mode while respecting positional launcher values and
/// `-make`, after which erlexec interprets no more flags.
pub(super) fn erlexec_man_index(tokens: &[OsString]) -> Option<usize> {
    launcher_flags(tokens)
        .take_while(|(_, flag)| *flag != "-make")
        .find_map(|(index, flag)| (flag == "-man").then_some(index))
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

/// Return the positional operand at `index`, or `None` when it is absent or is
/// the `--` that separates independent flag sources. erlexec's
/// `NEXT_ARG_CHECK` refuses that separator as a consumed value, so an operand
/// can never be borrowed from the next source.
pub(super) fn erlexec_operand(tokens: &[OsString], index: usize) -> Option<&OsStr> {
    tokens
        .get(index)
        .map(OsString::as_os_str)
        .filter(|value| *value != "--")
}

/// Decide whether an argv[0]=`erl` shim invocation boots the interactive
/// shell. OTP's `erl` defaults to a shell; the decision is a fold over the
/// flag list in `user_sup:check_flags/3` -- **last match wins**, and each
/// clause matches only at its exact arity (`{noshell, []}` does not match
/// a `-noshell` that picked up a value token). Verified empirically
/// against OTP 29: `erl -noshell foo`, `erl -noshell -oldshell`, bare
/// `erl -user`, and `erl -extra -noshell` all open a shell.
///
/// Suppressors, after [`LaunchStream::normalize_modes`] has replaced the modes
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
pub(super) fn erl_shim_wants_shell(tokens: &[OsString]) -> bool {
    let detached = launcher_flags(tokens).any(|(_, flag)| flag == "-detached");
    let mut wants = true;
    for (index, flag) in launcher_flags(tokens) {
        // user_sup matches flag arity after init groups plain values, while
        // erlexec skips known launcher flags positionally before init sees
        // them. Keep those two decisions separate.
        let values = tokens[index + 1..]
            .iter()
            .take_while(|token| !is_flag_token(token))
            .count();
        match (flag, values) {
            ("-noshell" | "-noinput" | "-nouser", 0) => wants = false,
            ("-oldshell", 0) if !detached => wants = true,
            ("-user" | "-master", 1) => wants = false,
            ("-detached", _) => wants = false,
            _ => {}
        }
    }
    wants
}

/// Whether the ordered init actions explicitly halt before `user_sup` may
/// expose a shell. OTP runs `-s`/`-run` actions during init and only releases
/// the shell after they return; the canonical launcher case is ct_run's
/// `-s ct_run script_start -s erlang halt`. Starting DREAM's shell eagerly in
/// that case leaks an Eshell banner and prompt before the tool output.
pub(super) fn erl_shim_halts_before_shell(tokens: &[OsString]) -> bool {
    tokens
        .windows(3)
        .any(|tokens| tokens[0] == "-s" && tokens[1] == "erlang" && tokens[2] == "halt")
}

pub(super) fn check_compat_flag_support(
    tool: &str,
    tokens: &[OsString],
) -> Result<(), DaemonError> {
    // Once erlexec reaches `-man`, every remaining token belongs to the
    // external viewer. Do not reject a man option merely because its spelling
    // resembles an unsupported VM flag.
    let tokens = &tokens[..erlexec_man_index(tokens).unwrap_or(tokens.len())];
    let usage = |message| DaemonError::usage(format!("dreamvm: {tool}: {message}"));
    validate_emulator_selection(tokens).map_err(usage)?;
    parse_start_epmd(tokens).map_err(usage)?;
    parse_epmd_start_command(tokens).map_err(usage)?;
    validate_no_epmd_mode(tokens).map_err(usage)?;

    for (index, flag) in launcher_flags(tokens) {
        // OTP 29 itself refuses `-smp disable` and its one-token spelling
        // `-smpdisable` ("Argument '-smp disable' not supported. Use \"+S 1\"
        // instead.", erlexec.c:512). This is the same refusal, not a DREAM
        // gap, so it is not recorded as one, and it exits 1 like erlexec's
        // `usage_aux`. The per-token classifier sees `-smp` (passthrough) +
        // `disable` (its consumed mode word), so the pair must be caught here.
        if flag == "-smpdisable"
            || (flag == "-smp" && text_operand(tokens, index + 1) == Some("disable"))
        {
            return Err(DaemonError::exception(format!(
                "dreamvm: {tool}: argument '-smp disable' not supported. Use \"+S 1\" instead."
            )));
        }
        if vm_flag_support(flag) == Some(FlagSupport::Unsupported) {
            record_compat_flag_gap(tool, flag);
            return Err(DaemonError::usage(format!(
                "dreamvm: {tool}: flag '{flag}' not yet supported"
            )));
        }
        if (flag.starts_with('+') || matches!(flag, "-name" | "-sname"))
            && launcher_operand_missing(tokens, index)
        {
            return Err(DaemonError::emulator_flag(format!(
                "dreamvm: {tool}: missing argument(s) for '{flag}'"
            )));
        }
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
pub(super) fn validate_no_epmd_mode(tokens: &[OsString]) -> Result<(), String> {
    let mut no_epmd = false;
    let mut proto_dist = false;
    let mut starts_distribution = false;
    for (index, flag) in launcher_flags(tokens) {
        no_epmd |= flag == "-no_epmd";
        starts_distribution |= matches!(flag, "-name" | "-sname" | "-remsh");
        if flag == "-proto_dist" {
            if text_operand(tokens, index + 1).is_none() {
                return Err("flag '-proto_dist' requires a protocol".to_owned());
            }
            proto_dist = true;
        }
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

    fn toks(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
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
        let frontend = extract_erlexec_frontend_flags(&toks(&[
            "-start_epmd",
            "false",
            "-noshell",
            "-env",
            "FOO",
            "bar",
            "-epmd",
            "/bin/true",
        ]))
        .expect("valid frontend flags");

        assert_eq!(frontend.epmd_mode, Some("external"));
        assert_eq!(frontend.epmd_start_command.as_deref(), Some("/bin/true"));
        assert_eq!(frontend.environment, ["FOO=bar"]);
        assert_eq!(frontend.flags, ["-start_epmd", "false", "-noshell"]);
    }

    #[test]
    fn extract_erlexec_frontend_flags_preserves_repeated_start_epmd_in_order() {
        let frontend =
            extract_erlexec_frontend_flags(&toks(&["-start_epmd", "true", "-start_epmd", "false"]))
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
            let Err(error) = extract_erlexec_frontend_flags(&tokens) else {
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
        LaunchStream::read(None, toks(command_line), |name| {
            let (_, value) = variables.iter().find(|(known, _)| *known == name)?;
            Some(OsString::from(value))
        })
    }

    #[test]
    fn launch_sources_keep_otps_order_and_end_with_a_separator() {
        let stream = launch(
            &["-a", "-extra", "x"],
            &[
                ("ERL_ZFLAGS", "-z -S not_terminal"),
                ("ERL_FLAGS", "-f -extra y"),
                ("ERL_AFLAGS", "-af 'two words'"),
                ("ERL_OTP29_FLAGS", "-o"),
            ],
        )
        .unwrap();
        assert_eq!(
            stream.ordinary,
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
            ]
        );
        assert_eq!(stream.extra, ["x", "y"]);
        assert_eq!(stream.terminal_s, None);
    }

    #[test]
    fn a_selected_vm_args_file_reads_like_a_leading_args_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("vm.args");
        // The last flag lacks its operand, which the next source must not supply.
        std::fs::write(&file, "-foo 'a\nb' # note\n-S tool -env X\n").unwrap();
        let selected = LaunchStream::read(Some(&file), toks(&["-noshell"]), |_| None).unwrap();
        assert_eq!(
            selected.ordinary,
            [
                "-foo", "a\nb", "-S", "tool", "-env", "X", "--", "--", "-noshell", "--"
            ]
        );
        assert_eq!(selected.terminal_s, None);
        assert!(extract_erlexec_frontend_flags(&selected.ordinary).is_err());

        let named = ["-args_file".as_ref(), file.as_os_str()].map(OsStr::to_owned);
        let named = LaunchStream::read(None, named.into(), |_| None).unwrap();
        assert!(selected.ordinary.starts_with(&named.ordinary));
    }

    #[test]
    fn a_terminal_s_ends_the_command_line_and_keeps_a_literal_separator() {
        for (command_line, literal) in [
            (["-foo", "-S", "mod", "--", "-args_file"], "--"),
            (["-foo", "-S", "mod", "\\--", "-args_file"], "\\--"),
            // `++S` is a vector another launcher already escaped.
            (["-foo", "++S", "mod", "\\--", "-args_file"], "--"),
        ] {
            let mut stream = launch(&command_line, &[("ERL_FLAGS", "-later 1")]).unwrap();
            assert!(stream.normalize_modes());
            assert_eq!(
                stream.ordinary,
                ["-foo", "--", "-later", "1", "--", "-noshell"]
            );
            assert_eq!(
                stream.terminal_s.as_deref().unwrap(),
                ["mod", literal, "-args_file"]
            );
        }

        // After `-extra`, `init` reads `-S` as a plain argument and runs a shell.
        let mut stream = launch(&["-S"], &[("ERL_AFLAGS", "-extra x")]).unwrap();
        assert!(!stream.normalize_modes());
        assert!(!stream.terminal_s_missing_module());
        assert!(erl_shim_wants_shell(&stream.ordinary));
    }

    #[test]
    fn operands_stop_at_the_end_of_their_source() {
        for (last, problem) in [
            ("-start_epmd", "requires true or false"),
            ("-emu_type", "requires a value"),
            ("+K", "missing argument(s) for '+K'"),
            ("-sname", "missing argument(s) for '-sname'"),
        ] {
            let stream = launch(&[last], &[("ERL_FLAGS", "true")]).unwrap();
            let error = check_compat_flag_support("erl", &stream.ordinary).unwrap_err();
            assert!(error.message.contains(problem), "{}", error.message);
        }
    }

    #[test]
    fn config_on_standard_input_suppresses_the_shell() {
        let mut stream = launch(&["-configfd", "0"], &[]).unwrap();
        assert!(stream.normalize_modes());
        assert_eq!(
            stream.ordinary,
            ["-noshell", "-noinput", "-configfd", "0", "--"]
        );
        assert!(!erl_shim_wants_shell(&stream.ordinary));
        let mut stream = launch(&["-configfd", "3"], &[]).unwrap();
        assert!(!stream.normalize_modes());
        assert!(erl_shim_wants_shell(&stream.ordinary));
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
            let stream = LaunchStream::read(None, command_line, |_| None).unwrap();
            stream.check_text().map(|()| stream)
        };
        let stream = read(vec![
            "-env".into(),
            "A".into(),
            bytes(b"\xff"),
            "-pa".into(),
            bytes(b"d\xff"),
            "-extra".into(),
            bytes(b"p\xff"),
        ])
        .unwrap();
        assert_eq!(stream.extra, [bytes(b"p\xff")]);
        let frontend = extract_erlexec_frontend_flags(&stream.ordinary).unwrap();
        assert_eq!(frontend.environment, [bytes(b"A=\xff")]);
        assert_eq!(
            frontend.flags,
            [OsString::from("-pa"), bytes(b"d\xff"), "--".into()]
        );

        for words in [vec![], vec!["peer@h".into()]] {
            let mut command_line = vec!["-setcookie".into()];
            command_line.extend(words);
            command_line.push(bytes(b"hunter2\xff"));
            let error = read(command_line).err().unwrap();
            assert_eq!(
                error.message,
                "an argument after '-setcookie' is not valid UTF-8"
            );
        }
    }
}
