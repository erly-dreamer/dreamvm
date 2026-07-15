//! Build OTP-style supervision trees in Rust.
//!
//! [`SupervisorSpec`] is a builder carrying OTP supervisor flags (restart
//! intensity and `auto_shutdown`) and a list of [`Child`]ren. Applications start
//! it through [`Node::spawn_supervisor`](crate::Node::spawn_supervisor). A child
//! may be:
//!
//! - a typed Rust service created from a reusable factory with
//!   [`Child::typed_gen_server`];
//! - a Rust gen_server created with [`Child::gen_server`];
//! - a restartable async, thread, or fiber [`ProcessSpec`] factory
//!   ([`Child::process`]);
//! - a nested Rust-defined supervisor ([`Child::supervisor`]).
//!
//! This builder is for Rust-owned trees. Put BEAM children under an Erlang or
//! Elixir supervisor, where their `{M, F, A}` startup contract can use the
//! ordinary OTP `start_link` handshake.
//!
//! [`Node::spawn_supervisor`](crate::Node::spawn_supervisor) validates the tree,
//! starts every initial child in order, and returns only after the whole tree
//! acknowledges initialization. The builder does not introduce a second
//! supervision model.
//!
//! The tree definition holds no Tokio [`Handle`]. `Node::spawn_supervisor`
//! binds native child factories and nested subtrees to that VM's runtime and
//! thread-process pool.

use std::collections::HashSet;
use std::sync::Arc;

use dreamvm_process::PendingWorkLimits;
use dreamvm_sched::{ChildSpawnError, Scheduler};
use erly_etf::Term as EtfTerm;
use erly_genserver_core::GenServer;
use erly_supervisor_host_core::{
    AutoShutdown, ChildSpec, ChildType, Modules, RestartStrategy, RestartType, Shutdown,
};
use erly_symbols::Atom;
use thiserror::Error;
use tokio::runtime::Handle;

use crate::gen_server_host::spawn_gen_server;
use crate::gen_supervisor_host::{
    ChildFactory, DynamicChildLowerer, StartedChild, StartedSupervisor, SupervisedChildSpec,
    spawn_supervisor_initializing,
};
use crate::node::{SpawnError, VmScopeId, map_spawn_error, registered_name_collision};
use crate::process_tier::{ProcessSpec, SupervisedProcessHome, ThreadTierPool};
use crate::service_spec::ServiceSpec;
use crate::typed_gen_server::{TypedGenServer, TypedHibernate};
use crate::{Hibernate, HibernateAfter};

type RuntimeChildFactory =
    Arc<dyn Fn(&Handle, Arc<ThreadTierPool>, VmScopeId) -> ChildFactory + Send + Sync>;

/// OTP `?default_flags` restart intensity (`supervisor.erl:444`): at most 1
/// restart in a 5-second window.
const DEFAULT_MAX_RESTARTS: u32 = 1;
const DEFAULT_MAX_SECONDS: u64 = 5;

/// OTP default child shutdown for a `worker` (`supervisor.erl:267`): 5000ms
/// then escalate to `kill`. A `supervisor` child defaults to `infinity`
/// (`supervisor.erl:268`).
const DEFAULT_WORKER_SHUTDOWN_MS: u64 = 5000;

/// How a Rust-authored supervisor restarts children after one child fails.
///
/// These are the named-child strategies DREAM drives end to end. Their trees
/// may add and remove children through the running supervisor handle. OTP's
/// retired `simple_one_for_one` strategy is intentionally absent.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SupervisorStrategy {
    /// Restart only the failed child.
    #[default]
    OneForOne,
    /// Stop every surviving child, then restart the complete tree.
    OneForAll,
    /// Stop and restart the failed child and every child after it.
    RestForOne,
}

impl SupervisorStrategy {
    fn into_core(self) -> RestartStrategy {
        match self {
            Self::OneForOne => RestartStrategy::OneForOne,
            Self::OneForAll => RestartStrategy::OneForAll,
            Self::RestForOne => RestartStrategy::RestForOne,
        }
    }
}

