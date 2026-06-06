//! Full `ApplicationController` state (ADR 0012: moved from `dreamvm-application`
//! to `dreamvm-sched`). The `dreamvm-application` crate is removed from the
//! workspace; this module carries the same behavior so the `--start` without
//! `--boot` daemon path continues to work via the `dispatch_application_controller`
//! intercept in `dreamvm-interp`.
//!
//! The `dispatch_application_controller` intercept in `dreamvm-interp` routes
//! `application_controller:*` BEAM calls into this Rust state machine, enabling
//! `application:ensure_all_started/1` to work without a running OTP
//! `application_controller.beam` gen_server.

use std::collections::HashMap;

use dreamvm_atom_table::AtomTable;
use dreamvm_ets::{AccessMode, EtsRegistry, TableId, TableOptions, TableType};
use dreamvm_term::{AtomIndex, Repr, Term};
use erly_symbols::Pid as ErlPid;

/// The OTP application start type (a.k.a. restart type).
///
/// Decides what happens to the node when the application's top supervisor
/// exits. OTP source: `application_controller.erl` start_application/2 doc
/// comment (lines 226-247) and `application_master.erl` terminate handling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartType {
    /// If the application terminates, all other applications and the node
    /// are terminated. OTP: `permanent`.
    Permanent,
    /// If the application terminates with reason `normal`, this is reported
    /// and the node stays up; any other reason -- including `shutdown` --
    /// takes the node down. OTP: `transient` (the clean case is keyed on
    /// `Reason =:= normal` only).
    Transient,
    /// If the application terminates (normally or not), it is reported and
    /// no other application is affected. OTP: `temporary`.
    Temporary,
}

impl StartType {
    /// Parse the start-type atom passed to `application:start/2`. OTP
    /// `application.erl` start/2 accepts `permanent | transient | temporary`
    /// and defaults to `temporary` for `application:start/1` (line 411).
    pub fn from_atom(name: &str) -> Option<Self> {
        match name {
            "permanent" => Some(Self::Permanent),
            "transient" => Some(Self::Transient),
            "temporary" => Some(Self::Temporary),
            _ => None,
        }
    }

    /// The atom name as OTP spells it (for `which_applications` and reports).
    pub fn as_atom_str(self) -> &'static str {
        match self {
            Self::Permanent => "permanent",
            Self::Transient => "transient",
            Self::Temporary => "temporary",
        }
    }

    /// Whether an exit with the given reason atom must take the node down,
    /// per the start-type policy.
    ///
    /// - `permanent`: any exit (even `normal`) takes the node down.
    /// - `transient`: takes the node down on any reason *except* `normal`. In
    ///   particular `shutdown` DOES take the node down -- OTP keys the clean
    ///   case on `Reason =:= normal` only, and a terminating supervision tree
    ///   exits with `shutdown`, not `normal` (see citation below).
    /// - `temporary`: never takes the node down.
    ///
    /// OTP source:
    /// `~/github/erlang/otp/lib/kernel/src/application_controller.erl:1246`
    /// -- `handle_info({'EXIT', ...})` matches `{_AppName, transient} when
    /// Reason =:= normal` for the clean (`{noreply, ...}`) path; every other
    /// reason (including `shutdown`) falls through to the `{_AppName, Type}`
    /// clause that returns `{stop, {application_terminated, ...}}`, halting the
    /// controller and thus the node. `permanent` always reaches that clause.
    /// The doc note at `application.erl:534` ("when a supervision tree
    /// terminates, the reason is set to shutdown, not normal") confirms why
    /// `shutdown` is *not* clean for transient.
    pub fn exit_takes_node_down(self, reason_is_normal: bool) -> bool {
        match self {
            Self::Permanent => true,
            Self::Transient => !reason_is_normal,
            Self::Temporary => false,
        }
    }
}

/// The parsed key/value set of an application's `.app` resource, as handed in
/// by [`ApplicationController::load`].
///
/// Covers every key OTP's `application_controller:get_key/2`
/// (`lib/kernel/src/application_controller.erl::get_key/2`) projects from
/// `#appl{}` / `#appl_data{}`: `description`, `id`, `vsn`,
/// `modules`, `maxP`, `maxT`, `registered`, `included_applications`,
/// `optional_applications`, `applications`, `env`, `mod`, `start_phases`. A
/// key absent from the `.app` source surfaces as the OTP default
/// (`[]`, `infinity`, or `undefined`) so a boot path
/// pattern-matching `{ok, _} = get_key(App, K)` never `badmatch`es on a key
/// that simply wasn't in the source. The full-coverage shape was added in
/// the Phase 3 design pass to batch-fix the iterative "next get_key clause
/// raises {badmatch, undefined}" surfaces. `dreamvm-config` (B2) owns the
/// `App` -> `AppKeys` projection.
#[derive(Debug, Clone, Default)]
pub struct AppKeys {
    /// `{ok, Descr}` value for `get_key(App, description)`. OTP `#appl.descr`.
    pub description: Option<String>,
    /// `{ok, Id}` value for `get_key(App, id)`. OTP `#appl.id`. Defaults to
    /// `""` (the empty charlist) when the `.app` source omits the key.
    pub id: Option<String>,
    /// `{ok, Vsn}` value for `get_key(App, vsn)`. OTP `#appl.vsn`.
    pub vsn: Option<String>,
    /// `{ok, Modules}` value for `get_key(App, modules)`. OTP
    /// `#appl_data.mods`. Defaults to `[]` when absent.
    pub modules: Vec<String>,
    /// `{ok, MaxP}` value for `get_key(App, maxP)`. OTP `#appl_data.maxP`,
    /// `pos_integer() | infinity` (default `infinity`).
    pub max_p: MaxLimit,
    /// `{ok, MaxT}` value for `get_key(App, maxT)`. OTP `#appl_data.maxT`,
    /// `pos_integer() | infinity` (default `infinity`).
    pub max_t: MaxLimit,
    /// `{ok, Registered}` value for `get_key(App, registered)`. OTP
    /// `#appl_data.regs`. Defaults to `[]` when absent.
    pub registered: Vec<String>,
    /// `{ok, IncludedApps}` value for `get_key(App, included_applications)`.
    /// OTP `#appl.inc_apps`. Defaults to `[]` when absent.
    pub included_applications: Vec<String>,
    /// The `optional_applications` key. OTP `#appl.opt_apps`;
    /// `ensure_all_started` pattern-matches
    /// `{ok, OptionalApps} = get_key(Name, optional_applications)` so an
    /// absent entry is `[]`, not `undefined`.
    pub optional_applications: Vec<String>,
    /// The `applications` key: apps that must be running first. OTP
    /// `#appl.apps`; checked by `ensure_all_started`.
    pub dependencies: Vec<String>,
    /// The `env` key: initial `{Key, Val}` environment, seeded into `ac_tab`
    /// on load. OTP seeds these as `{{env, App, Key}, Val}` objects.
    pub env: Vec<(Term, Term)>,
    /// The `mod` key: the callback module name and its start args term.
    /// `None` means a library application (no callback module) -- OTP's
    /// `#appl_data{mod=[]}` case in `spawn_starter` (line 1440), which
    /// "starts" immediately with `{ok, undefined}`.
    pub callback: Option<AppCallback>,
    /// The `start_phases` key. OTP `#appl_data.phases`; either a list of
    /// `{Phase, PhaseArgs}` pairs or the atom `undefined` (the OTP default
    /// when the source omits the key). DREAM models the absence as `None`,
    /// which `get_key` projects to the OTP atom `undefined` inside `{ok, _}`.
    pub start_phases: Option<Vec<(String, Term)>>,
}

/// OTP `pos_integer() | infinity` shape used by `maxP` / `maxT`.
///
/// Defaults to [`MaxLimit::Infinity`] so an `AppKeys::default()` produces
/// the same get_key value an OTP application without explicit `maxP` / `maxT`
/// would return.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MaxLimit {
    /// A positive integer cap.
    Limit(u64),
    /// The atom `infinity`. OTP default.
    #[default]
    Infinity,
}

/// The application callback spec from the `.app`'s `mod` key:
/// `{Module, StartArgs}`. OTP `#appl_data.mod`.
#[derive(Debug, Clone)]
pub struct AppCallback {
    /// The callback module (implements the `application` behaviour).
    pub module: AtomIndex,
    /// The `StartArgs` term passed as the second element to
    /// `Module:start(Type, StartArgs)`.
    pub start_args: Term,
}

/// A started application's controller-side record.
///
/// OTP keeps three parallel lists in `#state{}`: `loaded`, `started`
/// (`{Name, RestartType}`), and `running` (`{Name, MasterPid}`). DREAM folds
/// the started + running views into this one record because the master and
/// the running registration always move together in the synchronous Rust
/// boot path.
#[derive(Debug, Clone)]
pub struct StartedApp {
    /// The application name.
    pub name: String,
    /// The configured start type. Drives the exit policy.
    pub start_type: StartType,
    /// The application master pid (links the top supervisor to the
    /// controller). `None` for a library application (no callback module).
    pub master: Option<ErlPid>,
    /// The application's top supervisor pid, as returned by the callback
    /// `Mod:start/2` -> `{ok, SupPid}`. `None` for a library application.
    pub top_sup: Option<ErlPid>,
}

/// Errors the controller surfaces. These map to the `{error, Reason}` shapes
/// OTP's `application:start/1` and friends return.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControllerError {
    /// The application is not loaded and its `.app` was not handed in. OTP:
    /// `{error, {"no such file or directory", _}}` from `prim_load`, or a
    /// load failure. DREAM surfaces a structured variant.
    NotLoaded(String),
    /// `application:start` on an already-started app. OTP returns
    /// `{error, {already_started, App}}` (application.erl:415-420 via the
    /// `is_running` short-circuit).
    AlreadyStarted(String),
    /// A dependency is not running and `start` (not `ensure_all_started`)
    /// was used. OTP: `{error, {not_started, Dep}}` (application.erl:421).
    NotStarted(String),
    /// The callback `Mod:start/2` returned something other than `{ok, Pid}` or
    /// `{ok, Pid, State}`. OTP: `{error, {bad_return, {{M,F,A}, Return}}}`
    /// surfaced through the master (application_master.erl start_it).
    BadStartReturn(Term),
}

impl ControllerError {
    /// Render as the `{error, Reason}` term OTP's `application:start` returns.
    /// Requires an [`AtomTable`] to intern the reason atoms.
    pub fn to_error_term(&self, atoms: &AtomTable) -> Term {
        let intern = |s: &str| Term(Repr::Atom(atoms.intern(s).expect("atom cap")));
        let reason = match self {
            Self::NotLoaded(app) => Term(Repr::Tuple(vec![
                intern("not_loaded"),
                intern_app(atoms, app),
            ])),
            Self::AlreadyStarted(app) => Term(Repr::Tuple(vec![
                intern("already_started"),
                intern_app(atoms, app),
            ])),
            Self::NotStarted(dep) => Term(Repr::Tuple(vec![
                intern("not_started"),
                intern_app(atoms, dep),
            ])),
            Self::BadStartReturn(ret) => Term(Repr::Tuple(vec![intern("bad_return"), ret.clone()])),
        };
        Term(Repr::Tuple(vec![intern("error"), reason]))
    }
}

/// The result of attempting to boot one application's callback module.
///
/// The controller cannot itself run `Mod:start/2` (that lives in the
/// interpreter, which depends on this crate -- see the crate docs on the
/// one-way edge). [`ApplicationController::start_application`] therefore
/// returns a [`StartOutcome`] describing *what the caller must do*: either
/// the app is already running / is a library app (nothing to run), or the
/// caller must invoke a callback MFA and feed the result back via
/// [`ApplicationController::record_started`].
#[derive(Debug, Clone)]
pub enum StartOutcome {
    /// Already started -- `application:start` is idempotent and returns `ok`.
    /// OTP: the `is_running` short-circuit (application.erl:376-383).
    AlreadyRunning,
    /// A library application (no `mod` key): register as started with no
    /// master and return `ok`. OTP `spawn_starter` `#appl_data{mod=[]}` clause
    /// (application_controller.erl:1440).
    NoCallback,
    /// The caller must run `module:start(TypeAtom, StartArgs)` under an
    /// application master, then call [`ApplicationController::record_started`]
    /// with the `{ok, SupPid}` it returns.
    ///
    /// B1b: the interpreter redirects the calling process into the
    /// `dreamvm_app_master:boot/4` BEAM protocol with `(app, module,
    /// type_atom, start_args)`, so the callback's own
    /// `proc_lib:start_link`/`receive` park-and-resume on a real scheduler
    /// process instead of faulting inside `apply_fun` (the B1 deferral). The
    /// master records the result via `register_started/4`.
    RunCallback {
        /// The application name (the master records the start back against the
        /// controller under this name via `register_started/4`).
        app: String,
        /// The callback module to invoke (`Mod:start/2`).
        module: AtomIndex,
        /// `StartArgs` -- the second argument to `start/2`.
        start_args: Term,
        /// The start type (becomes the first `start/2` argument as an atom).
        start_type: StartType,
    },
}

/// DREAM's `application_controller`: tracks loaded/started applications and
/// owns the `ac_tab` environment table.
///
/// The scheduler owns one instance per node and threads a mutable borrow into
/// each interpreter slot (`ProcessBifCtx`). The interpreter intercepts
/// `application_controller:*` MFAs and routes them here.
#[derive(Debug)]
pub struct ApplicationController {
    /// The registered controller pid. Owns `ac_tab` and is the link target
    /// for every application master.
    controller_pid: ErlPid,
    /// The `ac_tab` environment + metadata table id. `None` until
    /// [`Self::ensure_ac_tab`] creates it.
    ac_tab: Option<TableId>,
    /// Loaded but not necessarily started applications, keyed by name.
    /// OTP `#state.loaded`.
    loaded: HashMap<String, AppKeys>,
    /// Started applications, in start order. OTP `#state.started` +
    /// `#state.running`.
    started: Vec<StartedApp>,
}

impl ApplicationController {
    /// Construct a controller registered under `controller_pid`.
    ///
    /// The pid should be the one registered as the `application_controller`
    /// atom in the process table. The `ac_tab` table is created lazily on the
    /// first env operation (or eagerly via [`Self::ensure_ac_tab`]).
    pub fn new(controller_pid: ErlPid) -> Self {
        Self {
            controller_pid,
            ac_tab: None,
            loaded: HashMap::new(),
            started: Vec::new(),
        }
    }

    /// The controller pid (link target for application masters).
    pub fn controller_pid(&self) -> &ErlPid {
        &self.controller_pid
    }

