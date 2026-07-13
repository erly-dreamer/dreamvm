//! Rust-side supervision-tree authoring sugar (v0.8 C1b).
//!
//! C1 shipped the machinery -- [`spawn_supervisor`] over
//! `erly-supervisor-host-core`, driving OTP restart strategies, restart types,
//! shutdown escalation, `auto_shutdown`, and restart intensity. But authoring a
//! tree over it meant hand-rolling `Vec<SupervisedChildSpec>`, wiring each
//! [`ChildFactory`] closure, and getting the OTP child-spec defaults right by
//! hand. On the BEAM side you author with `supervisor:start_link/2` + a
//! child-spec list; an embedder (`14`, E7 rung 1) has no Elixir side to author
//! on. This module is that authoring surface for Rust.
//!
//! [`SupervisorSpec`] is a builder carrying OTP supervisor flags (strategy,
//! intensity, `auto_shutdown`) and a list of [`Child`]ren. Applications start
//! it through [`Node::spawn_supervisor`](crate::Node::spawn_supervisor). A child
//! is one of four kinds mixed freely in one tree:
//!
//! - a **native** Rust `gen_server` ([`Child::gen_server`], over C1's
//!   [`spawn_gen_server`]);
//! - a restartable async, thread, or fiber [`ProcessSpec`] factory
//!   ([`Child::process`]);
//! - a **nested** Rust-defined supervisor ([`Child::supervisor`], a whole
//!   `SupervisorSpec` subtree);
//!
//! With the `beam` feature, a tree can also describe a BEAM `{M, F, A}` child.
//! That child shape is authorable but not yet startable from Rust supervision;
//! validation returns `SpecError::BeamChildNotYetSupported`.
//!
//! This is **sugar only**: no new runtime semantics. [`SupervisorSpec::start`]
//! validates the tree against OTP's spec rules, then lowers it onto the exact
//! C1 [`spawn_supervisor`] / [`SpawnChildRequest`](dreamvm_sched::SpawnChildRequest)
//! machinery. Values and semantics are OTP's, cited against
//! `stdlib/src/supervisor.erl` per knob.
//!
//! # Runtime-agnostic tree
//!
//! The tree definition holds no Tokio [`Handle`]. `Node::spawn_supervisor`
//! binds native child factories and nested subtrees to that VM's runtime and
//! thread-process pool. Runtime hosts that already own a scheduler may use
//! [`SupervisorSpec::start`] directly.

use std::collections::HashSet;
use std::sync::Arc;

use dreamvm_sched::{ChildSpawnError, Scheduler};
use erly_etf::Term as EtfTerm;
use erly_genserver_core::GenServer;
use erly_supervisor_host_core::{
    AutoShutdown, ChildSpec, ChildType, Modules, RestartStrategy, RestartType, Shutdown,
};
use erly_symbols::{Atom, Pid as ErlPid};
use tokio::runtime::Handle;

use crate::gen_server_host::spawn_gen_server;
use crate::gen_supervisor_host::{
    ChildFactory, StartedChild, SupervisedChildSpec, spawn_supervisor,
};
use crate::process_tier::{
    DEFAULT_THREAD_CEILING, ProcessSpec, SupervisedProcessHome, ThreadTierPool,
};

type RuntimeChildFactory = Arc<dyn Fn(&Handle, Arc<ThreadTierPool>) -> ChildFactory + Send + Sync>;

/// OTP `?default_flags` restart intensity (`supervisor.erl:444`): at most 1
/// restart in a 5-second window.
const DEFAULT_MAX_RESTARTS: u32 = 1;
const DEFAULT_MAX_SECONDS: u64 = 5;

/// OTP default child shutdown for a `worker` (`supervisor.erl:267`): 5000ms
/// then escalate to `kill`. A `supervisor` child defaults to `infinity`
/// (`supervisor.erl:268`).
const DEFAULT_WORKER_SHUTDOWN_MS: u64 = 5000;

