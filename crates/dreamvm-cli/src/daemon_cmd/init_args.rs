//! Boot flags, host qualification, and launcher program name helpers.

use super::*;

/// The `-user` value a `peer` child carries, and the one custom user DREAM
/// starts in place of `user_sup`.
pub(super) const PEER_USER_MODULE: &str = "peer";

/// Prepend `-boot no_dot_erlang` to a scripting-mode `erl` invocation that
/// would otherwise run with no boot script and thus no live
/// `application_controller`.
pub(crate) fn inject_scripted_boot(erl_flags: Vec<String>, clap_boot_present: bool) -> Vec<String> {
    let already_booted = clap_boot_present || extract_boot_flag(&erl_flags).is_some();
    let needs_kernel =
        erl_flags_has_eval_or_run(&erl_flags) || erl_flags_have_peer_user(&erl_flags);
    if !already_booted && needs_kernel {
        let mut with_boot = vec!["-boot".to_string(), "no_dot_erlang".to_string()];
        with_boot.extend(erl_flags);
        with_boot
    } else {
        erl_flags
    }
}

/// Return the value of the last `-boot <value>` flag in the token stream, or
/// `None` when no `-boot` appears. Scanning stops at `-extra` or `++S`.
pub(crate) fn extract_boot_flag(tokens: &[String]) -> Option<String> {
    let mut value = None;
    let mut i = 0;
    while i < tokens.len() {
        match tokens[i].as_str() {
            "-extra" | "++S" => break,
            "-boot" => {
                value = tokens.get(i + 1).cloned();
                i += 2;
            }
            _ => i += 1,
        }
    }
    value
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

/// Resolve a `-boot` value to a concrete `.boot` file path, mirroring
/// OTP's `init.erl::get_boot/2` resolution.
pub(super) fn resolve_boot_value(value: &str, otp: &OtpSource) -> Option<PathBuf> {
    if let Some(rest) = value.strip_prefix("$ROOT/") {
        return resolve_named_boot(rest, otp);
    }

    let as_given = if value.ends_with(".boot") {
        PathBuf::from(value)
    } else {
        PathBuf::from(format!("{value}.boot"))
    };
    if as_given.is_file() {
        return Some(as_given);
    }

    let base = value.strip_suffix(".boot").unwrap_or(value);
    resolve_named_boot(base, otp)
}

/// Resolve a named boot (`no_dot_erlang`, `start_clean`, ...) to a concrete
/// `.boot` path under `<root>/bin`, for either OTP source.
pub(super) fn resolve_named_boot(base: &str, otp: &OtpSource) -> Option<PathBuf> {
    let base = base.strip_suffix(".boot").unwrap_or(base);
    let rel = format!("bin/{base}.boot");
    match otp {
        OtpSource::OnDisk(root) => {
            let candidate = root.join(&rel);
            candidate.is_file().then_some(candidate)
        }
        OtpSource::Embedded(embedded) => {
            let virtual_path = Path::new(dreamvm_core_code::EMBEDDED_OTP_ROOT).join(&rel);
            embedded
                .read_file(&virtual_path)
                .is_some()
                .then_some(virtual_path)
        }
    }
}

/// Resolve the host part for qualifying a bare `-sname`/`-name` node name.
pub(super) fn host_part_for_bare_name(
    mode: NodeNameMode,
) -> Result<String, dreamvm_config::BareNameHostError> {
    let identity = dreamvm_bif_inet::resolver_identity();
    let hostname = shell_hostname_fallback(identity.hostname);
    dreamvm_config::bare_name_host_part(&hostname, &identity.domain, mode)
}

/// `$HOSTNAME` then `"localhost"`, for a box whose kernel hostname is unreadable.
pub(super) fn shell_hostname_fallback(hostname: String) -> String {
    let shell = std::env::var_os("HOSTNAME")
        .map(|hostname| hostname.to_string_lossy().trim().to_string())
        .filter(|hostname| !hostname.is_empty());
    hostname_or_fallback(hostname, shell)
}

/// The pure half of [`shell_hostname_fallback`].
pub(super) fn hostname_or_fallback(hostname: String, shell_hostname: Option<String>) -> String {
    if !hostname.is_empty() && hostname != "nohost" {
        return hostname;
    }
    shell_hostname
        .map(|hostname| match hostname.split_once('.') {
            Some((short, _)) => short.to_owned(),
            None => hostname,
        })
        .unwrap_or_else(|| "localhost".to_owned())
}

/// Resolve the invoked program name (`PROGNAME`, `argv[0]` basename, or `"dreamvm"`).
pub(super) fn invoked_program_name() -> String {
    if let Some(name) = std::env::var_os("PROGNAME") {
        let name = name.to_string_lossy().into_owned();
        if !name.is_empty() {
            return name;
        }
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
