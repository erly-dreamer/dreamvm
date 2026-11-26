//! OTP release-artifact ingestion: `.app`, `sys.config`, `vm.args`.
//!
//! Thin DREAM-side adapters over the erly artifact parsers. DREAM consumes
//! erly's typed parsers rather than reimplementing them, since erly's crates
//! carry their own oracle and real-fixture coverage. These re-export the erly
//! parsers and add the one DREAM-specific projection the code path needs:
//! extracting `-pa` / `-pz` directories from a parsed `vm.args`.
//!
//! - `.app` / `.app.src`: [`parse_app_resource`] (re-exports
//!   `erly_release::app_resource::from_source_bytes`). Surfaces the
//!   `{application, Name, Properties}` shape: modules, dependencies, the `mod`
//!   callback, env.
//! - `sys.config` / `app.config`: [`parse_sys_config`] (re-exports
//!   `erly_release::config::parse_sys_config`). Typed per-app environment with OTP
//!   last-wins merge semantics.
//! - `vm.args`: [`parse_vm_args`] (re-exports `erly_release::config::parse_vm_args`).
//!   Line-oriented BEAM startup flags.

use std::path::PathBuf;

// Re-export the typed parsers + values so DREAM consumers import from one
// place (`dreamvm_core_code::*`) without naming the erly crates directly.
pub use erly_release::app_resource::{
    App, AppResourceError, from_source_bytes as parse_app_resource,
};
pub use erly_release::config::{
    SysConfig, SysConfigError, VmArgs, VmArgsError, parse_sys_config, parse_vm_args,
};

/// The `-pa` and `-pz` directories from a parsed `vm.args`, split by flag.
///
/// Feeds [`CodePathSources`](crate::CodePathSources) (`-pa` to `pa`, `-pz` to
/// `pz`) so a release's `vm.args` contributes to the runtime code path with
/// the same precedence OTP applies. Later `-pa` groups precede earlier ones;
/// directory order within each group and `-pz` source order are preserved.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VmArgsCodeDirs {
    /// Directories from `-pa` flags, with later groups first.
    pub pa: Vec<PathBuf>,
    /// Directories from `-pz` flags, in source order.
    pub pz: Vec<PathBuf>,
}

/// Extract the `-pa` / `-pz` code-path directories from a parsed `vm.args`.
///
/// Each `-pa` / `-pz` flag may name several directories (whitespace
/// separated); all are collected. Other flags are ignored.
///
/// Pinned OTP `init.erl::path_flags` reverses the `-pa` groups before
/// flattening them, while `-pz` groups remain in source order.
pub fn vm_args_code_dirs(args: &VmArgs) -> VmArgsCodeDirs {
    let mut dirs = VmArgsCodeDirs::default();
    for flag in &args.flags {
        if flag.name == "-pz" {
            dirs.pz.extend(flag.args.iter().map(PathBuf::from));
        }
    }
    for flag in args.flags.iter().rev().filter(|flag| flag.name == "-pa") {
        dirs.pa.extend(flag.args.iter().map(PathBuf::from));
    }
    dirs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vm_args_extracts_startup_path_groups() {
        // A vm.args naming -pa and -pz dirs across multiple flags.
        let src = b"-pa /app/ebin /dep/ebin\n-name foo@host\n-pz /late/ebin /last/ebin\n-pa /override/ebin /plugin/ebin\n-pz /tail/ebin\n";
        let parsed = parse_vm_args(src).expect("vm.args must parse");
        let dirs = vm_args_code_dirs(&parsed);
        assert_eq!(
            dirs.pa,
            vec![
                PathBuf::from("/override/ebin"),
                PathBuf::from("/plugin/ebin"),
                PathBuf::from("/app/ebin"),
                PathBuf::from("/dep/ebin"),
            ],
            "later -pa groups precede earlier groups without reversing directories"
        );
        assert_eq!(
            dirs.pz,
            vec![
                PathBuf::from("/late/ebin"),
                PathBuf::from("/last/ebin"),
                PathBuf::from("/tail/ebin"),
            ],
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
        assert_eq!(
            app.modules
                .iter()
                .map(erly_symbols::Atom::as_str)
                .collect::<Vec<_>>(),
            ["myapp_app", "myapp_sup"]
        );
        assert_eq!(
            app.applications
                .iter()
                .map(erly_symbols::Atom::as_str)
                .collect::<Vec<_>>(),
            ["kernel", "stdlib"]
        );
    }

    #[test]
    fn sys_config_parses_app_env() {
        use erly_etf::Term;

        let src = b"[{myapp, [{port, 8080}, {host, \"localhost\"}]}].";
        let cfg = parse_sys_config(src).expect("sys.config must parse");
        let merged = cfg.merged_env();
        let atom = |bytes: &[u8]| erly_symbols::Atom::from_utf8(bytes).unwrap();
        assert_eq!(
            merged,
            std::collections::BTreeMap::from([(
                atom(b"myapp"),
                std::collections::BTreeMap::from([
                    (atom(b"port"), Term::Integer(8080)),
                    (
                        atom(b"host"),
                        Term::List {
                            elements: b"localhost"
                                .iter()
                                .copied()
                                .map(Term::SmallInteger)
                                .collect(),
                            tail: Box::new(Term::Nil),
                        }
                    ),
                ]),
            )])
        );
    }
}