/// Why a [`SupervisorSpec`] was invalid or could not start.
///
/// The significant-child and duplicate-id variants mirror OTP's child-spec
/// validation.
#[derive(Debug, Error)]
pub enum SpecError {
    /// Two children in one supervisor share an id. OTP requires unique child
    /// ids (`supervisor.erl` `check_startspec` -> `already_present`).
    #[error("duplicate child id `{}` in supervisor spec", id.as_str())]
    DuplicateChildId {
        /// The repeated child id.
        id: Atom,
    },
    /// A `significant` child under `auto_shutdown: never`. A significant child
    /// is meaningless if the supervisor never auto-shuts
    /// (`supervisor.erl:2207-2208`).
    #[error("child `{}` is significant but auto_shutdown is never", id.as_str())]
    SignificantRequiresAutoShutdown {
        /// The offending child id.
        id: Atom,
    },
    /// A `significant` child that is also `permanent`. A permanent child is
    /// always restarted, so it can never *trigger* a shutdown
    /// (`supervisor.erl:2209-2210`).
    #[error(
        "child `{}` is significant and permanent (a permanent child is always restarted)",
        id.as_str()
    )]
    SignificantChildCannotBePermanent {
        /// The offending child id.
        id: Atom,
    },
    /// The validated tree could not start.
    #[error("supervisor tree failed to start")]
    StartFailed {
        /// The typed runtime or initial-child failure.
        #[source]
        source: SupervisorStartError,
    },
}

/// Why a validated supervisor tree could not finish starting.
#[derive(Debug, Error)]
pub enum SupervisorStartError {
    /// The supervisor process itself could not be installed or registered.
    #[error("the supervisor process could not start")]
    Process {
        /// The process-spawn or registration failure.
        #[source]
        source: SpawnError,
    },
    /// An initial child failed before the tree became live.
    #[error("initial child `{}` failed to start", id.as_str())]
    InitialChild {
        /// The child id from the supervisor specification.
        id: Atom,
        /// The typed child startup failure.
        #[source]
        source: SupervisorChildStartError,
    },
}

/// Why one supervised child did not finish its initial start.
#[derive(Debug, Error)]
pub enum SupervisorChildStartError {
    /// The child did not finish spawning or initializing.
    #[error("the child process could not be spawned")]
    Spawn {
        /// The same structured failure returned by an unsupervised spawn.
        #[source]
        source: SpawnError,
    },
    /// A nested Rust supervisor failed while starting its own initial children.
    #[error("the nested supervisor failed to start")]
    NestedSupervisor {
        /// The nested tree's typed startup failure.
        #[source]
        source: Box<SupervisorStartError>,
    },
}

/// Why an operation on a running Rust supervisor did not complete.
#[derive(Debug, Error)]
pub enum SupervisorOperationError {
    /// The supervisor stopped before it accepted or answered the operation.
    #[error("the supervisor stopped")]
    Stopped,
    /// The requested child id is already present in the supervisor.
    #[error("child `{}` is already present", id.as_str())]
    AlreadyPresent {
        /// The conflicting child id.
        id: Atom,
    },
    /// The requested child id is not present in the supervisor.
    #[error("child `{}` was not found", id.as_str())]
    NotFound {
        /// The missing child id.
        id: Atom,
    },
    /// The child must be stopped before this operation can run.
    #[error("child `{}` is still running", id.as_str())]
    Running {
        /// The running child id.
        id: Atom,
    },
    /// The child is already in the automatic restart state machine.
    #[error("child `{}` is already restarting", id.as_str())]
    Restarting {
        /// The restarting child id.
        id: Atom,
    },
    /// A child termination is still in progress.
    #[error("another child termination is still in progress")]
    TerminationInProgress,
    /// A nested child specification was invalid.
    #[error("the child specification is invalid")]
    InvalidChildSpec {
        /// The validation failure from the nested tree.
        #[source]
        source: Box<SpecError>,
    },
    /// The child's factory or initialization failed.
    #[error("child `{}` failed to start", id.as_str())]
    StartFailed {
        /// The child id whose factory failed.
        id: Atom,
        /// The typed startup failure.
        #[source]
        source: SupervisorChildStartError,
    },
    /// The supervisor core or VM substrate rejected the operation.
    #[error("supervisor operation failed")]
    Runtime {
        /// The retained lower-level error.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
}

/// How a [`Child`] is (re)started when the tree runs. Lowered against the VM's
/// Tokio runtime when the tree is spawned.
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
    /// An anonymous typed Rust service child.
    ///
    /// `id` names the child inside the supervisor; it does not register the
    /// process. `make_service` runs for the initial start and every restart, so
    /// each process receives a fresh service value. The factory runs on a VM
    /// scheduler thread and must stay short and non-blocking.
    pub fn typed_gen_server<T, F>(id: Atom, make_service: F) -> Self
    where
        T: TypedGenServer,
        F: Fn() -> T + Send + Sync + 'static,
    {
        Self {
            spec: default_child_spec(id, ChildType::Worker),
            source: typed_gen_server_source(None, make_service),
        }
    }

