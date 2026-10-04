//! Inactive, code-owned permission for out-of-lock tracer admission.
//!
//! Canonical mutators and the complete tracer consumer must both join this
//! gate before it becomes execution authority.

use std::sync::{Arc, Mutex};

#[derive(Default)]
pub(crate) struct CodePermissionGate {
    active: Mutex<Option<Arc<CodePermissionControl>>>,
}

struct CodePermissionControl {
    released: tokio::sync::watch::Sender<bool>,
}

/// Purpose of one exclusive code permission.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CodePermissionPurpose {
    /// Qualify and invoke a tracer before its target transaction commits.
    TracerAdmission,
    /// Replace, delete, purge, or change a loaded NIF binding.
    Mutation,
}

/// A retained permission cannot authorize this code mutation.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum CodePermissionRejection {
    /// The code server has closed.
    #[error("code server is closed")]
    Closed,
    /// The permission belongs to another code server or has been released.
    #[error("code permission belongs to another authority")]
    ForeignPermission,
    /// The permission admits callback observation rather than code mutation.
    #[error("code permission does not admit mutation")]
    WrongPurpose,
}

/// Move-only exclusion token owned outside the code-server registry lock.
///
/// The token alone does not qualify a module or admit a callback. Drop releases
/// exclusion. Explicit release returns wake cleanup incidents to the caller.
#[doc(hidden)]
#[must_use = "code permission must remain owned through its complete transaction"]
pub struct CodePermission {
    gate: Arc<CodePermissionGate>,
    control: Option<Arc<CodePermissionControl>>,
    purpose: CodePermissionPurpose,
}

/// Wakeable observation of an exact busy code permission.
///
/// Waiting grants no permission. The original source remains with its caller,
/// which retries admission after release and may encounter another holder.
#[doc(hidden)]
#[derive(Clone)]
pub struct CodePermissionRetry {
    released: tokio::sync::watch::Receiver<bool>,
}

/// Nonblocking code permission admission with no source-token transfer.
#[doc(hidden)]
pub enum CodePermissionAdmission {
    /// This code server has closed; no transaction or source transfer is admitted.
    Closed,
    /// The caller owns the exclusive permission.
    Acquired(CodePermission),
    /// Another transaction owns it; retain the exact source and await release.
    Busy(CodePermissionRetry),
}

impl CodePermissionGate {
    pub(crate) fn try_acquire(
        self: &Arc<Self>,
        purpose: CodePermissionPurpose,
    ) -> CodePermissionAdmission {
        let mut active = self
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(control) = active.as_ref() {
            return CodePermissionAdmission::Busy(CodePermissionRetry {
                released: control.released.subscribe(),
            });
        }
        let (released, _) = tokio::sync::watch::channel(false);
        let control = Arc::new(CodePermissionControl { released });
        *active = Some(Arc::clone(&control));
        CodePermissionAdmission::Acquired(CodePermission {
            gate: Arc::clone(self),
            control: Some(control),
            purpose,
        })
    }
}

impl CodePermissionRetry {
    /// Observe whether the exact blocking permission has been released.
    #[must_use]
    pub fn is_released(&self) -> bool {
        *self.released.borrow()
    }

    /// Wait for the exact holder to release, without blocking a scheduler lane.
    pub async fn wait(mut self) {
        while !*self.released.borrow_and_update() {
            if self.released.changed().await.is_err() {
                break;
            }
        }
    }
}

impl CodePermission {
    /// Return the transaction purpose admitted by the code server.
    #[must_use]
    pub fn purpose(&self) -> CodePermissionPurpose {
        self.purpose
    }

    pub(crate) fn belongs_to(&self, gate: &Arc<CodePermissionGate>) -> bool {
        self.control.is_some() && Arc::ptr_eq(&self.gate, gate)
    }

    /// Release exclusion before waking retry observers outside the gate lock.
    ///
    /// Returns the first wake or control-retirement panic payload intact so
    /// the transaction owner can join its normal contained cleanup protocol.
    ///
    /// # Errors
    ///
    /// Returns the first panic payload raised while waking retry observers or
    /// retiring the released control. Exclusion is released before these steps.
    pub fn release(mut self) -> std::thread::Result<()> {
        self.release_inner()
    }

    fn release_inner(&mut self) -> std::thread::Result<()> {
        let Some(control) = self.control.take() else {
            return Ok(());
        };
        let retired = {
            let mut active = self
                .gate
                .active
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            assert!(
                active
                    .as_ref()
                    .is_some_and(|active| Arc::ptr_eq(active, &control)),
                "a code permission releases its exact active control"
            );
            active.take()
        };
        // No gate or registry guard survives notification or owning retirement.
        let mut incident = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            control.released.send_replace(true);
        }))
        .err();
        for retirement in [
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(retired))),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(control))),
        ] {
            if let Err(next) = retirement {
                if incident.is_none() {
                    incident = Some(next);
                } else {
                    retire_incident_contained(next);
                }
            }
        }
        incident.map_or(Ok(()), Err)
    }
}

impl Drop for CodePermission {
    fn drop(&mut self) {
        if let Err(incident) = self.release_inner() {
            retire_incident_contained(incident);
        }
    }
}

pub(crate) fn retire_incident_contained(mut incident: Box<dyn std::any::Any + Send>) {
    loop {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident))) {
            Ok(()) => break,
            Err(next) => incident = next,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn busy_retry_tracks_exact_holder_and_drop_reopens_gate() {
        let gate = Arc::new(CodePermissionGate::default());
        let CodePermissionAdmission::Acquired(permission) =
            gate.try_acquire(CodePermissionPurpose::TracerAdmission)
        else {
            panic!("empty gate must admit");
        };
        let CodePermissionAdmission::Busy(retry) =
            gate.try_acquire(CodePermissionPurpose::Mutation)
        else {
            panic!("live permit must exclude mutation");
        };
        assert!(!retry.is_released());
        assert!(permission.belongs_to(&gate));
        assert!(!permission.belongs_to(&Arc::new(CodePermissionGate::default())));
        drop(permission);
        assert!(retry.is_released());
        let CodePermissionAdmission::Acquired(next) =
            gate.try_acquire(CodePermissionPurpose::Mutation)
        else {
            panic!("abandoned permission must reopen gate");
        };
        assert_eq!(next.purpose(), CodePermissionPurpose::Mutation);
        assert!(next.release().is_ok());
    }
}
