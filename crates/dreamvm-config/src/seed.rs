//! Seeding the application-environment table (`ac_tab`) from parsed config.
//!
//! ## Ownership boundary (boot path vs `dreamvm-config`)
//!
//! This module owns *ingestion*: turning parsed `sys.config` and `.app`
//! resources into `(app_name, key_name, val)` tuples ([`EnvTuple`]) that the
//! boot path can emit as `ets:insert(ac_tab, {{env, App, Key}, Val})` Apply
//! directives after `application_controller` has started and created `ac_tab`
//! itself.
//!
//! ## Why tuples instead of direct ETS writes
//!
//! The real OTP `application_controller:init/2` creates `ac_tab` itself
//! (`ets:new(ac_tab, [set, public, named_table, {read_concurrency,true}])`
//! at OTP `application_controller.erl:544`). Pre-creating the table before the
//! AC starts causes the AC's `ets:new` to `badarg` on an already-present named
//! table. Returning raw tuples from this module keeps `dreamvm-config` free of
//! ETS writes; the boot wiring in `daemon_cmd.rs` emits one
//! `BootInstruction::Apply(ets:insert(ac_tab, Object))` per tuple, placed
//! after the `kernelProcess(application_controller, ...)` instruction so the
//! AC's `init/2` always runs first.
//!
//! ## Boot order and precedence
//!
//! 1. **`.app` env** -- the `{env, [...]}` key of the application resource.
//!    [`collect_env_tuples_from_app`] extracts these (precedence rung 1).
//! 2. **`sys.config`** -- the operator's per-deployment overrides.
//!    [`collect_env_tuples_from_sys_config`] extracts these (rung 2).
//! 3. **`set_env/3` at runtime** -- the running code's own writes via the real
//!    OTP `application_controller` gen_server.
//!
//! The net order is `set_env > sys.config > .app env`, matching OTP.
//!
//! ## Legacy ETS-write API
//!
//! [`seed_app_env`] and [`seed_sys_config`] remain for unit tests in
//! `dreamvm-config` itself that assert on the ETS shape directly. They are not
//! called from the daemon boot path.

use dreamvm_atom_table::AtomTable;
use dreamvm_etf::etf_to_dream;
use dreamvm_ets::{AccessMode, EtsRegistry, TableOptions, TableType};
use dreamvm_term::{Repr, Term};
use erly_app_resource::App;
use erly_config::SysConfig;
use erly_symbols::Pid as ErlPid;