    /// A typed Rust service child registered under `name`.
    ///
    /// The registered name is also used as the supervisor child id. Use
    /// [`Child::id`] when those identities should differ. `make_service` runs
    /// for the initial start and every restart. The factory runs on a VM
    /// scheduler thread and must stay short and non-blocking.
    pub fn named_typed_gen_server<T, F>(name: Atom, make_service: F) -> Self
    where
        T: TypedGenServer,
        F: Fn() -> T + Send + Sync + 'static,
    {
        Self {
            spec: default_child_spec(name.clone(), ChildType::Worker),
            source: typed_gen_server_source(Some(name), make_service),
        }
    }

    /// An anonymous hibernating typed Rust service child.
    ///
    /// `id` names the child inside the supervisor; it does not register the
    /// process. `make_service` runs for the initial start and every restart.
    /// `hibernate_after` controls idle compaction for each instance. The
    /// factory runs on a VM scheduler thread and must stay short and
    /// non-blocking.
    pub fn hibernating_typed_gen_server<T, F>(
        id: Atom,
        make_service: F,
        hibernate_after: HibernateAfter,
    ) -> Self
    where
        T: TypedHibernate,
        F: Fn() -> T + Send + Sync + 'static,
    {
        Self {
            spec: default_child_spec(id, ChildType::Worker),
            source: hibernating_typed_gen_server_source(None, make_service, hibernate_after),
        }
    }

    /// A hibernating typed Rust service child registered under `name`.
    ///
    /// The registered name is also used as the supervisor child id. Use
    /// [`Child::id`] when those identities should differ. `make_service` runs
    /// for the initial start and every restart. `hibernate_after` controls idle
    /// compaction for each instance. The factory runs on a VM scheduler thread
    /// and must stay short and non-blocking.
    pub fn named_hibernating_typed_gen_server<T, F>(
        name: Atom,
        make_service: F,
        hibernate_after: HibernateAfter,
    ) -> Self
    where
        T: TypedHibernate,
        F: Fn() -> T + Send + Sync + 'static,
    {
        Self {
            spec: default_child_spec(name.clone(), ChildType::Worker),
            source: hibernating_typed_gen_server_source(Some(name), make_service, hibernate_after),
        }
    }

    /// An anonymous native Rust `gen_server` child. `id` names the child inside
    /// the supervisor; it does not register the process. Defaults to a `worker`
    /// with a 5000ms shutdown timeout.
    pub fn gen_server<G: GenServer>(id: Atom, init_args: EtfTerm) -> Self {
        let start: RuntimeChildFactory = Arc::new(move |rt: &Handle, _thread_pool, _scope| {
            let init_args = init_args.clone();
            let rt = rt.clone();
            let factory: ChildFactory = Arc::new(move |sched: &mut Scheduler| {
                crate::gen_server_host::spawn_anonymous_gen_server::<G>(
                    sched,
                    init_args.clone(),
                    &rt,
                )
                .map_err(|e| -> ChildSpawnError { Box::new(e) })
                .map(StartedChild::ready)
            });
            factory
        });
        Self {
            spec: default_child_spec(id, ChildType::Worker),
            source: ChildSource::Native(start),
        }
    }

