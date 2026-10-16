//! Application-controller host queries: the ac_tab key lookup and application-master scan.

use dreamvm_term::{
    OwnedTerm, OwnedTermBoundedVisitEvent, OwnedTermBoundedVisitor, OwnedTermRolePath,
    OwnedTermVisitCursor, OwnedTermVisitCursorCapacityRejection, OwnedTermVisitCursorProgress,
    OwnedTermVisitCursorRejection, Pid, ResidentEtsHashSnapshotStep,
};
use erly_symbols::Atom;

// @generated-imports
use super::cursors::ResidentEtsBinaryInfoSource;

/// The two atom-tuple keys read by the scheduler from OTP's `ac_tab`.
///
/// Names are already detached canonical atoms. This host query does not
/// intern or construct a process term.
pub enum ResidentAcTabHostKey {
    /// `{application_master, Application}`.
    ApplicationMaster(Atom),
    /// `{env, Application, Key}`.
    Environment {
        /// Application whose environment is queried.
        application: Atom,
        /// Environment entry name.
        key: Atom,
    },
}

/// One immutable `ac_tab` read. Each advance examines at most one table row
/// or one semantic key event, regardless of table size.
#[must_use = "an ac_tab query must advance or retire"]
pub struct ResidentAcTabHostQuery {
    pub(crate) rows: ResidentEtsBinaryInfoSource,
    pub(crate) atoms: [Option<Atom>; 3],
    pub(crate) atom_count: usize,
    pub(crate) keypos: usize,
    pub(crate) current: Option<(OwnedTerm, OwnedTermVisitCursor, ResidentAcTabKeyMatch)>,
    pub(crate) terminal: bool,
}

/// Result of one bounded host read from OTP's application-controller table.
pub enum ResidentAcTabHostQueryStep {
    /// More immutable table or key work remains.
    Pending,
    /// An exact key was found. The row's second field is independently owned
    /// when present; a one-field row still establishes key presence.
    Found {
        /// Independently owned second field from the matching row.
        value: Option<OwnedTerm>,
    },
    /// The complete immutable table has no exact key.
    Missing,
}

/// Typed refusal to begin or advance one host table read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentAcTabHostQueryRejection {
    /// The named table is private to another process.
    AccessDenied,
    /// Host-only cursor or projection storage could not grow.
    Allocation,
    /// An immutable table or owned-term invariant failed.
    Projection,
    /// A completed query cannot advance again.
    Terminal,
}

pub(crate) struct ResidentAcTabKeyMatch {
    position: usize,
    matched: bool,
    atoms: [Option<Atom>; 3],
    len: usize,
}

impl OwnedTermBoundedVisitor for ResidentAcTabKeyMatch {
    type Error = core::convert::Infallible;

    fn visit(&mut self, event: OwnedTermBoundedVisitEvent) -> Result<(), Self::Error> {
        let valid = if self.position == 0 {
            matches!(event, OwnedTermBoundedVisitEvent::BeginTuple { arity } if arity == self.len)
        } else if self.position <= self.len {
            matches!(event, OwnedTermBoundedVisitEvent::Atom(atom)
                if self.atoms[self.position - 1].as_ref() == Some(&atom))
        } else {
            self.position == self.len + 1 && matches!(event, OwnedTermBoundedVisitEvent::End)
        };
        self.matched &= valid;
        self.position += 1;
        Ok(())
    }
}

