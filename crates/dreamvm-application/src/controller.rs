//! The `application_controller` state machine.
//!
//! This is a pure Rust realization of OTP's `application_controller`
//! `gen_server` state + `application_master` start-type policy. It tracks
//! loaded vs started applications and owns the `ac_tab` environment table.
//! See the crate docs for why the body lives in Rust rather than running
//! OTP's `application_controller.beam`.
//!
//! OTP source of truth:
//! - `~/github/erlang/otp/lib/kernel/src/application_controller.erl`
//!   (`load_application/1`, `start_application/2`, `which_applications/0`,
//!   `loaded_applications/0`, `get_env/2,3`, `set_env/3,4`, the `#state{}`
//!   `loaded`/`started`/`running` lists, and the `ac_tab` `{{env,_,_},_}`
//!   object shape).
//! - `~/github/erlang/otp/lib/kernel/src/application_master.erl`
//!   (`start_link/2` links the app's top supervisor to the controller; the
//!   master's exit behaviour encodes the start-type policy).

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

/// Intern an application name as an atom term.
fn intern_app(atoms: &AtomTable, app: &str) -> Term {
    Term(Repr::Atom(atoms.intern(app).expect("atom cap")))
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
}
