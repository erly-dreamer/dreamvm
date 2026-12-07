//! Boot flags, host qualification, and launcher program name helpers.

use std::ffi::OsStr;

use super::*;

/// The `-boot` operand init receives for this launch: the first `-boot` flag
/// verbatim (`lists:keyfind`), otherwise DREAM's `--boot FILE`.
pub(super) fn effective_boot_operand(
    args: &DaemonArgs,
    flags: &erly_release::config::VmArgs,
) -> Option<OsString> {
    flags
        .flags_named("-boot")
        .next()
        .and_then(|flag| flag.args.first().cloned())
        .or_else(|| args.boot.as_deref().map(boot_option_operand))
}

/// The init `-boot` operand for DREAM's `--boot FILE`, which names the file
/// itself while init appends `.boot` to its operand.
pub(super) fn boot_option_operand(path: &Path) -> OsString {
    if path
        .extension()
        .is_some_and(|extension| extension == "boot")
    {
        init_path(&path.with_extension(""))
    } else {
        init_path(path)
    }
}

/// `path` as an `init` flag's value. `init` would read a relative path that
/// starts with `-` as a flag.
pub(super) fn init_path(path: &Path) -> OsString {
    if path.as_os_str().as_encoded_bytes().starts_with(b"-") {
        Path::new(".").join(path).into_os_string()
    } else {
        path.as_os_str().to_owned()
    }
}

/// The boot script `init` reads without a `-boot` flag.
pub(super) const DEFAULT_BOOT_OPERAND: &str = "$ROOT/start";

/// The file `<operand>.boot`, where `init:get_boot/2` looks first unless the
/// operand starts with `$ROOT/`.
pub(super) fn direct_boot_file(operand: &OsStr) -> Option<PathBuf> {
    if under_root(operand).is_some() {
        return None;
    }
    let mut file = operand.to_owned();
    file.push(".boot");
    let file = PathBuf::from(file);
    file.is_file().then_some(file)
}

fn under_root(operand: &OsStr) -> Option<&OsStr> {
    operand.to_str()?.strip_prefix("$ROOT/").map(OsStr::new)
}

/// Resolve `<root>/bin/<operand>.boot`, init's fallback for a `-boot` operand,
/// for either OTP source.
pub(super) fn resolve_named_boot(operand: &OsStr, otp: &OtpSource) -> Option<PathBuf> {
    let mut rel = OsString::from("bin/");
    rel.push(under_root(operand).unwrap_or(operand));
    rel.push(".boot");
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
    fn the_first_boot_flag_wins_over_the_boot_option() {
        let mut args = DaemonArgs {
            boot: Some("-rel/start.boot".into()),
            ..DaemonArgs::default()
        };
        let operand = |args: &DaemonArgs| {
            let launch = args.launch_flags().unwrap();
            effective_boot_operand(args, &launch.flags)
        };
        assert_eq!(operand(&args), Some("./-rel/start".into()));
        args.erl_flags = ["-boot", "start_clean", "-boot", "missing"]
            .map(OsString::from)
            .into();
        assert_eq!(operand(&args), Some("start_clean".into()));
    }
}