impl ResidentAcTabHostQuery {
    /// Inspect at most one table row or one semantic key event.
    ///
    /// An immutable table snapshot retains the exact publication throughout
    /// every pending step. A mismatched key is discarded without inspecting
    /// its value. The matching value is selected from the same owned row and
    /// never exposes a table or process root to the caller.
    ///
    /// # Errors
    ///
    /// Returns `Terminal` after the query completes, `Allocation` when traversal
    /// or role-selection storage is refused, or `Projection` if the frozen row
    /// or semantic cursor cannot satisfy the query's projection contract.
    ///
    /// # Panics
    ///
    /// Panics if the internal pending-row state is absent after its admission.
    pub fn advance(
        &mut self,
    ) -> Result<ResidentAcTabHostQueryStep, ResidentAcTabHostQueryRejection> {
        if self.terminal {
            return Err(ResidentAcTabHostQueryRejection::Terminal);
        }
        if self.current.is_none() {
            let object = match &mut self.rows {
                ResidentEtsBinaryInfoSource::Hash(rows) => match rows.advance(1) {
                    Ok(ResidentEtsHashSnapshotStep::Object { object, .. }) => Some(object),
                    Ok(ResidentEtsHashSnapshotStep::End { .. }) => None,
                    Ok(ResidentEtsHashSnapshotStep::Pending { .. }) => {
                        return Ok(ResidentAcTabHostQueryStep::Pending);
                    }
                    Err(failure)
                        if failure.rejection
                            == dreamvm_term::ResidentEtsSetStoreRejection::Allocation =>
                    {
                        return Err(ResidentAcTabHostQueryRejection::Allocation);
                    }
                    Err(_) => return Err(ResidentAcTabHostQueryRejection::Projection),
                },
                ResidentEtsBinaryInfoSource::Ordered(rows) => {
                    rows.next().map_err(|error| match error {
                        crate::ResidentEtsOrderedRejection::Allocation => {
                            ResidentAcTabHostQueryRejection::Allocation
                        }
                        _ => ResidentAcTabHostQueryRejection::Projection,
                    })?
                }
            };
            let Some(object) = object else {
                self.terminal = true;
                return Ok(ResidentAcTabHostQueryStep::Missing);
            };
            let path = OwnedTermRolePath::root()
                .tuple_field(
                    self.keypos
                        .checked_sub(1)
                        .ok_or(ResidentAcTabHostQueryRejection::Projection)?,
                )
                .map_err(|_| ResidentAcTabHostQueryRejection::Allocation)?;
            let key = object
                .clone()
                .select_same_backing_roles(Box::new([path]))
                .map_err(|failure| match failure.rejection {
                    dreamvm_term::OwnedTermRoleSelectionRejection::Storage => {
                        ResidentAcTabHostQueryRejection::Allocation
                    }
                    _ => ResidentAcTabHostQueryRejection::Projection,
                })?
                .into_roles()
                .pop()
                .ok_or(ResidentAcTabHostQueryRejection::Projection)?;
            self.current = Some((
                object,
                OwnedTermVisitCursor::new_for_diagnostic_observation(key),
                ResidentAcTabKeyMatch {
                    position: 0,
                    matched: true,
                    atoms: self.atoms.clone(),
                    len: self.atom_count,
                },
            ));
            return Ok(ResidentAcTabHostQueryStep::Pending);
        }

        let (_, key, matcher) = self.current.as_mut().expect("one row is retained");
        let progress = match key.resume(matcher, 1) {
            Ok(progress) => progress,
            Err(failure) => match failure.rejection {
                // A resource or private value cannot equal an atom tuple.
                OwnedTermVisitCursorRejection::Resource
                | OwnedTermVisitCursorRejection::PrivateTerm => {
                    self.current = None;
                    return Ok(ResidentAcTabHostQueryStep::Pending);
                }
                OwnedTermVisitCursorRejection::Storage => {
                    return Err(ResidentAcTabHostQueryRejection::Allocation);
                }
                OwnedTermVisitCursorRejection::Visitor(never) => match never {},
                _ => return Err(ResidentAcTabHostQueryRejection::Projection),
            },
        };
        let complete = match progress {
            OwnedTermVisitCursorProgress::Pending { .. } => false,
            OwnedTermVisitCursorProgress::Ready { .. } => true,
            OwnedTermVisitCursorProgress::NeedCapacity { required, .. } => {
                key.reserve_work_capacity(required)
                    .map_err(|error| match error {
                        OwnedTermVisitCursorCapacityRejection::Storage => {
                            ResidentAcTabHostQueryRejection::Allocation
                        }
                        _ => ResidentAcTabHostQueryRejection::Projection,
                    })?;
                false
            }
        };
        if !matcher.matched || complete {
            let (object, _, matcher) = self.current.take().expect("one row is retained");
            if !matcher.matched || matcher.position != matcher.len + 2 {
                return Ok(ResidentAcTabHostQueryStep::Pending);
            }
            self.terminal = true;
            let path = OwnedTermRolePath::root()
                .tuple_field(1)
                .map_err(|_| ResidentAcTabHostQueryRejection::Allocation)?;
            let value = match object.select_same_backing_roles(Box::new([path])) {
                Ok(selected) => selected.into_roles().pop(),
                Err(failure) => match failure.rejection {
                    dreamvm_term::OwnedTermRoleSelectionRejection::InvalidPath => None,
                    dreamvm_term::OwnedTermRoleSelectionRejection::Storage => {
                        return Err(ResidentAcTabHostQueryRejection::Allocation);
                    }
                    _ => return Err(ResidentAcTabHostQueryRejection::Projection),
                },
            };
            return Ok(ResidentAcTabHostQueryStep::Found { value });
        }
        Ok(ResidentAcTabHostQueryStep::Pending)
    }
}

/// One immutable traversal of OTP application-master rows in `ac_tab`.
///
/// The key's application field is a wildcard. Neither the key nor an
/// unmatched row is copied into a process heap.
#[must_use = "an ac_tab master scan must advance or retire"]
pub struct ResidentAcTabApplicationMasters {
    pub(crate) rows: ResidentEtsBinaryInfoSource,
    pub(crate) current: Option<(OwnedTermVisitCursor, ResidentAcTabPidObserver)>,
    pub(crate) terminal: bool,
}