/// A validation failure raised at tree-build time by [`SupervisorSpec::validate`]
/// / [`SupervisorSpec::start`], before anything is spawned.
///
/// The `Significant*` / duplicate-id variants mirror OTP's `start_child`
/// spec checks (`supervisor.erl:2200-2210`, `check_startspec`); the
/// `*NotYetSupported` variants are DREAM capability gaps that ride later
/// increments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpecError {
    /// Two children in one supervisor share an id. OTP requires unique child
    /// ids (`supervisor.erl` `check_startspec` -> `already_present`).
    DuplicateChildId {
        /// The repeated child id.
        id: Atom,
    },
    /// A `significant` child under `auto_shutdown: never`. A significant child
    /// is meaningless if the supervisor never auto-shuts
    /// (`supervisor.erl:2207-2208`).
    SignificantRequiresAutoShutdown {
        /// The offending child id.
        id: Atom,
    },
    /// A `significant` child that is also `permanent`. A permanent child is
    /// always restarted, so it can never *trigger* a shutdown
    /// (`supervisor.erl:2209-2210`).
    SignificantChildCannotBePermanent {
        /// The offending child id.
        id: Atom,
    },
    /// A `simple_one_for_one` tree. Dynamic children are not yet startable
    /// through the C1 supervisor seam (a bounded C1 follow-up).
    SimpleOneForOneNotYetSupported,
    /// A BEAM `{M, F, A}` child. Starting arbitrary `M:F(A)` from the native
    /// side needs the C3 `eval` boundary; the child is otherwise a valid spec.
    #[cfg(feature = "beam")]
    BeamChildNotYetSupported {
        /// The child id that carried the BEAM start.
        id: Atom,
    },
    /// The validated tree failed to START -- today only a supervisor name
    /// collision (the OTP `{already_started, Pid}` posture). `reason` is the
    /// rendered start-failure reason.
    StartFailed {
        /// The rendered start-failure reason.
        reason: String,
    },
}

impl std::fmt::Display for SpecError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SpecError::DuplicateChildId { id } => {
                write!(f, "duplicate child id `{}` in supervisor spec", id.as_str())
            }
            SpecError::SignificantRequiresAutoShutdown { id } => write!(
                f,
                "child `{}` is significant but auto_shutdown is never",
                id.as_str()
            ),
            SpecError::SignificantChildCannotBePermanent { id } => write!(
                f,
                "child `{}` is significant and permanent (a permanent child is always restarted)",
                id.as_str()
            ),
            SpecError::SimpleOneForOneNotYetSupported => {
                write!(
                    f,
                    "simple_one_for_one dynamic children are not yet supported"
                )
            }
            SpecError::StartFailed { reason } => {
                write!(f, "supervisor tree failed to start: {reason}")
            }
            #[cfg(feature = "beam")]
            SpecError::BeamChildNotYetSupported { id } => write!(
                f,
                "BEAM {{M, F, A}} child `{}` is not yet startable from native supervision \
                 (needs the C3 eval boundary)",
                id.as_str()
            ),
        }
    }
}

impl std::error::Error for SpecError {}

/// A BEAM `{Module, Function, Args}` child start (OTP `apply(M, F, A)`),
/// carried until the C3 `eval` boundary can run it.
#[derive(Debug, Clone)]
#[cfg(feature = "beam")]
pub struct BeamMfa {
    /// The child id (kept so a validation error can name the child).
    id: Atom,
    /// The module to apply.
    pub module: Atom,
    /// The function to apply.
    pub function: Atom,
    /// The argument list, as ETF terms.
    pub args: Vec<EtfTerm>,
}

