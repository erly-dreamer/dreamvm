//! The original selected native spawn call owns its async completion receiver.

use crate::{
    ChildReadyClaim, ResidentChildSpawner, SelectedNativeChildFactories,
    SelectedNativeChildFactoryRefusal, SelectedNativeChildFailure, SpawnChildRequest,
};
use dreamvm_process::DirectoryGeneration;
use dreamvm_term::OwnedTerm;
use futures_util::FutureExt;
use std::sync::Arc;

pub(crate) enum NativeSpawnFailure {
    Factory(SelectedNativeChildFactoryRefusal),
    Child(SelectedNativeChildFailure),
    Unavailable,
}

/// Exact async child source, separate from the original thread-bound BIF call.
pub(crate) struct NativeSpawnPreparation {
    pub(crate) arguments: OwnedTerm,
    pub(crate) factories: Arc<dyn SelectedNativeChildFactories>,
    pub(crate) spawner: ResidentChildSpawner,
    pub(crate) completion: dreamvm_node_substrate::ResidentHostEffects,
}

pub(crate) enum NativeSpawnPhase {
    /// The original graph stays in the admitted task until postlease start.
    Preparation(OwnedTerm),
    /// One worker owns factory/init work; this receiver is its sole result seat.
    Running {
        worker: tokio::task::JoinHandle<()>,
        result: tokio::sync::oneshot::Receiver<Result<ChildReadyClaim, NativeSpawnFailure>>,
    },
    /// Retain the existing ready claim across destination-capacity retries.
    Complete(Result<ChildReadyClaim, NativeSpawnFailure>),
    /// Destination accepted; original claim/source retires after all loans end.
    Published(Option<ChildReadyClaim>),
    /// Source-free placeholder while the original phase is withdrawn.
    Ready,
}

pub(crate) struct PendingResidentNativeSpawn {
    pub(crate) call: Option<dreamvm_interp::ResidentProcessBifCall>,
    pub(crate) request: dreamvm_process::SelectedNativeSpawnRequest,
    pub(crate) generation: DirectoryGeneration,
    pub(crate) resume_ip: usize,
    pub(crate) phase: NativeSpawnPhase,
}

impl PendingResidentNativeSpawn {
    /// Start exactly once after the original caller/argument source is admitted.
    pub(crate) fn start(&mut self, source: NativeSpawnPreparation) {
        assert!(
            matches!(self.phase, NativeSpawnPhase::Ready),
            "start consumes the withdrawn preparation phase"
        );
        let type_name = self.request.type_name.clone();
        let name = self.request.name.clone();
        let resume_ip = self.resume_ip;
        let runtime = source.factories.runtime();
        let (sender, result) = tokio::sync::oneshot::channel();
        let worker = runtime.spawn(async move {
            let prepared = {
                let _caught = dreamvm_resources::CaughtDispatch::new();
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    source.factories.prepare(&type_name, name, source.arguments)
                }))
            };
            let outcome = std::panic::AssertUnwindSafe(async {
                match prepared {
                    Ok(Ok(prepared)) => {
                        let (request, reply) = SpawnChildRequest::new_async(prepared.plan);
                        if source.spawner.send_linked(request).is_err() {
                            Err(NativeSpawnFailure::Child(
                                SelectedNativeChildFailure::Interrupted,
                            ))
                        } else {
                            match reply.await {
                                Ok(Ok(receipt)) => match receipt.activate().await {
                                    Ok(receipt) => match (prepared.initialize)(receipt).await {
                                        Ok(receipt) => {
                                            receipt.finish_ready_claim().await.map_err(|error| {
                                                NativeSpawnFailure::Child(
                                                    SelectedNativeChildFailure::Ready(error),
                                                )
                                            })
                                        }
                                        Err(error) => Err(NativeSpawnFailure::Child(error)),
                                    },
                                    Err(error) => Err(NativeSpawnFailure::Child(
                                        SelectedNativeChildFailure::Ready(error),
                                    )),
                                },
                                Ok(Err(error)) => Err(NativeSpawnFailure::Child(
                                    SelectedNativeChildFailure::Admission(error),
                                )),
                                Err(_) => Err(NativeSpawnFailure::Child(
                                    SelectedNativeChildFailure::Interrupted,
                                )),
                            }
                        }
                    }
                    Ok(Err(error)) => Err(NativeSpawnFailure::Factory(error)),
                    Err(incident) => {
                        crate::host_attachment::retire_panic_contained(incident);
                        Err(NativeSpawnFailure::Child(
                            SelectedNativeChildFailure::FactoryPanicked(
                                "compiled factory panicked".into(),
                            ),
                        ))
                    }
                }
            })
            .catch_unwind()
            .await
            .unwrap_or_else(|incident| {
                crate::host_attachment::retire_panic_contained(incident);
                Err(NativeSpawnFailure::Child(
                    SelectedNativeChildFailure::FactoryPanicked(
                        "compiled initialization panicked".into(),
                    ),
                ))
            });
            // Result custody moves first. A lost receiver retires the exact
            // claim here, outside all runtime owner loans, and needs no wake.
            if let Err(outcome) = sender.send(outcome) {
                if let Err(incident) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(outcome)))
                {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                return;
            }
            if let Err(rejected) = source.completion.send_recovering(
                dreamvm_node_substrate::ResidentHostOp::NativeChildReady { resume_ip },
            ) {
                rejected.into_op().reject_process_gone();
            }
        });
        self.phase = NativeSpawnPhase::Running { worker, result };
    }

    /// Withdraw only after all interpreter and process owner loans end.
    pub(crate) fn retire(mut self) -> std::thread::Result<()> {
        let phase = std::mem::replace(&mut self.phase, NativeSpawnPhase::Ready);
        if let NativeSpawnPhase::Running { worker, result } = phase {
            worker.abort();
            // Abort before releasing its sole result receiver. Dropping a
            // buffered claim closes the exact startup generation.
            let retired =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop((result, worker))));
            let call = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self)));
            return match (retired, call) {
                (Err(first), Err(other)) => {
                    crate::host_attachment::retire_panic_contained(other);
                    Err(first)
                }
                (Err(first), _) | (_, Err(first)) => Err(first),
                _ => Ok(()),
            };
        }
        let retired = match phase {
            NativeSpawnPhase::Published(Some(claim)) => claim.retire_selected_publication(),
            phase => std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(phase))),
        };
        let call = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self)));
        match (retired, call) {
            (Err(first), Err(other)) => {
                crate::host_attachment::retire_panic_contained(other);
                Err(first)
            }
            (Err(first), _) | (_, Err(first)) => Err(first),
            _ => Ok(()),
        }
    }
}
