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

struct CompiledFactories {
    runtime: Handle,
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
        let Some(factory) = inventory::iter::<CompiledNativeChildRegistration>
            .into_iter()
            .find(|factory| factory.name == type_name.as_str())
        else {
            let mut known = Vec::new();
            let count = inventory::iter::<CompiledNativeChildRegistration>
                .into_iter()
                .count();
            if known.try_reserve_exact(count).is_err() {
                return Err(SelectedNativeChildFactoryRefusal {
                    arguments,
                    kind: SelectedNativeChildFactoryRefusalKind::Storage,
                });
            }
            for factory in inventory::iter::<CompiledNativeChildRegistration> {
                known.push(Atom::known(factory.name));
            }
            return Err(SelectedNativeChildFactoryRefusal {
                arguments,
                kind: SelectedNativeChildFactoryRefusalKind::UnknownType { known },
            });
        };
        (factory.prepare)(arguments, name, &self.runtime).map(selected_native_child_plan)
    }
}

/// Install the original runtime handle and immutable compiled factory inventory.
#[doc(hidden)]
pub fn install_compiled_native_child_factories(
    scheduler: &dreamvm_sched::Scheduler,
    runtime: &Handle,
) {
    let factories: Arc<dyn SelectedNativeChildFactories> = Arc::new(CompiledFactories {
        runtime: runtime.clone(),
    });
    assert!(
        scheduler
            .install_compiled_native_child_factories(factories)
            .is_ok(),
        "compiled native child factories are installed once per VM"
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