/// One bounded step in an application-master scan.
pub enum ResidentAcTabApplicationMastersStep {
    /// More immutable rows or value projection work remains.
    Pending,
    /// One row matched `{{application_master, _}, Pid}`.
    Master(Pid),
    /// Every row in the frozen table publication was examined.
    End,
}

#[derive(Default)]
pub(crate) struct ResidentAcTabPidObserver {
    observed: bool,
    pid: Option<Pid>,
}

impl OwnedTermBoundedVisitor for ResidentAcTabPidObserver {
    type Error = core::convert::Infallible;

    fn visit(&mut self, event: OwnedTermBoundedVisitEvent) -> Result<(), Self::Error> {
        self.observed = true;
        if let OwnedTermBoundedVisitEvent::Pid(pid) = event {
            self.pid = Some(pid);
        }
        Ok(())
    }
}

impl ResidentAcTabApplicationMasters {
    /// Examine one row or one semantic value event from the frozen table.
    ///
    /// # Errors
    ///
    /// Returns `Terminal` after the scan ends, `Allocation` if snapshot traversal
    /// or value-selection storage is refused, or `Projection` if the stored row
    /// or semantic cursor cannot satisfy the application-master projection.
    pub fn advance(
        &mut self,
    ) -> Result<ResidentAcTabApplicationMastersStep, ResidentAcTabHostQueryRejection> {
        if self.terminal {
            return Err(ResidentAcTabHostQueryRejection::Terminal);
        }
        if let Some((value, observer)) = self.current.as_mut() {
            let progress = match value.resume(observer, 1) {
                Ok(progress) => progress,
                Err(failure) => match failure.rejection {
                    OwnedTermVisitCursorRejection::Resource
                    | OwnedTermVisitCursorRejection::PrivateTerm => {
                        self.current = None;
                        return Ok(ResidentAcTabApplicationMastersStep::Pending);
                    }
                    OwnedTermVisitCursorRejection::Storage => {
                        return Err(ResidentAcTabHostQueryRejection::Allocation);
                    }
                    OwnedTermVisitCursorRejection::Visitor(never) => match never {},
                    _ => return Err(ResidentAcTabHostQueryRejection::Projection),
                },
            };
            if observer.observed {
                let pid = observer.pid.take();
                self.current = None;
                return Ok(match pid {
                    Some(pid) => ResidentAcTabApplicationMastersStep::Master(pid),
                    None => ResidentAcTabApplicationMastersStep::Pending,
                });
            }
            if let OwnedTermVisitCursorProgress::NeedCapacity { required, .. } = progress {
                value
                    .reserve_work_capacity(required)
                    .map_err(|error| match error {
                        OwnedTermVisitCursorCapacityRejection::Storage => {
                            ResidentAcTabHostQueryRejection::Allocation
                        }
                        _ => ResidentAcTabHostQueryRejection::Projection,
                    })?;
            } else if matches!(progress, OwnedTermVisitCursorProgress::Ready { .. }) {
                return Err(ResidentAcTabHostQueryRejection::Projection);
            }
            return Ok(ResidentAcTabApplicationMastersStep::Pending);
        }

        let object = match &mut self.rows {
            ResidentEtsBinaryInfoSource::Hash(rows) => match rows.advance(1) {
                Ok(ResidentEtsHashSnapshotStep::Object { object, .. }) => Some(object),
                Ok(ResidentEtsHashSnapshotStep::End { .. }) => None,
                Ok(ResidentEtsHashSnapshotStep::Pending { .. }) => {
                    return Ok(ResidentAcTabApplicationMastersStep::Pending);
                }
                Err(failure)
                    if failure.rejection
                        == dreamvm_term::ResidentEtsSetStoreRejection::Allocation =>
                {
                    return Err(ResidentAcTabHostQueryRejection::Allocation);
                }
                Err(_) => return Err(ResidentAcTabHostQueryRejection::Projection),
            },
            ResidentEtsBinaryInfoSource::Ordered(rows) => {
                rows.next().map_err(|error| match error {
                    crate::ResidentEtsOrderedRejection::Allocation => {
                        ResidentAcTabHostQueryRejection::Allocation
                    }
                    _ => ResidentAcTabHostQueryRejection::Projection,
                })?
            }
        };
        let Some(object) = object else {
            self.terminal = true;
            return Ok(ResidentAcTabApplicationMastersStep::End);
        };

        let root = OwnedTermRolePath::root();
        let third = root
            .tuple_field(2)
            .map_err(|_| ResidentAcTabHostQueryRejection::Allocation)?;
        match object.clone().select_same_backing_roles(Box::new([third])) {
            Err(failure)
                if failure.rejection
                    == dreamvm_term::OwnedTermRoleSelectionRejection::InvalidPath => {}
            Err(failure)
                if failure.rejection == dreamvm_term::OwnedTermRoleSelectionRejection::Storage =>
            {
                return Err(ResidentAcTabHostQueryRejection::Allocation);
            }
            Err(_) => return Err(ResidentAcTabHostQueryRejection::Projection),
            Ok(_) => return Ok(ResidentAcTabApplicationMastersStep::Pending),
        }
        let key_path = root
            .tuple_field(0)
            .map_err(|_| ResidentAcTabHostQueryRejection::Allocation)?;
        let key = match object
            .clone()
            .select_same_backing_roles(Box::new([key_path]))
        {
            Ok(parts) => parts.into_roles().pop(),
            Err(failure)
                if failure.rejection
                    == dreamvm_term::OwnedTermRoleSelectionRejection::InvalidPath =>
            {
                return Ok(ResidentAcTabApplicationMastersStep::Pending);
            }
            Err(failure)
                if failure.rejection == dreamvm_term::OwnedTermRoleSelectionRejection::Storage =>
            {
                return Err(ResidentAcTabHostQueryRejection::Allocation);
            }
            Err(_) => return Err(ResidentAcTabHostQueryRejection::Projection),
        }
        .ok_or(ResidentAcTabHostQueryRejection::Projection)?;
        let key_third = root
            .tuple_field(2)
            .map_err(|_| ResidentAcTabHostQueryRejection::Allocation)?;
        match key.clone().select_same_backing_roles(Box::new([key_third])) {
            Err(failure)
                if failure.rejection
                    == dreamvm_term::OwnedTermRoleSelectionRejection::InvalidPath => {}
            Err(failure)
                if failure.rejection == dreamvm_term::OwnedTermRoleSelectionRejection::Storage =>
            {
                return Err(ResidentAcTabHostQueryRejection::Allocation);
            }
            Err(_) => return Err(ResidentAcTabHostQueryRejection::Projection),
            Ok(_) => return Ok(ResidentAcTabApplicationMastersStep::Pending),
        }
        let first = root
            .tuple_field(0)
            .map_err(|_| ResidentAcTabHostQueryRejection::Allocation)?;
        let second = root
            .tuple_field(1)
            .map_err(|_| ResidentAcTabHostQueryRejection::Allocation)?;
        // The application field is a wildcard. Projecting one tuple field
        // proves its presence without traversing its value.
        match key.clone().select_same_backing_roles(Box::new([second])) {
            Ok(_) => {}
            Err(failure)
                if failure.rejection
                    == dreamvm_term::OwnedTermRoleSelectionRejection::InvalidPath =>
            {
                return Ok(ResidentAcTabApplicationMastersStep::Pending);
            }
            Err(failure)
                if failure.rejection == dreamvm_term::OwnedTermRoleSelectionRejection::Storage =>
            {
                return Err(ResidentAcTabHostQueryRejection::Allocation);
            }
            Err(_) => return Err(ResidentAcTabHostQueryRejection::Projection),
        }
        let first = key
            .select_same_backing_roles(Box::new([first]))
            .map_err(|failure| match failure.rejection {
                dreamvm_term::OwnedTermRoleSelectionRejection::Storage => {
                    ResidentAcTabHostQueryRejection::Allocation
                }
                _ => ResidentAcTabHostQueryRejection::Projection,
            })?
            .into_roles()
            .pop()
            .ok_or(ResidentAcTabHostQueryRejection::Projection)?;
        if first.as_portable_atom() != Some(&Atom::known("application_master")) {
            return Ok(ResidentAcTabApplicationMastersStep::Pending);
        }
        let value_path = root
            .tuple_field(1)
            .map_err(|_| ResidentAcTabHostQueryRejection::Allocation)?;
        let value = match object.select_same_backing_roles(Box::new([value_path])) {
            Ok(parts) => parts.into_roles().pop(),
            Err(failure)
                if failure.rejection
                    == dreamvm_term::OwnedTermRoleSelectionRejection::InvalidPath =>
            {
                return Ok(ResidentAcTabApplicationMastersStep::Pending);
            }
            Err(failure)
                if failure.rejection == dreamvm_term::OwnedTermRoleSelectionRejection::Storage =>
            {
                return Err(ResidentAcTabHostQueryRejection::Allocation);
            }
            Err(_) => return Err(ResidentAcTabHostQueryRejection::Projection),
        }
        .ok_or(ResidentAcTabHostQueryRejection::Projection)?;
        self.current = Some((
            OwnedTermVisitCursor::new_for_diagnostic_observation(value),
            ResidentAcTabPidObserver::default(),
        ));
        Ok(ResidentAcTabApplicationMastersStep::Pending)
    }
}
