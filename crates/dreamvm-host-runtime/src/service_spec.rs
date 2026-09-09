//! Reusable specifications for Rust services hosted by one DREAM VM.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_nif::Encode;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_nif::OwnedTerm;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_node_substrate::SelectedNativeExitSource;
use dreamvm_process::{PendingWorkLimits, SpawnOpts};
use dreamvm_sched::ChildSpawnError;
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;
use tokio::runtime::Handle;

use crate::gen_supervisor_host::PlannedChild;
use crate::raw_gen_server::{GenServer, Hibernate};
use crate::{HibernateAfter, SpawnError, TypedGenServer, TypedHibernate};

type ServiceSource =
    Arc<dyn Fn(&Handle, Option<Atom>, PendingWorkLimits) -> PlannedChild + Send + Sync>;

mod sealed {
    pub trait Sealed<T> {}

    impl<T> Sealed<T> for T where T: crate::TypedGenServer {}
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    impl<T, E> Sealed<T> for Result<T, E>
    where
        T: crate::TypedGenServer,
        E: dreamvm_nif::Encode,
    {
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    impl<T, E> Sealed<T> for Result<T, E>
    where
        T: crate::TypedGenServer,
        E: dreamvm_nif::Encode + Send + 'static,
    {
    }
}

/// Convert a typed-service factory result into initialized service state.
///
/// This trait is implemented for `T` and `Result<T, E>` where `E: Encode`.
/// The selected term-owner composition additionally requires `E: Send +
/// 'static` because it moves the encoder to the activated resident before
/// constructing the reason. It is sealed; it appears publicly only so
/// [`ServiceSpec::typed`] can accept infallible and fallible factories without
/// separate constructors.
#[doc(hidden)]
pub trait IntoServiceInit<T>: sealed::Sealed<T> {
    /// Produce the service or its exact encoded initialization reason.
    #[doc(hidden)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn into_service_init(self) -> Result<T, OwnedTerm>;

