//! Compiled Rust factories using the existing service and child admission spine.
//!
//! Configured initialization deadlines use the same `SpawnError::InitTimeout`
//! error as ordinary service starts; the BEAM caller receives its display text.

use crate::gen_supervisor_host::PlannedChild;
use crate::process_tier::InitAck;
use dreamvm_sched::{
    ActiveChildReceipt, SelectedNativeChildFactories, SelectedNativeChildFactoryRefusal,
    SelectedNativeChildFactoryRefusalKind, SelectedNativeChildFailure, SelectedNativeChildPlan,
};
use dreamvm_term::OwnedTerm;
use erly_symbols::Atom;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::runtime::Handle;

/// Registration of a compiled Rust service factory.
///
/// The factory receives canonical initialization arguments. It may decode the
/// shape its service accepts; it must return the original graph on refusal.
/// No implicit ETF export narrows the accepted term families.
#[doc(hidden)]
pub struct CompiledNativeChildRegistration {
    /// Type atom used by `dreamvm:spawn_native/2,3`.
    pub name: &'static str,
    /// Prepare one existing service child plan outside all runtime owner loans.
    pub prepare:
        fn(OwnedTerm, Atom, &Handle) -> Result<PlannedChild, SelectedNativeChildFactoryRefusal>,
}
inventory::collect!(CompiledNativeChildRegistration);

/// Decode one compiled service input without changing its canonical source.
///
/// Generated facade registrations use this adapter; runtime plans and the
/// admitting Tokio handle remain implementation details.
#[doc(hidden)]
#[allow(
    clippy::result_large_err,
    reason = "refusal returns the exact original argument graph"
)]
pub fn prepare_registered_service<T: dreamvm_nif::Decode>(
    arguments: OwnedTerm,
    name: Atom,
    runtime: &Handle,
    constructor: impl FnOnce(&T) -> crate::ServiceSpec,
) -> Result<PlannedChild, SelectedNativeChildFactoryRefusal> {
    let (source, value) = decode_registered_arguments::<T>(arguments)?;
    // Borrowed constructor inputs stay outside its unwind frame. Retire each
    // independent owner before propagating the first incident to the existing
    // compiled-child FactoryPanicked settlement.
    let (spec, mut incident) =
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| constructor(&value))) {
            Ok(spec) => (Some(spec), None),
            Err(incident) => (None, Some(incident)),
        };
    retain_registration_retirement(value, &mut incident);
    retain_registration_retirement(source, &mut incident);
    if let Some(incident) = incident {
        crate::process_tier::retire_native_home_value(spec);
        std::panic::resume_unwind(incident);
    }
    Ok(spec
        .expect("a successful constructor retains its specification")
        .registered(name)
        .start(runtime))
}

#[allow(
    clippy::result_large_err,
    reason = "refusal retains the original graph"
)]
pub(crate) fn decode_registered_arguments<T: dreamvm_nif::Decode>(
    arguments: OwnedTerm,
) -> Result<(OwnedTerm, T), SelectedNativeChildFactoryRefusal> {
    use dreamvm_nif::{OwnedDecodeCapacityRequest, OwnedDecodeProgress, OwnedDecodeSession};
    let mut session = OwnedDecodeSession::<T>::new(arguments);
    loop {
        session = match session.resume(128) {
            OwnedDecodeProgress::Ready { source, value, .. } => return Ok((source, value)),
            OwnedDecodeProgress::Pending { session, .. } => session,
            OwnedDecodeProgress::NeedCapacity {
                session,
                request: OwnedDecodeCapacityRequest::CursorWork(required),
                ..
            } => match session.reserve_cursor_capacity(required) {
                Ok(session) => session,
                Err(failure) => {
                    return Err(SelectedNativeChildFactoryRefusal {
                        arguments: failure.session.into_source(),
                        kind: SelectedNativeChildFactoryRefusalKind::Storage,
                    });
                }
            },
            OwnedDecodeProgress::NeedCapacity { session, .. } => {
                return Err(SelectedNativeChildFactoryRefusal {
                    arguments: session.into_source(),
                    kind: SelectedNativeChildFactoryRefusalKind::Storage,
                });
            }
            OwnedDecodeProgress::Failed {
                source, rejection, ..
            } => {
                return Err(SelectedNativeChildFactoryRefusal {
                    arguments: source,
                    kind: if matches!(rejection, dreamvm_nif::OwnedDecodeRejection::Storage) {
                        SelectedNativeChildFactoryRefusalKind::Storage
                    } else {
                        SelectedNativeChildFactoryRefusalKind::Badarg
                    },
                });
            }
        };
    }
}

