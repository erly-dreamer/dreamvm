//! BIF body implementations for `erlang:open_port/2`, `port_command/2`,
//! `port_close/1`, and `port_info/1-2`.
//!
//! Port operations accept decoded host values, identity wrappers, and
//! `OwnedTerm` sources, then return typed host plans for the lexical interpreter
//! settlement frame. They are standalone because port
//! operations need the port table and, for host I/O, a Tokio runtime handle.
//!
//! ## OTP citations (per BIF)
//!
//! - `open_port/2`: `open_driver`.
//! - `port_command/2`: `erts_port_command`.
//! - `port_close/1`: `close_port`.
//! - `port_info/1-2`: `erts_internal_port_info_1/2`; `erts_bld_port_info`.

use dreamvm_term::{Pid as DreamPid, Port as DreamPort};

use crate::port::{PortWrite, PortWriteCompletion};

use crate::table::PreparedPortClose;
use crate::table::{PortIdentityError, PortTable};

// ---------------------------------------------------------------------------
// Atom helpers
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Message-shape builders
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// open_port/2
// ---------------------------------------------------------------------------

/// Open one completely decoded selected host target.
///
/// This lower boundary returns only the VM-owned port identity or a scalar
/// error class. The lexical caller builds its destination terminal under the
/// sole process-term lender. Every table kind reserves its exact slot before
/// spawning, wrapping descriptors, binding a tracer listener, or registering
/// a RAM-file driver.
#[doc(hidden)]
pub fn open_port_selected(
    target: crate::ResidentPortOpen,
    owner: DreamPid,
    table: &mut PortTable,
    handle: &tokio::runtime::Handle,
) -> Result<DreamPort, crate::ResidentPortOpenError> {
    table
        .prepare_selected_port_open(target, owner)?
        .prepare_host(handle)
        .map(|prepared| prepared.commit())
}

// ---------------------------------------------------------------------------
// port_command/2
// ---------------------------------------------------------------------------

/// Apply one decoded selected command policy without a process-local term.
///
/// The lexical caller owns iodata decoding. This lower operation validates
/// the live port, samples busy state once, and either returns the `nosuspend`
/// answer or transfers the exact bytes into one selected write admission.
///
/// # Errors
///
/// Returns a typed `badarg`, `notsup`, or `system_limit` disposition for the
/// upper resident terminal to materialize under the caller's sole term scope.
#[doc(hidden)]
pub fn port_command_owned_policy(
    port: &DreamPort,
    data: Vec<u8>,
    policy: crate::ResidentPortCommandPolicy,
    table: &mut PortTable,
) -> Result<crate::ResidentPortCommandAdmission, crate::ResidentPortCommandError> {
    let admission = table.write_owned_command_policy(port, data, policy)?;
    if matches!(
        &admission,
        crate::ResidentPortCommandAdmission::Write(PortWrite {
            outcome: crate::SelectedPortWriteOutcome::Command(
                dreamvm_resources::native_trap::SelectedTrapAdmission::Immediate(
                    PortWriteCompletion::Error
                )
            ),
            ..
        })
    ) {
        return Err(crate::ResidentPortCommandError::Badarg);
    }
    Ok(admission)
}

// ---------------------------------------------------------------------------
// port_close/1
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// unlink/1 and exit/2, port arms
// ---------------------------------------------------------------------------

/// One selected linked-owner signal prepared from a still-live port.
#[doc(hidden)]
pub enum PreparedPortLinkExit<'exit> {
    /// The scalar `normal` reason needs no retained destination root.
    Normal {
        owner: &'exit DreamPid,
        from: &'exit DreamPort,
    },
    /// Every other reason is one immutable destination root.
    Abnormal {
        owner: &'exit DreamPid,
        from: &'exit DreamPort,
        reason: &'exit dreamvm_term::OwnedTerm,
    },
}

