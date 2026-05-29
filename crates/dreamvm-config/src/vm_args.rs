//! `vm.args` -> [`crate::CliOverrides`] projection.
//!
//! `vm.args` is OTP's release-time argument file: the lines in it are exactly
//! the flags `erl` would otherwise take on its command line (`erl -args_file
//! vm.args`). For DREAM it is the OTP-release-compatibility front door to the
//! same VM knobs `dream.toml` and the CLI flags configure.
//!
//! Because `vm.args` *is* the command line, its entries feed the precedence
//! chain at the CLI rung: a `-name` in `vm.args` is as authoritative as a
//! `--name` flag. (D1 already projects the `-pa`/`-pz` entries to code-path
//! directories through the same reasoning; B2 projects the remaining VM
//! knobs.) When both an explicit CLI flag and a `vm.args` entry are present,
//! the explicit flag wins -- see [`CliOverrides::merge_over`].
//!
//! OTP source: `erl` consults `vm.args` via `-args_file`; `-name`/`-sname`
//! set the node name and `-setcookie` the distribution cookie
//! (`~/github/erlang/otp/erts/etc/common/erlexec.c` arg handling;
//! `~/github/erlang/otp/lib/kernel/src/net_kernel.erl` for `-name`/`-sname`
//! semantics). Generic `-Name Value` flags are surfaced for callers that need
//! release-specific knobs DREAM does not model as typed fields.

use erly_config::VmArgs;

use crate::CliOverrides;

impl CliOverrides {
    /// Project a parsed `vm.args` into CLI-rung overrides.
    ///
    /// Recognised flags:
    /// - `-name` / `-sname` -> [`CliOverrides::node`] (first occurrence wins,
    ///   matching `erl`, which takes the first `-name`/`-sname` and ignores
    ///   later ones).
    /// - `-setcookie` -> [`CliOverrides::cookie`].
    ///
    /// Code-path flags (`-pa`/`-pz`) and the log level are NOT projected here:
    /// `-pa`/`-pz` are D1's code-path territory, and `vm.args` has no log-level
    /// flag in OTP (logging is configured via `sys.config`'s `kernel` /
    /// `logger` env). Unrecognised flags are available via
    /// [`vm_arg_value`].
    pub fn from_vm_args(args: &VmArgs) -> Self {
        let first_value = |name: &str| {
            args.flags_named(name)
                .find_map(|f| f.args.first().cloned())
                .filter(|s| !s.is_empty())
        };
        CliOverrides {
            node: first_value("-name").or_else(|| first_value("-sname")),
            cookie: first_value("-setcookie"),
            log_level: None,
            // No `vm.args` flag projects to the EPMD address (OTP carries it as
            // the `ERL_EPMD_ADDRESS`/`ERL_EPMD_PORT` environment, not a `-flag`);
            // the daemon's `--epmd-address` is the explicit CLI rung.
            epmd_address: None,
        }
    }

    /// Merge `self` over `lower`: a field set in `self` wins; an unset field
    /// falls through to `lower`. Used to layer explicit CLI flags (`self`)
    /// over a `vm.args` projection (`lower`) at the same precedence rung,
    /// with the explicit flag taking priority.
    pub fn merge_over(self, lower: CliOverrides) -> CliOverrides {
        CliOverrides {
            node: self.node.or(lower.node),
            cookie: self.cookie.or(lower.cookie),
            log_level: self.log_level.or(lower.log_level),
            epmd_address: self.epmd_address.or(lower.epmd_address),
        }
    }
}

/// The value of the first `-Name` flag in `args`, for generic release knobs
/// DREAM does not model as typed fields. Returns the flag's first argument, or
/// `None` if the flag is absent or carries no argument.
///
/// `name` is the bare flag name *including* its leading `-` (e.g. `"-proto_dist"`).
pub fn vm_arg_value<'a>(args: &'a VmArgs, name: &str) -> Option<&'a str> {
    // erly-config's `flags_named` ties the flag-name borrow to the iterator's
    // lifetime; iterate `flags` directly so the returned `&str` borrows only
    // from `args`, not from `name`.
    args.flags
        .iter()
        .find(|f| f.name == name)
        .and_then(|f| f.args.first())
        .map(String::as_str)
}

#[cfg(test)]
mod tests {
    use super::*;
    use erly_config::parse_vm_args;

    fn parse(src: &str) -> VmArgs {
        parse_vm_args(src.as_bytes()).expect("vm.args parses")
    }

    #[test]
    fn name_and_setcookie_project_to_overrides() {
        let args = parse("-name dream@host\n-setcookie s3cret\n");
        let cli = CliOverrides::from_vm_args(&args);
        assert_eq!(cli.node.as_deref(), Some("dream@host"));
        assert_eq!(cli.cookie.as_deref(), Some("s3cret"));
    }

    #[test]
    fn sname_is_accepted_as_node() {
        let args = parse("-sname dream\n");
        let cli = CliOverrides::from_vm_args(&args);
        assert_eq!(cli.node.as_deref(), Some("dream"));
    }

    #[test]
    fn name_takes_precedence_over_sname_when_both_present() {
        // erl uses the first node-name flag; -name listed first wins here.
        let args = parse("-name long@host\n-sname short\n");
        let cli = CliOverrides::from_vm_args(&args);
        assert_eq!(cli.node.as_deref(), Some("long@host"));
    }

    #[test]
    fn absent_flags_yield_none() {
        let args = parse("-noshell\n+P 1048576\n");
        let cli = CliOverrides::from_vm_args(&args);
        assert_eq!(cli.node, None);
        assert_eq!(cli.cookie, None);
    }

    #[test]
    fn generic_flag_value_is_accessible() {
        let args = parse("-proto_dist inet_tls\n");
        assert_eq!(vm_arg_value(&args, "-proto_dist"), Some("inet_tls"));
        assert_eq!(vm_arg_value(&args, "-missing"), None);
    }

    #[test]
    fn explicit_cli_flag_wins_over_vm_args_projection() {
        let from_args = CliOverrides::from_vm_args(&parse("-name args@host\n-setcookie c1\n"));
        let explicit = CliOverrides {
            node: Some("flag@host".into()),
            ..CliOverrides::default()
        };
        let merged = explicit.merge_over(from_args);
        // node: explicit flag wins; cookie: falls through to vm.args.
        assert_eq!(merged.node.as_deref(), Some("flag@host"));
        assert_eq!(merged.cookie.as_deref(), Some("c1"));
    }
}