    /// Create the `ac_tab` environment table if it does not yet exist, owned
    /// by the controller pid, and return its id.
    ///
    /// OTP creates `ac_tab` as a public named set in
    /// `application_controller:init/1`. DREAM uses a `set` named `ac_tab`
    /// with keypos 1 -- the env objects are `{{env, App, Key}, Val}`.
    pub fn ensure_ac_tab(&mut self, ets: &mut EtsRegistry, atoms: &AtomTable) -> TableId {
        if let Some(id) = self.ac_tab {
            return id;
        }
        let name = Term(Repr::Atom(atoms.intern("ac_tab").expect("atom cap")));
        // OTP creates ac_tab as a public named set so any process can read env
        // (application:get_env runs in arbitrary user processes).
        let opts = TableOptions {
            table_type: TableType::Set,
            access: AccessMode::Public,
            named_table: true,
            ..TableOptions::default()
        };
        let id = ets
            .new_table(name, opts, self.controller_pid.clone())
            .expect("ac_tab creation must succeed once");
        self.ac_tab = Some(id);
        id
    }

    /// The `ac_tab` table id, if created. The accessor B2 (`dreamvm-config`)
    /// uses to read/write env objects via the `ets:*` BIFs directly.
    pub fn ac_tab(&self) -> Option<TableId> {
        self.ac_tab
    }

    // -- application:load/1,2 -------------------------------------------------

    /// Register an application's `.app` key set and seed its environment into
    /// `ac_tab`, without starting it. OTP `load_application/1`
    /// (application_controller.erl:219) -> `handle_call({load_application,...})`.
    ///
    /// Re-loading an already-loaded application is idempotent here (OTP returns
    /// `{error, {already_loaded, App}}`; the caller decides whether that is an
    /// error -- `start_boot_application` treats it as success).
    pub fn load(
        &mut self,
        app: &str,
        keys: AppKeys,
        ets: &mut EtsRegistry,
        atoms: &AtomTable,
    ) -> bool {
        let already = self.loaded.contains_key(app);
        // Seed env into ac_tab as {{env, App, Key}, Val} objects.
        self.ensure_ac_tab(ets, atoms);
        for (key, val) in &keys.env {
            self.put_env_object(app, key.clone(), val.clone(), ets, atoms);
        }
        self.loaded.insert(app.to_string(), keys);
        !already
    }

    /// `unload/1`: drop the loaded keys and the app's env objects. OTP
    /// `unload_application/1` (application_controller.erl:222).
    pub fn unload(&mut self, app: &str, ets: &mut EtsRegistry, atoms: &AtomTable) -> bool {
        let existed = self.loaded.remove(app).is_some();
        if existed {
            self.clear_app_env(app, ets, atoms);
        }
        existed
    }

    /// Whether the application is loaded. OTP `ets:member(ac_tab, {loaded,_})`.
    pub fn is_loaded(&self, app: &str) -> bool {
        self.loaded.contains_key(app)
    }

    /// Whether the application is running. OTP `is_running/1`
    /// (application_controller.erl:260).
    pub fn is_running(&self, app: &str) -> bool {
        self.started.iter().any(|s| s.name == app)
    }

    // -- application:start/1,2 ------------------------------------------------

    /// Begin starting an application. Returns the [`StartOutcome`] telling the
    /// caller (the interpreter) whether it must run the callback `Mod:start/2`.
    ///
    /// `require_deps_running` mirrors the difference between `application:start`
    /// (deps must already be running -> `{error,{not_started,Dep}}`) and
    /// `ensure_all_started` (deps are started recursively by the caller before
    /// this call). OTP application.erl:415-421.
    pub fn start_application(
        &mut self,
        app: &str,
        start_type: StartType,
        require_deps_running: bool,
    ) -> Result<StartOutcome, ControllerError> {
        if self.is_running(app) {
            return Ok(StartOutcome::AlreadyRunning);
        }
        let keys = self
            .loaded
            .get(app)
            .ok_or_else(|| ControllerError::NotLoaded(app.to_string()))?;

        if require_deps_running {
            // OTP application_controller:find_missing_dependency excludes
            // opt_apps from the check (application_controller.erl:1461) so an
            // optional dep that failed to load (e.g. websock_adapter listing
            // plug_cowboy alongside bandit) does not trip the not_started
            // guard. Mirror that filter.
            for dep in &keys.dependencies {
                if keys.optional_applications.iter().any(|o| o == dep) {
                    continue;
                }
                if !self.is_running(dep) {
                    return Err(ControllerError::NotStarted(dep.clone()));
                }
            }
        }

        match &keys.callback {
            None => {
                // Library application: nothing to run; register immediately.
                self.started.push(StartedApp {
                    name: app.to_string(),
                    start_type,
                    master: None,
                    top_sup: None,
                });
                Ok(StartOutcome::NoCallback)
            }
            Some(cb) => Ok(StartOutcome::RunCallback {
                app: app.to_string(),
                module: cb.module.clone(),
                start_args: cb.start_args.clone(),
                start_type,
            }),
        }
    }

    /// Record a successful callback boot: the application master `master`
    /// links the top supervisor `top_sup` (returned by `Mod:start/2` as
    /// `{ok, SupPid}`) to the controller. OTP: `application_master:start_link`
    /// + `gen_server:cast({application_started, ...})` updating `#state.running`.
    ///
    /// The interpreter calls this after running the callback MFA and parsing
    /// `{ok, SupPid}` / `{ok, SupPid, _State}`.
    pub fn record_started(
        &mut self,
        app: &str,
        start_type: StartType,
        master: ErlPid,
        top_sup: ErlPid,
    ) {
        if self.is_running(app) {
            return;
        }
        self.started.push(StartedApp {
            name: app.to_string(),
            start_type,
            master: Some(master),
            top_sup: Some(top_sup),
        });
    }

    /// `stop/1`: deregister a running application and return its top
    /// supervisor pid (which the caller must shut down). OTP `stop_application`
    /// (application_controller.erl:285) returns `ok` even for an unknown app.
    pub fn stop_application(&mut self, app: &str) -> Option<StartedApp> {
        if let Some(pos) = self.started.iter().position(|s| s.name == app) {
            Some(self.started.remove(pos))
        } else {
            None
        }
    }

    // -- config reload (OTP release_handler sequence) ------------------------

    /// `application_controller:prep_config_change/0`: snapshot every running
    /// application's current env as `[{App, Env}]`, to be passed back to
    /// `config_change/1` after the env has been updated.
    ///
    /// OTP `handle_call(prep_config_change, ...)`:
    ///   `EnvBefore = lists:reverse(do_prep_config_change(RunningApps))`
    ///   where `do_prep_config_change` accumulates `[{App, get_all_env(App)}]`.
    ///
    /// The canonical caller sequence (OTP `release_handler.erl:1166`):
    ///   1. `EnvBefore = application_controller:prep_config_change()`
    ///   2. (update env via `change_application_data/2` or `set_env`)
    ///   3. `application_controller:config_change(EnvBefore)`
    pub fn prep_config_change(&self, ets: &EtsRegistry, atoms: &AtomTable) -> Term {
        // Walk running apps in start order (matching OTP's lists:reverse of the
        // accumulated pairs -- OTP prepends, then reverses, yielding start order).
        let pairs: Vec<Term> = self
            .started
            .iter()
            .map(|s| {
                let env = self.get_all_env(&s.name, ets, atoms);
                Term(Repr::Tuple(vec![intern_app(atoms, &s.name), env]))
            })
            .collect();
        list_from_vec(pairs)
    }

    /// `application_controller:change_application_data/2`:
    /// `(Applications, Config)` where
    ///   - `Applications` is `[{application, Name, Keys}]` updated app specs
    ///   - `Config` is `[{App, [{Key,Val}]}]` sys.config env overlay (often `[]`)
    ///
    /// Updates every loaded app that appears in `Applications`: re-parses its
    /// keys and reseeds its env, then applies the `Config` overlay on top.
    ///
    /// OTP `handle_call({change_application_data, Applications, Config}, ...)`:
    ///   for each loaded app that appears in `Applications`, call
    ///   `do_change_appl` which merges env from the new spec + sys.config +
    ///   command-line and updates `ac_tab`. DREAM mirrors the merge logic;
    ///   command-line env merging is omitted (DREAM does not expose `-AppName Key Val`
    ///   env injection today).
    ///
    /// Returns `ok` on success, `{error, Reason}` if parsing fails for any app.
    pub fn change_application_data(
        &mut self,
        applications: &Term,
        config: &Term,
        ets: &mut EtsRegistry,
        atoms: &AtomTable,
    ) -> Term {
        let ok = || intern_app(atoms, "ok");
        // Parse the Config overlay: [{App, [{Key,Val}]}] -> HashMap<String, Vec<(Term,Term)>>
        let config_overlay = parse_config_overlay(config);

        for spec in iter_list(applications) {
            let Some((name, mut new_keys)) = parse_app_resource_ac(&spec) else {
                continue;
            };
            // Merge the Config overlay env on top of the spec's env.
            if let Some(overlay) = config_overlay.get(&name) {
                for (k, v) in overlay {
                    if let Some(slot) = new_keys.env.iter_mut().find(|(ek, _)| ek == k) {
                        slot.1 = v.clone();
                    } else {
                        new_keys.env.push((k.clone(), v.clone()));
                    }
                }
            }
            // Update loaded keys (preserves running state, only updates static keys + env).
            self.clear_app_env(&name, ets, atoms);
            let env_pairs = new_keys.env.clone();
            self.loaded.insert(name.clone(), new_keys);
            // Reseed env into ac_tab from the updated spec.
            self.ensure_ac_tab(ets, atoms);
            for (key, val) in env_pairs {
                self.put_env_object(&name, key, val, ets, atoms);
            }
        }
        ok()
    }

    /// `application_controller:config_change/1`: diff each running app's
    /// current env against the `EnvBefore` snapshot (from `prep_config_change`)
    /// and invoke `Mod:config_change(Changed, New, Removed)` for each app
    /// whose env changed.
    ///
    /// OTP `handle_call({config_change, EnvBefore}, ...)` -> `do_config_change`.
    /// For each running app, compute `do_config_diff(EnvNow, EnvBefore)`:
    ///
    /// - `Changed` = keys present in both but with different values
    /// - `New` = keys present in EnvNow but not EnvBefore
    /// - `Removed` = keys present in EnvBefore but not EnvNow
    ///
    /// If diff is non-empty, call `Mod:config_change(Changed, New, Removed)`.
    ///   `config_change/3` is an `optional_callback`; `{'EXIT', {undef, _}}`
    ///   is treated as `ok`.
    ///
    /// **Chain A dependency**: The BEAM callback invocation requires a running
    /// OTP `application_controller` gen_server (Chain A, task #36). Until
    /// Chain A lands, this implementation computes the diff correctly but
    /// **skips the callback** for apps with a `mod` key whose env changed.
    /// This is OTP-faithful for the majority case: most applications do not
    /// define `config_change/3` (it is optional), so the undef-catch path
    /// fires and the result is `ok`. Apps that DO define the callback will not
    /// receive it until Chain A ships; this is documented in backlog.md.
    ///
    /// Library apps (no `mod` key) return `{error, {module_not_defined, App}}`
    /// per OTP semantics (application_controller.erl:1828 `{ok, []}` clause).
    ///
    /// Returns `ok` when no errors, `{error, Errors}` when any app's callback
    /// returned an error (OTP `do_config_change` aggregation shape).
    pub fn config_change(&self, env_before: &Term, ets: &EtsRegistry, atoms: &AtomTable) -> Term {
        let ok = || intern_app(atoms, "ok");
        let mut errors: Vec<Term> = Vec::new();

        // Parse EnvBefore: [{App, [{Key,Val}]}]
        let before_map = parse_env_before(env_before);

        for started in &self.started {
            let app = &started.name;
            // Snapshot current env (sorted, matching OTP's `lists:sort`).
            let env_now_term = self.get_all_env(app, ets, atoms);
            let mut env_now: Vec<(Term, Term)> = iter_list(&env_now_term)
                .into_iter()
                .filter_map(|t| match t.into_repr() {
                    Repr::Tuple(kv) if kv.len() == 2 => {
                        let mut it = kv.into_iter();
                        let k = it.next().unwrap();
                        let v = it.next().unwrap();
                        Some((k, v))
                    }
                    _ => None,
                })
                .collect();
            env_now.sort_by(|(k1, _), (k2, _)| term_cmp(k1, k2));

            let mut env_before_app: Vec<(Term, Term)> =
                before_map.get(app).cloned().unwrap_or_default();
            env_before_app.sort_by(|(k1, _), (k2, _)| term_cmp(k1, k2));

            // Compute diff.
            let (changed, new, removed) = config_diff(&env_now, &env_before_app, atoms);

            // Skip apps with no diff.
            if changed.is_empty() && new.is_empty() && removed.is_empty() {
                continue;
            }

            // OTP: check application's `mod` key.
            match self.get_key(app, "mod", atoms) {
                Some(mod_term) if mod_term == Term::nil() => {
                    // Library application: {ok, []} -> {error, {module_not_defined, App}}
                    errors.push(Term(Repr::Tuple(vec![
                        intern_app(atoms, "module_not_defined"),
                        intern_app(atoms, app),
                    ])));
                }
                Some(_mod_callback) => {
                    // App has a callback module. Chain A dependency: cannot invoke
                    // Mod:config_change/3 from the Rust-AC. Treat as ok (matches
                    // the optional-callback undef-catch path for the common case
                    // where config_change/3 is not defined).
                }
                None => {
                    // Application not found (shouldn't happen for a running app).
                    errors.push(Term(Repr::Tuple(vec![
                        intern_app(atoms, "application_not_found"),
                        intern_app(atoms, app),
                    ])));
                }
            }
        }

        if errors.is_empty() {
            ok()
        } else {
            Term(Repr::Tuple(vec![
                intern_app(atoms, "error"),
                list_from_vec(errors),
            ]))
        }
    }

    /// Node teardown: deregister every running application and return their
    /// masters in REVERSE start order (newest-started first), each paired with
    /// its name. The caller (`Scheduler`) then `exit(Master, shutdown)`s each so
    /// every application tree is torn down orderly before the VM goes down.
    ///
    /// OTP `application_controller:terminate/2`
    /// (`application_controller.erl:1263`) walks `S#state.running` -- which is
    /// built newest-first (`keyreplaceadd` prepends, `:1490`) -- and
    /// `exit(Id, shutdown)`s each master. DREAM stores `started` in start order
    /// (it pushes), so reversing it yields OTP's newest-first teardown order.
    /// Library applications (no master) are skipped, matching OTP's
    /// `is_pid(Id)` guard.
    pub fn drain_running_masters(&mut self) -> Vec<(String, ErlPid)> {
        let drained: Vec<(String, ErlPid)> = self
            .started
            .drain(..)
            .rev()
            .filter_map(|s| s.master.map(|m| (s.name, m)))
            .collect();
        drained
    }

