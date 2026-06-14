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
use dreamvm_term::Term;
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

/// A `kernel` `sync_nodes_*` option held an invalid value.
///
/// OTP's `kernel_config` validates these three options when the kernel
/// application starts and `throw`s `{error, {badopt, {Key, Else}}}` on a
/// bad value (a running-VM error during boot, not a config-parse error):
///
/// - `sync_nodes_timeout` must be a positive integer or the atom `infinity`;
///   anything else (including `0` and negative integers) is a `badopt`.
/// - `sync_nodes_mandatory` / `sync_nodes_optional` must each be a list;
///   a non-list value is a `badopt`. OTP checks only `is_list/1` -- it does
///   *not* validate that the elements are node-name atoms.
///
/// This error mirrors that `badopt` throw so the daemon boot path can fail
/// loud the way C BEAM does instead of silently coercing a bad value
/// (timeout -> infinity, non-list -> empty list).
///
/// ## OTP reference
///
/// `lib/kernel/src/kernel_config.erl::get_sync_timeout/0`,
/// `get_sync_mandatory_nodes/0`, `get_sync_optional_nodes/0` (the three
/// `throw({error, {badopt, ...}})` clauses).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "badopt: kernel {key} has an invalid value ({value}); \
         {key} must be {expectation}"
)]
pub struct BadSyncOpt {
    /// The offending option key, e.g. `sync_nodes_timeout`.
    pub key: &'static str,
    /// A short rendering of the offending value, for the diagnostic.
    pub value: String,
    /// What a valid value looks like, for the diagnostic.
    pub expectation: &'static str,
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
/// A malformed value fails loud with a [`BadSyncOpt`] error, mirroring OTP's
/// `kernel_config` `badopt` throw: a non-list mandatory/optional value, or a
/// `sync_nodes_timeout` that is neither a positive integer nor the atom
/// `infinity` (so `0` and negatives are rejected, matching `T > 0`). OTP
/// surfaces this when the kernel application starts; DREAM surfaces it at the
/// daemon's boot-time consumption point (see `dreamvm-cli::daemon_cmd`). The
/// VM must fail the way C BEAM does, not silently coerce a bad value to
/// infinity / an empty node list.
///
/// ## OTP reference
///
/// `lib/kernel/src/kernel_config.erl::get_sync_timeout/0`,
/// `get_sync_mandatory_nodes/0`, `get_sync_optional_nodes/0` (the validating
/// clauses + their `throw({error, {badopt, ...}})` else-branches).
pub fn extract_kernel_sync_nodes(config: &SysConfig) -> Result<crate::SyncNodesConfig, BadSyncOpt> {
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
                    optional = extract_node_list(val, "sync_nodes_optional")?;
                }
                "sync_nodes_mandatory" => {
                    mandatory = extract_node_list(val, "sync_nodes_mandatory")?;
                }
                "sync_nodes_timeout" => {
                    timeout_ms = extract_timeout(val)?;
                }
                _ => {}
            }
        }
    }

    Ok(SyncNodesConfig {
        optional,
        mandatory,
        timeout_ms,
    })
}

/// Extract the `kernel` application `error_logger_format_depth` env value from
/// a parsed `sys.config`.
///
/// OTP's `error_logger:get_format_depth/0` reads
/// `application:get_env(kernel, error_logger_format_depth, unlimited)` and
/// returns `max(10, Depth)` when the value is an integer, or the atom
/// `unlimited` otherwise. This function performs only the *ingestion* half:
/// it returns `Some(raw_integer)` when the env key is present and is an
/// integer, and `None` when the key is absent or non-integer (the OTP default
/// `unlimited` case). The `max(10, _)` clamp is applied later by the
/// `get_format_depth/0` BIF, matching OTP's split between the env value and the
/// display-time clamp.
///
/// Unlike `error_logger_format_depth`'s sibling `sync_nodes_*` keys, OTP does
/// not `throw` a `badopt` on a non-integer value here: `get_format_depth/0`
/// simply falls through to `unlimited`. So this extractor never errors -- a
/// malformed value degrades to the default rather than failing boot.
///
/// ## OTP reference
///
/// `lib/kernel/src/error_logger.erl::get_format_depth/0`.
pub fn extract_kernel_format_depth(config: &SysConfig) -> Option<i64> {
    use erly_etf::Term as T;

    let merged = config.merged_env();
    let kernel_env = merged
        .iter()
        .find(|(app, _)| app.as_str() == "kernel")
        .map(|(_, env)| env)?;

    let val = kernel_env
        .iter()
        .find(|(key, _)| key.as_str() == "error_logger_format_depth")
        .map(|(_, val)| val)?;

    match val {
        T::SmallInteger(n) => Some(i64::from(*n)),
        T::Integer(n) => Some(i64::from(*n)),
        // A BigInt depth is absurdly large; treat as "very deep" by saturating
        // at i64::MAX. The BIF's max(10, _) clamp keeps it well-formed.
        T::BigInt(bi) => {
            use erly_etf::Sign;
            if bi.sign == Sign::Negative {
                // A negative depth is non-sensical; OTP's max(10, _) would clamp
                // it to 10, so a negative integer is still a valid integer here.
                Some(i64::MIN)
            } else {
                Some(i64::MAX)
            }
        }
        // Non-integer (including the atom `unlimited`) -> OTP default.
        _ => None,
    }
}