/// Error converting a parsed config value into a DREAM term while seeding.
#[derive(Debug, thiserror::Error)]
pub enum SeedError {
    /// An `erly_etf::Term` value could not be converted to a DREAM term.
    #[error("failed to convert config value to a DREAM term: {0}")]
    TermConversion(#[from] dreamvm_etf::EtfError),
}

/// Error parsing a `.app` resource off disk.
#[derive(Debug, thiserror::Error)]
pub enum LoadAppError {
    /// `erly-app-resource` failed to parse the source bytes.
    #[error("parse: {0}")]
    Parse(#[from] erly_app_resource::AppResourceError),
    /// A value did not convert to a DREAM term.
    #[error("term conversion: {0}")]
    Term(#[from] dreamvm_etf::EtfError),
}

/// A raw `(application_name, key_name, value)` env triple.
///
/// These are collected from `.app` env sections and `sys.config` files and
/// handed to the boot wiring layer, which emits one
/// `BootInstruction::Apply(ets:insert(ac_tab, {{env, App, Key}, Val}))` per
/// tuple -- placed **after** the `kernelProcess(application_controller, ...)`
/// instruction so the AC's `ets:new(ac_tab, ...)` in `init/2` runs first.
///
/// The value is kept as an [`erly_etf::Term`] so `dreamvm-config` remains free
/// of `dreamvm-term` in the collection path (conversion to DREAM terms happens
/// inside the boot-wiring layer when constructing the Apply arg list).
///
/// OTP reference: `application_controller.erl:927` -- `set_env_l/2` writes
/// `{{env, App, Key}, Val}` into `ac_tab` after AC is running.
pub type EnvTuple = (String, erly_etf::Term, erly_etf::Term);

/// Collect env tuples from a `.app` resource's `{env, [...]}` section.
///
/// Returns one `(app_name, key_atom, val)` entry per key in the env list.
/// The app name is taken from [`App::name`].
///
/// This is the tuple-returning counterpart to [`seed_app_env`]: same data,
/// no ETS write.
pub fn collect_env_tuples_from_app(app: &App) -> Vec<EnvTuple> {
    let app_name = app.name.as_str().to_owned();
    app.env
        .iter()
        .map(|(key, val)| {
            (
                app_name.clone(),
                erly_etf::Term::Atom(
                    erly_symbols::Atom::from_utf8(key.as_str().as_bytes())
                        .expect("app env key must be a valid atom"),
                ),
                val.clone(),
            )
        })
        .collect()
}

/// Collect env tuples from a parsed `sys.config`.
///
/// Walks the merged per-application env (OTP `merge_env/2` last-wins across
/// duplicate `App` entries) and returns one `(app_name, key_atom, val)` entry
/// per `(App, Key)` pair.
///
/// This is the tuple-returning counterpart to [`seed_sys_config`]: same data,
/// no ETS write.
pub fn collect_env_tuples_from_sys_config(config: &SysConfig) -> Vec<EnvTuple> {
    let mut out = Vec::new();
    for (app, env) in config.merged_env() {
        let app_name = app.as_str().to_owned();
        for (key, val) in env {
            let key_atom = erly_etf::Term::Atom(
                erly_symbols::Atom::from_utf8(key.as_str().as_bytes())
                    .expect("sys.config key must be a valid atom"),
            );
            out.push((app_name.clone(), key_atom, val));
        }
    }
    out
}

/// Seed an application's `.app` env section into `ac_tab` (precedence rung 1).
///
/// Writes `{{env, App, Key}, Val}` objects for each `{env, [...]}` entry in
/// the `.app` resource. Creates `ac_tab` if it does not yet exist (it is
/// pre-created here so the boot script finds env already in place when the
/// real OTP `application_controller.beam` starts).
///
/// `controller_pid` is the registered `application_controller` placeholder
/// process that owns the `ac_tab` ETS table.
pub fn seed_app_env(
    ets: &mut EtsRegistry,
    atoms: &AtomTable,
    controller_pid: &ErlPid,
    app: &App,
) -> Result<(), SeedError> {
    let app_name = app.name.as_str();
    for (key, val) in &app.env {
        let key_term = atom_term(atoms, key.as_str());
        let val_term = etf_to_dream(val, atoms)?;
        put_env(ets, atoms, controller_pid, app_name, key_term, val_term);
    }
    Ok(())
}

/// Extract `kernel` application `sync_nodes_*` keys from a parsed `sys.config`
/// (#co-3).
///
/// `kernel` uses three env keys for the cluster-join-wait mechanism:
///
/// - `sync_nodes_optional` -- list of node-name atoms, failures tolerated.
/// - `sync_nodes_mandatory` -- list of node-name atoms, failures abort boot.
/// - `sync_nodes_timeout` -- integer milliseconds, or the atom `infinity`.
///
/// This function walks the `kernel` section of `sys.config` and extracts those
/// three keys into a [`crate::SyncNodesConfig`]. It is called before seeding
/// so the boot path can implement the wait loop without parsing the raw ETS table.
///
/// Keys with unrecognised shapes are silently ignored (defensive: a mis-typed
/// node list in a production `sys.config` must not crash VM startup).
///
/// ## OTP reference
///
/// `lib/kernel/src/kernel.erl::sync_nodes_optional/0` -- the kernel startup
/// reads `application:get_env(kernel, sync_nodes_optional)` and
/// `application:get_env(kernel, sync_nodes_mandatory)`, then starts the
/// `dist_ac` process which waits on them.
pub fn extract_kernel_sync_nodes(config: &SysConfig) -> crate::SyncNodesConfig {
    use crate::SyncNodesConfig;

    let mut optional: Vec<String> = Vec::new();
    let mut mandatory: Vec<String> = Vec::new();
    let mut timeout_ms: Option<u64> = None;

    let merged = config.merged_env();
    if let Some(kernel_env) = merged
        .iter()
        .find(|(app, _)| app.as_str() == "kernel")
        .map(|(_, env)| env)
    {
        for (key, val) in kernel_env {
            match key.as_str() {
                "sync_nodes_optional" => {
                    optional = extract_atom_list(val);
                }
                "sync_nodes_mandatory" => {
                    mandatory = extract_atom_list(val);
                }
                "sync_nodes_timeout" => {
                    timeout_ms = extract_timeout(val);
                }
                _ => {}
            }
        }
    }

    SyncNodesConfig {
        optional,
        mandatory,
        timeout_ms,
    }
}

/// Extract a list of atom names from an ETF term.
///
/// The OTP `sync_nodes_optional`/`sync_nodes_mandatory` values are lists of
/// node-name atoms: `['n1@host', 'n2@host']`. Returns only the atoms; any
/// non-atom list element is silently skipped (defensive).
fn extract_atom_list(term: &erly_etf::Term) -> Vec<String> {
    use erly_etf::Term as T;
    match term {
        T::List { elements, .. } => elements
            .iter()
            .filter_map(|elem| {
                if let T::Atom(a) = elem {
                    Some(a.as_str().to_owned())
                } else {
                    None
                }
            })
            .collect(),
        T::Nil => Vec::new(),
        _ => Vec::new(),
    }
}

/// Extract a timeout value from an ETF term.
///
/// `sync_nodes_timeout` is either an integer (milliseconds) or the atom
/// `infinity`. Returns `None` for `infinity` or unrecognised shapes.
fn extract_timeout(term: &erly_etf::Term) -> Option<u64> {
    use erly_etf::Term as T;
    match term {
        T::SmallInteger(n) => Some(u64::from(*n)),
        T::Integer(n) => u64::try_from(*n).ok(),
        T::BigInt(bi) => {
            // Treat any positive BigInt as a large timeout; OTP allows it.
            // We cap at u64::MAX (a timeout > ~5e11 years is effectively infinity).
            use erly_etf::Sign;
            if bi.sign == Sign::Negative {
                None
            } else {
                // Compute the u64 value from the little-endian base-256 digits.
                let mut val: u128 = 0;
                for (i, &byte) in bi.digits.iter().enumerate().take(16) {
                    val |= (byte as u128) << (i * 8);
                }
                Some(val.min(u64::MAX as u128) as u64)
            }
        }
        T::Atom(a) if a.as_str() == "infinity" => None,
        _ => None,
    }
}

/// Seed a parsed `sys.config` into `ac_tab` (precedence rung 2).
///
/// Walks the merged per-application env (OTP `merge_env/2` last-wins across
/// duplicate `App` entries) and writes each `{App, Key, Val}` triplet as a
/// `{{env, App, Key}, Val}` object, overwriting any `.app`-seeded value for
/// the same key. Returns the number of `(App, Key)` pairs seeded.
pub fn seed_sys_config(
    ets: &mut EtsRegistry,
    atoms: &AtomTable,
    controller_pid: &ErlPid,
    config: &SysConfig,
) -> Result<usize, SeedError> {
    let mut seeded = 0usize;
    for (app, env) in config.merged_env() {
        let app_name = app.as_str();
        for (key, val) in env {
            let key_term = atom_term(atoms, key.as_str());
            let val_term = etf_to_dream(&val, atoms)?;
            put_env(ets, atoms, controller_pid, app_name, key_term, val_term);
            seeded += 1;
        }
    }
    Ok(seeded)
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Ensure `ac_tab` exists and insert `{{env, App, Key}, Val}` into it.
fn put_env(
    ets: &mut EtsRegistry,
    atoms: &AtomTable,
    controller_pid: &ErlPid,
    app: &str,
    key: Term,
    val: Term,
) {
    let tid_term = ensure_ac_tab(ets, atoms, controller_pid);
    let env_tuple = Term(Repr::Tuple(vec![
        Term(Repr::Atom(atoms.intern("env").expect("atom cap"))),
        atom_term(atoms, app),
        key,
    ]));
    let object = Term(Repr::Tuple(vec![env_tuple, val]));
    ets.insert(&tid_term, controller_pid, object)
        .expect("ac_tab insert must succeed");
}

/// Ensure `ac_tab` exists (creates it if needed).
///
/// Returns the atom term `ac_tab` which can be used as a `tid` by
/// `EtsRegistry::insert` (named-table resolution).
fn ensure_ac_tab(ets: &mut EtsRegistry, atoms: &AtomTable, controller_pid: &ErlPid) -> Term {
    let name_term = atom_term(atoms, "ac_tab");
    if ets.get_by_name("ac_tab").is_none() {
        // Create with the OTP shape: `[set, public, named_table,
        // {read_concurrency, true}]` (OTP application_controller.erl:544).
        let opts = TableOptions {
            table_type: TableType::Set,
            access: AccessMode::Public,
            named_table: true,
            read_concurrency: true,
            ..TableOptions::default()
        };
        ets.new_table(name_term.clone(), opts, controller_pid.clone())
            .expect("ac_tab creation must succeed");
    }
    // Use the atom name as the tid for all subsequent operations
    // (EtsRegistry::resolve accepts atom names for named tables).
    name_term
}

/// Intern an atom name into a DREAM atom term.
fn atom_term(atoms: &AtomTable, name: &str) -> Term {
    Term(Repr::Atom(
        atoms.intern(name).expect("atom table cap exceeded seeding"),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use erly_config::parse_sys_config;
    use erly_symbols::{Atom, Pid as ErlPid};

    fn controller_pid() -> ErlPid {
        ErlPid::new(Atom::from_utf8(b"nonode@nohost").unwrap(), 0, 0, 0)
    }

    fn setup() -> (EtsRegistry, AtomTable) {
        (EtsRegistry::new(), AtomTable::default())
    }

    /// Look up an env value directly from ac_tab for test assertions.
    fn get_env_from_ets(
        ets: &EtsRegistry,
        atoms: &AtomTable,
        controller_pid: &ErlPid,
        app: &str,
        key: &str,
    ) -> Option<Term> {
        // Use the atom name as tid (named-table resolution in EtsRegistry).
        let tid = Term(Repr::Atom(atoms.intern("ac_tab").unwrap()));
        let env_key = Term(Repr::Tuple(vec![
            Term(Repr::Atom(atoms.intern("env").unwrap())),
            Term(Repr::Atom(atoms.intern(app).unwrap())),
            Term(Repr::Atom(atoms.intern(key).unwrap())),
        ]));
        let objects = ets.lookup(&tid, controller_pid, env_key).ok()?;
        let mut cur = &objects;
        while let Repr::Cons(pair) = &cur.0 {
            if let Repr::Tuple(elems) = &pair.0.0
                && elems.len() >= 2
            {
                return Some(elems[1].clone());
            }
            cur = &pair.1;
        }
        None
    }

    // -- extract_kernel_sync_nodes (#co-3) ------------------------------------

    #[test]
    fn extract_sync_nodes_optional_from_kernel_section() {
        let cfg = parse_sys_config(b"[{kernel, [{sync_nodes_optional, ['n1@host', 'n2@host']}]}].")
            .unwrap();
        let sync = extract_kernel_sync_nodes(&cfg);
        assert_eq!(sync.optional, vec!["n1@host", "n2@host"]);
        assert!(sync.mandatory.is_empty());
        assert_eq!(sync.timeout_ms, None);
    }

    #[test]
    fn extract_sync_nodes_mandatory_from_kernel_section() {
        let cfg = parse_sys_config(b"[{kernel, [{sync_nodes_mandatory, ['n1@host']}]}].").unwrap();
        let sync = extract_kernel_sync_nodes(&cfg);
        assert_eq!(sync.mandatory, vec!["n1@host"]);
        assert!(sync.optional.is_empty());
    }

    #[test]
    fn extract_sync_nodes_timeout_integer() {
        let cfg = parse_sys_config(b"[{kernel, [{sync_nodes_timeout, 30000}]}].").unwrap();
        let sync = extract_kernel_sync_nodes(&cfg);
        assert_eq!(sync.timeout_ms, Some(30_000));
    }

    #[test]
    fn extract_sync_nodes_timeout_infinity_atom() {
        let cfg = parse_sys_config(b"[{kernel, [{sync_nodes_timeout, infinity}]}].").unwrap();
        let sync = extract_kernel_sync_nodes(&cfg);
        assert_eq!(sync.timeout_ms, None);
    }

    #[test]
    fn extract_sync_nodes_all_three_keys() {
        let cfg = parse_sys_config(
            b"[{kernel, [{sync_nodes_optional, ['n1@h']}, {sync_nodes_mandatory, ['n2@h']}, {sync_nodes_timeout, 5000}]}]."
        ).unwrap();
        let sync = extract_kernel_sync_nodes(&cfg);
        assert_eq!(sync.optional, vec!["n1@h"]);
        assert_eq!(sync.mandatory, vec!["n2@h"]);
        assert_eq!(sync.timeout_ms, Some(5_000));
    }

    #[test]
    fn extract_sync_nodes_empty_when_no_kernel_section() {
        let cfg = parse_sys_config(b"[{myapp, [{port, 8080}]}].").unwrap();
        let sync = extract_kernel_sync_nodes(&cfg);
        assert!(sync.optional.is_empty());
        assert!(sync.mandatory.is_empty());
        assert_eq!(sync.timeout_ms, None);
    }

    #[test]
    fn extract_sync_nodes_empty_when_empty_lists() {
        let cfg = parse_sys_config(
            b"[{kernel, [{sync_nodes_optional, []}, {sync_nodes_mandatory, []}]}].",
        )
        .unwrap();
        let sync = extract_kernel_sync_nodes(&cfg);
        assert!(sync.optional.is_empty());
        assert!(sync.mandatory.is_empty());
    }

    #[test]
    fn sys_config_seeds_into_ac_tab_observable_via_lookup() {
        let pid = controller_pid();
        let (mut ets, atoms) = setup();
        let cfg = parse_sys_config(b"[{myapp, [{port, 8080}, {host, localhost}]}].").unwrap();
        let n = seed_sys_config(&mut ets, &atoms, &pid, &cfg).unwrap();
        assert_eq!(n, 2);

        match get_env_from_ets(&ets, &atoms, &pid, "myapp", "port") {
            Some(t) => assert_eq!(t, Term::int(8080)),
            None => panic!("port not seeded"),
        }
    }

    #[test]
    fn sys_config_overrides_app_env() {
        let pid = controller_pid();
        let (mut ets, atoms) = setup();
        // Seed .app env first.
        let app = erly_app_resource::App {
            name: "myapp".parse().unwrap(),
            description: None,
            id: None,
            vsn: None,
            modules: vec![],
            registered: vec![],
            applications: vec![],
            optional_applications: vec![],
            env: vec![
                ("port".parse().unwrap(), erly_etf::Term::Integer(4000)),
                ("only_in_app".parse().unwrap(), erly_etf::Term::Integer(1)),
            ],
            mod_callback: None,
            start_phases: None,
            included_applications: vec![],
            max_p: None,
            max_t: None,
            runtime_dependencies: vec![],
            other: vec![],
        };
        seed_app_env(&mut ets, &atoms, &pid, &app).unwrap();
        assert_eq!(
            get_env_from_ets(&ets, &atoms, &pid, "myapp", "port"),
            Some(Term::int(4000))
        );

        let cfg = parse_sys_config(b"[{myapp, [{port, 8080}]}].").unwrap();
        seed_sys_config(&mut ets, &atoms, &pid, &cfg).unwrap();
        assert_eq!(
            get_env_from_ets(&ets, &atoms, &pid, "myapp", "port"),
            Some(Term::int(8080))
        );
        assert_eq!(
            get_env_from_ets(&ets, &atoms, &pid, "myapp", "only_in_app"),
            Some(Term::int(1))
        );
    }
}