    /// An application master process exited. Find the started app whose master
    /// is `master`, deregister it, and return `(app_name, node_down)`:
    /// `node_down` is `true` if the start type takes the node down. Returns
    /// `None` if no started app is mastered by `master` (already stopped, or
    /// never tracked -- e.g. the master died during a normal `stop`).
    ///
    /// B1b: this is the live wiring of the start-type exit policy. OTP's
    /// `application_controller:handle_info({'EXIT', Pid, Reason}, S)`
    /// (`application_controller.erl:1230`) matches the dying master pid in
    /// `#state.running`, deletes it, and applies the `started`-list restart
    /// type: `temporary` -> `{noreply, ...}`; `transient` clean only on
    /// `Reason =:= normal`; otherwise `{stop, {application_terminated, ...}}`
    /// which halts the controller and thus the node. DREAM's controller is a
    /// Rust placeholder rather than a `gen_server` loop, so the scheduler calls
    /// this when a controller-linked master exits and acts on the verdict.
    pub fn master_exited(
        &mut self,
        master: &ErlPid,
        reason_atom: Option<&str>,
    ) -> Option<(String, bool)> {
        let pos = self
            .started
            .iter()
            .position(|s| s.master.as_ref() == Some(master))?;
        let app = self.started.remove(pos);
        // OTP keys the transient clean case on `Reason =:= normal` ONLY;
        // `shutdown` is abnormal for this purpose (a terminating supervision
        // tree exits with `shutdown`). See `application_controller.erl:1246`.
        let reason_is_normal = matches!(reason_atom, Some("normal"));
        Some((
            app.name,
            app.start_type.exit_takes_node_down(reason_is_normal),
        ))
    }

    // -- which_applications / loaded_applications ----------------------------

    /// `which_applications/0`: `[{Name, Descr, Vsn}]` for each running app.
    /// OTP application_controller.erl:294. `Descr`/`Vsn` come from the loaded
    /// `.app` keys (empty string when absent, matching OTP's default `""`).
    ///
    /// `Descr` and `Vsn` are OTP `string()` = charlists, not binaries
    /// (`application.erl:711-713`: `Description :: string(), Vsn :: string()`;
    /// the values originate as charlists in the `.app` resource). DREAM emits
    /// them as proper lists of integer codepoints.
    pub fn which_applications(&self, atoms: &AtomTable) -> Term {
        let entries: Vec<Term> = self
            .started
            .iter()
            .map(|s| {
                let keys = self.loaded.get(&s.name);
                let descr = keys.and_then(|k| k.description.clone()).unwrap_or_default();
                let vsn = keys.and_then(|k| k.vsn.clone()).unwrap_or_default();
                Term(Repr::Tuple(vec![
                    intern_app(atoms, &s.name),
                    charlist(&descr),
                    charlist(&vsn),
                ]))
            })
            .collect();
        list_from_vec(entries)
    }

    /// `loaded_applications/0`: `[{Name, Descr, Vsn}]` for each loaded app.
    /// OTP application_controller.erl:299 (an `ets:select` over the `loaded`
    /// objects).
    pub fn loaded_applications(&self, atoms: &AtomTable) -> Term {
        let entries: Vec<Term> = self
            .loaded
            .iter()
            .map(|(name, keys)| {
                let descr = keys.description.clone().unwrap_or_default();
                let vsn = keys.vsn.clone().unwrap_or_default();
                Term(Repr::Tuple(vec![
                    intern_app(atoms, name),
                    charlist(&descr),
                    charlist(&vsn),
                ]))
            })
            .collect();
        list_from_vec(entries)
    }

    // -- environment (the B2 accessor) ---------------------------------------

    /// `get_env(App, Key)` -> `Some(Val)` when the key is present (`Val` may
    /// itself be the atom `undefined`), `None` when absent. The Rust accessor
    /// B2 wraps this as the `application:get_env/2` BIF, mapping `Some(Val)` to
    /// `{ok, Val}` and `None` to `undefined`.
    ///
    /// Existence vs value: a *stored* `undefined` is a real value and must
    /// return `Some(undefined)`, not absent. OTP achieves this with a fresh
    /// `make_ref()` not-found sentinel
    /// (`~/github/erlang/otp/lib/kernel/src/application_controller.erl:355`,
    /// `get_env(AppName, Key) -> NotFound = make_ref(), ...`). DREAM does the
    /// same distinction with an explicit existence check: `ets:lookup` returns
    /// the matching objects (none -> absent), so a stored `undefined` round-
    /// trips correctly. Phoenix legitimately stores `undefined` config values.
    pub fn get_env(
        &self,
        app: &str,
        key: &Term,
        ets: &EtsRegistry,
        atoms: &AtomTable,
    ) -> Option<Term> {
        let tid = self.ac_tab?;
        let env_key = self.env_key(app, key, atoms);
        // ac_tab is a `set`, so lookup returns at most one {{env,A,K}, Val}
        // object. An empty list means the key is absent; a present object
        // yields its Val (element 2), which may be the atom `undefined`.
        let objects = ets
            .lookup(&tid.to_term(), &self.controller_pid, env_key)
            .ok()?;
        let first = iter_list(&objects).into_iter().next()?;
        match first.into_repr() {
            Repr::Tuple(elems) if elems.len() >= 2 => Some(elems[1].clone()),
            _ => None,
        }
    }

    /// `get_all_env(App)` -> `[{Key, Val}]` for every env object of `App`.
    /// OTP application_controller.erl:369
    /// (`map(fun([Key,Val]) -> {Key,Val} end, ets:match(ac_tab, {{env,App,'$1'},'$2'}))`).
    /// An unloaded app (or one with no env) yields `[]`.
    pub fn get_all_env(&self, app: &str, ets: &EtsRegistry, atoms: &AtomTable) -> Term {
        let Some(tid) = self.ac_tab else {
            return Term::nil();
        };
        // Match the {{env, App, '$1'}, '$2'} objects and project to {Key, Val}.
        let var1 = Term(Repr::Atom(atoms.intern("$1").expect("atom cap")));
        let var2 = Term(Repr::Atom(atoms.intern("$2").expect("atom cap")));
        let env_atom = Term(Repr::Atom(atoms.intern("env").expect("atom cap")));
        let pattern = Term(Repr::Tuple(vec![
            Term(Repr::Tuple(vec![env_atom, intern_app(atoms, app), var1])),
            var2,
        ]));
        let mut pairs = Vec::new();
        if let Ok(matched) = ets.match_object(&tid.to_term(), &self.controller_pid, &pattern) {
            for obj in iter_list(&matched) {
                // obj is {{env, App, Key}, Val}; project to {Key, Val}.
                if let Repr::Tuple(elems) = &obj.0
                    && elems.len() == 2
                    && let Repr::Tuple(key_tuple) = &elems[0].0
                    && key_tuple.len() == 3
                {
                    pairs.push(Term(Repr::Tuple(vec![
                        key_tuple[2].clone(),
                        elems[1].clone(),
                    ])));
                }
            }
        }
        list_from_vec(pairs)
    }

    /// `get_key(App, Key)` -> `{ok, Val}` | `undefined` for the *static* `.app`
    /// keys. OTP application_controller.erl:379-409 reads these from the
    /// `#appl{}`/`#appl_data{}` records of the loaded app; an unloaded app or
    /// an unsupported key yields `undefined` (the `get_key(_,_)` fallback).
    ///
    /// B1's [`AppKeys`] carries the subset the boot path needs:
    /// `description`, `vsn`, `applications`, `mod`, `env`. Keys OTP supports
    /// but B1 does not yet parse (`modules`, `registered`, `maxP`/`maxT`,
    /// `id`, `start_phases`, `included_applications`, `optional_applications`)
    /// return `undefined` -- the same shape OTP returns for an absent record
    /// field. `dreamvm-config` (B2) owns full `.app` parsing.
    pub fn get_key(&self, app: &str, key: &str, atoms: &AtomTable) -> Option<Term> {
        let keys = self.loaded.get(app)?;
        let atom_list =
            |xs: &[String]| list_from_vec(xs.iter().map(|s| intern_app(atoms, s)).collect());
        let max_limit_term = |m: MaxLimit| match m {
            MaxLimit::Infinity => intern_app(atoms, "infinity"),
            MaxLimit::Limit(n) => Term::from(n as i64),
        };
        match key {
            "description" => Some(charlist(keys.description.as_deref().unwrap_or_default())),
            "id" => Some(charlist(keys.id.as_deref().unwrap_or_default())),
            "vsn" => Some(charlist(keys.vsn.as_deref().unwrap_or_default())),
            "modules" => Some(atom_list(&keys.modules)),
            "maxP" => Some(max_limit_term(keys.max_p)),
            "maxT" => Some(max_limit_term(keys.max_t)),
            "registered" => Some(atom_list(&keys.registered)),
            "included_applications" => Some(atom_list(&keys.included_applications)),
            "optional_applications" => Some(atom_list(&keys.optional_applications)),
            "applications" => Some(atom_list(&keys.dependencies)),
            "mod" => match &keys.callback {
                // OTP returns {Module, StartArgs} for `mod`, or `[]` (the
                // #appl_data{mod=[]} default) for a library application.
                Some(cb) => Some(Term(Repr::Tuple(vec![
                    Term(Repr::Atom(cb.module.clone())),
                    cb.start_args.clone(),
                ]))),
                None => Some(Term::nil()),
            },
            "env" => Some(list_from_vec(
                keys.env
                    .iter()
                    .map(|(k, v)| Term(Repr::Tuple(vec![k.clone(), v.clone()])))
                    .collect(),
            )),
            "start_phases" => Some(match &keys.start_phases {
                None => intern_app(atoms, "undefined"),
                Some(phases) => list_from_vec(
                    phases
                        .iter()
                        .map(|(phase, args)| {
                            Term(Repr::Tuple(vec![intern_app(atoms, phase), args.clone()]))
                        })
                        .collect(),
                ),
            }),
            _ => None,
        }
    }

    /// `set_env(App, Key, Val, Opts)`: insert/overwrite the env object.
    /// OTP application_controller.erl:926 (`handle_call({set_env, AppName,
    /// Key, Val, Opts}, ...)`).
    ///
    /// When `persistent` is true, also keystore the `{Key, Val}` pair into
    /// the loaded application's `env` list so a subsequent `unload` /
    /// `load` cycle replays the value -- matching OTP's `change_app_env`
    /// path. Non-persistent sets touch only `ac_tab`.
    pub fn set_env(
        &mut self,
        app: &str,
        key: Term,
        val: Term,
        persistent: bool,
        ets: &mut EtsRegistry,
        atoms: &AtomTable,
    ) {
        self.ensure_ac_tab(ets, atoms);
        self.put_env_object(app, key.clone(), val.clone(), ets, atoms);
        if persistent && let Some(keys) = self.loaded.get_mut(app) {
            if let Some(slot) = keys.env.iter_mut().find(|(k, _)| k == &key) {
                slot.1 = val;
            } else {
                keys.env.push((key, val));
            }
        }
    }

    /// `unset_env(App, Key, Opts)`: delete the env object. OTP
    /// application_controller.erl:936 (`handle_call({unset_env, AppName,
    /// Key, Opts}, ...)`).
    ///
    /// When `persistent` is true, also drop the matching key from the
    /// loaded application's `env` list so a subsequent `unload` / `load`
    /// cycle doesn't restore it -- matching OTP's `change_app_env` path.
    pub fn unset_env(
        &mut self,
        app: &str,
        key: &Term,
        persistent: bool,
        ets: &mut EtsRegistry,
        atoms: &AtomTable,
    ) {
        if let Some(tid) = self.ac_tab {
            let env_key = self.env_key(app, key, atoms);
            let _ = ets.delete_key(&tid.to_term(), &self.controller_pid, env_key);
        }
        if persistent && let Some(keys) = self.loaded.get_mut(app) {
            keys.env.retain(|(k, _)| k != key);
        }
    }

    // -- internal helpers ----------------------------------------------------

    /// The `{env, App, Key}` ETS key term.
    fn env_key(&self, app: &str, key: &Term, atoms: &AtomTable) -> Term {
        Term(Repr::Tuple(vec![
            Term(Repr::Atom(atoms.intern("env").expect("atom cap"))),
            intern_app(atoms, app),
            key.clone(),
        ]))
    }

    /// Insert a `{{env, App, Key}, Val}` object into `ac_tab` (overwriting any
    /// existing object with that key, since `ac_tab` is a `set`).
    fn put_env_object(
        &mut self,
        app: &str,
        key: Term,
        val: Term,
        ets: &mut EtsRegistry,
        atoms: &AtomTable,
    ) {
        let tid = self.ensure_ac_tab(ets, atoms);
        let env_key = self.env_key(app, &key, atoms);
        let object = Term(Repr::Tuple(vec![env_key, val]));
        ets.insert(&tid.to_term(), &self.controller_pid, object)
            .expect("ac_tab insert must succeed");
    }

    /// Delete every env object belonging to `app`. Used by `unload`.
    fn clear_app_env(&mut self, app: &str, ets: &mut EtsRegistry, atoms: &AtomTable) {
        let Some(tid) = self.ac_tab else { return };
        // ac_tab is a set keyed by {env, App, Key}; we delete by re-deriving
        // each key we seeded. We re-walk the loaded keys' env -- but the app
        // was already removed from `loaded` by the caller, so accept the keys
        // explicitly is not possible here. Instead match {{env, App, '_'}, '_'}
        // via match_object and delete each.
        let env_atom = Term(Repr::Atom(atoms.intern("env").expect("atom cap")));
        let app_term = intern_app(atoms, app);
        // Pattern: {{env, App, '$1'}, '$2'} -- match_object returns the whole
        // objects; we then delete each by its key.
        let var1 = Term(Repr::Atom(atoms.intern("$1").expect("atom cap")));
        let var2 = Term(Repr::Atom(atoms.intern("$2").expect("atom cap")));
        let pattern = Term(Repr::Tuple(vec![
            Term(Repr::Tuple(vec![env_atom, app_term, var1])),
            var2,
        ]));
        if let Ok(matched) = ets.match_object(&tid.to_term(), &self.controller_pid, &pattern) {
            for obj in iter_list(&matched) {
                if let Repr::Tuple(elems) = &obj.0
                    && let Some(key) = elems.first()
                {
                    let _ = ets.delete_key(&tid.to_term(), &self.controller_pid, key.clone());
                }
            }
        }
    }
}

