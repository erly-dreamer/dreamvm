//! Seeding the application-environment table (`ac_tab`) from parsed config.
//!
//! ## Ownership boundary (B1 vs B2)
//!
//! B1 (`dreamvm-application`) owns `ac_tab` and the *read/write* path:
//! `application:get_env/set_env/...` run through the committed `application.beam`
//! shim, which delegates to `application_controller:*`, which the interpreter
//! intercepts and routes into [`ApplicationController`]. B2 does **not** add
//! those BIFs -- it would duplicate B1's interception.
//!
//! B2 (this module) owns *ingestion*: turning parsed `sys.config` and `.app`
//! resources into env objects and seeding them into `ac_tab` **through B1's
//! [`ApplicationController`] API** (`load` for `.app` env, `set_env` for
//! `sys.config` overrides). Once seeded, a later `application:get_env` -- routed
//! through B1's interception -- observes the seeded value. The seam is the
//! `&mut ApplicationController` + `&mut EtsRegistry` + `&AtomTable` the
//! scheduler already threads into the interpreter slot.
//!
//! ## Boot order and precedence
//!
//! OTP reads `sys.config` at boot (in `init`) and merges it into each
//! application's env **before** that application's `start`
//! (`~/github/erlang/otp/lib/kernel/src/application_controller.erl`
//! `check_conf_sys/4` + `merge_env/2`; the merged config is applied as the
//! application is loaded). The precedence, lowest to highest:
//!
//! 1. **`.app` env** -- the `{env, [...]}` key of the application resource,
//!    the application author's defaults. B1 seeds these on
//!    `application:load` ([`ApplicationController::load`]); this module also
//!    exposes [`seed_app_env`] for callers loading a `.app` resource directly.
//! 2. **`sys.config`** -- the operator's per-deployment overrides, applied on
//!    top of the `.app` env before `start`. [`seed_sys_config`] writes these
//!    via `set_env`, so they overwrite any `.app` value for the same key.
//! 3. **`set_env/3` at runtime** -- the running code's own writes, applied
//!    last. These go through B1's interception and naturally overwrite both
//!    seeds (same `ac_tab` key).
//!
//! The net order is therefore `set_env > sys.config > .app env`, matching OTP.

use dreamvm_application::{
    AppCallback, AppKeys, ApplicationController, MaxLimit as ControllerMaxLimit,
};
use dreamvm_atom_table::AtomTable;
use dreamvm_etf::etf_to_dream;
use dreamvm_ets::EtsRegistry;
use dreamvm_term::{AtomIndex, Repr, Term};
use erly_app_resource::{App, MaxLimit as ResourceMaxLimit, StartPhase, Vsn};
use erly_config::SysConfig;