fn retain_registration_retirement<T>(value: T, first: &mut Option<Box<dyn std::any::Any + Send>>) {
    if let Err(incident) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(value))) {
        if first.is_none() {
            *first = Some(incident);
        } else {
            crate::process_tier::retire_native_home_value(incident);
        }
    }
}

/// Registered by the runtime itself rather than through the inventory.
const NET_KERNEL_TYPE: &str = "dreamvm_net_kernel";

struct CompiledFactories {
    runtime: Handle,
    net_kernel: crate::net_kernel_host::NetKernelChildFactory,
    registrations: HashMap<&'static str, &'static CompiledNativeChildRegistration>,
}

/// Two linked registrations, or a registration and the runtime, claim one type.
#[derive(Debug, PartialEq, Eq)]
struct RegistrationConflict(&'static str);

impl std::fmt::Display for RegistrationConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "native service type `{}` is registered more than once in this executable",
            self.0
        )
    }
}

/// Index registrations by type name so link order can never pick between them.
fn index_registrations(
    registrations: impl IntoIterator<Item = &'static CompiledNativeChildRegistration>,
) -> Result<HashMap<&'static str, &'static CompiledNativeChildRegistration>, RegistrationConflict> {
    let mut index = HashMap::new();
    for registration in registrations {
        let reserved = registration.name == NET_KERNEL_TYPE;
        if reserved || index.insert(registration.name, registration).is_some() {
            return Err(RegistrationConflict(registration.name));
        }
    }
    Ok(index)
}

impl SelectedNativeChildFactories for CompiledFactories {
    fn runtime(&self) -> Handle {
        self.runtime.clone()
    }
    fn classify_admission(
        &self,
        error: dreamvm_sched::ChildSpawnError,
    ) -> SelectedNativeChildFailure {
        match error.downcast::<crate::SpawnError>() {
            Ok(error) => match *error {
                crate::SpawnError::InitFailed { reason } => {
                    SelectedNativeChildFailure::Reason(reason)
                }
                error => SelectedNativeChildFailure::Admission(Box::new(error)),
            },
            Err(error) => SelectedNativeChildFailure::Admission(error),
        }
    }
    fn prepare(
        &self,
        type_name: &Atom,
        name: Atom,
        arguments: OwnedTerm,
    ) -> Result<SelectedNativeChildPlan, SelectedNativeChildFactoryRefusal> {
        if type_name.as_str() == NET_KERNEL_TYPE {
            return self
                .net_kernel
                .prepare(arguments, name, &self.runtime)
                .map(selected_native_child_plan);
        }
        let Some(factory) = self.registrations.get(type_name.as_str()) else {
            let mut known = Vec::new();
            if known.try_reserve_exact(self.registrations.len()).is_err() {
                return Err(SelectedNativeChildFactoryRefusal {
                    arguments,
                    kind: SelectedNativeChildFactoryRefusalKind::Storage,
                });
            }
            let mut names: Vec<&str> = self.registrations.keys().copied().collect();
            names.sort_unstable();
            known.extend(names.into_iter().map(Atom::known));
            return Err(SelectedNativeChildFactoryRefusal {
                arguments,
                kind: SelectedNativeChildFactoryRefusalKind::UnknownType { known },
            });
        };
        (factory.prepare)(arguments, name, &self.runtime).map(selected_native_child_plan)
    }
}

/// Install the original runtime handle and immutable compiled factory inventory.
///
/// # Panics
///
/// Panics when two linked registrations, or a registration and the runtime's
/// own `dreamvm_net_kernel`, claim one type name: which service BEAM code
/// would start under that atom would otherwise depend on link order.
#[doc(hidden)]
pub fn install_compiled_native_child_factories(
    scheduler: &dreamvm_sched::Scheduler,
    runtime: &Handle,
) {
    capture_auth_launch_initialization(scheduler);
    let registrations = index_registrations(inventory::iter::<CompiledNativeChildRegistration>)
        .unwrap_or_else(|conflict| panic!("{conflict}"));
    let factories: Arc<dyn SelectedNativeChildFactories> = Arc::new(CompiledFactories {
        runtime: runtime.clone(),
        net_kernel: crate::net_kernel_host::NetKernelChildFactory::new(scheduler),
        registrations,
    });
    assert!(
        scheduler
            .install_compiled_native_child_factories(factories)
            .is_ok(),
        "compiled native child factories are installed once per VM"
    );
}