/// Parse `EnvBefore = [{App, [{Key,Val}]}]` from `prep_config_change` into
/// a `HashMap<String, Vec<(Term,Term)>>`.
fn parse_env_before(env_before: &Term) -> HashMap<String, Vec<(Term, Term)>> {
    let mut map: HashMap<String, Vec<(Term, Term)>> = HashMap::new();
    for entry in iter_list(env_before) {
        if let Repr::Tuple(kv) = &entry.0
            && kv.len() == 2
        {
            let app_name = atom_str_of(&kv[0]).unwrap_or("").to_owned();
            let pairs: Vec<(Term, Term)> = iter_list(&kv[1])
                .into_iter()
                .filter_map(|t| match t.into_repr() {
                    Repr::Tuple(pair) if pair.len() == 2 => {
                        let mut it = pair.into_iter();
                        let k = it.next().unwrap();
                        let v = it.next().unwrap();
                        Some((k, v))
                    }
                    _ => None,
                })
                .collect();
            if !app_name.is_empty() {
                map.insert(app_name, pairs);
            }
        }
    }
    map
}

/// Parse `Config = [{App, [{Key,Val}]}]` (sys.config overlay) into a
/// `HashMap<String, Vec<(Term,Term)>>`.
fn parse_config_overlay(config: &Term) -> HashMap<String, Vec<(Term, Term)>> {
    // The shape is identical to EnvBefore.
    parse_env_before(config)
}

/// Compute the config diff between the current env and the before-snapshot,
/// returning `(Changed, New, Removed)` as `Vec<Term>` ready for building the
/// `[{Key,Val}]` / `[Key]` lists.
///
/// OTP `do_config_diff` (`application_controller.erl:1860`):
///   - `Changed`: keys present in both with DIFFERENT values -> `{Key, NewVal}`
///   - `New`: keys in `env_now` not in `env_before` -> `{Key, Val}`
///   - `Removed`: keys in `env_before` not in `env_now` -> just `Key`
///
/// Both slices must be sorted by key before calling.
fn config_diff(
    env_now: &[(Term, Term)],
    env_before: &[(Term, Term)],
    _atoms: &AtomTable,
) -> (Vec<Term>, Vec<Term>, Vec<Term>) {
    let mut changed: Vec<Term> = Vec::new();
    let mut new: Vec<Term> = Vec::new();
    // Keys remaining in env_before after we account for env_now entries.
    let mut before_remaining: Vec<(Term, Term)> = env_before.to_vec();

    for (key, val) in env_now {
        if let Some(pos) = before_remaining.iter().position(|(bk, _)| bk == key) {
            let (_, bval) = before_remaining.remove(pos);
            if &bval != val {
                // Present in both, value changed.
                changed.push(Term(Repr::Tuple(vec![key.clone(), val.clone()])));
            }
            // Else: same value, no diff entry.
        } else {
            // Not in before: new key.
            new.push(Term(Repr::Tuple(vec![key.clone(), val.clone()])));
        }
    }
    // Whatever is left in before_remaining was not in env_now: removed.
    let removed: Vec<Term> = before_remaining.into_iter().map(|(k, _)| k).collect();

    (changed, new, removed)
}

/// Term comparison for sort order. Used to produce a stable sort for config
/// diff; `Term` implements `Ord` (total BEAM ordering) so this is always
/// defined. Note: atom ordering uses string order in DREAM vs atom-table-index
/// order in OTP -- this divergence (tracked in plan.md) does not affect
/// correctness of the diff (equality is correct), only the sort position of
/// atom keys relative to each other.
fn term_cmp(a: &Term, b: &Term) -> std::cmp::Ordering {
    a.cmp(b)
}

/// Intern an application name as an atom term.
fn intern_app(atoms: &AtomTable, app: &str) -> Term {
    Term(Repr::Atom(atoms.intern(app).expect("atom cap")))
}

/// Build the `{application, Name, [{Key, Val}, ...]}` term shape that the real
/// OTP `application_controller:start/1` takes as its single argument
/// (the *packed* kernel app descriptor).
///
/// This is the term `systools_make:pack_app/1` emits at
/// `~/github/erlang/otp/lib/sasl/src/systools_make.erl:1515` and that
/// `reltool_target:kernel_processes/1` (`reltool_target.erl:58`) hands to
/// the `kernelProcess(application_controller, application_controller, start,
/// [KernelApp])` boot directive. The receiving AC `start/1` -> `init/2`
/// (`application_controller.erl:198+529`) immediately calls
/// `make_appl/1` on the term to construct its internal `#appl{}` record,
/// then enters its `gen_server:enter_loop/4` after acking the caller.
///
/// The key list mirrors `pack_app`'s output verbatim:
///   description, vsn, id, modules, registered, applications,
///   optional_applications, included_applications, env, maxT, maxP,
///   start_phases (when defined), mod (when defined).
///
/// `pack_app` filters `mod=[]` and `start_phases=undefined` out via its
/// `behave/1` helper; this builder mirrors that: `start_phases` is omitted
/// when `keys.start_phases` is `None`, and `mod` is omitted when
/// `keys.callback` is `None` (library application).
///
/// The chunk #36 boot-wiring work uses this to build the kernel descriptor
/// term that the `kernelProcess(application_controller, ...)` directive
/// passes to `application_controller:start/1`. The kernel `AppKeys` come
/// from `dreamvm-config`'s `.app` parse of `kernel-VSN/ebin/kernel.app`
/// from the runtime code path.
pub fn pack_app_descriptor_term(name: &str, keys: &AppKeys, atoms: &AtomTable) -> Term {
    let atom = |s: &str| Term(Repr::Atom(atoms.intern(s).expect("atom cap")));
    let max_term = |m: MaxLimit| match m {
        MaxLimit::Infinity => atom("infinity"),
        MaxLimit::Limit(n) => Term::from(n as i64),
    };
    let atom_list = |xs: &[String]| -> Term {
        list_from_vec(xs.iter().map(|s| intern_app(atoms, s)).collect())
    };
    let pair = |k: &str, v: Term| Term(Repr::Tuple(vec![atom(k), v]));

    let env_term = list_from_vec(
        keys.env
            .iter()
            .map(|(k, v)| Term(Repr::Tuple(vec![k.clone(), v.clone()])))
            .collect(),
    );

    let mut props: Vec<Term> = vec![
        pair(
            "description",
            charlist(keys.description.as_deref().unwrap_or_default()),
        ),
        pair("vsn", charlist(keys.vsn.as_deref().unwrap_or_default())),
        pair("id", charlist(keys.id.as_deref().unwrap_or_default())),
        pair("modules", atom_list(&keys.modules)),
        pair("registered", atom_list(&keys.registered)),
        pair("applications", atom_list(&keys.dependencies)),
        pair(
            "optional_applications",
            atom_list(&keys.optional_applications),
        ),
        pair(
            "included_applications",
            atom_list(&keys.included_applications),
        ),
        pair("env", env_term),
        pair("maxT", max_term(keys.max_t)),
        pair("maxP", max_term(keys.max_p)),
    ];

    // OTP `behave/1` (systools_make.erl:1532) filters `start_phases=undefined`
    // and `mod=[]` out of the proplist. Mirror that filter.
    if let Some(phases) = &keys.start_phases {
        let phases_term = list_from_vec(
            phases
                .iter()
                .map(|(p, args)| Term(Repr::Tuple(vec![intern_app(atoms, p), args.clone()])))
                .collect(),
        );
        props.push(pair("start_phases", phases_term));
    }
    if let Some(cb) = &keys.callback {
        let mod_term = Term(Repr::Tuple(vec![
            Term(Repr::Atom(cb.module.clone())),
            cb.start_args.clone(),
        ]));
        props.push(pair("mod", mod_term));
    }

    Term(Repr::Tuple(vec![
        atom("application"),
        intern_app(atoms, name),
        list_from_vec(props),
    ]))
}

/// Pack an `AppKeys` into the ETF form `systools_make:pack_app/1` emits.
///
/// Wrapper over [`pack_app_descriptor_term`] + `dreamvm_etf::dream_to_etf` for
/// the boot-script preamble path: `BootInstruction::KernelProcess` carries ETF
/// args (the directive ends up on the wire to the boot driver process), so the
/// daemon synthesizer needs an ETF-shaped descriptor rather than a DREAM
/// [`Term`]. The encoding is lossless: `dream_to_etf` is total over the term
/// shapes `pack_app_descriptor_term` emits (atoms, charlists, proper lists,
/// tuples, small integers).
///
/// Panics if the encoding fails -- which can only happen for term shapes
/// `pack_app_descriptor_term` does not produce (NaN floats, pids, refs),
/// none of which appear in a `.app` descriptor. A failure here is a
/// substrate wiring fault, not a recoverable condition.
pub fn pack_app_descriptor_etf(name: &str, keys: &AppKeys, atoms: &AtomTable) -> erly_etf::Term {
    let dream_term = pack_app_descriptor_term(name, keys, atoms);
    dreamvm_etf::dream_to_etf(&dream_term, atoms)
        .expect("pack_app_descriptor_term produces only ETF-encodable shapes")
}

/// Build an Erlang charlist (a proper list of small-integer codepoints) from
/// `s`. OTP carries `.app` `description`/`vsn` as `string()` (charlists), and
/// `which_applications`/`loaded_applications` return them unchanged
/// (`application.erl:711-713`). An empty string becomes `[]` (nil), matching
/// OTP's default `""`.
fn charlist(s: &str) -> Term {
    list_from_vec(s.chars().map(|c| Term::int(c as i64)).collect())
}

/// Build a proper Erlang list term from a vec of element terms.
fn list_from_vec(items: Vec<Term>) -> Term {
    let mut acc = Term::nil();
    for item in items.into_iter().rev() {
        acc = Term(Repr::Cons(Box::new((item, acc))));
    }
    acc
}

/// Iterate the elements of a proper list term.
fn iter_list(list: &Term) -> Vec<Term> {
    let mut out = Vec::new();
    let mut cur = list;
    while let Repr::Cons(pair) = &cur.0 {
        out.push(pair.0.clone());
        cur = &pair.1;
    }
    out
}

/// Implement the `AcQuery` trait (read-only subset, used by `AcDispatch`).
impl dreamvm_interp::AcQuery for ApplicationController {
    fn is_running(&self, app: &str) -> bool {
        ApplicationController::is_running(self, app)
    }

    fn which_applications(&self, atoms: &AtomTable) -> dreamvm_term::Term {
        ApplicationController::which_applications(self, atoms)
    }

    fn loaded_applications(&self, atoms: &AtomTable) -> dreamvm_term::Term {
        ApplicationController::loaded_applications(self, atoms)
    }
}

/// Implement the full `AcDispatch` trait so `ApplicationController` handles
/// ALL `application_controller:*` BEAM calls via the Rust state machine.
///
/// ADR 0012: the logic moved from `dreamvm-interp/src/lib.rs`
/// (`dispatch_application_controller`) to here. `dreamvm-interp` defines the
/// trait + `AcDispatchOutcome` enum; `dreamvm-sched` provides this impl.
impl dreamvm_interp::AcDispatch for ApplicationController {
    #[allow(clippy::too_many_arguments)]
    fn dispatch(
        &mut self,
        func_name: &str,
        arity: u32,
        args: &[dreamvm_term::Term],
        atoms: &AtomTable,
        ets: Option<&mut dreamvm_ets::EtsRegistry>,
        code_server: Option<&mut dreamvm_code_server::CodeServer>,
        code_path: Option<&mut dreamvm_code_server::CodePath>,
        app_master_module: Option<std::sync::Arc<dreamvm_ir::DreamModule>>,
    ) -> Option<dreamvm_interp::AcDispatchOutcome> {
        use dreamvm_interp::AcDispatchOutcome;

        let atom = |s: &str| {
            dreamvm_term::Term::atom(
                erly_symbols::Atom::from_utf8(s.as_bytes()).expect("static atom"),
            )
        };
        let ok = || atom("ok");

        let sync = |r: Result<dreamvm_term::Term, dreamvm_error::Exception>| match r {
            Ok(t) => AcDispatchOutcome::Value(t),
            Err(e) => AcDispatchOutcome::Raise(e),
        };

        match (func_name, arity) {
            ("which_applications", 0) => {
                Some(AcDispatchOutcome::Value(self.which_applications(atoms)))
            }
            ("loaded_applications", 0) => {
                Some(AcDispatchOutcome::Value(self.loaded_applications(atoms)))
            }
            ("is_running", 1) => {
                let name = atom_name_of(&args[0])?;
                Some(AcDispatchOutcome::Value(atom(if self.is_running(&name) {
                    "true"
                } else {
                    "false"
                })))
            }
            ("load_application", 1) => Some(sync(handle_load_application_ac(
                self,
                atoms,
                ets,
                code_server,
                code_path,
                &args[0],
            ))),
            ("unload_application", 1) => {
                let name = atom_name_of(&args[0])?;
                let ets = ets?;
                self.unload(&name, ets, atoms);
                Some(AcDispatchOutcome::Value(ok()))
            }
            ("get_env", 2) => {
                let name = atom_name_of(&args[0])?;
                let ets = ets.as_deref()?;
                Some(AcDispatchOutcome::Value(
                    match self.get_env(&name, &args[1], ets, atoms) {
                        Some(val) => dreamvm_term::Term(dreamvm_term::Repr::Tuple(vec![ok(), val])),
                        None => atom("undefined"),
                    },
                ))
            }
            ("get_env", 3) => {
                let name = atom_name_of(&args[0])?;
                let ets = ets.as_deref()?;
                Some(AcDispatchOutcome::Value(
                    self.get_env(&name, &args[1], ets, atoms)
                        .unwrap_or_else(|| args[2].clone()),
                ))
            }
            ("get_all_env", 1) => {
                let name = atom_name_of(&args[0])?;
                let ets = ets.as_deref()?;
                Some(AcDispatchOutcome::Value(
                    self.get_all_env(&name, ets, atoms),
                ))
            }
            ("get_key", 2) => {
                let name = atom_name_of(&args[0])?;
                let key = atom_name_of(&args[1])?;
                Some(AcDispatchOutcome::Value(
                    match self.get_key(&name, &key, atoms) {
                        Some(val) => dreamvm_term::Term(dreamvm_term::Repr::Tuple(vec![ok(), val])),
                        None => atom("undefined"),
                    },
                ))
            }
            ("set_env", 3) => {
                let name = atom_name_of(&args[0])?;
                let ets = ets?;
                self.set_env(&name, args[1].clone(), args[2].clone(), false, ets, atoms);
                Some(AcDispatchOutcome::Value(ok()))
            }
            ("set_env", 4) => {
                let name = atom_name_of(&args[0])?;
                let persistent = proplist_bool_ac(&args[3], "persistent");
                let ets = ets?;
                self.set_env(
                    &name,
                    args[1].clone(),
                    args[2].clone(),
                    persistent,
                    ets,
                    atoms,
                );
                Some(AcDispatchOutcome::Value(ok()))
            }
            ("unset_env", 2) => {
                let name = atom_name_of(&args[0])?;
                let persistent = false;
                let ets = ets?;
                self.unset_env(&name, &args[1], persistent, ets, atoms);
                Some(AcDispatchOutcome::Value(ok()))
            }
            ("unset_env", 3) => {
                let name = atom_name_of(&args[0])?;
                let persistent = proplist_bool_ac(&args[2], "persistent");
                let ets = ets?;
                self.unset_env(&name, &args[1], persistent, ets, atoms);
                Some(AcDispatchOutcome::Value(ok()))
            }
            ("start_application", 2) => Some(
                handle_start_application_dispatch(
                    self,
                    atoms,
                    ets,
                    &args[0],
                    &args[1],
                    app_master_module,
                )
                .unwrap_or_else(AcDispatchOutcome::Raise),
            ),
            ("stop_application", 1) => {
                let name = atom_name_of(&args[0])?;
                self.stop_application(&name);
                Some(AcDispatchOutcome::Value(ok()))
            }
            ("register_started", 4) => Some(sync(handle_register_started_ac(
                self, atoms, &args[0], &args[1], &args[2], &args[3],
            ))),
            ("prep_config_change", 0) => {
                let ets = ets.as_deref()?;
                Some(AcDispatchOutcome::Value(
                    self.prep_config_change(ets, atoms),
                ))
            }
            ("change_application_data", 2) => {
                let ets = ets?;
                let result = self.change_application_data(&args[0], &args[1], ets, atoms);
                Some(AcDispatchOutcome::Value(result))
            }
            ("config_change", 1) => {
                let ets = ets.as_deref()?;
                Some(AcDispatchOutcome::Value(
                    self.config_change(&args[0], ets, atoms),
                ))
            }
            _ => None,
        }
    }