/// Allocation-complete selected port exit held before destructive close.
#[doc(hidden)]
#[must_use = "a prepared selected port exit must commit or retire"]
pub struct PreparedOwnedPortExit<'table> {
    close: PreparedPortClose<'table>,
    reason: dreamvm_term::OwnedTerm,
    replaced_reason: Option<dreamvm_term::OwnedTerm>,
    normal: bool,
    broken_link: Option<DreamPid>,
}

/// Selected result of validating one owned port-exit request.
///
/// A missing port is still a successful signal-send result, but the lexical
/// reason remains an exact source which the upper frame must retire under its
/// chronological containment authority.
#[doc(hidden)]
#[must_use = "a selected port-exit preparation must commit or retire"]
pub enum SelectedPortExitPreparation<'table> {
    /// The local port is already absent; no table mutation occurred.
    Missing(dreamvm_term::OwnedTerm),
    /// The exact live port remains borrowed through destructive commit.
    Live(PreparedOwnedPortExit<'table>),
}

impl SelectedPortExitPreparation<'_> {
    /// Retire an uncommitted preparation after all upper borrows are restored.
    ///
    /// # Errors
    ///
    /// Returns a contained panic payload if a retained source panics on drop.
    pub fn retire(self) -> std::thread::Result<()> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self)))
    }
}

/// Source-returning selected port-exit preparation rejection.
#[doc(hidden)]
#[must_use = "the rejected exit reason must retire under containment"]
pub struct SelectedPortExitRejection {
    error: PortIdentityError,
    source: dreamvm_term::OwnedTerm,
}

impl SelectedPortExitRejection {
    /// Recover the scalar rejection and exact unconsumed source.
    pub fn into_parts(self) -> (PortIdentityError, dreamvm_term::OwnedTerm) {
        (self.error, self.source)
    }
}

/// Committed selected port exit and its remaining retirement sources.
#[doc(hidden)]
#[must_use = "close and reason sources must retire under containment"]
pub struct SelectedCommittedPortExit {
    closed: crate::SelectedClosedPort,
    reason: dreamvm_term::OwnedTerm,
    replaced_reason: Option<dreamvm_term::OwnedTerm>,
    profile_captured: bool,
}

impl SelectedCommittedPortExit {
    /// Complete accepted callbacks after registry guards end.
    /// The retained original cause selects driver flushing; published exits
    /// keep the already rewritten visible reason.
    #[doc(hidden)]
    pub fn finish_close_callbacks(&mut self) {
        let original_reason = self.replaced_reason.as_ref().unwrap_or(&self.reason);
        self.profile_captured = self
            .closed
            .finish_close_callbacks(&self.reason, original_reason);
    }

    /// Return the original still-flushing driver after callbacks have finished.
    #[doc(hidden)]
    pub fn retain_classic_flush(&mut self, table: &mut PortTable) -> bool {
        self.closed.retain_classic_flush(table)
    }

    /// Cancel output retained by an abandoned committed close.
    #[doc(hidden)]
    pub fn stop_classic_flush(&self) {
        self.closed.stop_classic_flush();
    }

    /// Whether this committed driver callback captured a runnable-port edge.
    #[must_use]
    pub fn profile_captured(&self) -> bool {
        self.profile_captured
    }

    /// Split close state from canonical and rewritten-away reason sources.
    pub fn into_parts(
        self,
    ) -> (
        crate::SelectedClosedPort,
        dreamvm_term::OwnedTerm,
        Option<dreamvm_term::OwnedTerm>,
    ) {
        (self.closed, self.reason, self.replaced_reason)
    }
}