    /// A native Rust `gen_server` child registered under `name`.
    ///
    /// The registered name is also used as the supervisor child id. Use
    /// [`Child::id`] when those identities should differ.
    pub fn named_gen_server<G: GenServer>(name: Atom, init_args: EtfTerm) -> Self {
        let reg_name = name.clone();
        let start: RuntimeChildFactory = Arc::new(move |rt: &Handle, _thread_pool, _scope| {
            let name = reg_name.clone();
            let init_args = init_args.clone();
            let rt = rt.clone();
            let factory: ChildFactory = Arc::new(move |sched: &mut Scheduler| {
                if let Some(error) = registered_name_collision(sched, &name) {
                    return Err(Box::new(error));
                }
                spawn_gen_server::<G>(sched, name.clone(), init_args.clone(), &rt)
                    .map_err(|e| -> ChildSpawnError { Box::new(e) })
                    .map(StartedChild::ready)
            });
            factory
        });
        Self {
            spec: default_child_spec(name, ChildType::Worker),
            source: ChildSource::Native(start),
        }
    }

    /// An anonymous hibernating native Rust `gen_server` child.
    ///
    /// `id` names the child inside the supervisor; it does not register the
    /// process. `G::init` runs for the initial start and every restart, and
    /// `hibernate_after` controls idle compaction for each instance.
    pub fn hibernating_gen_server<G: Hibernate>(
        id: Atom,
        init_args: EtfTerm,
        hibernate_after: HibernateAfter,
    ) -> Self {
        let start: RuntimeChildFactory = Arc::new(move |rt: &Handle, _thread_pool, _scope| {
            let init_args = init_args.clone();
            let rt = rt.clone();
            let factory: ChildFactory = Arc::new(move |sched: &mut Scheduler| {
                crate::gen_server_host::spawn_anonymous_hibernating_gen_server::<G>(
                    sched,
                    init_args.clone(),
                    &rt,
                    hibernate_after,
                )
                .map_err(|e| -> ChildSpawnError { Box::new(e) })
                .map(StartedChild::ready)
            });
            factory
        });
        Self {
            spec: default_child_spec(id, ChildType::Worker),
            source: ChildSource::Native(start),
        }
    }

    /// A hibernating native Rust `gen_server` child registered under `name`.
    ///
    /// The registered name is also used as the supervisor child id. Use
    /// [`Child::id`] when those identities should differ. `G::init` runs for
    /// the initial start and every restart, and `hibernate_after` controls idle
    /// compaction for each instance.
    pub fn named_hibernating_gen_server<G: Hibernate>(
        name: Atom,
        init_args: EtfTerm,
        hibernate_after: HibernateAfter,
    ) -> Self {
        let reg_name = name.clone();
        let start: RuntimeChildFactory = Arc::new(move |rt: &Handle, _thread_pool, _scope| {
            let name = reg_name.clone();
            let init_args = init_args.clone();
            let rt = rt.clone();
            let factory: ChildFactory = Arc::new(move |sched: &mut Scheduler| {
                if let Some(error) = registered_name_collision(sched, &name) {
                    return Err(Box::new(error));
                }
                crate::gen_server_host::spawn_hibernating_gen_server::<G>(
                    sched,
                    name.clone(),
                    init_args.clone(),
                    &rt,
                    hibernate_after,
                )
                .map_err(|e| -> ChildSpawnError { Box::new(e) })
                .map(StartedChild::ready)
            });
            factory
        });
        Self {
            spec: default_child_spec(name, ChildType::Worker),
            source: ChildSource::Native(start),
        }
    }