    fn record_started(
        &mut self,
        app: &str,
        start_type_str: &str,
        master: erly_symbols::Pid,
        top_sup: erly_symbols::Pid,
    ) {
        let start_type = StartType::from_atom(start_type_str).unwrap_or(StartType::Temporary);
        self.record_started(app, start_type, master, top_sup);
    }
}

// ---------------------------------------------------------------------------
// Helper functions for AcDispatch::dispatch
// ---------------------------------------------------------------------------

/// `application_controller:load_application/1` handler.
fn handle_load_application_ac(
    ctrl: &mut ApplicationController,
    atoms: &AtomTable,
    ets: Option<&mut dreamvm_ets::EtsRegistry>,
    code_server: Option<&mut dreamvm_code_server::CodeServer>,
    code_path: Option<&mut dreamvm_code_server::CodePath>,
    arg: &dreamvm_term::Term,
) -> Result<dreamvm_term::Term, dreamvm_error::Exception> {
    use dreamvm_term::Repr;
    let ok = || dreamvm_term::Term::atom(erly_symbols::Atom::from_utf8(b"ok").expect("atom"));
    let already = |name: &str| {
        let a = |s: &str| {
            dreamvm_term::Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("atom"))
        };
        dreamvm_term::Term(Repr::Tuple(vec![
            a("error"),
            dreamvm_term::Term(Repr::Tuple(vec![a("already_loaded"), a(name)])),
        ]))
    };

    let (name, keys) = match parse_app_resource_ac(arg) {
        Some((n, k)) => (n, k),
        None => {
            // Bare atom: check already-loaded first (OTP does the same --
            // `handle_call({load_application,...})` checks `get_loaded` before
            // any file I/O). An in-memory-loaded app may have no `.app` on disk
            // (e.g. loaded via an inline `{application, Name, [...]}` resource),
            // so resolving the file before the is_loaded check would wrongly
            // return `{error, {"no such file or directory", ...}}`.
            let name = match &arg.0 {
                Repr::Atom(a) => a.atom().as_str().to_owned(),
                _ => return Err(dreamvm_error::Exception::badarg_no_interner()),
            };
            if ctrl.is_loaded(&name) {
                return Ok(already(&name));
            }
            let bytes = try_resolve_app_file_ac(code_server, code_path, &name);
            let bytes = match bytes {
                Some(b) => b,
                None => {
                    let a = |s: &str| {
                        dreamvm_term::Term::atom(
                            erly_symbols::Atom::from_utf8(s.as_bytes()).expect("atom"),
                        )
                    };
                    // OTP's application_controller returns
                    // {error, {"no such file or directory", Filename}} when the
                    // .app file is not found. This shape is matched by
                    // application.erl::enqueue_or_start to skip optional apps.
                    // Both strings are charlists (Erlang string() = list of ints).
                    let charlist = |s: &str| -> dreamvm_term::Term {
                        let mut acc = dreamvm_term::Term::nil();
                        for c in s.chars().rev() {
                            acc = dreamvm_term::Term(dreamvm_term::Repr::Cons(Box::new((
                                dreamvm_term::Term::int(c as i64),
                                acc,
                            ))));
                        }
                        acc
                    };
                    let filename = format!("{}.app", name);
                    let enoent = || {
                        dreamvm_term::Term(Repr::Tuple(vec![
                            a("error"),
                            dreamvm_term::Term(Repr::Tuple(vec![
                                charlist("no such file or directory"),
                                charlist(&filename),
                            ])),
                        ]))
                    };
                    return Ok(enoent());
                }
            };
            let (n, k) = match load_app_keys_from_bytes(&bytes, atoms) {
                Ok(x) => x,
                Err(_) => return Err(dreamvm_error::Exception::badarg_no_interner()),
            };
            // The Err arm above is intentionally lossy: this code path is reached
            // from the `application:load(AppName)` BIF intercept where OTP
            // returns `{error, badarg}` for any malformed `.app`; the structured
            // [`AppKeysLoadError`] surface is only useful for the daemon-side
            // boot-script preamble synthesis (see `kernel_app_keys_from_code_path`).
            (n, k)
        }
    };

    // For the inline resource path (parse_app_resource_ac returned Some): check
    // after parsing (we need the name from the parsed resource).
    if ctrl.is_loaded(&name) {
        return Ok(already(&name));
    }

    // Convert AppKeys from dreamvm_config to AppKeys in ApplicationController.
    // The types are structurally identical; we just reconstruct.
    let ets_ref = ets
        .map(|e| e as &mut _)
        .map(|e: &mut dreamvm_ets::EtsRegistry| e);
    if let Some(ets) = ets_ref {
        ctrl.load(&name, keys, ets, atoms);
    } else {
        // If ets is not available, still load the keys (no env seeding).
        let mut tmp_ets = dreamvm_ets::EtsRegistry::new();
        ctrl.load(&name, keys, &mut tmp_ets, atoms);
    }
    Ok(ok())
}

/// Resolve `<name>.app` bytes from the code path. Returns `None` if not found.
fn try_resolve_app_file_ac(
    code_server: Option<&mut dreamvm_code_server::CodeServer>,
    code_path: Option<&mut dreamvm_code_server::CodePath>,
    name: &str,
) -> Option<Vec<u8>> {
    let server = code_server?;
    let path = code_path?;
    let filename = format!("{}.app", name);
    for dir in path.get_path() {
        let candidate = dir.join(&filename);
        if let Ok(bytes) = std::fs::read(&candidate) {
            let _ = server;
            return Some(bytes);
        }
    }
    None
}