impl PreparedOwnedPortExit<'_> {
    /// Borrow the same table and canonical exit reason for trace preadmission.
    /// The caller leaves the original Port live until this close commits.
    #[doc(hidden)]
    pub fn trace_source(&mut self) -> (&mut PortTable, &dreamvm_term::OwnedTerm) {
        (self.close.table_for_traces(), &self.reason)
    }

    /// Prepare a pre-close unlink without mutating the actual link graph.
    /// Owner exit excludes its dying subject; OTP `driver_exit` excludes the
    /// connected owner. Acceptance commits the unlink with the original close.
    #[doc(hidden)]
    pub fn prepare_broken_link(&mut self, subject: &DreamPid) {
        self.close.exclude_broken_link(subject);
        self.broken_link = Some(subject.clone());
    }

    /// Restore the exact original reason after effect-free cohort refusal.
    /// The inactive close preparation releases its table loan before the
    /// arbitrary reason returns to the original operation head.
    #[doc(hidden)]
    #[must_use = "the original reason must return to its operation or retire after loans"]
    pub fn withdraw_original_reason(self) -> dreamvm_term::OwnedTerm {
        let Self {
            close,
            reason,
            replaced_reason,
            normal: _,
            broken_link: _,
        } = self;
        drop(close);
        if let Some(original) = replaced_reason {
            // The replacement is only the portable atom `killed`.
            drop(reason);
            original
        } else {
            reason
        }
    }

    /// Borrow the rewritten reason and exact linked identities.
    ///
    /// The process-side preparation reserves the stable owner route, wake,
    /// staged entry, and cohort storage before cloning the abnormal reason.
    /// Monitor delivery continues to retain this original immutable owner.
    #[must_use]
    pub fn link_exits(&self) -> impl ExactSizeIterator<Item = PreparedPortLinkExit<'_>> {
        self.close.links().iter().map(|owner| {
            let from = self.close.port();
            if self.normal {
                PreparedPortLinkExit::Normal { owner, from }
            } else {
                PreparedPortLinkExit::Abnormal {
                    owner,
                    from,
                    reason: &self.reason,
                }
            }
        })
    }

    /// Accept driver exit only while its prepared connected owner and links
    /// remain current under the original selected-grant lock.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "stale owner refusal returns the same inline preparation without allocation"
    )]
    pub fn commit_driver(self, connected: &DreamPid) -> Result<SelectedCommittedPortExit, Self> {
        let Self {
            close,
            reason,
            replaced_reason,
            normal,
            broken_link,
        } = self;
        match close.commit_driver(&reason, connected) {
            Ok(closed) => Ok(SelectedCommittedPortExit {
                closed,
                reason,
                replaced_reason,
                profile_captured: false,
            }),
            Err(close) => Err(Self {
                close,
                reason,
                replaced_reason,
                normal,
                broken_link,
            }),
        }
    }

    /// Withdraw the original canonical seat before postguard callbacks.
    #[doc(hidden)]
    pub fn commit_canonical(self) -> SelectedCommittedPortExit {
        let Self {
            mut close,
            reason,
            replaced_reason,
            normal: _,
            broken_link,
        } = self;
        if let Some(subject) = &broken_link {
            close.commit_broken_link(subject);
        }
        let closed = close.commit_canonical(&reason);
        SelectedCommittedPortExit {
            closed,
            reason,
            replaced_reason,
            profile_captured: false,
        }
    }

    /// Close the exact prevalidated port without any monitor-DOWN growth.
    #[doc(hidden)]
    pub fn commit(self) -> SelectedCommittedPortExit {
        let Self {
            mut close,
            reason,
            replaced_reason,
            normal: _,
            broken_link,
        } = self;
        if let Some(subject) = &broken_link {
            close.commit_broken_link(subject);
        }
        let (closed, profile_captured) = close.commit(&reason);
        SelectedCommittedPortExit {
            closed,
            reason,
            replaced_reason,
            profile_captured,
        }
    }
}

