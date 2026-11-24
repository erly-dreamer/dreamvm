#![forbid(unsafe_code)]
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
//! (`ets:new(ac_tab, [set, public, named_table, {read_concurrency,true}])`).
//! Pre-creating the table before the AC starts causes the AC's `ets:new` to
//! `badarg` on an already-present named table. Returning raw tuples from this
//! module keeps `dreamvm-config` free of ETS writes; the boot wiring in
//! `daemon_cmd.rs` emits one
//! `BootInstruction::Apply(ets:insert(ac_tab, Object))` per tuple, placed
//! after the `kernelProcess(application_controller, ...)` instruction so the
//! AC's `init/2` always runs first.
//!
//! ## Boot order and precedence
//!
//! 1. **`.app` env**: the `{env, [...]}` key of the application resource.
//!    [`collect_env_tuples_from_app`] extracts these (precedence rung 1).
//! 2. **`sys.config`**: the operator's per-deployment overrides.
//!    [`collect_env_tuples_from_sys_config`] extracts these (rung 2).
//! 3. **`set_env/3` at runtime**: the running code's own writes via the real
//!    OTP `application_controller` gen_server.
//!
//! The net order is `set_env > sys.config > .app env`, matching OTP.
//!
use erly_release::app_resource::App;
use erly_release::config::SysConfig;

/// A raw `(application_name, key_name, value)` env triple.
///
/// These are collected from `.app` env sections and `sys.config` files and
/// handed to the boot wiring layer, which emits one
/// `BootInstruction::Apply(ets:insert(ac_tab, {{env, App, Key}, Val}))` per
/// tuple, placed after the `kernelProcess(application_controller, ...)`
/// instruction so the AC's `ets:new(ac_tab, ...)` in `init/2` runs first.
///
/// The value is kept as an [`erly_etf::Term`] so `dreamvm-config` remains free
/// of `dreamvm-term` in the collection path (conversion to DREAM terms happens
/// inside the boot-wiring layer when constructing the Apply arg list).
///
/// OTP's `application_controller` writes `{{env, App, Key}, Val}` into
/// `ac_tab` via `set_env_l/2` after the AC is running.
pub type EnvTuple = (String, erly_etf::Term, erly_etf::Term);

/// Collect env tuples from a `.app` resource's `{env, [...]}` section.
///
/// Returns one `(app_name, key_atom, val)` entry per key in the env list.
/// The app name is taken from [`App::name`].
///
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
///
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

/// Borrow an application's final kernel value from the boot seed stream.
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

        assert!(matches!(
            &tuples[0].1,
            erly_etf::Term::Atom(atom) if atom.as_str() == key
        ));
    }

    #[test]
    fn sys_config_collection_preserves_maximum_length_unicode_atom() {
        let key = "\u{3b1}".repeat(255);
        let source = format!("[{{kernel, [{{'{key}', ok}}]}}].");
        let config = parse_sys_config(source.as_bytes()).unwrap();

        let tuples = collect_env_tuples_from_sys_config(&config);

        assert!(matches!(
            &tuples[0].1,
            erly_etf::Term::Atom(atom) if atom.as_str() == key
        ));
    }
}