    /// A raw or typed Rust service described by a reusable specification.
    ///
    /// `id` is supervisor metadata and remains independent of the optional
    /// registered name on `spec`. The specification's factory runs for the
    /// initial child and every replacement.
    pub fn service(id: Atom, spec: ServiceSpec) -> Self {
        let start: RuntimeChildFactory = Arc::new(move |runtime, _thread_pool, _scope| {
            let spec = spec.clone();
            let runtime = runtime.clone();
            Arc::new(move |sched| spec.start(sched, &runtime).map(StartedChild::ready))
        });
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
        let start: RuntimeChildFactory = Arc::new(move |_runtime, thread_pool, scope| {
            H::supervised_factory(Arc::clone(&make_spec), thread_pool, scope)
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

    fn lower_dynamic(
        self,
        runtime: &Handle,
        thread_pool: Arc<ThreadTierPool>,
        scope: VmScopeId,
    ) -> Result<SupervisedChildSpec, SupervisorOperationError> {
        if let ChildSource::Nested(spec) = &self.source {
            spec.validate()
                .map_err(|source| SupervisorOperationError::InvalidChildSpec {
                    source: Box::new(source),
                })?;
        }
        Ok(SupervisedChildSpec {
            spec: self.spec,
            factory: self.source.lower(runtime, thread_pool, scope),
        })
    }
}

fn typed_gen_server_source<T, F>(registration: Option<Atom>, make_service: F) -> ChildSource
where
    T: TypedGenServer,
    F: Fn() -> T + Send + Sync + 'static,
{
    let make_service: Arc<dyn Fn() -> T + Send + Sync> = Arc::new(make_service);
    let start: RuntimeChildFactory = Arc::new(move |runtime, _thread_pool, _scope| {
        let registration = registration.clone();
        let make_service = Arc::clone(&make_service);
        let runtime = runtime.clone();
        Arc::new(move |sched| {
            if let Some(name) = registration.as_ref()
                && let Some(error) = registered_name_collision(sched, name)
            {
                return Err(Box::new(error));
            }
            let service = make_service();
            match registration.clone() {
                Some(name) => {
                    crate::typed_gen_server::spawn_typed_gen_server(sched, name, service, &runtime)
                }
                None => crate::typed_gen_server::spawn_anonymous_typed_gen_server(
                    sched, service, &runtime,
                ),
            }
            .map(StartedChild::ready)
            .map_err(|error| -> ChildSpawnError { Box::new(error) })
        })
    });
    ChildSource::Native(start)
}

fn hibernating_typed_gen_server_source<T, F>(
    registration: Option<Atom>,
    make_service: F,
    hibernate_after: HibernateAfter,
) -> ChildSource
where
    T: TypedHibernate,
    F: Fn() -> T + Send + Sync + 'static,
{
    let make_service: Arc<dyn Fn() -> T + Send + Sync> = Arc::new(make_service);
    let start: RuntimeChildFactory = Arc::new(move |runtime, _thread_pool, _scope| {
        let registration = registration.clone();
        let make_service = Arc::clone(&make_service);
        let runtime = runtime.clone();
        Arc::new(move |sched| {
            if let Some(name) = registration.as_ref()
                && let Some(error) = registered_name_collision(sched, name)
            {
                return Err(Box::new(error));
            }
            let service = make_service();
            match registration.clone() {
                Some(name) => crate::typed_gen_server::spawn_hibernating_typed_gen_server(
                    sched,
                    name,
                    service,
                    &runtime,
                    hibernate_after,
                ),
                None => crate::typed_gen_server::spawn_anonymous_hibernating_typed_gen_server(
                    sched,
                    service,
                    &runtime,
                    hibernate_after,
                ),
            }
            .map(StartedChild::ready)
            .map_err(|error| -> ChildSpawnError { Box::new(error) })
        })
    });
    ChildSource::Native(start)
}

/// A Rust-side OTP supervision tree, built fluently and started through
/// [`Node::spawn_supervisor`](crate::Node::spawn_supervisor).
///
/// Cloneable: a nested-supervisor child holds a `SupervisorSpec` that is
/// re-lowered on each (re)start of that child.
#[derive(Clone)]
pub struct SupervisorSpec {
    name: Option<Atom>,
    strategy: SupervisorStrategy,
    max_restarts: u32,
    max_seconds: u64,
    auto_shutdown: AutoShutdown,
    pending_work_limits: PendingWorkLimits,
    children: Vec<Child>,
}

impl Default for SupervisorSpec {
    fn default() -> Self {
        Self::new()
    }
}

impl SupervisorSpec {
    /// A new `one_for_one` tree with OTP's `?default_flags`
    /// (`supervisor.erl:442-446`): intensity 1 / period 5 /
    /// `auto_shutdown => never`, no registered name.
    pub fn new() -> Self {
        Self {
            name: None,
            strategy: SupervisorStrategy::OneForOne,
            max_restarts: DEFAULT_MAX_RESTARTS,
            max_seconds: DEFAULT_MAX_SECONDS,
            auto_shutdown: AutoShutdown::Never,
            pending_work_limits: PendingWorkLimits::new(),
            children: Vec::new(),
        }
    }

    /// Register the supervisor process under `name`.
    pub fn named(mut self, name: Atom) -> Self {
        self.name = Some(name);
        self
    }

    /// Set the restart strategy. Defaults to [`SupervisorStrategy::OneForOne`].
    pub fn strategy(mut self, strategy: SupervisorStrategy) -> Self {
        self.strategy = strategy;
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

    /// Apply pending-work limits to the supervisor process itself.
    ///
    /// Child services and process homes retain the policies on their own
    /// specifications.
    pub fn pending_work_limits(mut self, limits: PendingWorkLimits) -> Self {
        self.pending_work_limits = limits;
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

    /// The restart-intensity bounds `(max_restarts, max_seconds)`.
    pub fn intensity_bounds(&self) -> (u32, u64) {
        (self.max_restarts, self.max_seconds)
    }

    /// The configured named-child restart strategy.
    pub fn restart_strategy(&self) -> SupervisorStrategy {
        self.strategy
    }

    /// The configured `auto_shutdown` policy.
    pub fn auto_shutdown_policy(&self) -> AutoShutdown {
        self.auto_shutdown
    }

    /// Validate the tree against OTP's supervisor spec rules without starting
    /// it. [`Node::spawn_supervisor`](crate::Node::spawn_supervisor) performs
    /// the same validation first. Validation recurses into nested supervisors,
    /// so a bad grandchild fails the whole tree.
    ///
    /// Rejects duplicate child ids and the two `significant` bad-combinations
    /// (`supervisor.erl:2207-2210`).
    pub fn validate(&self) -> Result<(), SpecError> {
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
                ChildSource::Nested(sub) => sub.validate()?,
                ChildSource::Native(_) => {}
            }
        }
        Ok(())
    }

    pub(crate) fn start_with_thread_pool(
        self,
        sched: &mut Scheduler,
        runtime: &Handle,
        thread_pool: Arc<ThreadTierPool>,
        scope: VmScopeId,
    ) -> Result<StartedSupervisor, SpecError> {
        self.validate()?;
        let children = self.lower_children(runtime, Arc::clone(&thread_pool), scope);
        let dynamic_runtime = runtime.clone();
        let dynamic_thread_pool = Arc::clone(&thread_pool);
        let dynamic_lowerer: DynamicChildLowerer = Arc::new(move |child| {
            child.lower_dynamic(&dynamic_runtime, Arc::clone(&dynamic_thread_pool), scope)
        });
        spawn_supervisor_initializing(
            sched,
            self.name.clone(),
            self.strategy.into_core(),
            self.max_restarts,
            self.max_seconds,
            self.auto_shutdown,
            children,
            runtime,
            self.pending_work_limits,
            Some(dynamic_lowerer),
        )
        .map_err(|e| SpecError::StartFailed {
            source: SupervisorStartError::Process {
                source: map_spawn_error(Box::new(e)),
            },
        })
    }

    /// Lower each [`Child`] to a [`SupervisedChildSpec`] against `runtime`.
    /// Infallible after [`validate`](Self::validate) succeeds.
    fn lower_children(
        &self,
        runtime: &Handle,
        thread_pool: Arc<ThreadTierPool>,
        scope: VmScopeId,
    ) -> Vec<SupervisedChildSpec> {
        self.children
            .iter()
            .map(|child| SupervisedChildSpec {
                spec: child.spec.clone(),
                factory: child.source.lower(runtime, Arc::clone(&thread_pool), scope),
            })
            .collect()
    }
}

impl ChildSource {
    /// Bind this source to `runtime`, yielding the [`ChildFactory`] the
    /// supervisor calls on every (re)start.
    fn lower(
        &self,
        runtime: &Handle,
        thread_pool: Arc<ThreadTierPool>,
        scope: VmScopeId,
    ) -> ChildFactory {
        match self {
            ChildSource::Native(start) => start(runtime, thread_pool, scope),
            ChildSource::Nested(sub) => {
                nested_factory((**sub).clone(), runtime.clone(), thread_pool, scope)
            }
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
    scope: VmScopeId,
) -> ChildFactory {
    Arc::new(move |sched: &mut Scheduler| {
        spec.clone()
            .start_with_thread_pool(sched, &runtime, Arc::clone(&thread_pool), scope)
            .map(StartedSupervisor::into_child)
            .map_err(|e| -> ChildSpawnError { Box::new(e) })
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

#[cfg(test)]
mod tests {
    use erly_genserver_core::{CallReply, CastReply, GenServer, InfoReply};
    use erly_node_substrate::GenCallEnvelope;

    use super::*;

    struct Worker;

    impl GenServer for Worker {
        type State = ();

        fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
            Ok(())
        }

        fn handle_call(state: Self::State, _call: GenCallEnvelope) -> CallReply<Self::State> {
            CallReply::StopNoReply {
                reason: EtfTerm::Atom(Atom::known("normal")),
                state,
            }
        }

        fn handle_cast(state: Self::State, _message: EtfTerm) -> CastReply<Self::State> {
            CastReply::Continue { state }
        }

        fn handle_info(state: Self::State, _message: EtfTerm) -> InfoReply<Self::State> {
            InfoReply::Continue { state }
        }
    }

    #[test]
    fn child_builders_preserve_otp_defaults_and_overrides() {
        let default_worker = Child::gen_server::<Worker>(Atom::known("worker"), EtfTerm::Nil);
        assert_eq!(default_worker.spec.id, Atom::known("worker"));
        assert_eq!(default_worker.spec.restart_type, RestartType::Permanent);
        assert_eq!(default_worker.spec.shutdown, Shutdown::Timeout(5000));
        assert_eq!(default_worker.spec.child_type, ChildType::Worker);
        assert_eq!(default_worker.spec.modules, Modules::Dynamic);
        assert!(!default_worker.spec.significant);

        let default_supervisor =
            Child::supervisor(Atom::known("supervisor"), SupervisorSpec::new());
        assert_eq!(default_supervisor.spec.child_type, ChildType::Supervisor);
        assert_eq!(default_supervisor.spec.shutdown, Shutdown::Infinity);

        let tuned = Child::gen_server::<Worker>(Atom::known("worker"), EtfTerm::Nil)
            .id(Atom::known("custom_id"))
            .restart(RestartType::Transient)
            .shutdown(Shutdown::BrutalKill)
            .modules(Modules::List(vec![Atom::known("module")]))
            .significant(true);
        assert_eq!(tuned.spec.id, Atom::known("custom_id"));
        assert_eq!(tuned.spec.restart_type, RestartType::Transient);
        assert_eq!(tuned.spec.shutdown, Shutdown::BrutalKill);
        assert_eq!(
            tuned.spec.modules,
            Modules::List(vec![Atom::known("module")])
        );
        assert!(tuned.spec.significant);

        for restart_type in [
            RestartType::Permanent,
            RestartType::Transient,
            RestartType::Temporary,
        ] {
            let child = Child::gen_server::<Worker>(Atom::known("worker"), EtfTerm::Nil)
                .restart(restart_type);
            assert_eq!(child.spec.restart_type, restart_type);
        }
        for shutdown in [
            Shutdown::BrutalKill,
            Shutdown::Timeout(1234),
            Shutdown::Infinity,
        ] {
            let child =
                Child::gen_server::<Worker>(Atom::known("worker"), EtfTerm::Nil).shutdown(shutdown);
            assert_eq!(child.spec.shutdown, shutdown);
        }
    }
}