/// Validate and allocation-complete one selected `exit(Port, Reason)`.
///
/// `kill` becomes the ordinary trappable reason `killed` exactly once before
/// either the linked owner or monitor cohort retains it. A dead local port
/// returns `Ok(None)`, matching the signal-send result of `true`.
///
/// # Errors
///
/// Returns the exact foreign-identity or monitor-DOWN storage rejection. No
/// port, link, monitor, or pending notification changes on failure.
#[doc(hidden)]
pub fn prepare_port_exit_owned(
    port: DreamPort,
    reason: dreamvm_term::OwnedTerm,
    table: &mut PortTable,
) -> Result<SelectedPortExitPreparation<'_>, SelectedPortExitRejection> {
    let kill = reason
        .as_portable_atom()
        .is_some_and(|atom| atom.as_str() == "kill");
    let normal = reason
        .as_portable_atom()
        .is_some_and(|atom| atom.as_str() == "normal");
    let close = match table.prepare_port_close(&port) {
        Ok(Some(close)) => close,
        Ok(None) => return Ok(SelectedPortExitPreparation::Missing(reason)),
        Err(error) => {
            return Err(SelectedPortExitRejection {
                error,
                source: reason,
            });
        }
    };
    let (reason, replaced_reason) = if kill {
        (
            dreamvm_term::OwnedTerm::portable_atom(erly_symbols::Atom::known("killed")),
            Some(reason),
        )
    } else {
        (reason, None)
    };
    Ok(SelectedPortExitPreparation::Live(PreparedOwnedPortExit {
        close,
        reason,
        replaced_reason,
        normal,
        broken_link: None,
    }))
}