/// Parse `{application, Name, Opts}` from a Term into `(String, AppKeys)`.
fn parse_app_resource_ac(term: &dreamvm_term::Term) -> Option<(String, AppKeys)> {
    use dreamvm_term::Repr;
    let Repr::Tuple(elems) = &term.0 else {
        return None;
    };
    if elems.len() != 3 || atom_str_of(&elems[0]) != Some("application") {
        return None;
    }
    let name = atom_str_of(&elems[1])?.to_owned();
    let mut keys = AppKeys::default();
    for opt in proper_list_iter_ac(&elems[2]) {
        let Repr::Tuple(kv) = &opt.0 else { continue };
        if kv.len() != 2 {
            continue;
        }
        let k = atom_str_of(&kv[0])?;
        match k {
            "description" => keys.description = term_to_string_ac(&kv[1]),
            "id" => keys.id = term_to_string_ac(&kv[1]),
            "vsn" => keys.vsn = term_to_string_ac(&kv[1]),
            "applications" => {
                keys.dependencies = proper_list_iter_ac(&kv[1])
                    .into_iter()
                    .filter_map(|t| atom_str_of(&t).map(str::to_owned))
                    .collect()
            }
            "optional_applications" => {
                keys.optional_applications = proper_list_iter_ac(&kv[1])
                    .into_iter()
                    .filter_map(|t| atom_str_of(&t).map(str::to_owned))
                    .collect()
            }
            "included_applications" => {
                keys.included_applications = proper_list_iter_ac(&kv[1])
                    .into_iter()
                    .filter_map(|t| atom_str_of(&t).map(str::to_owned))
                    .collect()
            }
            "modules" => {
                keys.modules = proper_list_iter_ac(&kv[1])
                    .into_iter()
                    .filter_map(|t| atom_str_of(&t).map(str::to_owned))
                    .collect()
            }
            "registered" => {
                keys.registered = proper_list_iter_ac(&kv[1])
                    .into_iter()
                    .filter_map(|t| atom_str_of(&t).map(str::to_owned))
                    .collect()
            }
            "env" => {
                keys.env = proper_list_iter_ac(&kv[1])
                    .into_iter()
                    .filter_map(|t| {
                        if let Repr::Tuple(kv2) = &t.0 {
                            if kv2.len() == 2 {
                                Some((kv2[0].clone(), kv2[1].clone()))
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    })
                    .collect()
            }
            "mod" => {
                if let Repr::Tuple(mc) = &kv[1].0
                    && mc.len() == 2
                    && let Repr::Atom(mod_idx) = &mc[0].0
                {
                    keys.callback = Some(AppCallback {
                        module: mod_idx.clone(),
                        start_args: mc[1].clone(),
                    });
                }
            }
            "maxP" => keys.max_p = parse_max_limit_ac(&kv[1]),
            "maxT" => keys.max_t = parse_max_limit_ac(&kv[1]),
            "start_phases" => {
                if atom_str_of(&kv[1]) == Some("undefined") {
                    keys.start_phases = None;
                } else {
                    keys.start_phases = Some(
                        proper_list_iter_ac(&kv[1])
                            .into_iter()
                            .filter_map(|t| {
                                if let Repr::Tuple(sp) = &t.0 {
                                    if sp.len() == 2 {
                                        Some((atom_str_of(&sp[0])?.to_owned(), sp[1].clone()))
                                    } else {
                                        None
                                    }
                                } else {
                                    None
                                }
                            })
                            .collect(),
                    );
                }
            }
            _ => {}
        }
    }
    Some((name, keys))
}

/// `application_controller:start_application/2` handler.
///
/// Returns `AcDispatchOutcome` directly (not `Result<Term, Exception>`) because
/// the `RunCallback` case needs to return a `Redirect`, not a `Value` or `Raise`.
#[allow(clippy::too_many_arguments)]
fn handle_start_application_dispatch(
    ctrl: &mut ApplicationController,
    atoms: &AtomTable,
    ets: Option<&mut dreamvm_ets::EtsRegistry>,
    app_term: &dreamvm_term::Term,
    type_term: &dreamvm_term::Term,
    app_master_module: Option<std::sync::Arc<dreamvm_ir::DreamModule>>,
) -> Result<dreamvm_interp::AcDispatchOutcome, dreamvm_error::Exception> {
    use dreamvm_interp::AcDispatchOutcome;
    let a = |s: &str| {
        dreamvm_term::Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("static atom"))
    };
    let ok = || a("ok");

    let name = atom_str_of(app_term)
        .ok_or_else(dreamvm_error::Exception::badarg_no_interner)?
        .to_owned();
    let start_type = atom_str_of(type_term)
        .and_then(StartType::from_atom)
        .ok_or_else(dreamvm_error::Exception::badarg_no_interner)?;

    let require_deps = true;
    let outcome = match ctrl.start_application(&name, start_type, require_deps) {
        Ok(o) => o,
        Err(e) => {
            // ControllerError -> OTP's {error, Reason} term shape.
            return Ok(AcDispatchOutcome::Value(e.to_error_term(atoms)));
        }
    };

    let _ = (ets, atoms);

    match outcome {
        StartOutcome::AlreadyRunning => {
            // OTP application_controller:start_application returns
            // {error, {already_started, App}} when the app is already running.
            // application.erl::enqueue_or_start_app matches on this shape.
            Ok(AcDispatchOutcome::Value(dreamvm_term::Term(
                dreamvm_term::Repr::Tuple(vec![
                    a("error"),
                    dreamvm_term::Term(dreamvm_term::Repr::Tuple(vec![
                        a("already_started"),
                        a(&name),
                    ])),
                ]),
            )))
        }
        StartOutcome::NoCallback => Ok(AcDispatchOutcome::Value(ok())),
        StartOutcome::RunCallback {
            app,
            module,
            start_args,
            start_type,
        } => {
            // Redirect the calling process into dreamvm_app_master:boot/4.
            // Protocol: boot(App, Mod, Type, StartArgs).
            let app_master =
                app_master_module.ok_or_else(dreamvm_error::Exception::badarg_no_interner)?;
            // Find boot/4 entry IP: look up the FunctionIr and resolve its label.
            let boot_entry = app_master
                .functions
                .iter()
                .find(|f| f.name.atom().as_str() == "boot" && f.arity == 4)
                .and_then(|f| app_master.label_offsets.get(&f.entry).copied())
                .ok_or_else(dreamvm_error::Exception::badarg_no_interner)?;
            let type_atom = a(start_type.as_atom_str());
            let app_atom = a(&app);
            let mod_term = dreamvm_term::Term(dreamvm_term::Repr::Atom(module));
            Ok(AcDispatchOutcome::Redirect {
                module: app_master,
                entry_ip: boot_entry,
                args: vec![app_atom, mod_term, type_atom, start_args],
            })
        }
    }
}

/// `application_controller:register_started/4` handler.
fn handle_register_started_ac(
    ctrl: &mut ApplicationController,
    atoms: &AtomTable,
    app_term: &dreamvm_term::Term,
    type_term: &dreamvm_term::Term,
    master_term: &dreamvm_term::Term,
    sup_term: &dreamvm_term::Term,
) -> Result<dreamvm_term::Term, dreamvm_error::Exception> {
    use dreamvm_term::Repr;
    let ok = || dreamvm_term::Term::atom(erly_symbols::Atom::from_utf8(b"ok").expect("atom"));

    let name = atom_str_of(app_term)
        .ok_or_else(dreamvm_error::Exception::badarg_no_interner)?
        .to_owned();
    let start_type = atom_str_of(type_term)
        .and_then(StartType::from_atom)
        .ok_or_else(dreamvm_error::Exception::badarg_no_interner)?;
    let master_pid = match &master_term.0 {
        Repr::Pid(p) => p.inner().clone(),
        _ => return Err(dreamvm_error::Exception::badarg_no_interner()),
    };
    let sup_pid = match &sup_term.0 {
        Repr::Pid(p) => p.inner().clone(),
        _ => return Err(dreamvm_error::Exception::badarg_no_interner()),
    };

    ctrl.record_started(&name, start_type, master_pid, sup_pid);
    let _ = atoms;
    Ok(ok())
}

/// The atom name of a term if it's an atom.
fn atom_str_of(term: &dreamvm_term::Term) -> Option<&str> {
    match &term.0 {
        dreamvm_term::Repr::Atom(a) => Some(a.atom().as_str()),
        _ => None,
    }
}

/// The atom name as owned String.
fn atom_name_of(term: &dreamvm_term::Term) -> Option<String> {
    atom_str_of(term).map(str::to_owned)
}

/// Parse a Term as MaxLimit.
fn parse_max_limit_ac(term: &dreamvm_term::Term) -> MaxLimit {
    match &term.0 {
        dreamvm_term::Repr::Int(n) if *n > 0 => MaxLimit::Limit(*n as u64),
        dreamvm_term::Repr::Atom(a) if a.atom().as_str() == "infinity" => MaxLimit::Infinity,
        _ => MaxLimit::Infinity,
    }
}

/// Term to optional string (for description/vsn/id).
fn term_to_string_ac(term: &dreamvm_term::Term) -> Option<String> {
    match &term.0 {
        dreamvm_term::Repr::Atom(a) => Some(a.atom().as_str().to_owned()),
        dreamvm_term::Repr::Binary(bytes) => String::from_utf8(bytes.to_vec()).ok(),
        _ => {
            // Try charlist
            let mut s = String::new();
            let mut cur = term;
            loop {
                match &cur.0 {
                    dreamvm_term::Repr::Nil => break,
                    dreamvm_term::Repr::Cons(pair) => {
                        if let dreamvm_term::Repr::Int(c) = &pair.0.0
                            && let Some(ch) = char::from_u32(*c as u32)
                        {
                            s.push(ch);
                        }
                        cur = &pair.1;
                    }
                    _ => return None,
                }
            }
            if s.is_empty() { None } else { Some(s) }
        }
    }
}

/// Iterate the elements of a proper list term.
fn proper_list_iter_ac(list: &dreamvm_term::Term) -> Vec<dreamvm_term::Term> {
    let mut out = Vec::new();
    let mut cur = list;
    while let dreamvm_term::Repr::Cons(pair) = &cur.0 {
        out.push(pair.0.clone());
        cur = &pair.1;
    }
    out
}

/// Lookup a boolean-valued option in an OTP-style proplist.
fn proplist_bool_ac(opts: &dreamvm_term::Term, key: &str) -> bool {
    for entry in proper_list_iter_ac(opts) {
        match &entry.0 {
            dreamvm_term::Repr::Atom(a) if a.atom().as_str() == key => return true,
            dreamvm_term::Repr::Tuple(elems)
                if elems.len() == 2 && atom_str_of(&elems[0]) == Some(key) =>
            {
                return matches!(&elems[1].0, dreamvm_term::Repr::Atom(a) if a.atom().as_str() == "true");
            }
            _ => continue,
        }
    }
    false
}

/// Error parsing a `.app` source byte stream into [`AppKeys`].
///
/// Surfaced by [`load_app_keys_from_bytes`] and [`kernel_app_keys_from_code_path`]
/// so callers can distinguish parse failures from filesystem misses.
#[derive(Debug, thiserror::Error)]
pub enum AppKeysLoadError {
    /// The bytes failed to parse as an OTP `.app` resource.
    #[error("parse .app source: {0}")]
    Parse(String),

    /// An ETF-shaped value in the resource (env value, `mod` start args)
    /// could not be converted to a DREAM [`Term`].
    #[error("term conversion: {0}")]
    Term(String),

    /// No `.app` file was found on the configured code path. Used only
    /// by the higher-level resolver helpers; [`load_app_keys_from_bytes`]
    /// itself is filesystem-agnostic.
    #[error("`{0}.app` not found on the code path")]
    NotOnPath(String),
}

/// Parse an OTP `.app` / `.app.src` source byte stream and return `(Name, AppKeys)`.
///
/// Public so the boot path (`daemon_cmd::run_start_apps`) can synthesize the
/// `kernelProcess(application_controller, start, [PackedKernel])` directive
/// from kernel.app on the code path, instead of building it from the inline
/// helper baked into [`handle_load_application_ac`]. See the wrapper
/// [`kernel_app_keys_from_code_path`].
pub fn load_app_keys_from_bytes(
    bytes: &[u8],
    atoms: &AtomTable,
) -> Result<(String, AppKeys), AppKeysLoadError> {
    let app = erly_app_resource::from_source_bytes(bytes)
        .map_err(|e| AppKeysLoadError::Parse(e.to_string()))?;
    let name = app.name.as_str().to_string();
    let map_atoms = |xs: &[erly_symbols::Atom]| -> Vec<String> {
        xs.iter().map(|a| a.as_str().to_owned()).collect()
    };
    let map_max = |m: Option<erly_app_resource::MaxLimit>| match m {
        None | Some(erly_app_resource::MaxLimit::Infinity) => MaxLimit::Infinity,
        Some(erly_app_resource::MaxLimit::Limit(n)) => MaxLimit::Limit(n),
    };
    let mut env = Vec::new();
    for (k, v) in &app.env {
        let k_term = dreamvm_term::Term(dreamvm_term::Repr::Atom(
            atoms.intern(k.as_str()).expect("atom cap"),
        ));
        let v_term = dreamvm_etf::etf_to_dream(v, atoms)
            .map_err(|e| AppKeysLoadError::Term(e.to_string()))?;
        env.push((k_term, v_term));
    }
    let callback = if let Some(mc) = &app.mod_callback {
        let module = atoms.intern(mc.module.as_str()).expect("atom cap");
        let start_args = dreamvm_etf::etf_to_dream(&mc.args, atoms)
            .map_err(|e| AppKeysLoadError::Term(e.to_string()))?;
        Some(AppCallback { module, start_args })
    } else {
        None
    };
    let keys = AppKeys {
        description: app.description.clone(),
        id: app.id.clone(),
        vsn: match &app.vsn {
            Some(erly_app_resource::Vsn::Literal(s)) => Some(s.clone()),
            _ => None,
        },
        modules: map_atoms(&app.modules),
        registered: map_atoms(&app.registered),
        dependencies: map_atoms(&app.applications),
        optional_applications: map_atoms(&app.optional_applications),
        included_applications: map_atoms(&app.included_applications),
        max_p: map_max(app.max_p),
        max_t: map_max(app.max_t),
        env,
        callback,
        start_phases: None,
    };
    Ok((name, keys))
}

/// Read `kernel.app` off the configured runtime code path and parse it into
/// [`AppKeys`] for the OTP application controller's `kernelProcess` directive.
///
/// The boot-script preamble (`daemon_cmd::run_start_apps`) prepends a
/// `kernelProcess(application_controller, start, [PackedKernelTerm])`
/// directive when no `--boot` script was supplied. The MFA arg is the term
/// `systools_make:pack_app/1` would have produced from `kernel.app`; this
/// helper does that read+parse step. The pack step itself is
/// [`pack_app_descriptor_term`] (see its scope-doc note for the `behave/1`
/// filter).
///
/// Looks up `<dir>/kernel.app` in code-path order and returns the first match.
/// OTP layouts `kernel.app` under `kernel-VSN/ebin/kernel.app`; the runtime
/// code path resolves the per-version ebin dirs, so a plain `kernel.app`
/// lookup is sufficient (no glob over `kernel-*` is needed at runtime).
///
/// `Err(AppKeysLoadError::NotOnPath)` means no `kernel.app` was found anywhere
/// on `path.get_path()`. Callers can treat that as "no kernel descriptor to
/// pack" -- the synthesized kernelProcess directive is then omitted.
pub fn kernel_app_keys_from_code_path(
    code_path: &dreamvm_code_server::CodePath,
    atoms: &AtomTable,
) -> Result<AppKeys, AppKeysLoadError> {
    for dir in code_path.get_path() {
        let candidate = dir.join("kernel.app");
        let bytes = match std::fs::read(&candidate) {
            Ok(b) => b,
            Err(_) => continue,
        };
        let (_name, keys) = load_app_keys_from_bytes(&bytes, atoms)?;
        return Ok(keys);
    }
    Err(AppKeysLoadError::NotOnPath("kernel".to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use erly_symbols::Atom;

    fn pid(id: u32) -> ErlPid {
        ErlPid::new(Atom::from_utf8(b"nonode@nohost").unwrap(), id, 0, 0)
    }

    fn setup() -> (ApplicationController, EtsRegistry, AtomTable) {
        let ctrl = ApplicationController::new(pid(0));
        (ctrl, EtsRegistry::new(), AtomTable::default())
    }

    fn intern(atoms: &AtomTable, s: &str) -> Term {
        Term(Repr::Atom(atoms.intern(s).unwrap()))
    }

    fn keys_with_env(atoms: &AtomTable) -> AppKeys {
        AppKeys {
            vsn: Some("1.0".into()),
            description: Some("test".into()),
            env: vec![(intern(atoms, "k"), intern(atoms, "v"))],
            ..AppKeys::default()
        }
    }

    // -- environment table ----------------------------------------------------

    #[test]
    fn load_seeds_env_and_get_env_reads_it() {
        let (mut ctrl, mut ets, atoms) = setup();
        let keys = keys_with_env(&atoms);
        assert!(ctrl.load("myapp", keys, &mut ets, &atoms));

        let got = ctrl.get_env("myapp", &intern(&atoms, "k"), &ets, &atoms);
        assert_eq!(got, Some(intern(&atoms, "v")));
    }

    #[test]
    fn get_env_missing_key_is_none() {
        let (mut ctrl, mut ets, atoms) = setup();
        ctrl.load("myapp", AppKeys::default(), &mut ets, &atoms);
        assert_eq!(
            ctrl.get_env("myapp", &intern(&atoms, "nope"), &ets, &atoms),
            None
        );
    }

    #[test]
    fn stored_undefined_value_is_present_not_absent() {
        // OTP uses a make_ref() not-found sentinel so a stored `undefined`
        // returns {ok, undefined}, distinct from an absent key returning
        // `undefined`. Phoenix stores `undefined` config values; get_env must
        // round-trip them. (application_controller.erl:355)
        let (mut ctrl, mut ets, atoms) = setup();
        let key = intern(&atoms, "maybe");
        let undefined = intern(&atoms, "undefined");
        ctrl.set_env("a", key.clone(), undefined.clone(), false, &mut ets, &atoms);
        // Present with value `undefined` -- NOT None.
        assert_eq!(ctrl.get_env("a", &key, &ets, &atoms), Some(undefined));
        // A genuinely absent key is None.
        assert_eq!(
            ctrl.get_env("a", &intern(&atoms, "absent"), &ets, &atoms),
            None
        );
    }

    #[test]
    fn set_env_overwrites_and_unset_env_removes() {
        let (mut ctrl, mut ets, atoms) = setup();
        let key = intern(&atoms, "k");
        ctrl.set_env(
            "a",
            key.clone(),
            intern(&atoms, "v1"),
            false,
            &mut ets,
            &atoms,
        );
        ctrl.set_env(
            "a",
            key.clone(),
            intern(&atoms, "v2"),
            false,
            &mut ets,
            &atoms,
        );
        assert_eq!(
            ctrl.get_env("a", &key, &ets, &atoms),
            Some(intern(&atoms, "v2"))
        );

        ctrl.unset_env("a", &key, false, &mut ets, &atoms);
        assert_eq!(ctrl.get_env("a", &key, &ets, &atoms), None);
    }

    #[test]
    fn set_env_persistent_survives_reload() {
        // OTP `handle_call({set_env, AppName, Key, Val, Opts}, ...)`: when
        // `persistent` is true the value is also keystored into the loaded
        // application's `env` list. The `unload` strips ETS clean; a
        // re-`load` of the same keys (i.e. the now-mutated set) seeds the
        // persisted value back -- non-persistent writes do not survive.
        let (mut ctrl, mut ets, atoms) = setup();
        let key = intern(&atoms, "endpoint");
        let val = intern(&atoms, "live");

        // Initial load with no env entry for `endpoint`.
        ctrl.load("a", AppKeys::default(), &mut ets, &atoms);
        ctrl.set_env("a", key.clone(), val.clone(), true, &mut ets, &atoms);

        // The loaded keys carry the persisted entry now.
        let keys = ctrl.loaded.get("a").expect("loaded");
        assert!(keys.env.iter().any(|(k, v)| k == &key && v == &val));

        // Unload (clears ETS for this app) and re-load the mutated keys;
        // the env should come back from keys.env.
        let snapshot = ctrl.loaded.get("a").unwrap().clone();
        ctrl.unload("a", &mut ets, &atoms);
        ctrl.load("a", snapshot, &mut ets, &atoms);
        assert_eq!(ctrl.get_env("a", &key, &ets, &atoms), Some(val));
    }

    #[test]
    fn set_env_non_persistent_does_not_touch_loaded_keys() {
        let (mut ctrl, mut ets, atoms) = setup();
        let key = intern(&atoms, "transient");
        ctrl.load("a", AppKeys::default(), &mut ets, &atoms);
        ctrl.set_env(
            "a",
            key.clone(),
            intern(&atoms, "v"),
            false,
            &mut ets,
            &atoms,
        );
        assert!(ctrl.loaded.get("a").unwrap().env.is_empty());
    }

    #[test]
    fn unset_env_persistent_removes_from_loaded_keys() {
        let (mut ctrl, mut ets, atoms) = setup();
        let key = intern(&atoms, "k");
        ctrl.load("a", keys_with_env(&atoms), &mut ets, &atoms);
        // keys_with_env seeded {k, v} into both ETS (via load) and keys.env.
        ctrl.unset_env("a", &key, true, &mut ets, &atoms);
        assert!(ctrl.loaded.get("a").unwrap().env.is_empty());
        assert_eq!(ctrl.get_env("a", &key, &ets, &atoms), None);
    }

    #[test]
    fn unload_clears_app_env() {
        let (mut ctrl, mut ets, atoms) = setup();
        ctrl.load("a", keys_with_env(&atoms), &mut ets, &atoms);
        assert!(ctrl.is_loaded("a"));
        assert!(ctrl.unload("a", &mut ets, &atoms));
        assert!(!ctrl.is_loaded("a"));
        assert_eq!(ctrl.get_env("a", &intern(&atoms, "k"), &ets, &atoms), None);
    }

    #[test]
    fn ac_tab_uses_otp_env_object_shape() {
        // The env object is {{env, App, Key}, Val} -- the same shape OTP's
        // application_controller:get_env reads via ets:lookup_element(ac_tab,
        // {env, App, Key}, 2, _). A direct ETS lookup against that key must hit.
        let (mut ctrl, mut ets, atoms) = setup();
        ctrl.set_env(
            "a",
            intern(&atoms, "k"),
            intern(&atoms, "v"),
            false,
            &mut ets,
            &atoms,
        );
        let tid = ctrl.ac_tab().expect("ac_tab created");
        let env_key = Term(Repr::Tuple(vec![
            intern(&atoms, "env"),
            intern(&atoms, "a"),
            intern(&atoms, "k"),
        ]));
        let obj = ets
            .lookup(&tid.to_term(), ctrl.controller_pid(), env_key)
            .unwrap();
        // lookup returns a list of matching objects.
        assert_eq!(
            obj,
            Term(Repr::Cons(Box::new((
                Term(Repr::Tuple(vec![
                    Term(Repr::Tuple(vec![
                        intern(&atoms, "env"),
                        intern(&atoms, "a"),
                        intern(&atoms, "k"),
                    ]),),
                    intern(&atoms, "v"),
                ])),
                Term::nil(),
            ))))
        );
    }

    #[test]
    fn get_all_env_lists_seeded_pairs() {
        let (mut ctrl, mut ets, atoms) = setup();
        ctrl.load("a", keys_with_env(&atoms), &mut ets, &atoms);
        ctrl.set_env(
            "a",
            intern(&atoms, "extra"),
            intern(&atoms, "val"),
            false,
            &mut ets,
            &atoms,
        );
        let env = ctrl.get_all_env("a", &ets, &atoms);
        let pairs = iter_list(&env);
        assert_eq!(pairs.len(), 2);
        // Each element is a {Key, Val} tuple. Order is not guaranteed, so
        // check membership.
        let want_k = Term(Repr::Tuple(vec![intern(&atoms, "k"), intern(&atoms, "v")]));
        let want_extra = Term(Repr::Tuple(vec![
            intern(&atoms, "extra"),
            intern(&atoms, "val"),
        ]));
        assert!(pairs.contains(&want_k));
        assert!(pairs.contains(&want_extra));
        // Unloaded app yields [].
        assert_eq!(ctrl.get_all_env("ghost", &ets, &atoms), Term::nil());
    }

    #[test]
    fn get_key_reads_static_app_keys() {
        let (mut ctrl, mut ets, atoms) = setup();
        let modidx = atoms.intern("cb_mod").unwrap();
        let keys = AppKeys {
            vsn: Some("2.3.4".into()),
            description: Some("desc".into()),
            id: Some("id-42".into()),
            callback: Some(AppCallback {
                module: modidx.clone(),
                start_args: Term::nil(),
            }),
            dependencies: vec!["dep_a".into(), "dep_b".into()],
            optional_applications: vec!["opt_a".into()],
            included_applications: vec!["inc_a".into()],
            modules: vec!["mod_a".into(), "mod_b".into()],
            registered: vec!["reg_a".into()],
            max_p: MaxLimit::Limit(1024),
            max_t: MaxLimit::Infinity,
            env: vec![(intern(&atoms, "k"), intern(&atoms, "v"))],
            start_phases: Some(vec![("init".into(), Term::nil())]),
        };
        ctrl.load("a", keys, &mut ets, &atoms);

        // vsn / description are charlists (OTP string()).
        assert_eq!(ctrl.get_key("a", "vsn", &atoms), Some(charlist("2.3.4")));
        assert_eq!(
            ctrl.get_key("a", "description", &atoms),
            Some(charlist("desc"))
        );
        // applications is a list of atoms.
        assert_eq!(
            ctrl.get_key("a", "applications", &atoms),
            Some(list_from_vec(vec![
                intern(&atoms, "dep_a"),
                intern(&atoms, "dep_b"),
            ]))
        );
        // mod is {Module, StartArgs}.
        assert_eq!(
            ctrl.get_key("a", "mod", &atoms),
            Some(Term(Repr::Tuple(vec![
                Term(Repr::Atom(modidx)),
                Term::nil(),
            ])))
        );
        // Full key surface (Phase 3 audit batch): every key OTP's
        // application_controller:get_key/2 projects from #appl/#appl_data
        // returns a value -- never None -- for a loaded app, so a boot path
        // pattern-matching `{ok, _} = get_key(App, K)` never `badmatch`es.
        assert_eq!(ctrl.get_key("a", "id", &atoms), Some(charlist("id-42")));
        assert_eq!(
            ctrl.get_key("a", "optional_applications", &atoms),
            Some(list_from_vec(vec![intern(&atoms, "opt_a")]))
        );
        assert_eq!(
            ctrl.get_key("a", "included_applications", &atoms),
            Some(list_from_vec(vec![intern(&atoms, "inc_a")]))
        );
        assert_eq!(
            ctrl.get_key("a", "modules", &atoms),
            Some(list_from_vec(vec![
                intern(&atoms, "mod_a"),
                intern(&atoms, "mod_b"),
            ]))
        );
        assert_eq!(
            ctrl.get_key("a", "registered", &atoms),
            Some(list_from_vec(vec![intern(&atoms, "reg_a")]))
        );
        assert_eq!(ctrl.get_key("a", "maxP", &atoms), Some(Term::from(1024i64)));
        assert_eq!(
            ctrl.get_key("a", "maxT", &atoms),
            Some(intern(&atoms, "infinity"))
        );
        assert_eq!(
            ctrl.get_key("a", "start_phases", &atoms),
            Some(list_from_vec(vec![Term(Repr::Tuple(vec![
                intern(&atoms, "init"),
                Term::nil(),
            ]))]))
        );

        // Genuinely unsupported key -> None (OTP `undefined`).
        assert_eq!(ctrl.get_key("a", "no_such_key", &atoms), None);
        // An unloaded app -> None.
        assert_eq!(ctrl.get_key("ghost", "vsn", &atoms), None);
    }

    #[test]
    fn get_key_mod_is_nil_for_library_app() {
        let (mut ctrl, mut ets, atoms) = setup();
        ctrl.load("lib", AppKeys::default(), &mut ets, &atoms);
        // Library app (no callback): OTP #appl_data{mod=[]} -> {ok, []}.
        assert_eq!(ctrl.get_key("lib", "mod", &atoms), Some(Term::nil()));
        // Default AppKeys -> start_phases absent -> `undefined` atom.
        assert_eq!(
            ctrl.get_key("lib", "start_phases", &atoms),
            Some(intern(&atoms, "undefined"))
        );
        // maxP/maxT default to `infinity`.
        assert_eq!(
            ctrl.get_key("lib", "maxP", &atoms),
            Some(intern(&atoms, "infinity"))
        );
    }

    // -- start-type exit policy ----------------------------------------------

    #[test]
    fn permanent_takes_node_down_on_any_exit() {
        assert!(StartType::Permanent.exit_takes_node_down(true));
        assert!(StartType::Permanent.exit_takes_node_down(false));
    }

    #[test]
    fn transient_takes_node_down_only_on_abnormal_exit() {
        assert!(!StartType::Transient.exit_takes_node_down(true));
        assert!(StartType::Transient.exit_takes_node_down(false));
    }

    #[test]
    fn temporary_never_takes_node_down() {
        assert!(!StartType::Temporary.exit_takes_node_down(true));
        assert!(!StartType::Temporary.exit_takes_node_down(false));
    }

    #[test]
    fn master_exited_deregisters_and_returns_node_down_verdict() {
        // B1b: when an application master exits, master_exited finds the app
        // by master pid, deregisters it, and returns (name, node_down).
        let (mut ctrl, _ets, _atoms) = setup();
        ctrl.record_started("perm", StartType::Permanent, pid(1), pid(2));
        ctrl.record_started("trans", StartType::Transient, pid(3), pid(4));
        ctrl.record_started("temp", StartType::Temporary, pid(5), pid(6));

        // permanent master crash -> node down; app deregistered.
        assert_eq!(
            ctrl.master_exited(&pid(1), Some("crash")),
            Some(("perm".to_string(), true))
        );
        assert!(!ctrl.is_running("perm"));
        // A second call for the same (now-removed) master is None.
        assert_eq!(ctrl.master_exited(&pid(1), Some("crash")), None);

        // transient master with `normal` -> stays up; deregistered.
        assert_eq!(
            ctrl.master_exited(&pid(3), Some("normal")),
            Some(("trans".to_string(), false))
        );
        assert!(!ctrl.is_running("trans"));

        // temporary master crash -> stays up.
        assert_eq!(
            ctrl.master_exited(&pid(5), Some("boom")),
            Some(("temp".to_string(), false))
        );

        // An unknown master pid is None (e.g. a worker, or already stopped).
        assert_eq!(ctrl.master_exited(&pid(99), Some("crash")), None);
    }

    #[test]
    fn master_exited_transient_shutdown_takes_node_down() {
        // A terminating supervision tree exits with `shutdown`, which is NOT
        // `normal`, so a transient app's master exiting `shutdown` takes the
        // node down (application_controller.erl:1246; application.erl:534).
        let (mut ctrl, _ets, _atoms) = setup();
        ctrl.record_started("trans", StartType::Transient, pid(7), pid(8));
        assert_eq!(
            ctrl.master_exited(&pid(7), Some("shutdown")),
            Some(("trans".to_string(), true))
        );
    }

    // -- start_application outcomes ------------------------------------------

    #[test]
    fn library_app_starts_with_no_callback() {
        let (mut ctrl, mut ets, atoms) = setup();
        ctrl.load("lib", AppKeys::default(), &mut ets, &atoms);
        let outcome = ctrl
            .start_application("lib", StartType::Temporary, true)
            .unwrap();
        assert!(matches!(outcome, StartOutcome::NoCallback));
        assert!(ctrl.is_running("lib"));
    }

    #[test]
    fn callback_app_requests_callback_run() {
        let (mut ctrl, mut ets, atoms) = setup();
        let modidx = atoms.intern("my_callback").unwrap();
        let keys = AppKeys {
            callback: Some(AppCallback {
                module: modidx.clone(),
                start_args: Term::nil(),
            }),
            ..AppKeys::default()
        };
        ctrl.load("app", keys, &mut ets, &atoms);
        let outcome = ctrl
            .start_application("app", StartType::Permanent, true)
            .unwrap();
        match outcome {
            StartOutcome::RunCallback {
                app,
                module,
                start_type,
                ..
            } => {
                assert_eq!(app, "app");
                assert_eq!(module, modidx);
                assert_eq!(start_type, StartType::Permanent);
            }
            other => panic!("expected RunCallback, got {other:?}"),
        }
        // Not yet running until record_started.
        assert!(!ctrl.is_running("app"));
    }

    #[test]
    fn start_unloaded_app_is_not_loaded_error() {
        let (mut ctrl, _ets, _atoms) = setup();
        let err = ctrl
            .start_application("ghost", StartType::Temporary, true)
            .unwrap_err();
        assert_eq!(err, ControllerError::NotLoaded("ghost".into()));
    }

    #[test]
    fn start_with_unrunning_dependency_is_not_started_error() {
        let (mut ctrl, mut ets, atoms) = setup();
        let keys = AppKeys {
            dependencies: vec!["dep".into()],
            ..AppKeys::default()
        };
        ctrl.load("app", keys, &mut ets, &atoms);
        let err = ctrl
            .start_application("app", StartType::Temporary, true)
            .unwrap_err();
        assert_eq!(err, ControllerError::NotStarted("dep".into()));
    }

    #[test]
    fn already_running_app_returns_already_running_outcome() {
        let (mut ctrl, mut ets, atoms) = setup();
        ctrl.load("lib", AppKeys::default(), &mut ets, &atoms);
        ctrl.record_started("lib", StartType::Temporary, pid(1), pid(2));
        let outcome = ctrl
            .start_application("lib", StartType::Temporary, true)
            .unwrap();
        assert!(matches!(outcome, StartOutcome::AlreadyRunning));
    }

    // -- which / loaded views -------------------------------------------------

    #[test]
    fn which_applications_lists_running_apps_with_descr_and_vsn() {
        let (mut ctrl, mut ets, atoms) = setup();
        ctrl.load("a", keys_with_env(&atoms), &mut ets, &atoms);
        ctrl.record_started("a", StartType::Permanent, pid(1), pid(2));
        let term = ctrl.which_applications(&atoms);
        let entries = iter_list(&term);
        assert_eq!(entries.len(), 1);
        // Descr/Vsn are charlists (OTP string()), not binaries.
        assert_eq!(
            entries[0],
            Term(Repr::Tuple(vec![
                intern(&atoms, "a"),
                charlist("test"),
                charlist("1.0"),
            ]))
        );
    }

    #[test]
    fn loaded_applications_lists_loaded_but_not_started() {
        let (mut ctrl, mut ets, atoms) = setup();
        ctrl.load("a", keys_with_env(&atoms), &mut ets, &atoms);
        let term = ctrl.loaded_applications(&atoms);
        assert_eq!(iter_list(&term).len(), 1);
        // which_applications is empty until started.
        assert_eq!(iter_list(&ctrl.which_applications(&atoms)).len(), 0);
    }

    #[test]
    fn stop_application_deregisters() {
        let (mut ctrl, mut ets, atoms) = setup();
        ctrl.load("a", AppKeys::default(), &mut ets, &atoms);
        ctrl.record_started("a", StartType::Temporary, pid(1), pid(2));
        assert!(ctrl.is_running("a"));
        let removed = ctrl.stop_application("a").expect("was running");
        assert_eq!(removed.name, "a");
        assert!(!ctrl.is_running("a"));
    }

    // ----- pack_app_descriptor_term -----

    /// Walk a packed descriptor's proplist looking for a `{key, val}` pair.
    fn pack_lookup(packed: &Term, key: &str) -> Option<Term> {
        let elems = match &packed.0 {
            Repr::Tuple(t) => t,
            _ => return None,
        };
        if elems.len() != 3 {
            return None;
        }
        let proplist = &elems[2];
        for item in iter_list(proplist) {
            if let Repr::Tuple(pair) = &item.0
                && pair.len() == 2
                && let Repr::Atom(a) = &pair[0].0
                && a.atom().as_str() == key
            {
                return Some(pair[1].clone());
            }
        }
        None
    }

    /// Read the application name (the 2nd tuple element) from a packed term.
    fn pack_name(packed: &Term) -> Option<String> {
        let elems = match &packed.0 {
            Repr::Tuple(t) => t,
            _ => return None,
        };
        if elems.len() != 3 {
            return None;
        }
        match &elems[1].0 {
            Repr::Atom(a) => Some(a.atom().as_str().to_owned()),
            _ => None,
        }
    }

    #[test]
    fn pack_app_descriptor_term_emits_application_tag_and_name() {
        let atoms = AtomTable::default();
        let packed = pack_app_descriptor_term("kernel", &AppKeys::default(), &atoms);
        // Shape: {application, kernel, [...]}
        let elems = match &packed.0 {
            Repr::Tuple(t) => t,
            _ => panic!("expected tuple, got {packed:?}"),
        };
        assert_eq!(elems.len(), 3);
        match &elems[0].0 {
            Repr::Atom(a) => assert_eq!(a.atom().as_str(), "application"),
            _ => panic!("first element must be the atom `application`"),
        }
        assert_eq!(pack_name(&packed).as_deref(), Some("kernel"));
    }

    #[test]
    fn pack_app_descriptor_term_includes_required_keys() {
        let atoms = AtomTable::default();
        let packed = pack_app_descriptor_term("kernel", &AppKeys::default(), &atoms);
        // Per OTP `pack_app/1` the proplist always includes these keys:
        for k in [
            "description",
            "vsn",
            "id",
            "modules",
            "registered",
            "applications",
            "optional_applications",
            "included_applications",
            "env",
            "maxT",
            "maxP",
        ] {
            assert!(
                pack_lookup(&packed, k).is_some(),
                "missing required key {k:?} in packed descriptor"
            );
        }
    }

    #[test]
    fn pack_app_descriptor_term_omits_mod_when_no_callback() {
        let atoms = AtomTable::default();
        let packed = pack_app_descriptor_term("kernel", &AppKeys::default(), &atoms);
        // OTP `behave/1` filters `mod=[]`; the library-app case omits the key.
        assert!(pack_lookup(&packed, "mod").is_none());
    }

    #[test]
    fn pack_app_descriptor_term_omits_start_phases_when_undefined() {
        let atoms = AtomTable::default();
        let packed = pack_app_descriptor_term("kernel", &AppKeys::default(), &atoms);
        assert!(pack_lookup(&packed, "start_phases").is_none());
    }

    #[test]
    fn pack_app_descriptor_term_includes_mod_when_callback_present() {
        let atoms = AtomTable::default();
        let module_idx = atoms.intern("kernel").unwrap();
        let keys = AppKeys {
            callback: Some(AppCallback {
                module: module_idx.clone(),
                start_args: Term::nil(),
            }),
            ..AppKeys::default()
        };
        let packed = pack_app_descriptor_term("kernel", &keys, &atoms);
        let mod_val = pack_lookup(&packed, "mod").expect("mod must be present when callback set");
        // {Module, StartArgs}
        let pair = match &mod_val.0 {
            Repr::Tuple(t) => t,
            _ => panic!("mod must be a 2-tuple"),
        };
        assert_eq!(pair.len(), 2);
        match &pair[0].0 {
            Repr::Atom(a) => assert_eq!(a, &module_idx),
            _ => panic!("mod[0] must be an atom"),
        }
        assert!(matches!(pair[1].0, Repr::Nil));
    }

    #[test]
    fn pack_app_descriptor_term_env_is_proplist_of_pairs() {
        let atoms = AtomTable::default();
        let key = Term(Repr::Atom(atoms.intern("logger").unwrap()));
        let val = Term(Repr::Atom(atoms.intern("undefined").unwrap()));
        let keys = AppKeys {
            env: vec![(key.clone(), val.clone())],
            ..AppKeys::default()
        };
        let packed = pack_app_descriptor_term("kernel", &keys, &atoms);
        let env_term = pack_lookup(&packed, "env").expect("env present");
        let entries = iter_list(&env_term);
        assert_eq!(entries.len(), 1);
        let pair = match &entries[0].0 {
            Repr::Tuple(t) => t,
            _ => panic!("env entry must be a tuple"),
        };
        assert_eq!(pair.len(), 2);
        assert_eq!(pair[0], key);
        assert_eq!(pair[1], val);
    }

    #[test]
    fn pack_app_descriptor_term_max_p_max_t_default_to_infinity_atom() {
        let atoms = AtomTable::default();
        let packed = pack_app_descriptor_term("kernel", &AppKeys::default(), &atoms);
        for k in ["maxP", "maxT"] {
            let v = pack_lookup(&packed, k).expect("present");
            match &v.0 {
                Repr::Atom(a) => assert_eq!(a.atom().as_str(), "infinity"),
                _ => panic!("{k:?} default must be atom `infinity`, got {v:?}"),
            }
        }
    }

    // -- config reload (prep_config_change / config_change) -------------------

    #[test]
    fn prep_config_change_snapshots_running_app_env() {
        // prep_config_change/0 returns [{App, [{Key,Val},...]}] for each running
        // app. OTP application_controller.erl:893.
        let (mut ctrl, mut ets, atoms) = setup();
        let key = intern(&atoms, "greeting");
        let val = intern(&atoms, "hello");
        let keys = AppKeys {
            env: vec![(key.clone(), val.clone())],
            ..AppKeys::default()
        };
        ctrl.load("myapp", keys, &mut ets, &atoms);
        ctrl.record_started("myapp", StartType::Temporary, pid(1), pid(2));

        let snapshot = ctrl.prep_config_change(&ets, &atoms);
        let entries = iter_list(&snapshot);
        assert_eq!(entries.len(), 1, "one running app in snapshot");
        if let Repr::Tuple(kv) = &entries[0].0 {
            assert_eq!(kv.len(), 2);
            assert_eq!(atom_str_of(&kv[0]), Some("myapp"));
            // Env list must contain {greeting, hello}.
            let env_pairs = iter_list(&kv[1]);
            let pair = Term(Repr::Tuple(vec![key, val]));
            assert!(
                env_pairs.contains(&pair),
                "snapshot must contain {{greeting,hello}}"
            );
        } else {
            panic!("snapshot entry must be a tuple, got {:?}", entries[0]);
        }
    }

    #[test]
    fn prep_config_change_empty_when_no_running_apps() {
        let (ctrl, ets, atoms) = setup();
        let snapshot = ctrl.prep_config_change(&ets, &atoms);
        assert_eq!(snapshot, Term::nil());
    }

    #[test]
    fn config_change_returns_ok_when_no_diff() {
        // When env is unchanged between prep and config_change, the diff is
        // empty for every app: no callback needed -> ok.
        let (mut ctrl, mut ets, atoms) = setup();
        let keys = AppKeys {
            env: vec![(intern(&atoms, "k"), intern(&atoms, "v"))],
            ..AppKeys::default()
        };
        ctrl.load("a", keys, &mut ets, &atoms);
        ctrl.record_started("a", StartType::Temporary, pid(1), pid(2));
        let env_before = ctrl.prep_config_change(&ets, &atoms);
        // No env change: config_change must return ok.
        let result = ctrl.config_change(&env_before, &ets, &atoms);
        assert_eq!(result, intern(&atoms, "ok"));
    }

    #[test]
    fn config_change_returns_ok_for_app_with_mod_and_changed_env() {
        // An app WITH a mod callback whose env changed: the Rust-AC returns ok
        // (treating as the optional undef-catch path -- Chain A dependency for
        // real callback invocation per backlog #96).
        let (mut ctrl, mut ets, atoms) = setup();
        let modidx = atoms.intern("my_mod").unwrap();
        let keys = AppKeys {
            callback: Some(AppCallback {
                module: modidx,
                start_args: Term::nil(),
            }),
            env: vec![(intern(&atoms, "level"), intern(&atoms, "debug"))],
            ..AppKeys::default()
        };
        ctrl.load("app_with_mod", keys, &mut ets, &atoms);
        ctrl.record_started("app_with_mod", StartType::Temporary, pid(1), pid(2));
        let env_before = ctrl.prep_config_change(&ets, &atoms);
        // Mutate env.
        ctrl.set_env(
            "app_with_mod",
            intern(&atoms, "level"),
            intern(&atoms, "info"),
            false,
            &mut ets,
            &atoms,
        );
        // config_change must return ok (Chain A dependency: callback not invoked).
        let result = ctrl.config_change(&env_before, &ets, &atoms);
        assert_eq!(result, intern(&atoms, "ok"));
    }

    #[test]
    fn config_change_returns_error_for_library_app_with_changed_env() {
        // A library app (mod = []) with a changed env: OTP returns
        // {error, [{module_not_defined, App}]} per do_config_change:
        //   {ok, []} -> {error, {module_not_defined, App}}
        // application_controller.erl:1828.
        let (mut ctrl, mut ets, atoms) = setup();
        let keys = AppKeys {
            env: vec![(intern(&atoms, "k"), intern(&atoms, "v1"))],
            ..AppKeys::default()
        };
        ctrl.load("lib", keys, &mut ets, &atoms);
        ctrl.record_started("lib", StartType::Temporary, pid(1), pid(2));
        let env_before = ctrl.prep_config_change(&ets, &atoms);
        ctrl.set_env(
            "lib",
            intern(&atoms, "k"),
            intern(&atoms, "v2"),
            false,
            &mut ets,
            &atoms,
        );
        let result = ctrl.config_change(&env_before, &ets, &atoms);
        // Result must be {error, [{module_not_defined, lib}]}.
        if let Repr::Tuple(elems) = &result.0 {
            assert_eq!(atom_str_of(&elems[0]), Some("error"));
            let errors = iter_list(&elems[1]);
            assert_eq!(errors.len(), 1);
            if let Repr::Tuple(err_kv) = &errors[0].0 {
                assert_eq!(atom_str_of(&err_kv[0]), Some("module_not_defined"));
                assert_eq!(atom_str_of(&err_kv[1]), Some("lib"));
            } else {
                panic!("error entry must be a tuple, got {:?}", errors[0]);
            }
        } else {
            panic!(
                "config_change must return {{error, ...}} for lib app with diff, got {result:?}"
            );
        }
    }

    #[test]
    fn change_application_data_updates_env_from_new_spec() {
        // change_application_data/2 updates loaded app keys + reseeds env.
        // The test calls it with a new {application, Name, Keys} spec that has
        // different env, then verifies get_env reflects the update.
        let (mut ctrl, mut ets, atoms) = setup();
        let old_keys = AppKeys {
            env: vec![(intern(&atoms, "greeting"), intern(&atoms, "hello"))],
            vsn: Some("1.0".into()),
            ..AppKeys::default()
        };
        ctrl.load("myapp", old_keys, &mut ets, &atoms);

        // Build a [{application, myapp, [...]}] term with updated env.
        let a = |s: &str| Term(Repr::Atom(atoms.intern(s).unwrap()));
        let env_term = Term(Repr::Cons(Box::new((
            Term(Repr::Tuple(vec![a("greeting"), a("world")])),
            Term::nil(),
        ))));
        let app_spec = Term(Repr::Tuple(vec![
            a("application"),
            a("myapp"),
            Term(Repr::Cons(Box::new((
                Term(Repr::Tuple(vec![a("env"), env_term])),
                Term::nil(),
            )))),
        ]));
        let applications = Term(Repr::Cons(Box::new((app_spec, Term::nil()))));
        let result = ctrl.change_application_data(&applications, &Term::nil(), &mut ets, &atoms);
        assert_eq!(result, a("ok"));

        // The env must now reflect the updated value.
        assert_eq!(
            ctrl.get_env("myapp", &a("greeting"), &ets, &atoms),
            Some(a("world"))
        );
        // The old env value is gone.
        let all_env = ctrl.get_all_env("myapp", &ets, &atoms);
        let pairs = iter_list(&all_env);
        let want = Term(Repr::Tuple(vec![a("greeting"), a("world")]));
        assert!(
            pairs.contains(&want),
            "env must contain {{greeting, world}}"
        );
    }

    // -- load_app_keys_from_bytes + kernel_app_keys_from_code_path -----------

    /// Minimal `.app` source: `{application, demo, [{vsn, "0.1"}, {env, [{k, v}]}]}.`
    const MINIMAL_APP_SRC: &[u8] = b"{application, demo, [{vsn, \"0.1\"}, {env, [{k, v}]}]}.\n";

    #[test]
    fn load_app_keys_from_bytes_parses_minimal_source() {
        let atoms = AtomTable::default();
        let (name, keys) = load_app_keys_from_bytes(MINIMAL_APP_SRC, &atoms).expect("parse");
        assert_eq!(name, "demo");
        assert_eq!(keys.vsn.as_deref(), Some("0.1"));
        assert_eq!(keys.env.len(), 1);
    }

    #[test]
    fn load_app_keys_from_bytes_surfaces_parse_error() {
        let atoms = AtomTable::default();
        let err = load_app_keys_from_bytes(b"not a valid term", &atoms).unwrap_err();
        assert!(matches!(err, AppKeysLoadError::Parse(_)));
    }

    #[test]
    fn kernel_app_keys_from_code_path_returns_not_on_path_for_empty_path() {
        let atoms = AtomTable::default();
        let path = dreamvm_code_server::CodePath::new();
        let err = kernel_app_keys_from_code_path(&path, &atoms).unwrap_err();
        match err {
            AppKeysLoadError::NotOnPath(name) => assert_eq!(name, "kernel"),
            other => panic!("expected NotOnPath, got {other:?}"),
        }
    }

    #[test]
    fn kernel_app_keys_from_code_path_reads_first_match() {
        let atoms = AtomTable::default();
        // Write a fake kernel.app into a temp dir and put it on the path.
        let tmp =
            std::env::temp_dir().join(format!("dream_kernel_app_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).expect("mkdir tmp");
        let kernel_app = tmp.join("kernel.app");
        std::fs::write(
            &kernel_app,
            b"{application, kernel, [{vsn, \"1.0\"}, {env, [{logger_level, info}]}]}.\n",
        )
        .expect("write kernel.app");

        let mut path = dreamvm_code_server::CodePath::new();
        path.add_pathz(tmp.clone());
        let keys = kernel_app_keys_from_code_path(&path, &atoms).expect("kernel found");
        assert_eq!(keys.vsn.as_deref(), Some("1.0"));
        assert_eq!(keys.env.len(), 1);

        // Cleanup; not strictly required but keeps /tmp tidy across runs.
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