    /// Produce the service or a move-only reason for resident construction.
    #[doc(hidden)]
    #[cfg(feature = "term-heap-kernel-migration")]
    fn into_service_init(self) -> Result<T, SelectedNativeExitSource>;
}

impl<T> IntoServiceInit<T> for T
where
    T: TypedGenServer,
{
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn into_service_init(self) -> Result<T, OwnedTerm> {
        Ok(self)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn into_service_init(self) -> Result<T, SelectedNativeExitSource> {
        Ok(self)
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl<T, E> IntoServiceInit<T> for Result<T, E>
where
    T: TypedGenServer,
    E: Encode,
{
    fn into_service_init(self) -> Result<T, OwnedTerm> {
        self.map_err(OwnedTerm::encode_owned)
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl<T, E> IntoServiceInit<T> for Result<T, E>
where
    T: TypedGenServer,
    E: Encode + Send + 'static,
{
    fn into_service_init(self) -> Result<T, SelectedNativeExitSource> {
        self.map_err(SelectedNativeExitSource::from_typed)
    }
}

/// A reusable specification for a raw or typed Rust service.
///
/// The specification owns registration, hibernation, and pending-work policy.
/// It can be started directly with [`Node::spawn_service`](crate::Node::spawn_service)
/// or placed under a supervisor with [`Child::service`](crate::Child::service).
/// Typed factories run after pid allocation and registration, and run again for
/// every supervised replacement.
///
/// Synchronous factories and raw `GenServer::init` callbacks execute on a
/// scheduler thread, so keep them short and nonblocking. The asynchronous
/// constructors reserve the pid and optional name first, then run their future
/// on the VM-owned Tokio runtime without holding up the scheduler.
#[derive(Clone)]
#[must_use = "a service specification does nothing until it is spawned or added to a supervisor"]
pub struct ServiceSpec {
    registration: Option<Atom>,
    pending_work_limits: PendingWorkLimits,
    source: ServiceSource,
}

impl ServiceSpec {
    /// Build a typed service from an infallible or fallible factory.
    ///
    /// A fallible factory may return `Result<T, E>` for any supported `E:
    /// Encode`. Its encoded error is returned as [`SpawnError::InitFailed`]
    /// without a wrapper. The selected term-owner composition also requires
    /// `E: Send + 'static` so the activated resident constructs that reason.
    pub fn typed<T, F, O>(factory: F) -> Self
    where
        T: TypedGenServer,
        F: Fn() -> O + Send + Sync + 'static,
        O: IntoServiceInit<T>,
    {
        let factory = Arc::new(factory);
        let source: ServiceSource = Arc::new(move |runtime, registration, limits| {
            let factory = Arc::clone(&factory);
            let runtime = runtime.clone();
            PlannedChild::build(spawn_opts(limits), move |admission, runtime_receiver| {
                crate::typed_gen_server::seat_typed_gen_server_with_init::<T, _>(
                    admission,
                    runtime_receiver,
                    registration,
                    &runtime,
                    move || {
                        factory()
                            .into_service_init()
                            .map_err(hosted_owned_init_reason)
                    },
                )
                .map_err(map_typed_child_boot_error)
            })
        });
        Self::new(source)
    }

    /// Build a typed service whose reusable factory initializes asynchronously.
    ///
    /// The factory future runs on this VM's Tokio runtime after the pid, name,
    /// and mailbox bridge exist. It runs fresh for the initial service and each
    /// supervised replacement. A fallible future may return `Result<T, E>` for
    /// any supported `E: Encode`; the exact encoded error becomes
    /// [`SpawnError::InitFailed`]. The selected term-owner composition also
    /// requires `E: Send + 'static`. Initialization waits without a deadline;
    /// use [`Self::typed_async_with_init_timeout`] to set one.
    pub fn typed_async<T, F, Fut, O>(factory: F) -> Self
    where
        T: TypedGenServer,
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = O> + Send + 'static,
        O: IntoServiceInit<T>,
    {
        Self::typed_async_configured(factory, None)
    }

    /// Build a typed service with a finite asynchronous initialization deadline.
    ///
    /// The timeout begins after DREAM reserves the pid, optional name, and
    /// mailbox. Expiry drops the factory future, reaps the provisional process,
    /// and returns [`SpawnError::InitTimeout`].
    pub fn typed_async_with_init_timeout<T, F, Fut, O>(factory: F, timeout: Duration) -> Self
    where
        T: TypedGenServer,
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = O> + Send + 'static,
        O: IntoServiceInit<T>,
    {
        Self::typed_async_configured(factory, Some(timeout))
    }

    fn typed_async_configured<T, F, Fut, O>(factory: F, init_timeout: Option<Duration>) -> Self
    where
        T: TypedGenServer,
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = O> + Send + 'static,
        O: IntoServiceInit<T>,
    {
        let factory = Arc::new(factory);
        let source: ServiceSource = Arc::new(move |runtime, registration, limits| {
            let factory = Arc::clone(&factory);
            let runtime = runtime.clone();
            PlannedChild::build(spawn_opts(limits), move |admission, runtime_receiver| {
                crate::typed_gen_server::seat_typed_gen_server_with_async_init::<T, _, _>(
                    admission,
                    runtime_receiver,
                    registration,
                    &runtime,
                    init_timeout,
                    move || async move {
                        factory()
                            .await
                            .into_service_init()
                            .map_err(hosted_owned_init_reason)
                    },
                )
                .map_err(map_typed_child_boot_error)
            })
        });
        Self::new(source)
    }

    /// Build a hibernating typed service from an infallible or fallible factory.
    pub fn hibernating_typed<T, F, O>(factory: F, hibernate_after: HibernateAfter) -> Self
    where
        T: TypedHibernate,
        F: Fn() -> O + Send + Sync + 'static,
        O: IntoServiceInit<T>,
    {
        let factory = Arc::new(factory);
        let source: ServiceSource = Arc::new(move |runtime, registration, limits| {
            let factory = Arc::clone(&factory);
            let runtime = runtime.clone();
            PlannedChild::build(spawn_opts(limits), move |admission, runtime_receiver| {
                crate::typed_gen_server::seat_hibernating_typed_gen_server_with_init::<T, _>(
                    admission,
                    runtime_receiver,
                    registration,
                    &runtime,
                    hibernate_after,
                    move || {
                        factory()
                            .into_service_init()
                            .map_err(hosted_owned_init_reason)
                    },
                )
                .map_err(map_typed_child_boot_error)
            })
        });
        Self::new(source)
    }

    /// Build a hibernating typed service with asynchronous initialization.
    ///
    /// Initialization waits without a deadline; use
    /// [`Self::hibernating_typed_async_with_init_timeout`] to set one.
    pub fn hibernating_typed_async<T, F, Fut, O>(
        factory: F,
        hibernate_after: HibernateAfter,
    ) -> Self
    where
        T: TypedHibernate,
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = O> + Send + 'static,
        O: IntoServiceInit<T>,
    {
        Self::hibernating_typed_async_configured(factory, hibernate_after, None)
    }

    /// Build a hibernating typed service with a finite async init deadline.
    ///
    /// Pid and mailbox reservation, expiry, and provisional-process cleanup
    /// match [`Self::typed_async_with_init_timeout`]. The hibernation policy
    /// begins only after initialization is ready.
    pub fn hibernating_typed_async_with_init_timeout<T, F, Fut, O>(
        factory: F,
        hibernate_after: HibernateAfter,
        timeout: Duration,
    ) -> Self
    where
        T: TypedHibernate,
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = O> + Send + 'static,
        O: IntoServiceInit<T>,
    {
        Self::hibernating_typed_async_configured(factory, hibernate_after, Some(timeout))
    }

    fn hibernating_typed_async_configured<T, F, Fut, O>(
        factory: F,
        hibernate_after: HibernateAfter,
        init_timeout: Option<Duration>,
    ) -> Self
    where
        T: TypedHibernate,
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = O> + Send + 'static,
        O: IntoServiceInit<T>,
    {
        let factory = Arc::new(factory);
        let source: ServiceSource = Arc::new(move |runtime, registration, limits| {
            let factory = Arc::clone(&factory);
            let runtime = runtime.clone();
            PlannedChild::build(spawn_opts(limits), move |admission, runtime_receiver| {
                crate::typed_gen_server::seat_hibernating_typed_gen_server_with_async_init::<
                    T,
                    _,
                    _,
                >(
                    admission,
                    runtime_receiver,
                    registration,
                    &runtime,
                    hibernate_after,
                    init_timeout,
                    move || async move {
                        factory()
                            .await
                            .into_service_init()
                            .map_err(hosted_owned_init_reason)
                    },
                )
                .map_err(map_typed_child_boot_error)
            })
        });
        Self::new(source)
    }

    /// Build a raw ETF-level gen server from its initialization arguments.
    pub fn gen_server<G>(init_args: EtfTerm) -> Self
    where
        G: GenServer,
    {
        let source: ServiceSource = Arc::new(move |runtime, registration, limits| {
            let init_args = init_args.clone();
            let runtime = runtime.clone();
            PlannedChild::build(spawn_opts(limits), move |admission, runtime_receiver| {
                crate::gen_server_host::seat_raw_gen_server::<G>(
                    admission,
                    runtime_receiver,
                    registration,
                    init_args,
                    &runtime,
                )
                .map_err(map_raw_child_boot_error)
            })
        });
        Self::new(source)
    }

    /// Build a hibernating raw ETF-level gen server.
    pub fn hibernating_gen_server<G>(init_args: EtfTerm, hibernate_after: HibernateAfter) -> Self
    where
        G: Hibernate,
    {
        let source: ServiceSource = Arc::new(move |runtime, registration, limits| {
            let init_args = init_args.clone();
            let runtime = runtime.clone();
            PlannedChild::build(spawn_opts(limits), move |admission, runtime_receiver| {
                crate::gen_server_host::seat_raw_hibernating_gen_server::<G>(
                    admission,
                    runtime_receiver,
                    registration,
                    init_args,
                    &runtime,
                    hibernate_after,
                )
                .map_err(map_raw_child_boot_error)
            })
        });
        Self::new(source)
    }

    /// Register each service instance under `name`.
    pub fn registered(mut self, name: Atom) -> Self {
        self.registration = Some(name);
        self
    }

    /// Apply process-local pending-message and pending-signal limits.
    pub fn pending_work_limits(mut self, limits: PendingWorkLimits) -> Self {
        self.pending_work_limits = limits;
        self
    }

    fn new(source: ServiceSource) -> Self {
        Self {
            registration: None,
            pending_work_limits: PendingWorkLimits::new(),
            source,
        }
    }

    pub(crate) fn start(&self, runtime: &Handle) -> PlannedChild {
        (self.source)(runtime, self.registration.clone(), self.pending_work_limits)
    }
}

fn spawn_opts(pending_work_limits: PendingWorkLimits) -> SpawnOpts {
    SpawnOpts {
        pending_work_limits,
        ..SpawnOpts::default()
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn hosted_owned_init_reason(reason: OwnedTerm) -> dreamvm_term::OffHeapTerm {
    reason.into_off_heap()
}

#[cfg(feature = "term-heap-kernel-migration")]
fn hosted_owned_init_reason(
    reason: SelectedNativeExitSource,
) -> crate::gen_server_host::SelectedHostedInitReason {
    crate::gen_server_host::SelectedHostedInitReason::Native(reason)
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn map_typed_child_boot_error(
    error: crate::gen_server_host::ChildGenServerBootError<dreamvm_term::OffHeapTerm>,
) -> ChildSpawnError {
    match error {
        crate::gen_server_host::ChildGenServerBootError::Init(reason) => {
            Box::new(SpawnError::InitFailed {
                reason: OwnedTerm::from_off_heap(reason),
            })
        }
        crate::gen_server_host::ChildGenServerBootError::Admission(source) => source,
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn map_typed_child_boot_error(
    error: crate::gen_server_host::ChildGenServerBootError<dreamvm_nif::OwnedTerm>,
) -> ChildSpawnError {
    match error {
        crate::gen_server_host::ChildGenServerBootError::Init(reason) => {
            Box::new(SpawnError::InitFailed { reason })
        }
        crate::gen_server_host::ChildGenServerBootError::Admission(source) => source,
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn map_raw_child_boot_error(
    error: crate::gen_server_host::ChildGenServerBootError<EtfTerm>,
) -> ChildSpawnError {
    match error {
        crate::gen_server_host::ChildGenServerBootError::Init(reason) => {
            Box::new(erly_genserver_core::GenServerError::<
                dreamvm_node_substrate::SubstrateError,
            >::InitFailed { reason })
        }
        crate::gen_server_host::ChildGenServerBootError::Admission(source) => source,
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn map_raw_child_boot_error(
    error: crate::gen_server_host::ChildGenServerBootError<dreamvm_nif::OwnedTerm>,
) -> ChildSpawnError {
    match error {
        crate::gen_server_host::ChildGenServerBootError::Init(reason) => {
            Box::new(SpawnError::InitFailed { reason })
        }
        crate::gen_server_host::ChildGenServerBootError::Admission(source) => source,
    }
}
