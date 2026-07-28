//! One-shot starts for already-constructed typed Rust services.

use dreamvm_process::PendingWorkLimits;
use dreamvm_sched::{ChildSpawnError, Scheduler};
use dreamvm_term::Pid;
use erly_symbols::Atom;
use tokio::runtime::Handle;

use crate::service_spec::map_typed_boot_error;
use crate::{HibernateAfter, TypedGenServer, TypedHibernate};

type OneShotSource = Box<
    dyn FnOnce(
            &mut Scheduler,
            &Handle,
            Option<Atom>,
            PendingWorkLimits,
        ) -> Result<Pid, ChildSpawnError>
        + Send,
>;

/// A move-only start description for one already-constructed typed service.
///
/// Use this when service construction has already happened or the value is not
/// cloneable. Registration and pending-work policy travel with the value, but
/// the description can be started only once and cannot be placed under a
/// supervisor. Use [`ServiceSpec`](crate::ServiceSpec) when DREAM must construct
/// fresh state for restarts.
#[must_use = "a service start description does nothing until it is spawned"]
pub struct ServiceStart {
    registration: Option<Atom>,
    pending_work_limits: PendingWorkLimits,
    source: OneShotSource,
}

impl ServiceStart {
    /// Describe one already-constructed typed service.
    pub fn typed<T>(service: T) -> Self
    where
        T: TypedGenServer,
    {
        let source: OneShotSource = Box::new(move |sched, runtime, registration, limits| {
            crate::typed_gen_server::spawn_typed_gen_server_with_init::<T, _>(
                sched,
                registration,
                runtime,
                limits,
                || Ok(service),
            )
            .map_err(map_typed_boot_error)
        });
        Self::new(source)
    }

    /// Describe one already-constructed typed service that can hibernate.
    pub fn hibernating_typed<T>(service: T, hibernate_after: HibernateAfter) -> Self
    where
        T: TypedHibernate,
    {
        let source: OneShotSource = Box::new(move |sched, runtime, registration, limits| {
            crate::typed_gen_server::spawn_hibernating_typed_gen_server_with_init::<T, _>(
                sched,
                registration,
                runtime,
                hibernate_after,
                limits,
                || Ok(service),
            )
            .map_err(map_typed_boot_error)
        });
        Self::new(source)
    }

    /// Register the service under `name` when it starts.
    pub fn registered(mut self, name: Atom) -> Self {
        self.registration = Some(name);
        self
    }

    /// Apply process-local pending-message and pending-signal limits.
    pub fn pending_work_limits(mut self, limits: PendingWorkLimits) -> Self {
        self.pending_work_limits = limits;
        self
    }

    fn new(source: OneShotSource) -> Self {
        Self {
            registration: None,
            pending_work_limits: PendingWorkLimits::new(),
            source,
        }
    }

    pub(crate) fn start(
        self,
        sched: &mut Scheduler,
        runtime: &Handle,
    ) -> Result<Pid, ChildSpawnError> {
        if let Some(name) = self.registration.as_ref()
            && let Some(error) = crate::node::registered_name_collision(sched, name)
        {
            return Err(Box::new(error));
        }
        (self.source)(sched, runtime, self.registration, self.pending_work_limits)
    }
}