/// Error converting a parsed config value into a DREAM term while seeding.
#[derive(Debug, thiserror::Error)]
pub enum SeedError {
    /// An `erly_etf::Term` value could not be converted to a DREAM term
    /// (an unrepresentable shape, e.g. a pid/ref/port literal that cannot
    /// appear in a config file but is structurally rejected by the codec).
    #[error("failed to convert config value to a DREAM term: {0}")]
    TermConversion(#[from] dreamvm_etf::EtfError),
}

/// Error parsing a `.app` resource off disk into [`AppKeys`].
#[derive(Debug, thiserror::Error)]
pub enum LoadAppError {
    /// `erly-app-resource` failed to parse the source bytes (not a
    /// well-formed `{application, Name, Properties}.` term).
    #[error("parse: {0}")]
    Parse(#[from] erly_app_resource::AppResourceError),
    /// A `mod`-callback `StartArgs` or an `env` value did not convert to
    /// a DREAM term.
    #[error("term conversion: {0}")]
    Term(#[from] dreamvm_etf::EtfError),
}

/// Parse an OTP `.app` / `.app.src` source byte stream and project it into the
/// controller-shaped [`AppKeys`].
///
/// Returns `(Name, AppKeys)` so the caller can pass both straight into
/// [`ApplicationController::load`]. The keys cover the boot-path-relevant
/// subset (`vsn`, `description`, `applications` deps, `mod` callback, `env`);
/// other properties are ignored at v0.5 per [`AppKeys`]'s scope doc.
///
/// `Vsn::Literal` is mapped to `Some(s)`; the rebar3 directive forms
/// ([`Vsn::Vcs`] / [`Vsn::Cmd`] / [`Vsn::File`] / [`Vsn::VcsTagged`]) yield
/// `None` -- OTP's `.app` files (the boot-path consumers) always carry literal
/// strings; directive forms appear only in `.app.src` sources tools resolve at
/// build time.
///
/// OTP source: `application_controller.erl::make_appl_i/1` parses the same
/// 3-tuple shape; this is the equivalent end-to-end for the DREAM
/// `application_controller:load_application/1` intercept's disk path.
pub fn load_app_keys_from_source(
    bytes: &[u8],
    atoms: &AtomTable,
) -> Result<(String, AppKeys), LoadAppError> {
    let app = erly_app_resource::from_source_bytes(bytes)?;
    let name = app.name.as_str().to_string();
    let keys = app_to_keys(&app, atoms)?;
    Ok((name, keys))
}

/// Project a parsed [`App`] resource into the controller-shaped [`AppKeys`].
///
/// Public alongside [`load_app_keys_from_source`] for callers that already
/// have a parsed [`App`] (e.g. via [`erly_app_resource::from_term`] from an
/// ETF source rather than text).
pub fn app_to_keys(app: &App, atoms: &AtomTable) -> Result<AppKeys, LoadAppError> {
    let vsn = match &app.vsn {
        Some(Vsn::Literal(s)) => Some(s.clone()),
        Some(Vsn::Vcs(_) | Vsn::Cmd(_) | Vsn::File(_) | Vsn::VcsTagged { .. }) | None => None,
    };
    let atoms_to_strings = |xs: &[erly_symbols::Atom]| -> Vec<String> {
        xs.iter().map(|a| a.as_str().to_string()).collect()
    };
    let callback = match &app.mod_callback {
        Some(mc) => {
            let module = intern(atoms, mc.module.as_str());
            let start_args = etf_to_dream(&mc.args, atoms)?;
            Some(AppCallback { module, start_args })
        }
        None => None,
    };
    let env = app
        .env
        .iter()
        .map(|(k, v)| {
            let k_term = atom_term(atoms, k.as_str());
            let v_term = etf_to_dream(v, atoms)?;
            Ok::<(Term, Term), LoadAppError>((k_term, v_term))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let start_phases = app
        .start_phases
        .as_ref()
        .map(|phases| -> Result<Vec<(String, Term)>, LoadAppError> {
            phases
                .iter()
                .map(|StartPhase { phase, args }| {
                    Ok((phase.as_str().to_string(), etf_to_dream(args, atoms)?))
                })
                .collect()
        })
        .transpose()?;
    Ok(AppKeys {
        description: app.description.clone(),
        id: app.id.clone(),
        vsn,
        modules: atoms_to_strings(&app.modules),
        max_p: map_max_limit(app.max_p),
        max_t: map_max_limit(app.max_t),
        registered: atoms_to_strings(&app.registered),
        included_applications: atoms_to_strings(&app.included_applications),
        optional_applications: atoms_to_strings(&app.optional_applications),
        dependencies: atoms_to_strings(&app.applications),
        env,
        callback,
        start_phases,
    })
}

fn map_max_limit(value: Option<ResourceMaxLimit>) -> ControllerMaxLimit {
    match value {
        None | Some(ResourceMaxLimit::Infinity) => ControllerMaxLimit::Infinity,
        Some(ResourceMaxLimit::Limit(n)) => ControllerMaxLimit::Limit(n),
    }
}

/// Seed an application's `.app` env section into `ac_tab` (precedence rung 1).
///
/// This is the file-level equivalent of what B1 does internally on
/// `application:load` with an in-memory key set: it converts the `.app`
/// resource's `{env, [{Key, Val}]}` pairs to DREAM terms and writes them via
/// [`ApplicationController::set_env`]. Use it when ingesting a `.app`/`.app.src`
/// file parsed by `erly-app-resource` (the on-disk path D1 resolves) rather
/// than the in-memory resource term B1's boot path accepts.
///
/// Subsequent `sys.config` seeding ([`seed_sys_config`]) overwrites any key
/// also present here, matching OTP's `.app`-then-`sys.config` order.
pub fn seed_app_env(
    ctrl: &mut ApplicationController,
    ets: &mut EtsRegistry,
    atoms: &AtomTable,
    app: &App,
) -> Result<(), SeedError> {
    let app_name = app.name.as_str();
    for (key, val) in &app.env {
        let key_term = atom_term(atoms, key.as_str());
        let val_term = etf_to_dream(val, atoms)?;
        ctrl.set_env(app_name, key_term, val_term, false, ets, atoms);
    }
    Ok(())
}

/// Seed a parsed `sys.config` into `ac_tab` (precedence rung 2).
///
/// Walks the merged per-application env (OTP `merge_env/2` last-wins across
/// duplicate `App` entries; first-wins within one entry -- both handled by
/// [`SysConfig::merged_env`]) and writes each `{App, Key, Val}` via
/// [`ApplicationController::set_env`], overwriting any `.app`-seeded value for
/// the same key. Returns the number of `(App, Key)` pairs seeded.
///
/// `Include` entries are skipped here; resolve them first with
/// `SysConfig::resolved_with` if the deployment uses include chaining (the
/// v0.5 acceptance uses a single flat `sys.config`, so include resolution is a
/// caller concern, not seeded automatically).
pub fn seed_sys_config(
    ctrl: &mut ApplicationController,
    ets: &mut EtsRegistry,
    atoms: &AtomTable,
    config: &SysConfig,
) -> Result<usize, SeedError> {
    let mut seeded = 0usize;
    for (app, env) in config.merged_env() {
        let app_name = app.as_str();
        for (key, val) in env {
            let key_term = atom_term(atoms, key.as_str());
            let val_term = etf_to_dream(&val, atoms)?;
            ctrl.set_env(app_name, key_term, val_term, false, ets, atoms);
            seeded += 1;
        }
    }
    Ok(seeded)
}

/// Intern an atom name into a DREAM atom term.
fn atom_term(atoms: &AtomTable, name: &str) -> Term {
    Term(Repr::Atom(intern(atoms, name)))
}

/// Intern an atom name into an `AtomIndex`.
fn intern(atoms: &AtomTable, name: &str) -> AtomIndex {
    atoms.intern(name).expect("atom table cap exceeded seeding")
}

#[cfg(test)]
mod tests {
    use super::*;
    use erly_config::parse_sys_config;
    use erly_symbols::{Atom, Pid as ErlPid};

    fn pid() -> ErlPid {
        ErlPid::new(Atom::from_utf8(b"nonode@nohost").unwrap(), 0, 0, 0)
    }

    fn setup() -> (ApplicationController, EtsRegistry, AtomTable) {
        (
            ApplicationController::new(pid()),
            EtsRegistry::new(),
            AtomTable::default(),
        )
    }

    /// Read back an env value as the DREAM term `ac_tab` holds, for assertions.
    fn get_env(
        ctrl: &ApplicationController,
        ets: &EtsRegistry,
        atoms: &AtomTable,
        app: &str,
        key: &str,
    ) -> Option<Term> {
        let key_term = Term(Repr::Atom(atoms.intern(key).unwrap()));
        ctrl.get_env(app, &key_term, ets, atoms)
    }

    #[test]
    fn sys_config_seeds_into_ac_tab_observable_via_get_env() {
        // The core B2 invariant: a parsed sys.config seeds ac_tab through B1's
        // controller API, and get_env (B1's read path) returns the value.
        let (mut ctrl, mut ets, atoms) = setup();
        let cfg = parse_sys_config(b"[{myapp, [{port, 8080}, {host, localhost}]}].").unwrap();
        let n = seed_sys_config(&mut ctrl, &mut ets, &atoms, &cfg).unwrap();
        assert_eq!(n, 2);

        // port -> integer 8080.
        assert_eq!(
            get_env(&ctrl, &ets, &atoms, "myapp", "port"),
            Some(Term::int(8080))
        );
        // host -> atom localhost.
        assert_eq!(
            get_env(&ctrl, &ets, &atoms, "myapp", "host"),
            Some(Term(Repr::Atom(atoms.intern("localhost").unwrap())))
        );
    }

    #[test]
    fn sys_config_overrides_app_env() {
        // .app env seeds `port => 4000`; sys.config overrides to `8080`.
        // Precedence: sys.config > .app env.
        let (mut ctrl, mut ets, atoms) = setup();
        let app = App {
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
        seed_app_env(&mut ctrl, &mut ets, &atoms, &app).unwrap();
        assert_eq!(
            get_env(&ctrl, &ets, &atoms, "myapp", "port"),
            Some(Term::int(4000))
        );

        let cfg = parse_sys_config(b"[{myapp, [{port, 8080}]}].").unwrap();
        seed_sys_config(&mut ctrl, &mut ets, &atoms, &cfg).unwrap();

        // sys.config wins for the overlapping key.
        assert_eq!(
            get_env(&ctrl, &ets, &atoms, "myapp", "port"),
            Some(Term::int(8080))
        );
        // the .app-only key survives (independent seeding).
        assert_eq!(
            get_env(&ctrl, &ets, &atoms, "myapp", "only_in_app"),
            Some(Term::int(1))
        );
    }

    #[test]
    fn runtime_set_env_overrides_both_seeds() {
        // Precedence top rung: a later set_env (the running code's write, which
        // in production routes through B1's interception) overwrites the
        // sys.config seed, which overwrote the .app seed.
        let (mut ctrl, mut ets, atoms) = setup();
        let cfg = parse_sys_config(b"[{myapp, [{port, 8080}]}].").unwrap();
        seed_sys_config(&mut ctrl, &mut ets, &atoms, &cfg).unwrap();

        // Simulate the runtime set_env/3 write (same ac_tab key path).
        let key = Term(Repr::Atom(atoms.intern("port").unwrap()));
        ctrl.set_env("myapp", key, Term::int(9000), false, &mut ets, &atoms);
        assert_eq!(
            get_env(&ctrl, &ets, &atoms, "myapp", "port"),
            Some(Term::int(9000))
        );
    }

    #[test]
    fn binary_and_list_values_round_trip() {
        // sys.config commonly carries binaries (secret_key_base) and lists.
        let (mut ctrl, mut ets, atoms) = setup();
        let cfg = parse_sys_config(b"[{phoenix, [{secret, <<\"abc\">>}, {hosts, [localhost]}]}].")
            .unwrap();
        seed_sys_config(&mut ctrl, &mut ets, &atoms, &cfg).unwrap();

        match get_env(&ctrl, &ets, &atoms, "phoenix", "secret").map(|t| t.into_repr()) {
            Some(Repr::Binary(bytes)) => assert_eq!(bytes.as_slice(), b"abc"),
            other => panic!("expected binary secret, got {other:?}"),
        }
        // hosts -> [localhost] (a cons cell).
        match get_env(&ctrl, &ets, &atoms, "phoenix", "hosts").map(|t| t.into_repr()) {
            Some(Repr::Cons(_)) => {}
            other => panic!("expected a list for hosts, got {other:?}"),
        }
    }

    #[test]
    fn multi_app_sys_config_seeds_each_independently() {
        let (mut ctrl, mut ets, atoms) = setup();
        let cfg = parse_sys_config(b"[{a, [{k, 1}]}, {b, [{k, 2}]}].").unwrap();
        seed_sys_config(&mut ctrl, &mut ets, &atoms, &cfg).unwrap();
        assert_eq!(get_env(&ctrl, &ets, &atoms, "a", "k"), Some(Term::int(1)));
        assert_eq!(get_env(&ctrl, &ets, &atoms, "b", "k"), Some(Term::int(2)));
    }
}