/// How a [`Child`] is (re)started when the tree runs. Lowered against the tokio
/// runtime at [`SupervisorSpec::start`] time.
///
/// Native children carry a runtime-late `start` thunk rather than a bound
/// [`ChildFactory`] so the tree definition stays runtime-agnostic (the thunk is
/// applied to the runtime handle during lowering).
#[derive(Clone)]
enum ChildSource {
    /// A native process: given the runtime handle, yields the restart-safe
    /// [`ChildFactory`] the supervisor calls on every (re)start.
    Native(RuntimeChildFactory),
    /// A nested Rust-defined supervisor: a whole subtree, re-lowered on each
    /// (re)start of the nested-supervisor child.
    Nested(Box<SupervisorSpec>),
    /// A BEAM `{M, F, A}` child. Rejected at [`SupervisorSpec::start`]; kept in
    /// the source so a tree can be *authored* against the final surface today.
    #[cfg(feature = "beam")]
    Beam(BeamMfa),
}

/// One child in a [`SupervisorSpec`], built fluently.
///
/// A constructor picks the kind and seeds OTP's child-spec defaults
/// (`supervisor.erl` `?default_child_spec` + the type-dependent shutdown at
/// `supervisor.erl:267-268`): `restart => permanent`, `modules => dynamic`
/// (closure-started children have no static start MFA, so OTP's `[M]`
/// derivation cannot apply -- see `erly-supervisor-host-core`'s `Modules`
/// docs), `significant => false`, and `shutdown => 5000` for a worker /
/// `infinity` for a supervisor. The setters override individual knobs.
#[derive(Clone)]
pub struct Child {
    spec: ChildSpec,
    source: ChildSource,
}

impl Child {
    /// A native Rust `gen_server` child (the default service home), registered
    /// under `name` and started through C1's [`spawn_gen_server`]. Defaults to
    /// a `worker` (5000ms shutdown). The child id is `name`; override it with
    /// [`Child::id`] if the registered name and the supervisor-internal id must
    /// differ.
    pub fn gen_server<G: GenServer>(name: Atom, init_args: EtfTerm) -> Self {
        let reg_name = name.clone();
        let start: RuntimeChildFactory = Arc::new(move |rt: &Handle, _thread_pool| {
            let name = reg_name.clone();
            let init_args = init_args.clone();
            let rt = rt.clone();
            let factory: ChildFactory = Arc::new(move |sched: &mut Scheduler| {
                spawn_gen_server::<G>(sched, name.clone(), init_args.clone(), &rt)
                    .map_err(|e| -> ChildSpawnError { format!("{e}").into() })
                    .map(StartedChild::ready)
            });
            factory
        });
        Self {
            spec: default_child_spec(name, ChildType::Worker),
            source: ChildSource::Native(start),
        }
    }

    /// A native child started by a raw [`ChildFactory`] (the C1 primitive), for
    /// cases the `gen_server` helper does not cover (a hand-built factory, a
    /// non-gen_server native process). `id` names the child in the tree.
    /// Defaults to a `worker`.
    pub fn native(id: Atom, factory: ChildFactory) -> Self {
        let start: RuntimeChildFactory =
            Arc::new(move |_rt: &Handle, _thread_pool| factory.clone());
        Self {
            spec: default_child_spec(id, ChildType::Worker),
            source: ChildSource::Native(start),
        }
    }

    /// A restartable async, thread, or fiber process child.
    ///
    /// `make_spec` is called for the initial start and every restart. It must
    /// return a fresh [`ProcessSpec`], which lets each instance own its
    /// `FnOnce` body while the supervisor retains a reusable factory. The
    /// child id is independent of the process's registered name.
    pub fn process<H, F>(id: Atom, make_spec: F) -> Self
    where
        H: SupervisedProcessHome,
        F: Fn() -> ProcessSpec<H> + Send + Sync + 'static,
    {
        let make_spec: Arc<dyn Fn() -> ProcessSpec<H> + Send + Sync> = Arc::new(make_spec);
        let start: RuntimeChildFactory = Arc::new(move |_runtime, thread_pool| {
            H::supervised_factory(Arc::clone(&make_spec), thread_pool)
        });
        Self {
            spec: default_child_spec(id, ChildType::Worker),
            source: ChildSource::Native(start),
        }
    }

