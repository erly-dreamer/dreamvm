//! OTP release-artifact ingestion: `.app`, `sys.config`, `vm.args`.
//!
//! # What this module is
//!
//! Thin DREAM-side adapters over the erly artifact parsers. ADR 0010 is
//! explicit: DREAM **consumes** erly's parsers rather than hand-rolling its
//! own. These were the parsers deferred at v0.3 ("`.app`, `sys.config`,
//! `vm.args` parsers ... deferred to G1"); D1 lands them by re-exporting the
//! erly crates and adding the one DREAM-specific projection the code path
//! needs: extracting `-pa` / `-pz` directories from a parsed `vm.args`.
//!
//! - **`.app` / `.app.src`**: `erly_app_resource::from_source_bytes`
//!   ([`parse_app_resource`]). Surfaces the `{application, Name, Properties}`
//!   shape: modules, dependencies, the `mod` callback, env.
//! - **`sys.config` / `app.config`**: `erly_config::parse_sys_config`
//!   ([`parse_sys_config`]). Typed per-app environment with OTP last-wins
//!   merge semantics.
//! - **`vm.args`**: `erly_config::parse_vm_args` ([`parse_vm_args`]).
//!   Line-oriented BEAM startup flags.
//!
//! # Why these are re-exports, not reimplementations
//!
//! erly's crates carry their own oracle / real-fixture coverage (ADR 0010
//! view-crate inheritance). Re-implementing the consult-style `sys.config`
//! reader or the `.app` property catalogue here would duplicate wire-format
//! knowledge that erly already ships verified, and would drift from OTP on
//! the next OTP bump. The DREAM-specific logic is only the projection into
//! the code path; everything else is erly's.
//!
//! OTP source for the code-path-relevant `vm.args` flags: `code.erl` doc
//! header (lines 70-90) -- `-pa Dir` and `-pz Dir` flags map to
//! `code:add_patha/1` / `code:add_pathz/1` at startup; `erlexec.c` tokenises
//! them from `vm.args` / `-args_file`.

use std::path::PathBuf;

// Re-export the typed parsers + values so DREAM consumers import from one
// place (`dreamvm_code_server::*`) without naming the erly crates directly.
pub use erly_app_resource::{App, AppResourceError, from_source_bytes as parse_app_resource};
pub use erly_config::{
    SysConfig, SysConfigError, VmArgs, VmArgsError, parse_sys_config, parse_vm_args,
};

/// The `-pa` and `-pz` directories from a parsed `vm.args`, split by flag.
///
/// Feeds `CodePathSources` (`-pa` -> `pa`, `-pz` -> `pz`) so a release's
/// `vm.args` contributes to the runtime code path with BEAM-faithful
/// precedence. Source order within each flag is preserved.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VmArgsCodeDirs {
    /// Directories from `-pa` flags, in source order.
    pub pa: Vec<PathBuf>,
    /// Directories from `-pz` flags, in source order.
    pub pz: Vec<PathBuf>,
}

/// Extract the `-pa` / `-pz` code-path directories from a parsed `vm.args`.
///
/// Each `-pa` / `-pz` flag may name several directories (whitespace
/// separated); all are collected. Other flags are ignored.
///
/// OTP: `erl(1)` documents `-pa Dir1 Dir2 ...` (prepend) and `-pz Dir1 ...`
/// (append); `init` calls `code:add_patha/1` / `code:add_pathz/1` for each.
pub fn vm_args_code_dirs(args: &VmArgs) -> VmArgsCodeDirs {
    let mut dirs = VmArgsCodeDirs::default();
    for flag in &args.flags {
        match flag.name.as_str() {
            "-pa" => dirs.pa.extend(flag.args.iter().map(PathBuf::from)),
            "-pz" => dirs.pz.extend(flag.args.iter().map(PathBuf::from)),
            _ => {}
        }
    }
    dirs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vm_args_extracts_pa_and_pz_dirs_in_order() {
        // A vm.args naming -pa and -pz dirs across multiple flags.
        let src = b"-pa /app/ebin /dep/ebin\n-name foo@host\n-pz /late/ebin\n";
        let parsed = parse_vm_args(src).expect("vm.args must parse");
        let dirs = vm_args_code_dirs(&parsed);
        assert_eq!(
            dirs.pa,
            vec![PathBuf::from("/app/ebin"), PathBuf::from("/dep/ebin")],
            "-pa dirs collected in source order"
        );
        assert_eq!(
            dirs.pz,
            vec![PathBuf::from("/late/ebin")],
            "-pz dirs collected"
        );
    }

    #[test]
    fn vm_args_without_path_flags_yields_empty() {
        let src = b"-name foo@host\n+P 1000000\n";
        let parsed = parse_vm_args(src).expect("vm.args must parse");
        let dirs = vm_args_code_dirs(&parsed);
        assert!(dirs.pa.is_empty() && dirs.pz.is_empty());
    }

    #[test]
    fn app_resource_parses_modules_and_deps() {
        // A minimal .app resource: {application, myapp, [...]}.
        let src = br#"{application, myapp,
            [{description, "my app"},
             {vsn, "1.0.0"},
             {modules, [myapp_app, myapp_sup]},
             {applications, [kernel, stdlib]},
             {mod, {myapp_app, []}}]}."#;
        let app = parse_app_resource(src).expect(".app must parse");
        assert_eq!(app.name.as_str(), "myapp");
        assert_eq!(app.modules.len(), 2, "two modules declared");
        assert!(
            app.applications.iter().any(|a| a.as_str() == "kernel"),
            "kernel dependency present"
        );
    }

    #[test]
    fn sys_config_parses_app_env() {
        // A minimal sys.config: [{myapp, [{key, val}]}].
        let src = b"[{myapp, [{port, 8080}, {host, \"localhost\"}]}].";
        let cfg = parse_sys_config(src).expect("sys.config must parse");
        let merged = cfg.merged_env();
        let myapp = erly_symbols::Atom::from_utf8(b"myapp").unwrap();
        assert!(merged.contains_key(&myapp), "myapp env present after merge");
    }
}
