//! One-shot host socket options admitted before the descriptor syscall.

use super::*;
use dreamvm_error::{
    YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep,
    YieldingMapSnapshotId, YieldingResumeContext, YieldingResumeFailure, YieldingRootId,
};
use dreamvm_term::PreparedTermBuildPlan;

pub(super) enum HostSetOption {
    Raw {
        level: i32,
        number: i32,
        payload: Vec<u8>,
    },
    Integer {
        level: i32,
        number: i32,
        value: i32,
    },
    Ipv4Address {
        level: i32,
        number: i32,
        address: [u8; 4],
    },
    #[cfg(target_os = "linux")]
    Ipv6Membership {
        level: i32,
        number: i32,
        payload: [u8; 20],
    },
    Linger {
        onoff: bool,
        seconds: i32,
    },
    #[cfg(target_os = "linux")]
    Ipv4Filter(SelectedIpv4Filter),
    #[cfg(target_os = "linux")]
    Ipv4Membership {
        number: i32,
        request: SelectedIpv4Membership,
    },
}

impl HostSetOption {
    fn apply(self, fd: i32) -> io::Result<()> {
        match self {
            Self::Raw {
                level,
                number,
                payload,
            } => crate::raw_sockopt::raw_setsockopt_ordinal(fd, level, number, &payload),
            Self::Integer {
                level,
                number,
                value,
            } => {
                crate::raw_sockopt::raw_setsockopt_ordinal(fd, level, number, &value.to_ne_bytes())
            }
            Self::Ipv4Address {
                level,
                number,
                address,
            } => crate::raw_sockopt::raw_setsockopt_ordinal(fd, level, number, &address),
            #[cfg(target_os = "linux")]
            Self::Ipv6Membership {
                level,
                number,
                payload,
            } => crate::raw_sockopt::raw_setsockopt_ordinal(fd, level, number, &payload),
            Self::Linger { onoff, seconds } => {
                crate::raw_sockopt::write_linger_ordinal(fd, onoff, seconds)
            }
            #[cfg(target_os = "linux")]
            Self::Ipv4Filter(filter) => {
                let payload = match &filter {
                    SelectedIpv4Filter::Null => None,
                    SelectedIpv4Filter::Payload(bytes) => Some(bytes.as_slice()),
                };
                crate::raw_sockopt::write_ipv4_filter_ordinal(fd, payload)
            }
            #[cfg(target_os = "linux")]
            Self::Ipv4Membership { number, request } => {
                crate::raw_sockopt::write_ipv4_membership_ordinal(
                    fd,
                    number,
                    request.multiaddr,
                    request.interface,
                    request.sourceaddr,
                )
            }
        }
    }
}

pub(super) fn start<'call>(
    slot: Arc<Slot>,
    operation: HostSetOption,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(YieldingBifStart::new(HostSetSeed {
        slot,
        operation,
    }))
}

struct HostSetSeed {
    slot: Arc<Slot>,
    operation: HostSetOption,
}

impl YieldingBifSeed for HostSetSeed {
    fn root_seed_count(&self) -> usize {
        0
    }

    fn root_seed(&self, _index: usize) -> Option<dreamvm_error::YieldingRootSeed> {
        None
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        snapshots: &[YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        if !roots.is_empty() || !snapshots.is_empty() {
            return Err(YieldingResumeFailure::BackendInvariant);
        }
        Ok(Box::new(HostSetContinuation {
            slot: self.slot,
            operation: Some(self.operation),
            result: None,
        }))
    }
}

struct HostSetContinuation {
    slot: Arc<Slot>,
    operation: Option<HostSetOption>,
    /// The syscall result survives destination allocation and root refusal.
    result: Option<Result<(), &'static str>>,
}

impl YieldingBifContinuation for HostSetContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if self.result.is_none() {
            let state = self.slot.state.lock().expect("socket slot poisoned");
            let result = if matches!(&*state, SockState::Closed) {
                Err("closed")
            } else {
                self.operation
                    .take()
                    .ok_or(YieldingResumeFailure::BackendInvariant)?
                    .apply(self.slot.primary_fd)
                    .map_err(|error| io_reason(&error))
            };
            self.result = Some(result);
        }
        let result = self.result.ok_or(YieldingResumeFailure::BackendInvariant)?;
        let plan = PreparedTermBuildPlan::build(0, move |builder, roots| {
            debug_assert!(roots.is_empty());
            let value = match result {
                Ok(()) => builder.atom(Atom::known("ok"))?,
                Err(reason) => {
                    let error = builder.atom(Atom::known("error"))?;
                    let reason = builder.atom(Atom::known(reason))?;
                    builder.tuple(&[error, reason])?
                }
            };
            builder.select_result(value)
        });
        let plan = match plan {
            Ok(plan) => plan,
            Err(
                RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
            ) => {
                return Ok(YieldingBifStep::Yielded { reductions: 0 });
            }
            Err(_) => return Err(YieldingResumeFailure::Build),
        };
        match context.return_prepared_term_plan(plan) {
            Ok(()) => Ok(YieldingBifStep::Complete { reductions: 1 }),
            Err(
                YieldingResumeFailure::Allocation
                | YieldingResumeFailure::Build
                | YieldingResumeFailure::RootInventory,
            ) => Ok(YieldingBifStep::Yielded { reductions: 0 }),
            Err(error) => Err(error),
        }
    }
}