    /// A nested Rust-defined supervisor child. `id` names it in the parent;
    /// the nested tree's own [`SupervisorSpec::named`] (if any) registers the
    /// nested supervisor process. Defaults to a `supervisor` (`infinity`
    /// shutdown), matching OTP's default for a supervisor child.
    pub fn supervisor(id: Atom, spec: SupervisorSpec) -> Self {
        Self {
            spec: default_child_spec(id, ChildType::Supervisor),
            source: ChildSource::Nested(Box::new(spec)),
        }
    }

    /// A BEAM `{Module, Function, Args}` child. Authorable today so a tree can
    /// be written against the final mixed-child surface, but NOT yet startable
    /// from native supervision -- [`SupervisorSpec::start`] rejects a tree
    /// containing one with [`SpecError::BeamChildNotYetSupported`] (rides C3).
    /// Defaults to a `worker`.
    #[cfg(feature = "beam")]
    pub fn beam(id: Atom, module: Atom, function: Atom, args: Vec<EtfTerm>) -> Self {
        Self {
            spec: default_child_spec(id.clone(), ChildType::Worker),
            source: ChildSource::Beam(BeamMfa {
                id,
                module,
                function,
                args,
            }),
        }
    }

    /// Override the supervisor-internal child id (defaults to the constructor's
    /// `name`/`id`).
    pub fn id(mut self, id: Atom) -> Self {
        self.spec.id = id;
        self
    }

    /// Set the restart type (`permanent` / `transient` / `temporary`). Defaults
    /// to `permanent`.
    pub fn restart(mut self, restart_type: RestartType) -> Self {
        self.spec.restart_type = restart_type;
        self
    }

    /// Set the shutdown discipline (`brutal_kill` / `Timeout(ms)` /
    /// `infinity`). Defaults to `5000ms` for a worker / `infinity` for a
    /// supervisor.
    pub fn shutdown(mut self, shutdown: Shutdown) -> Self {
        self.spec.shutdown = shutdown;
        self
    }

    /// Set the callback module set surfaced in `which_children`. Defaults to
    /// `dynamic`.
    pub fn modules(mut self, modules: Modules) -> Self {
        self.spec.modules = modules;
        self
    }

    /// Mark this child `significant` (OTP-24 `auto_shutdown` participation).
    /// Defaults to `false`. A significant child requires the tree's
    /// `auto_shutdown` to be other than `never` and must not be `permanent`
    /// (validated at build time).
    pub fn significant(mut self, significant: bool) -> Self {
        self.spec.significant = significant;
        self
    }

    /// The OTP child-spec metadata this child lowers to (for inspection /
    /// testing).
    pub fn spec(&self) -> &ChildSpec {
        &self.spec
    }
}

/// A Rust-side OTP supervision tree, built fluently and started through
/// [`Node::spawn_supervisor`](crate::Node::spawn_supervisor).
///
/// Cloneable: a nested-supervisor child holds a `SupervisorSpec` that is
/// re-lowered on each (re)start of that child.
#[derive(Clone)]
pub struct SupervisorSpec {
    name: Option<Atom>,
    strategy: RestartStrategy,
    max_restarts: u32,
    max_seconds: u64,
    auto_shutdown: AutoShutdown,
    children: Vec<Child>,
}

impl SupervisorSpec {
    /// A new tree with `strategy` and OTP's `?default_flags`
    /// (`supervisor.erl:442-446`): intensity 1 / period 5 /
    /// `auto_shutdown => never`, no registered name.
    pub fn new(strategy: RestartStrategy) -> Self {
        Self {
            name: None,
            strategy,
            max_restarts: DEFAULT_MAX_RESTARTS,
            max_seconds: DEFAULT_MAX_SECONDS,
            auto_shutdown: AutoShutdown::Never,
            children: Vec::new(),
        }
    }

    /// Register the supervisor process under `name`.
    pub fn named(mut self, name: Atom) -> Self {
        self.name = Some(name);
        self
    }

