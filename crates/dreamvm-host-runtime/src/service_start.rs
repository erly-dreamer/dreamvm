//! One-shot starts for already-constructed typed Rust services.

use dreamvm_process::{PendingWorkLimits, SpawnOpts};
use dreamvm_sched::{ChildAdmission, ChildSeat, ChildSpawnError, ResidentRuntimeReceiver};
use erly_symbols::Atom;
use tokio::runtime::Handle;

use crate::{HibernateAfter, TypedGenServer, TypedHibernate};

type OneShotSource = Box<
    dyn FnOnce(
            &mut ChildAdmission<'_>,
            ResidentRuntimeReceiver,
            &Handle,
            Option<Atom>,
        )
            -> Result<(ChildSeat, crate::gen_supervisor_host::StartedChild), ChildSpawnError>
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
        let source: OneShotSource = Box::new(move |admission, receiver, runtime, registration| {
            crate::typed_gen_server::seat_typed_gen_server_with_init::<T, _>(
                admission,
                receiver,
                registration,
                runtime,
                || Ok(service),
            )
            .map_err(crate::service_spec::map_typed_child_boot_error)
        });
        Self::new(source)
    }

    /// Describe one already-constructed typed service that can hibernate.
    pub fn hibernating_typed<T>(service: T, hibernate_after: HibernateAfter) -> Self
    where
        T: TypedHibernate,
    {
        let source: OneShotSource = Box::new(move |admission, receiver, runtime, registration| {
            crate::typed_gen_server::seat_hibernating_typed_gen_server_with_init::<T, _>(
                admission,
                receiver,
                registration,
                runtime,
                hibernate_after,
                || Ok(service),
            )
            .map_err(crate::service_spec::map_typed_child_boot_error)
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

    pub(crate) fn start(self, runtime: &Handle) -> crate::gen_supervisor_host::PlannedChild {
        let opts = SpawnOpts {
            pending_work_limits: self.pending_work_limits,
            ..SpawnOpts::default()
        };
        let registration = self.registration;
        let runtime = runtime.clone();
        let source = self.source;
        crate::gen_supervisor_host::PlannedChild::build(opts, move |admission, receiver| {
            source(admission, receiver, &runtime, registration)
        })
    }
}
