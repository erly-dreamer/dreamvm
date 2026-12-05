#![forbid(unsafe_code)]
//! The preboot application-environment view built from parsed config.
//!
//! ## Ownership boundary (config parsing vs boot)
//!
//! This module owns *ingestion*: turning parsed `sys.config` and `.app`
//! resources into `(app_name, key_name, val)` tuples ([`EnvTuple`]). OTP's
//! real boot seeds `ac_tab` itself: `application_controller:init/2` creates
//! the table and `application:load` reads each `.app` resource, while the
//! launcher passes `sys.config` files through as `-config` init flags. The
//! collected tuples are the launcher's merged preboot view of that
//! environment, consulted for DREAM's own launch decisions (for example
//! `dist_listen`, `net_ticktime`, `sync_nodes_timeout`, and `epmd_module`
//! under `kernel`) via [`kernel_env_value`]. The daemon's collector extends
//! the view with app-env entries taken from the effective `vm.args` and
//! inline `erl_flags`, appended after the `sys.config` rows.
//!
//! ## Why tuples instead of direct ETS writes
//!
//! The real OTP `application_controller:init/2` creates `ac_tab` itself
//! (`ets:new(ac_tab, [set, public, named_table, {read_concurrency,true}])`).
//! Pre-creating the table before the AC starts causes the AC's `ets:new` to
//! `badarg` on an already-present named table. This module therefore only
//! builds the raw tuple view: config parsing stays free of ETS writes and of
//! VM-owned terms, and consumers read values directly out of the slice (see
//! [`kernel_env_value`]).
use erly_release::app_resource::App;
use erly_release::config::SysConfig;

/// A raw `(application_name, key_name, value)` env triple.
///
/// These are collected from `.app` env sections and `sys.config` files into
/// the launcher's merged preboot view; values stay untouched
/// [`erly_etf::Term`]s so the collection path stays free of ETS writes and of
/// `dreamvm-core-heap` terms. Consumers borrow values straight out of the
/// slice (see [`kernel_env_value`]); OTP's application controller owns the
/// real `ac_tab` contents (`application_controller:init/2` creates the table
/// and writes `{env, App, Key}` entries, and it keeps owning them across
/// runtime `application:set_env` calls).
pub type EnvTuple = (String, erly_etf::Term, erly_etf::Term);

/// Collect env tuples from a `.app` resource's `{env, [...]}` section.
///
/// Returns one `(app_name, key_atom, val)` entry per input row of the env
/// list, in input order; duplicate keys are not deduplicated. The app name is
/// taken from [`App::name`].
pub fn collect_env_tuples_from_app(app: &App) -> Vec<EnvTuple> {
    let app_name = app.name.as_str().to_owned();
    app.env
        .iter()
        .map(|(key, val)| {
            (
                app_name.clone(),
                erly_etf::Term::Atom(key.clone()),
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
pub fn collect_env_tuples_from_sys_config(config: &SysConfig) -> Vec<EnvTuple> {
    let mut out = Vec::new();
    for (app, env) in config.merged_env() {
        let app_name = app.as_str().to_owned();
        for (key, val) in env {
            let key_atom = erly_etf::Term::Atom(key);
            out.push((app_name.clone(), key_atom, val));
        }
    }
    out
}

/// Borrow the last value recorded for `name` under the `kernel` application
/// in the boot seed stream (later rows override earlier ones).
pub fn kernel_env_value<'env>(env: &'env [EnvTuple], name: &str) -> Option<&'env erly_etf::Term> {
    env.iter().rev().find_map(|(app, key, value)| {
        (app == "kernel" && matches!(key, erly_etf::Term::Atom(atom) if atom.as_str() == name))
            .then_some(value)
    })
}

#[cfg(test)]
mod tests {
    use erly_release::config::parse_sys_config;

    use super::*;

    #[test]
    fn app_env_collection_preserves_maximum_length_unicode_atom() {
        let key = "\u{3b1}".repeat(255);
        let source = format!("{{application, demo, [{{env, [{{'{key}', ok}}]}}]}}.");
        let app = erly_release::app_resource::from_source_bytes(source.as_bytes()).unwrap();

        let tuples = collect_env_tuples_from_app(&app);

        assert_eq!(tuples.len(), 1, "one entry per input env row");
        assert_eq!(tuples[0].0, "demo");
        assert!(matches!(
            &tuples[0].1,
            erly_etf::Term::Atom(atom) if atom.as_str() == key
        ));
        assert!(matches!(
            &tuples[0].2,
            erly_etf::Term::Atom(atom) if atom.as_str() == "ok"
        ));
    }

    #[test]
    fn sys_config_collection_preserves_maximum_length_unicode_atom() {
        let key = "\u{3b1}".repeat(255);
        let source = format!("[{{kernel, [{{'{key}', ok}}]}}].");
        let config = parse_sys_config(source.as_bytes()).unwrap();

        let tuples = collect_env_tuples_from_sys_config(&config);

        assert_eq!(tuples.len(), 1, "one entry per merged (app, key) pair");
        assert_eq!(tuples[0].0, "kernel");
        assert!(matches!(
            &tuples[0].1,
            erly_etf::Term::Atom(atom) if atom.as_str() == key
        ));
        assert!(matches!(
            &tuples[0].2,
            erly_etf::Term::Atom(atom) if atom.as_str() == "ok"
        ));
    }
}