    /// Set the restart intensity: at most `max_restarts` restarts within
    /// `max_seconds`. Defaults to OTP's 1-in-5.
    pub fn intensity(mut self, max_restarts: u32, max_seconds: u64) -> Self {
        self.max_restarts = max_restarts;
        self.max_seconds = max_seconds;
        self
    }

    /// Set the OTP-24 `auto_shutdown` policy. Defaults to `never`.
    pub fn auto_shutdown(mut self, policy: AutoShutdown) -> Self {
        self.auto_shutdown = policy;
        self
    }

    /// Append a child.
    pub fn child(mut self, child: Child) -> Self {
        self.children.push(child);
        self
    }

    /// Append several children.
    pub fn children(mut self, children: impl IntoIterator<Item = Child>) -> Self {
        self.children.extend(children);
        self
    }

    /// The registered name, if any.
    pub fn name(&self) -> Option<&Atom> {
        self.name.as_ref()
    }

    /// The restart strategy.
    pub fn strategy(&self) -> RestartStrategy {
        self.strategy
    }

    /// The restart-intensity bounds `(max_restarts, max_seconds)`.
    pub fn intensity_bounds(&self) -> (u32, u64) {
        (self.max_restarts, self.max_seconds)
    }

    /// The configured `auto_shutdown` policy.
    pub fn auto_shutdown_policy(&self) -> AutoShutdown {
        self.auto_shutdown
    }

    /// Validate the tree against OTP's supervisor spec rules WITHOUT starting
    /// it -- the build-time gate [`start`](Self::start) runs first. Recurses
    /// into nested supervisors, so a bad grandchild fails the whole tree.
    ///
    /// Rejects: `simple_one_for_one` (not yet supported), duplicate child ids,
    /// the two `significant` bad-combinations (`supervisor.erl:2207-2210`), and
    /// BEAM `{M, F, A}` children (rides C3).
    pub fn validate(&self) -> Result<(), SpecError> {
        // OTP allows simple_one_for_one, but the C1 seam has no dynamic-child
        // path yet, so a tree that names it cannot be lowered.
        if self.strategy == RestartStrategy::SimpleOneForOne {
            return Err(SpecError::SimpleOneForOneNotYetSupported);
        }
        let mut seen: HashSet<&Atom> = HashSet::new();
        for child in &self.children {
            if !seen.insert(&child.spec.id) {
                return Err(SpecError::DuplicateChildId {
                    id: child.spec.id.clone(),
                });
            }
            // supervisor.erl:2207-2210, mirroring erly's `validate_significant`
            // order: significant-requires-auto_shutdown before
            // significant-cannot-be-permanent.
            if child.spec.significant {
                if self.auto_shutdown == AutoShutdown::Never {
                    return Err(SpecError::SignificantRequiresAutoShutdown {
                        id: child.spec.id.clone(),
                    });
                }
                if child.spec.restart_type == RestartType::Permanent {
                    return Err(SpecError::SignificantChildCannotBePermanent {
                        id: child.spec.id.clone(),
                    });
                }
            }
            match &child.source {
                #[cfg(feature = "beam")]
                ChildSource::Beam(mfa) => {
                    return Err(SpecError::BeamChildNotYetSupported { id: mfa.id.clone() });
                }
                ChildSource::Nested(sub) => sub.validate()?,
                ChildSource::Native(_) => {}
            }
        }
        Ok(())
    }

    /// Validate, lower onto C1's [`spawn_supervisor`] machinery, and start the
    /// tree, returning the supervisor's pid.
    ///
    /// `runtime` is bound into every native child factory and nested subtree
    /// here (the tree definition is runtime-agnostic until this point). As with
    /// [`spawn_supervisor`], children start asynchronously via the drive task;
    /// a caller polling the scheduler drives the initial spawns.
    pub fn start(self, sched: &mut Scheduler, runtime: &Handle) -> Result<ErlPid, SpecError> {
        self.start_with_thread_pool(sched, runtime, ThreadTierPool::new(DEFAULT_THREAD_CEILING))
    }