/// Selected identity-only `unlink(Port)` body.
///
/// A dead local port is a no-op. A live link is dropped only when the caller
/// is the current owner, matching the default Term-facing implementation.
#[doc(hidden)]
pub fn port_unlink_identity(
    port: &DreamPort,
    caller: &DreamPid,
    table: &mut PortTable,
) -> Result<(), PortIdentityError> {
    let owner = table.owner_snapshot(port)?;
    if owner.as_ref() == Some(caller) {
        table.drop_owner_link(port)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// port_set_data/2 + port_get_data/1
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// port_info/1-2
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// port_connect/2
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Bang-op dispatch (Port ! Msg)
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod selected_tests {
    use super::*;
    use crate::port::PortConfig;
    use dreamvm_term::VmIdentityDomain;

    fn local_handle() -> tokio::runtime::Handle {
        use std::sync::OnceLock;
        static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
        let rt = RT.get_or_init(|| tokio::runtime::Runtime::new().expect("rt"));
        rt.handle().clone()
    }

    fn test_owner(table: &PortTable) -> DreamPid {
        table
            .identity_domain()
            .mint_pid(1, 0)
            .expect("valid test pid")
    }

    #[test]
    fn selected_owned_port_exit_rewrites_kill_and_closes_once() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let owner = test_owner(&table);
        let port = table
            .open_port(
                &PortConfig {
                    program: "/bin/cat".to_string(),
                    binary_mode: true,
                    ..Default::default()
                },
                owner.clone(),
                &handle,
            )
            .expect("open selected port");
        let prepared = prepare_port_exit_owned(
            port.clone(),
            dreamvm_term::OwnedTerm::portable_atom(erly_symbols::Atom::known("kill")),
            &mut table,
        )
        .unwrap_or_else(|rejection| {
            let (error, _source) = rejection.into_parts();
            panic!("local selected port rejected: {error:?}")
        });
        let SelectedPortExitPreparation::Live(prepared) = prepared else {
            panic!("selected port remains live")
        };
        let PreparedPortLinkExit::Abnormal {
            owner: linked_owner,
            from,
            reason,
        } = prepared.link_exits().next().expect("open-time owner link")
        else {
            panic!("kill must rewrite to ordinary abnormal killed");
        };
        assert_eq!(linked_owner, &owner);
        assert_eq!(from, &port);
        assert_eq!(
            reason.as_portable_atom().map(erly_symbols::Atom::as_str),
            Some("killed")
        );
        let committed = prepared.commit();
        let (closed, reason, replaced_reason) = committed.into_parts();
        let (closed_port, closed_owner, port_data) = closed.into_parts();
        assert_eq!(closed_port, port);
        assert_eq!(closed_owner, owner);
        assert!(
            port_data.as_ref().is_none(),
            "no opaque port data was installed"
        );
        assert!(
            port_data.is_some(),
            "the original driver survives canonical withdrawal"
        );
        port_data
            .retire()
            .unwrap_or_else(|incident| std::panic::resume_unwind(incident));
        assert_eq!(
            reason.as_portable_atom().map(erly_symbols::Atom::as_str),
            Some("killed")
        );
        assert_eq!(
            replaced_reason
                .as_ref()
                .and_then(dreamvm_term::OwnedTerm::as_portable_atom)
                .map(erly_symbols::Atom::as_str),
            Some("kill")
        );
        assert!(table.is_empty());
    }

    #[test]
    fn selected_dead_port_exit_returns_the_exact_reason_source() {
        let mut table = PortTable::new(VmIdentityDomain::new());
        let dead = table
            .identity_domain()
            .mint_port(97)
            .expect("local dead selected port");
        let source = dreamvm_term::OwnedTerm::portable_atom(erly_symbols::Atom::known("boom"));
        let prepared = prepare_port_exit_owned(dead, source, &mut table)
            .unwrap_or_else(|_| panic!("a dead local port is not a rejection"));
        let SelectedPortExitPreparation::Missing(source) = prepared else {
            panic!("a dead selected port cannot acquire close authority")
        };
        assert_eq!(
            source.as_portable_atom().map(erly_symbols::Atom::as_str),
            Some("boom")
        );
        assert!(table.is_empty());
    }

    #[test]
    fn selected_port_exit_reservation_rejection_returns_the_exact_reason_source() {
        let mut table = PortTable::new(VmIdentityDomain::new());
        let owner = test_owner(&table);
        let port = table
            .register_ram_file(true, owner)
            .expect("register selected port");
        table.fail_next_monitor_down_reservation_for_test();
        let source = dreamvm_term::OwnedTerm::portable_atom(erly_symbols::Atom::known("boom"));

        let rejection = prepare_port_exit_owned(port.clone(), source, &mut table)
            .err()
            .expect("selected close reserve must reject before mutation");
        let (error, source) = rejection.into_parts();
        assert_eq!(error, PortIdentityError::Storage);
        assert_eq!(
            source.as_portable_atom().map(erly_symbols::Atom::as_str),
            Some("boom")
        );
        assert!(table.is_port_open(&port).expect("local selected port"));
        table
            .close_port(&port)
            .expect("selected port close")
            .expect("selected port remains live")
            .retire_port_data()
            .expect("portable data retirement");
    }

    #[test]
    fn selected_open_returns_identity_and_scalar_limit_failure() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let owner = test_owner(&table);
        let port = open_port_selected(
            crate::ResidentPortOpen::RamFile {
                parallelism: false,
                binary_mode: true,
                name: "ram_file_drv".to_owned(),
            },
            owner.clone(),
            &mut table,
            &handle,
        )
        .expect("selected RAM-file open");
        assert_eq!(table.is_port_open(&port), Ok(true));

        table.set_max_ports(1);
        assert_eq!(
            open_port_selected(
                crate::ResidentPortOpen::RamFile {
                    parallelism: false,
                    binary_mode: false,
                    name: "ram_file_drv".to_owned(),
                },
                owner,
                &mut table,
                &handle,
            ),
            Err(crate::ResidentPortOpenError::SystemLimit)
        );
        assert_eq!(table.len(), 1);
    }

    #[test]
    fn selected_port_command_keeps_identity_bytes_and_result_host_owned() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let port = table
            .register_ram_file(true, test_owner(&table))
            .expect("local owner");
        let admission = {
            let _guard = handle.enter();
            port_command_owned_policy(
                &port,
                vec![2],
                crate::ResidentPortCommandPolicy::default(),
                &mut table,
            )
        }
        .expect("linked-in command succeeds without a term result");
        let crate::ResidentPortCommandAdmission::Write(write) = admission else {
            panic!("default command policy cannot return nosuspend")
        };
        assert!(matches!(
            write.outcome,
            crate::SelectedPortWriteOutcome::Command(
                dreamvm_resources::native_trap::SelectedTrapAdmission::Immediate(
                    PortWriteCompletion::Success
                )
            )
        ));
        assert!(!write.suspended);
        assert!(table.has_pending_messages());
    }
}
