//! Boot flags, host qualification, and launcher program name helpers.

use super::*;

/// Return the value of the first `-boot <value>` flag in the token stream, or
/// `None` when no `-boot` appears. Init uses the first occurrence
/// (`lists:keyfind`). Scanning stops at `-extra` or `++S`.
pub(crate) fn extract_boot_flag(tokens: &[String]) -> Option<String> {
    let mut i = 0;
    while i < tokens.len() {
        match tokens[i].as_str() {
            "-extra" | "++S" => break,
            "-boot" => return tokens.get(i + 1).cloned(),
            _ => i += 1,
        }
    }
    None
}

/// Collect every `-boot_var Var Dir` binding in the token stream as a flat
/// `[Var, Dir, Var, Dir, ...]` list.
pub(crate) fn extract_boot_var_flags(tokens: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        match tokens[i].as_str() {
            "-extra" | "++S" => break,
            "-boot_var" => {
                if let (Some(var), Some(dir)) = (tokens.get(i + 1), tokens.get(i + 2)) {
                    out.push(var.clone());
                    out.push(dir.clone());
                }
                i += 3;
            }
            _ => i += 1,
        }
    }
    out
}

/// The `-boot` operand init receives for this launch: an erlexec `-boot`
/// verbatim, otherwise DREAM's `--boot FILE` without its `.boot` suffix.
pub(super) fn effective_boot_operand(args: &DaemonArgs) -> Option<String> {
    extract_boot_flag(&args.erl_flags).or_else(|| args.boot.as_deref().map(boot_option_operand))
}

/// The init `-boot` operand for DREAM's `--boot FILE`, which names the file
/// itself while init appends `.boot` to its operand.
pub(super) fn boot_option_operand(path: &Path) -> String {
    let boot = path.to_string_lossy();
    boot.strip_suffix(".boot").unwrap_or(&boot).to_owned()
}

/// Resolve `<root>/bin/<base>.boot`, init's fallback for a `-boot` operand,
/// for either OTP source.
pub(super) fn resolve_named_boot(base: &str, otp: &OtpSource) -> Option<PathBuf> {
    let rel = format!("bin/{base}.boot");
    match otp {
        OtpSource::OnDisk(root) => {
            let candidate = root.join(&rel);
            candidate.is_file().then_some(candidate)
        }
        OtpSource::Embedded(embedded) => {
            let virtual_path = Path::new(dreamvm_core_code::EMBEDDED_OTP_ROOT).join(&rel);
            embedded
                .metadata(&virtual_path)
                .is_some_and(|meta| meta.file_type == dreamvm_core_code::EmbeddedFileType::Regular)
                .then_some(virtual_path)
        }
    }
}

/// Resolve the host part for qualifying a bare `-sname`/`-name` node name.
pub(super) fn host_part_for_bare_name(
    mode: NodeNameMode,
) -> Result<String, dreamvm_host_runtime::config::BareNameHostError> {
    let identity = dreamvm_bif_io::resolver_identity();
    let hostname = shell_hostname_fallback(identity.hostname);
    dreamvm_host_runtime::config::bare_name_host_part(&hostname, &identity.domain, mode)
}

/// The resolver hostname when it is usable, for a box whose kernel hostname
/// is unreadable: otherwise the first label of `$HOSTNAME`, then `"localhost"`.
///
/// Only the label before the first `.` of `$HOSTNAME` is kept, matching the
/// short resolver hostname; any domain comes separately from the resolver
/// when [`host_part_for_bare_name`] qualifies the name.
fn shell_hostname_fallback(hostname: String) -> String {
    if !hostname.is_empty() && hostname != "nohost" {
        return hostname;
    }
    std::env::var_os("HOSTNAME")
        .map(|hostname| hostname.to_string_lossy().trim().to_owned())
        .filter(|hostname| !hostname.is_empty())
        .map(|hostname| match hostname.split_once('.') {
            Some((short, _)) => short.to_owned(),
            None => hostname,
        })
        .unwrap_or_else(|| "localhost".to_owned())
}

/// The `PROGNAME` environment variable, which `erlexec` reports verbatim as
/// `-progname` when it is set.
fn explicit_program_name() -> Option<String> {
    std::env::var_os("PROGNAME")
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
}

/// The `-progname` of a daemon VM whose child `PATH` maps `erl` to this executable.
///
/// OTP's `peer`, `slave`, and `ct_slave` start another node by looking
/// `progname` up on `PATH` and passing it emulator flags. Every stock launcher
/// (`erl`, `elixir`, `iex`, `mix`, `escript`) ends in the `erl` script, which
/// reports `erl`, so that is the default. An explicit `PROGNAME` still wins for
/// daemon invocations, while compatibility tool launches always default to `erl`.
pub(super) fn vm_program_name() -> String {
    explicit_program_name().unwrap_or_else(|| "erl".to_owned())
}

/// Resolve the invoked program name (`PROGNAME`, `argv[0]` basename, or `"dreamvm"`).
///
/// The result is a display label (init's `-progname` argument, for one): a
/// name that is not valid Unicode is converted lossily, so distinct native
/// spellings can share a label.
#[cfg(feature = "cli")]
pub(super) fn invoked_program_name() -> String {
    if let Some(name) = explicit_program_name() {
        return name;
    }
    std::env::args_os()
        .next()
        .map(std::path::PathBuf::from)
        .as_ref()
        .and_then(|path| path.file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "dreamvm".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_boot_flags_use_the_first_operand_like_init() {
        let tokens: Vec<String> = ["-noshell", "-boot", "start_clean", "-boot", "missing"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        assert_eq!(extract_boot_flag(&tokens).as_deref(), Some("start_clean"));
    }
}