    pub(crate) fn start_with_thread_pool(
        self,
        sched: &mut Scheduler,
        runtime: &Handle,
        thread_pool: Arc<ThreadTierPool>,
    ) -> Result<ErlPid, SpecError> {
        self.validate()?;
        let children = self.lower_children(runtime, thread_pool);
        spawn_supervisor(
            sched,
            self.name.clone(),
            self.strategy,
            self.max_restarts,
            self.max_seconds,
            self.auto_shutdown,
            children,
            runtime,
        )
        .map_err(|e| SpecError::StartFailed {
            reason: format!("{e:?}"),
        })
    }

    /// Lower each [`Child`] to a C1 [`SupervisedChildSpec`] against `runtime`.
    /// Infallible: [`validate`](Self::validate) has already rejected the
    /// unsupported arms, so BEAM children never reach here (the defensive arm
    /// in [`ChildSource::lower`] guards a logic drift without panicking).
    fn lower_children(
        &self,
        runtime: &Handle,
        thread_pool: Arc<ThreadTierPool>,
    ) -> Vec<SupervisedChildSpec> {
        self.children
            .iter()
            .map(|child| SupervisedChildSpec {
                spec: child.spec.clone(),
                factory: child.source.lower(runtime, Arc::clone(&thread_pool)),
            })
            .collect()
    }
}

impl ChildSource {
    /// Bind this source to `runtime`, yielding the [`ChildFactory`] the
    /// supervisor calls on every (re)start.
    fn lower(&self, runtime: &Handle, thread_pool: Arc<ThreadTierPool>) -> ChildFactory {
        match self {
            ChildSource::Native(start) => start(runtime, thread_pool),
            ChildSource::Nested(sub) => {
                nested_factory((**sub).clone(), runtime.clone(), thread_pool)
            }
            // Unreachable in a started tree (`validate` rejects BEAM children).
            // Kept as a typed start failure -- never a panic on a library path.
            #[cfg(feature = "beam")]
            ChildSource::Beam(mfa) => beam_stub_factory(mfa.clone()),
        }
    }
}

/// The [`ChildFactory`] for a nested supervisor: re-lower the subtree and spawn
/// it. Called on the scheduler thread on each (re)start of the nested-supervisor
/// child, minting a fresh nested supervisor pid.
fn nested_factory(
    spec: SupervisorSpec,
    runtime: Handle,
    thread_pool: Arc<ThreadTierPool>,
) -> ChildFactory {
    Arc::new(move |sched: &mut Scheduler| {
        let children = spec.lower_children(&runtime, Arc::clone(&thread_pool));
        spawn_supervisor(
            sched,
            spec.name.clone(),
            spec.strategy,
            spec.max_restarts,
            spec.max_seconds,
            spec.auto_shutdown,
            children,
            &runtime,
        )
        .map_err(|e| -> ChildSpawnError { format!("nested supervisor start failed: {e:?}").into() })
        .map(StartedChild::ready)
    })
}

/// A defensive [`ChildFactory`] for a BEAM child that slipped past validation:
/// a typed not-yet-supported start failure. Never reached on the normal path.
#[cfg(feature = "beam")]
fn beam_stub_factory(mfa: BeamMfa) -> ChildFactory {
    Arc::new(move |_sched: &mut Scheduler| {
        Err(format!(
            "BEAM {{{}, {}, _}} child is not yet startable from native supervision \
             (needs the C3 eval boundary)",
            mfa.module.as_str(),
            mfa.function.as_str()
        )
        .into())
    })
}

/// A child spec carrying OTP's child-spec defaults for `child_type`.
fn default_child_spec(id: Atom, child_type: ChildType) -> ChildSpec {
    ChildSpec {
        id,
        restart_type: RestartType::Permanent,
        shutdown: match child_type {
            ChildType::Worker => Shutdown::Timeout(DEFAULT_WORKER_SHUTDOWN_MS),
            ChildType::Supervisor => Shutdown::Infinity,
        },
        child_type,
        modules: Modules::Dynamic,
        significant: false,
    }
}