// Immutable launch input, independent of the managed auth generation. The
// loaded owner creates and owns its actual cookie state and ETS table.
fn capture_auth_launch_initialization(scheduler: &dreamvm_sched::Scheduler) {
    use dreamvm_bif_erlang::vm_registries::{AuthLaunchInitialization, CookieProjectionError};
    let registries = scheduler.vm_registries();
    let (cookie, peers) = {
        let store = registries.cookies.read().expect("cookie store poisoned");
        (store.default_cookie.clone(), store.per_node.clone())
    };
    let launch = (|| {
        let Some(cookie) = cookie else {
            return Ok(AuthLaunchInitialization::Otp);
        };
        let source = peers
            .snapshot()
            .map_err(|_| CookieProjectionError::Unavailable)?;
        let mut rows = Vec::new();
        rows.try_reserve_exact(source.len())
            .map_err(|_| CookieProjectionError::Unavailable)?;
        for (node, cookie) in source {
            rows.push((
                node.as_portable_atom()
                    .ok_or(CookieProjectionError::InvalidCookie)?
                    .clone(),
                cookie
                    .as_portable_atom()
                    .ok_or(CookieProjectionError::InvalidCookie)?
                    .clone(),
            ));
        }
        Ok(AuthLaunchInitialization::Configured {
            cookie: cookie
                .as_portable_atom()
                .ok_or(CookieProjectionError::InvalidCookie)?
                .clone(),
            peers: rows.into(),
        })
    })();
    assert!(
        registries
            .cookies
            .write()
            .expect("cookie store poisoned")
            .auth_launch
            .set(launch)
            .is_ok(),
        "auth launch input is captured once"
    );
}

/// Adapt a service plan without replacing its admission or initialization channel.
#[doc(hidden)]
pub fn selected_native_child_plan(planned: PlannedChild) -> SelectedNativeChildPlan {
    let (plan, started) = planned.into_parts();
    SelectedNativeChildPlan {
        plan,
        initialize: Box::new(move |receipt| {
            Box::pin(async move {
                let started = started.await.map_err(|_| {
                    SelectedNativeChildFailure::InitializationInterrupted(
                        "scheduler shut down before publishing child init state",
                    )
                })?;
                assert_eq!(
                    receipt.pid(),
                    started.pid(),
                    "initialization belongs to its original child receipt"
                );
                let Some((ack, timeout)) = started.into_process_initialization() else {
                    return Ok(receipt);
                };
                await_initialization(receipt, ack, timeout).await
            })
        }),
    }
}

async fn await_initialization(
    receipt: ActiveChildReceipt,
    ack: tokio::sync::oneshot::Receiver<InitAck>,
    timeout: Option<std::time::Duration>,
) -> Result<ActiveChildReceipt, SelectedNativeChildFailure> {
    let ack = match timeout {
        None => ack.await.map_err(|_| {
            SelectedNativeChildFailure::InitializationInterrupted(
                "native child ended before acknowledging init",
            )
        })?,
        Some(duration) => match tokio::time::timeout(duration, ack).await {
            Ok(Ok(ack)) => ack,
            Ok(Err(_)) => {
                return Err(SelectedNativeChildFailure::InitializationInterrupted(
                    "native child ended before acknowledging init",
                ));
            }
            Err(_) => {
                return Err(SelectedNativeChildFailure::Admission(Box::new(
                    crate::SpawnError::InitTimeout { timeout: duration },
                )));
            }
        },
    };
    match ack {
        InitAck::Ready => Ok(receipt),
        InitAck::Failed { cleanup } => {
            drop(receipt);
            let cleanup = cleanup.ok_or(SelectedNativeChildFailure::InitializationInterrupted(
                "scheduler stopped before publishing the child init failure",
            ))?;
            let reason = cleanup.wait_reason().await.map_err(|_| {
                SelectedNativeChildFailure::InitializationInterrupted(
                    "scheduler stopped before publishing the child init failure",
                )
            })?;
            Err(SelectedNativeChildFailure::Reason(reason))
        }
        InitAck::FactoryPanicked { message, cleanup } => {
            drop(receipt);
            if let Some(cleanup) = cleanup {
                cleanup.wait().await;
            }
            Err(SelectedNativeChildFailure::FactoryPanicked(message))
        }
    }
}

#[cfg(test)]
mod tests;
