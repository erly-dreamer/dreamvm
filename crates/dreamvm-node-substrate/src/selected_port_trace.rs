//! Original encoded trace frame transferred to the tracer's canonical Port home.
use dreamvm_process::inbox::ResidentTracePortParts;
use dreamvm_term::{Port, VmIdentityDomain};

/// One original frame and its deferred identity saves. Enqueue is not delivery.
#[doc(hidden)]
pub struct SelectedPortTraceFrame {
    pub port: Port,
    pub domain: VmIdentityDomain,
    pub payload: Option<Vec<u8>>,
    pub encoded: [Option<dreamvm_etf::SelectedOwnedEtfTerm>; 2],
    pub parts: Option<ResidentTracePortParts>,
    /// Original source waits for actual driver disposition, never queue admission.
    pub completion: Option<std::sync::mpsc::Sender<bool>>,
}

impl std::fmt::Debug for SelectedPortTraceFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SelectedPortTraceFrame")
            .field("port", &self.port)
            .field("payload_len", &self.payload.as_ref().map(Vec::len))
            .finish_non_exhaustive()
    }
}

impl SelectedPortTraceFrame {
    /// Independently retire every source after the Port table loan ends.
    /// Deferred same-VM saves publish only after the actual driver queue commit.
    ///
    /// # Errors
    /// Returns the first original publication or source retirement incident.
    pub fn retire(mut self, delivered: bool) -> std::thread::Result<()> {
        let result = self.retire_sources(delivered);
        if let Some(completion) = self.completion.take() {
            let _ = completion.send(delivered);
        }
        result
    }

    fn retire_sources(&mut self, delivered: bool) -> std::thread::Result<()> {
        let mut first = None;
        fn keep(
            result: std::thread::Result<()>,
            first: &mut Option<Box<dyn core::any::Any + Send>>,
        ) {
            if let Err(incident) = result {
                if first.is_none() {
                    *first = Some(incident);
                } else {
                    if let Err(secondary) =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
                    {
                        std::mem::forget(secondary);
                    }
                }
            }
        }
        for encoded in &mut self.encoded {
            if let Some(encoded) = encoded.take() {
                let (source, chunks, saves) = encoded.into_parts();
                for save in saves {
                    keep(
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            if delivered {
                                if save.publish().is_err() {
                                    return Err(Box::new(
                                        "selected Port trace MagicRef save rejected",
                                    )
                                        as Box<dyn core::any::Any + Send>);
                                }
                            } else {
                                drop(save);
                            }
                            Ok(())
                        }))
                        .unwrap_or_else(Err),
                        &mut first,
                    );
                }
                keep(
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(source))),
                    &mut first,
                );
                keep(
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(chunks))),
                    &mut first,
                );
            }
        }
        keep(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self.parts.take()))),
            &mut first,
        );
        keep(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self.payload.take()))),
            &mut first,
        );
        first.map_or(Ok(()), Err)
    }
}

impl Drop for SelectedPortTraceFrame {
    fn drop(&mut self) {
        let result = self.retire_sources(false);
        if let Some(completion) = self.completion.take() {
            let _ = completion.send(false);
        }
        if let Err(incident) = result {
            if std::thread::panicking() {
                if let Err(secondary) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
                {
                    std::mem::forget(secondary);
                }
            } else {
                std::panic::resume_unwind(incident);
            }
        }
    }
}
