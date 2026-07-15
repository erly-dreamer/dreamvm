//! Reusable specifications for Rust services hosted by one DREAM VM.

use std::sync::Arc;

use dreamvm_nif::{Encode, OwnedTerm};
use dreamvm_process::PendingWorkLimits;
use dreamvm_sched::{ChildSpawnError, Scheduler};
use erly_etf::Term as EtfTerm;
use erly_symbols::{Atom, Pid};
use tokio::runtime::Handle;

use crate::gen_server_host::GenServerBootError;
use crate::raw_gen_server::{GenServer, Hibernate};
use crate::{HibernateAfter, SpawnError, TypedGenServer, TypedHibernate};

type ServiceSource = Arc<
    dyn Fn(&mut Scheduler, &Handle, Option<Atom>, PendingWorkLimits) -> Result<Pid, ChildSpawnError>
        + Send
        + Sync,
>;

mod sealed {
    pub trait Sealed<T> {}

    impl<T> Sealed<T> for T where T: crate::TypedGenServer {}
    impl<T, E> Sealed<T> for Result<T, E>
    where
        T: crate::TypedGenServer,
        E: dreamvm_nif::Encode,
    {
    }
}

/// Convert a typed-service factory result into initialized service state.
///
/// This trait is implemented for `T` and `Result<T, E>` where `E: Encode`.
/// It is sealed; it appears publicly only so [`ServiceSpec::typed`] can accept
/// infallible and fallible factories without separate constructors.
#[doc(hidden)]
pub trait IntoServiceInit<T>: sealed::Sealed<T> {
    /// Produce the service or its exact encoded initialization reason.
    #[doc(hidden)]
    fn into_service_init(self) -> Result<T, OwnedTerm>;
}

impl<T> IntoServiceInit<T> for T
where
    T: TypedGenServer,
{
    fn into_service_init(self) -> Result<T, OwnedTerm> {
        Ok(self)
    }
}

impl<T, E> IntoServiceInit<T> for Result<T, E>
where
    T: TypedGenServer,
    E: Encode,
{
    fn into_service_init(self) -> Result<T, OwnedTerm> {
        self.map_err(OwnedTerm::encode_owned)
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
/// Factories and raw `GenServer::init` callbacks execute on a scheduler thread.
/// Keep them short and nonblocking. Construct expensive or blocking state
/// beforehand and start it with [`ServiceStart`](crate::ServiceStart), or use a
/// process home suited to that work.
#[derive(Clone)]
pub struct ServiceSpec {
    registration: Option<Atom>,
    pending_work_limits: PendingWorkLimits,
    source: ServiceSource,
}

impl ServiceSpec {
    /// Build a typed service from an infallible or fallible factory.
    ///
    /// A fallible factory may return `Result<T, E>` for any `E: Encode`. Its
    /// encoded error is returned as [`SpawnError::InitFailed`] without a wrapper.
    pub fn typed<T, F, O>(factory: F) -> Self
    where
        T: TypedGenServer,
        F: Fn() -> O + Send + Sync + 'static,
        O: IntoServiceInit<T>,
    {
        let source: ServiceSource = Arc::new(move |sched, runtime, registration, limits| {
            crate::typed_gen_server::spawn_typed_gen_server_with_init::<T, _>(
                sched,
                registration,
                runtime,
                limits,
                || {
                    factory()
                        .into_service_init()
                        .map_err(OwnedTerm::into_off_heap)
                },
            )
            .map_err(map_typed_boot_error)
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
        let source: ServiceSource = Arc::new(move |sched, runtime, registration, limits| {
            crate::typed_gen_server::spawn_hibernating_typed_gen_server_with_init::<T, _>(
                sched,
                registration,
                runtime,
                hibernate_after,
                limits,
                || {
                    factory()
                        .into_service_init()
                        .map_err(OwnedTerm::into_off_heap)
                },
            )
            .map_err(map_typed_boot_error)
        });
        Self::new(source)
    }

    /// Build a raw ETF-level gen server from its initialization arguments.
    pub fn gen_server<G>(init_args: EtfTerm) -> Self
    where
        G: GenServer,
    {
        let source: ServiceSource = Arc::new(move |sched, runtime, registration, limits| {
            crate::gen_server_host::spawn_raw_gen_server_with_limits::<G>(
                sched,
                registration,
                init_args.clone(),
                runtime,
                limits,
            )
            .map_err(|error| -> ChildSpawnError { Box::new(error) })
        });
        Self::new(source)
    }

    /// Build a hibernating raw ETF-level gen server.
    pub fn hibernating_gen_server<G>(init_args: EtfTerm, hibernate_after: HibernateAfter) -> Self
    where
        G: Hibernate,
    {
        let source: ServiceSource = Arc::new(move |sched, runtime, registration, limits| {
            crate::gen_server_host::spawn_raw_hibernating_gen_server_with_limits::<G>(
                sched,
                registration,
                init_args.clone(),
                runtime,
                hibernate_after,
                limits,
            )
            .map_err(|error| -> ChildSpawnError { Box::new(error) })
        });
        Self::new(source)
    }

    /// Register each service instance under `name`.
    #[must_use]
    pub fn registered(mut self, name: Atom) -> Self {
        self.registration = Some(name);
        self
    }

    /// Apply process-local pending-message and pending-signal limits.
    #[must_use]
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

    pub(crate) fn start(
        &self,
        sched: &mut Scheduler,
        runtime: &Handle,
    ) -> Result<Pid, ChildSpawnError> {
        if let Some(name) = self.registration.as_ref()
            && let Some(error) = crate::node::registered_name_collision(sched, name)
        {
            return Err(Box::new(error));
        }
        (self.source)(
            sched,
            runtime,
            self.registration.clone(),
            self.pending_work_limits,
        )
    }
}

pub(crate) fn map_typed_boot_error(
    error: GenServerBootError<dreamvm_term::OffHeapTerm>,
) -> ChildSpawnError {
    let error = match error {
        GenServerBootError::Init(reason) => SpawnError::InitFailed {
            reason: OwnedTerm::from_off_heap(reason),
        },
        GenServerBootError::ProcessLimitReached => SpawnError::ProcessLimitReached,
    };
    Box::new(error)
}