/// Extract a list of node names from a `sync_nodes_*` ETF term.
///
/// The OTP `sync_nodes_optional`/`sync_nodes_mandatory` values are lists of
/// node-name atoms: `['n1@host', 'n2@host']`. OTP validates only `is_list/1`
/// (`get_sync_mandatory_nodes/0`); a non-list value is a `badopt`. It does
/// *not* validate element atom-ness, so neither do we -- non-atom elements are
/// skipped (an improper list or stray non-atom would be a user error C BEAM
/// tolerates here, since the list is only consumed later by `net_adm:ping`).
fn extract_node_list(term: &erly_etf::Term, key: &'static str) -> Result<Vec<String>, BadSyncOpt> {
    use erly_etf::Term as T;
    match term {
        T::List { elements, .. } => Ok(elements
            .iter()
            .filter_map(|elem| {
                if let T::Atom(a) = elem {
                    Some(a.as_str().to_owned())
                } else {
                    None
                }
            })
            .collect()),
        T::Nil => Ok(Vec::new()),
        other => Err(BadSyncOpt {
            key,
            value: render_value(other),
            expectation: "a list of node-name atoms",
        }),
    }
}

/// Extract a timeout value from a `sync_nodes_timeout` ETF term.
///
/// OTP (`get_sync_timeout/0`) accepts a positive integer (`is_integer(T),
/// T > 0`) or the atom `infinity`; anything else -- including `0`, negatives,
/// and non-integers -- is a `badopt`. A positive integer maps to
/// `Some(milliseconds)`; `infinity` maps to `None`.
fn extract_timeout(term: &erly_etf::Term) -> Result<Option<u64>, BadSyncOpt> {
    use erly_etf::Term as T;
    let badopt = || BadSyncOpt {
        key: "sync_nodes_timeout",
        value: render_value(term),
        expectation: "a positive integer (milliseconds) or the atom 'infinity'",
    };
    match term {
        // OTP requires T > 0: zero is a badopt, not a no-wait timeout.
        T::SmallInteger(0) => Err(badopt()),
        T::SmallInteger(n) => Ok(Some(u64::from(*n))),
        T::Integer(n) if *n > 0 => Ok(Some(u64::from(u32::try_from(*n).expect("n > 0 fits u32")))),
        T::BigInt(bi) => {
            // A positive BigInt is a very large but valid timeout; OTP allows
            // arbitrary-precision integers. Cap at u64::MAX (a timeout beyond
            // ~5e11 years is effectively infinity). A non-positive BigInt is a
            // badopt (OTP requires T > 0).
            use erly_etf::Sign;
            if bi.sign == Sign::Negative || bi.digits.iter().all(|&b| b == 0) {
                Err(badopt())
            } else {
                let mut val: u128 = 0;
                for (i, &byte) in bi.digits.iter().enumerate().take(16) {
                    val |= u128::from(byte) << (i * 8);
                }
                Ok(Some(val.min(u128::from(u64::MAX)) as u64))
            }
        }
        T::Atom(a) if a.as_str() == "infinity" => Ok(None),
        _ => Err(badopt()),
    }
}

/// Render an ETF term as a short, human-readable string for a [`BadSyncOpt`]
/// diagnostic. Common scalar shapes get a clean rendering (`0`, `'foo'`,
/// `{...}`); anything else falls back to a coarse type label so the message
/// stays readable.
fn render_value(term: &erly_etf::Term) -> String {
    use erly_etf::Term as T;
    match term {
        T::SmallInteger(n) => n.to_string(),
        T::Integer(n) => n.to_string(),
        T::BigInt(_) => "<big integer>".to_owned(),
        T::Atom(a) => format!("'{}'", a.as_str()),
        T::Tuple(_) => "<tuple>".to_owned(),
        T::Binary(_) => "<binary>".to_owned(),
        T::Float(_) => "<float>".to_owned(),
        _ => "<non-list, non-integer value>".to_owned(),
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
    let env_tuple = Term::tuple(vec![
        Term::atom_indexed(atoms.intern("env").expect("atom cap")),
        atom_term(atoms, app),
        key,
    ]);
    let object = Term::tuple(vec![env_tuple, val]);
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
    Term::atom_indexed(atoms.intern(name).expect("atom table cap exceeded seeding"))
}

#[cfg(test)]
mod tests {
    use dreamvm_term::ReprView;
    use erly_config::parse_sys_config;

    use super::*;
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
        let tid = Term::atom_indexed(atoms.intern("ac_tab").unwrap());
        let env_key = Term::tuple(vec![
            Term::atom_indexed(atoms.intern("env").unwrap()),
            Term::atom_indexed(atoms.intern(app).unwrap()),
            Term::atom_indexed(atoms.intern(key).unwrap()),
        ]);
        let objects = ets.lookup(&tid, controller_pid, env_key).ok()?;
        let mut cur = &objects;
        while let ReprView::Cons(pair_h, pair_t) = cur.view() {
            if let ReprView::Tuple(elems) = pair_h.view()
                && elems.len() >= 2
            {
                return Some(elems[1].clone());
            }
            cur = pair_t;
        }
        None
    }

    // -- extract_kernel_sync_nodes (#co-3) ------------------------------------

    #[test]
    fn extract_sync_nodes_optional_from_kernel_section() {
        let cfg = parse_sys_config(b"[{kernel, [{sync_nodes_optional, ['n1@host', 'n2@host']}]}].")
            .unwrap();
        let sync = extract_kernel_sync_nodes(&cfg).unwrap();
        assert_eq!(sync.optional, vec!["n1@host", "n2@host"]);
        assert!(sync.mandatory.is_empty());
        assert_eq!(sync.timeout_ms, None);
    }

    #[test]
    fn extract_sync_nodes_mandatory_from_kernel_section() {
        let cfg = parse_sys_config(b"[{kernel, [{sync_nodes_mandatory, ['n1@host']}]}].").unwrap();
        let sync = extract_kernel_sync_nodes(&cfg).unwrap();
        assert_eq!(sync.mandatory, vec!["n1@host"]);
        assert!(sync.optional.is_empty());
    }

    #[test]
    fn extract_sync_nodes_timeout_integer() {
        let cfg = parse_sys_config(b"[{kernel, [{sync_nodes_timeout, 30000}]}].").unwrap();
        let sync = extract_kernel_sync_nodes(&cfg).unwrap();
        assert_eq!(sync.timeout_ms, Some(30_000));
    }

    #[test]
    fn extract_sync_nodes_timeout_infinity_atom() {
        let cfg = parse_sys_config(b"[{kernel, [{sync_nodes_timeout, infinity}]}].").unwrap();
        let sync = extract_kernel_sync_nodes(&cfg).unwrap();
        assert_eq!(sync.timeout_ms, None);
    }

    // -- badopt validation (OTP kernel_config:get_sync_*/0) -------------------
    //
    // OTP `kernel_config` throws `{error, {badopt, {Key, Else}}}` for an
    // invalid value when the kernel application starts. DREAM mirrors that as a
    // `BadSyncOpt`; the daemon surfaces it loud at boot rather than silently
    // coercing the bad value. OTP ref: `lib/kernel/src/kernel_config.erl`
    // `get_sync_timeout/0` (`is_integer(T), T > 0`) and
    // `get_sync_mandatory_nodes/0` / `get_sync_optional_nodes/0` (`is_list/1`).

    #[test]
    fn timeout_zero_is_badopt() {
        // OTP requires `T > 0`; 0 throws badopt, it is not "no wait".
        let cfg = parse_sys_config(b"[{kernel, [{sync_nodes_timeout, 0}]}].").unwrap();
        let err = extract_kernel_sync_nodes(&cfg).unwrap_err();
        assert_eq!(err.key, "sync_nodes_timeout");
        assert_eq!(err.value, "0");
    }

    #[test]
    fn timeout_negative_is_badopt() {
        let cfg = parse_sys_config(b"[{kernel, [{sync_nodes_timeout, -5}]}].").unwrap();
        let err = extract_kernel_sync_nodes(&cfg).unwrap_err();
        assert_eq!(err.key, "sync_nodes_timeout");
    }

    #[test]
    fn timeout_non_integer_atom_is_badopt() {
        // A non-`infinity` atom is not a valid timeout.
        let cfg = parse_sys_config(b"[{kernel, [{sync_nodes_timeout, soon}]}].").unwrap();
        let err = extract_kernel_sync_nodes(&cfg).unwrap_err();
        assert_eq!(err.key, "sync_nodes_timeout");
        assert_eq!(err.value, "'soon'");
    }

    #[test]
    fn mandatory_non_list_is_badopt() {
        // OTP checks `is_list/1`; a bare atom is a badopt.
        let cfg = parse_sys_config(b"[{kernel, [{sync_nodes_mandatory, 'n1@host'}]}].").unwrap();
        let err = extract_kernel_sync_nodes(&cfg).unwrap_err();
        assert_eq!(err.key, "sync_nodes_mandatory");
        assert_eq!(err.value, "'n1@host'");
    }

    #[test]
    fn optional_non_list_is_badopt() {
        let cfg = parse_sys_config(b"[{kernel, [{sync_nodes_optional, 42}]}].").unwrap();
        let err = extract_kernel_sync_nodes(&cfg).unwrap_err();
        assert_eq!(err.key, "sync_nodes_optional");
        assert_eq!(err.value, "42");
    }

    #[test]
    fn empty_node_list_is_valid_not_badopt() {
        // `[]` is a list -> valid, distinct from a non-list value.
        let cfg = parse_sys_config(b"[{kernel, [{sync_nodes_mandatory, []}]}].").unwrap();
        let sync = extract_kernel_sync_nodes(&cfg).unwrap();
        assert!(sync.mandatory.is_empty());
    }

    #[test]
    fn non_atom_list_elements_are_tolerated() {
        // OTP validates only `is_list/1`, not element atom-ness; a mixed list
        // is accepted and the non-atom element is skipped.
        let cfg =
            parse_sys_config(b"[{kernel, [{sync_nodes_mandatory, ['n1@host', 7]}]}].").unwrap();
        let sync = extract_kernel_sync_nodes(&cfg).unwrap();
        assert_eq!(sync.mandatory, vec!["n1@host"]);
    }

    #[test]
    fn extract_sync_nodes_all_three_keys() {
        let cfg = parse_sys_config(
            b"[{kernel, [{sync_nodes_optional, ['n1@h']}, {sync_nodes_mandatory, ['n2@h']}, {sync_nodes_timeout, 5000}]}]."
        ).unwrap();
        let sync = extract_kernel_sync_nodes(&cfg).unwrap();
        assert_eq!(sync.optional, vec!["n1@h"]);
        assert_eq!(sync.mandatory, vec!["n2@h"]);
        assert_eq!(sync.timeout_ms, Some(5_000));
    }

    #[test]
    fn extract_sync_nodes_empty_when_no_kernel_section() {
        let cfg = parse_sys_config(b"[{myapp, [{port, 8080}]}].").unwrap();
        let sync = extract_kernel_sync_nodes(&cfg).unwrap();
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
        let sync = extract_kernel_sync_nodes(&cfg).unwrap();
        assert!(sync.optional.is_empty());
        assert!(sync.mandatory.is_empty());
    }

    // -- extract_kernel_format_depth (L3) -------------------------------------
    //
    // OTP `error_logger:get_format_depth/0` reads
    // `application:get_env(kernel, error_logger_format_depth, unlimited)` and
    // returns `max(10, Depth)` for an integer, `unlimited` otherwise. The
    // extractor performs only the ingestion half (`Some(raw)` / `None`); the
    // `max(10, _)` clamp lives in the BIF.

    #[test]
    fn extract_format_depth_integer_from_kernel_section() {
        let cfg = parse_sys_config(b"[{kernel, [{error_logger_format_depth, 30}]}].").unwrap();
        // Raw value is returned; the BIF applies max(10, _).
        assert_eq!(extract_kernel_format_depth(&cfg), Some(30));
    }

    #[test]
    fn extract_format_depth_small_integer_below_clamp_is_raw() {
        // A value below 10 is still returned raw; the BIF clamps to 10.
        let cfg = parse_sys_config(b"[{kernel, [{error_logger_format_depth, 3}]}].").unwrap();
        assert_eq!(extract_kernel_format_depth(&cfg), Some(3));
    }

    #[test]
    fn extract_format_depth_none_when_unset() {
        let cfg = parse_sys_config(b"[{kernel, [{sync_nodes_timeout, 5000}]}].").unwrap();
        assert_eq!(extract_kernel_format_depth(&cfg), None);
    }

    #[test]
    fn extract_format_depth_none_when_no_kernel_section() {
        let cfg = parse_sys_config(b"[{myapp, [{port, 8080}]}].").unwrap();
        assert_eq!(extract_kernel_format_depth(&cfg), None);
    }

    #[test]
    fn extract_format_depth_none_for_unlimited_atom() {
        // OTP's explicit default value -- a non-integer falls through to None.
        let cfg =
            parse_sys_config(b"[{kernel, [{error_logger_format_depth, unlimited}]}].").unwrap();
        assert_eq!(extract_kernel_format_depth(&cfg), None);
    }

    #[test]
    fn extract_format_depth_none_for_non_integer_value() {
        // OTP does not throw here; a bogus value just degrades to `unlimited`.
        let cfg = parse_sys_config(b"[{kernel, [{error_logger_format_depth, [a,b]}]}].").unwrap();
        assert_eq!(extract_kernel_format_depth(&cfg), None);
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
