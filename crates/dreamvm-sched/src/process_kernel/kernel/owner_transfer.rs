//! Offline and online owner transfer.

use crate::process_kernel::*;

impl ProcessKernel {
    /// Withdraw one complete ordinary BEAM owner after admitting all source
    /// inverse and transport storage. Explicit bindings must request the exact
    /// destination; ordinary evacuation continues to select unbound owners.
    /// No worker lease leaves this home.
    #[cfg(feature = "beam")]
    fn begin_resident_owner_transfer(
        &mut self,
        home: &mut crate::offline_evacuation::MigrationHome,
        pid: DreamPid,
        destination: usize,
        halt: &crate::environment::SharedHaltCell,
    ) -> Result<bool, ()> {
        use crate::offline_evacuation::{
            MigrationEnvelope, MigrationOffer, SourceMigration, SourceMigrationPhase,
            SourceReseatProof,
        };
        if home.source.is_some() {
            return Ok(false);
        }
        if self
            .with_resident(&pid, |process| {
                process
                    .generation_claim()
                    .expect("a published migration source retains its claim")
                    .route_epoch()
                    .get()
                    == u32::MAX
            })
            .ok_or(())?
        {
            // Exhaustion seals Closing. Select the existing terminal while
            // its complete body is still seated so ordinary owner-exit
            // cleanup can publish Dead and release its admission.
            match self.select_resident_exit(&pid, ExitReason::SystemLimit) {
                Ok(ResidentTerminalStart::Ready(selected)) => {
                    self.finish_selected_resident_terminal(selected);
                }
                Ok(ResidentTerminalStart::Prepared(prepared)) => {
                    self.finish_prepared_selected_resident_terminal(prepared);
                }
                Ok(ResidentTerminalStart::Deferred | ResidentTerminalStart::Missing) => {}
                Err(
                    ResidentTerminalPrepareError::CleanupAllocation
                    | ResidentTerminalPrepareError::Resident(
                        ResidentSeatError::Allocation | ResidentSeatError::RecoveryPending,
                    ),
                ) => return Err(()),
                Err(error) => {
                    panic!("exhausted migration source lost terminal authority: {error:?}")
                }
            }
            return Ok(true);
        }
        if self
            .with_resident(
                &pid,
                dreamvm_process::Process::has_selected_receive_trace_holder,
            )
            .unwrap_or(false)
        {
            // Do not prepare arrival/timer withdrawal while this home still
            // owns the receiver's admitted trace batch. General Service can
            // settle it locally before the original nomination retries.
            return Err(());
        }
        let directory = self.state.pid_directory_handle();
        let sender = home.routes.get(destination).ok_or(())?.sender.clone();
        let wake = Arc::clone(&home.routes.get(destination).ok_or(())?.wake);
        let doorbell = Arc::clone(&home.routes.get(destination).ok_or(())?.doorbell);
        let batch = dreamvm_resources::cross_sched::PreparedOwnedBatch::try_with_capacity(1)
            .map_err(|_| ())?;
        let reply = home.prepare_reply()?;
        if !self.publish_dist_outbox_before_owner_transfer() {
            return Err(());
        }
        let ingress = self
            .with_resident(&pid, |process| {
                process
                    .generation_claim()
                    .expect("a published migration source retains its claim")
                    .open_arrival_ingress()
            })
            .ok_or(())?
            .map_err(|_| ())?;
        let fence = self
            .residents
            .with_resident_mut(&pid, |process| {
                self.state
                    .prepare_owner_transfer_timer_cancellations(process)?;
                let claim = process.take_arrival_owner_claim();
                let fence = ingress.prepare_owner_transfer(claim.as_ref());
                if let Some(claim) = claim {
                    process.restore_arrival_owner_claim(claim);
                }
                fence
            })
            .map_err(|_| ())?
            .ok_or(())??;
        let storage = self
            .residents
            .prepare_migration_body_owner_storage(&pid, self.state.term_domain_lease())
            .map_err(|_| ())?;
        let (source, body) = self.residents.withdraw_migration(&pid).map_err(|_| ())?;
        // Withdrawal and this observation occur without any callback or Store
        // mutation between them, so they name the same original placeholder.
        let origin = self
            .residents
            .prepare_migration_pending_origin(&source)
            .expect("an exact withdrawal retains its original pending origin");
        let membership = source.membership();
        let prepared = self.residents.prepare_migration_body_owner_transfer(
            &source,
            body,
            storage,
            self.state.term_domain_lease(),
            |parts, admission| {
                admit_beam_owner_transfer_inventory(
                    &self.state,
                    &self.host_attachments,
                    &self.fibers,
                    parts,
                    admission,
                )
            },
        );
        let (flight, inverse) = match prepared {
            Ok(prepared) => prepared,
            Err((error, body, storage)) => {
                tracing::debug!(
                    ?error,
                    "owner transfer preparation retained the original body"
                );
                home.source = Some(SourceMigration {
                    seat: Some(source),
                    phase: SourceMigrationPhase::Reseat {
                        body,
                        proof: SourceReseatProof::Unstarted { fence },
                    },
                });
                drop(storage);
                return Err(());
            }
        };
        // All owning values stay outside the halt mutex until admission. A
        // rejected halt boundary leaves the exact sealed flight unstarted.
        let mut fence = Some(fence);
        let mut flight = Some(flight);
        let mut origin = Some(origin);
        let mut reply = Some(reply);
        let mut batch = Some(batch);
        let mut publication = None;
        home.source = Some(SourceMigration {
            seat: Some(source),
            phase: SourceMigrationPhase::Awaiting(inverse),
        });
        let admitted = halt.admit_owner_handoff(|| {
            let migration = match directory.begin_owner_migration(
                flight
                    .as_mut()
                    .expect("the original flight retains its generation")
                    .generation_claim_mut(),
                &pid,
                destination,
                fence.take().expect("the original fence is admitted once"),
            ) {
                Ok(migration) => migration,
                Err((error, retained)) => {
                    assert_ne!(
                        error,
                        dreamvm_process::PidMigrationError::RouteEpochExhausted,
                        "the seated source claim is checked before withdrawal"
                    );
                    fence = Some(retained);
                    return false;
                }
            };
            let mut prepared = batch
                .take()
                .expect("the original offer storage is admitted once");
            prepared.push_prepared(MigrationEnvelope::Offer(MigrationOffer {
                flight: flight.take().expect("the original flight is admitted once"),
                migration,
                membership,
                origin: origin
                    .take()
                    .expect("the original pending origin is admitted once"),
                reply: reply
                    .take()
                    .expect("the original reply storage is admitted once"),
            }));
            if let Some(router) = &self.host_op_router {
                router.activity.record(router.home);
            }
            publication = Some(sender.commit_prepared(prepared));
            true
        });
        if admitted != Some(true) {
            let source = home
                .source
                .take()
                .expect("unpublished custody retains its source");
            let SourceMigrationPhase::Awaiting(inverse) = source.phase else {
                unreachable!("unpublished custody retains its original inverse")
            };
            home.source = Some(SourceMigration {
                seat: source.seat,
                phase: SourceMigrationPhase::Restore {
                    custody: crate::resident_store::ResidentBodyOwnerRefusedCustody::Transfer(
                        flight.take().expect("refusal retains the original flight"),
                    ),
                    inverse,
                    proof: SourceReseatProof::Unstarted {
                        fence: fence.take().expect("refusal retains the original fence"),
                    },
                },
            });
            return Err(());
        }
        match publication.expect("an admitted movement retains its queue outcome") {
            Ok(()) => {
                doorbell.ring();
                wake.notify_one();
                Ok(true)
            }
            Err(mut batch) => {
                let Some(MigrationEnvelope::Offer(offer)) = batch.pop_prepared() else {
                    unreachable!("the original offer batch retains exactly one offer")
                };
                let source = home
                    .source
                    .take()
                    .expect("the offer retains source inverse custody");
                let SourceMigrationPhase::Awaiting(inverse) = source.phase else {
                    unreachable!("an unpublished offer retains its original inverse")
                };
                home.source = Some(SourceMigration {
                    seat: source.seat,
                    phase: SourceMigrationPhase::Restore {
                        custody: crate::resident_store::ResidentBodyOwnerRefusedCustody::Transfer(
                            offer.flight,
                        ),
                        inverse,
                        proof: SourceReseatProof::Moving(offer.migration),
                    },
                });
                Err(())
            }
        }
    }

    #[cfg(feature = "beam")]
    fn advance_offline_source_transfer(
        &mut self,
        home: &mut crate::offline_evacuation::MigrationHome,
    ) -> bool {
        use crate::offline_evacuation::{SourceMigrationPhase, SourceReseatProof};
        let Some(mut source) = home.source.take() else {
            return false;
        };
        match source.phase {
            SourceMigrationPhase::Awaiting(inverse) => {
                source.phase = SourceMigrationPhase::Awaiting(inverse);
                home.source = Some(source);
                false
            }
            SourceMigrationPhase::CommitAck { ack, inverse } => {
                let seat = source
                    .seat
                    .take()
                    .expect("an ACK retains its exact source placeholder");
                match self.residents.commit_migration(seat, ack) {
                    Ok(()) => {
                        drop(inverse);
                        true
                    }
                    Err((_error, seat, ack)) => {
                        source.seat = Some(seat);
                        source.phase = SourceMigrationPhase::CommitAck { ack, inverse };
                        home.source = Some(source);
                        false
                    }
                }
            }
            SourceMigrationPhase::Restore {
                custody,
                inverse,
                proof,
            } => match custody.into_original_transfer(self.state.term_domain_lease()) {
                Ok(flight) => match flight
                    .restore_owner_transfer_to_source(self.state.term_domain_lease(), inverse)
                {
                    Ok(body) => {
                        source.phase = SourceMigrationPhase::Reseat { body, proof };
                        home.source = Some(source);
                        true
                    }
                    Err((error, custody, inverse)) => {
                        tracing::debug!(?error, "source owner restore retained original custody");
                        source.phase = SourceMigrationPhase::Restore {
                            custody,
                            inverse,
                            proof,
                        };
                        home.source = Some(source);
                        false
                    }
                },
                Err((_error, custody)) => {
                    source.phase = SourceMigrationPhase::Restore {
                        custody,
                        inverse,
                        proof,
                    };
                    home.source = Some(source);
                    false
                }
            },
            SourceMigrationPhase::Reseat { body, proof } => {
                let seat = source
                    .seat
                    .take()
                    .expect("source refill retains its original placeholder");
                match proof {
                    SourceReseatProof::Unstarted { fence } => {
                        match self.residents.abort_prepared_migration(seat, body) {
                            Ok(()) => {
                                drop(fence);
                                true
                            }
                            Err((_error, seat, body)) => {
                                source.seat = Some(seat);
                                source.phase = SourceMigrationPhase::Reseat {
                                    body,
                                    proof: SourceReseatProof::Unstarted { fence },
                                };
                                home.source = Some(source);
                                false
                            }
                        }
                    }
                    SourceReseatProof::Moving(mut migration) => {
                        let installed = match migration.prepare_source_restoration() {
                            Ok(restoration) => {
                                match self.residents.restore_migration_gated(
                                    seat,
                                    body,
                                    &restoration,
                                ) {
                                    Ok(restored) => {
                                        restoration.publish();
                                        Ok(restored)
                                    }
                                    Err((_error, seat, body)) => Err((seat, body)),
                                }
                            }
                            Err(_) => Err((seat, body)),
                        };
                        match installed {
                            Ok(restoration) => {
                                source.phase = SourceMigrationPhase::FinishArrival {
                                    restoration,
                                    migration,
                                };
                                home.source = Some(source);
                                true
                            }
                            Err((seat, body)) => {
                                source.seat = Some(seat);
                                source.phase = SourceMigrationPhase::Reseat {
                                    body,
                                    proof: SourceReseatProof::Moving(migration),
                                };
                                home.source = Some(source);
                                false
                            }
                        }
                    }
                }
            }
            SourceMigrationPhase::FinishArrival {
                restoration,
                mut migration,
            } => {
                match self
                    .residents
                    .finish_migration_restoration(restoration, &mut migration)
                {
                    Ok(()) => true,
                    Err((_error, restoration)) => {
                        source.phase = SourceMigrationPhase::FinishArrival {
                            restoration,
                            migration,
                        };
                        home.source = Some(source);
                        false
                    }
                }
            }
        }
    }

    #[cfg(feature = "beam")]
    fn drain_offline_migration_lane(
        &mut self,
        home: &mut crate::offline_evacuation::MigrationHome,
    ) -> bool {
        use crate::offline_evacuation::{
            MigrationEnvelope, SourceMigration, SourceMigrationPhase, SourceReseatProof,
            TargetMigration,
        };
        let mut progressed = false;
        for _ in 0..64 {
            let Some(entry) = home.receiver.take_front() else {
                break;
            };
            match entry {
                MigrationEnvelope::Offer(offer) => {
                    if home.target.is_some() {
                        home.receiver.restore_front(MigrationEnvelope::Offer(offer));
                        break;
                    }
                    home.target = Some(TargetMigration::Offer(offer));
                    progressed = true;
                }
                entry => {
                    let Some(source) = home.source.take() else {
                        home.receiver.restore_front(entry);
                        break;
                    };
                    let SourceMigrationPhase::Awaiting(inverse) = source.phase else {
                        home.source = Some(source);
                        home.receiver.restore_front(entry);
                        break;
                    };
                    let phase = match entry {
                        MigrationEnvelope::Installed(ack) => {
                            SourceMigrationPhase::CommitAck { ack, inverse }
                        }
                        MigrationEnvelope::Refused { flight, migration } => {
                            SourceMigrationPhase::Restore {
                                custody:
                                    crate::resident_store::ResidentBodyOwnerRefusedCustody::Transfer(
                                        flight,
                                    ),
                                inverse,
                                proof: SourceReseatProof::Moving(migration),
                            }
                        }
                        MigrationEnvelope::Offer(_) => {
                            unreachable!("offers retain their target custody")
                        }
                    };
                    home.source = Some(SourceMigration {
                        seat: source.seat,
                        phase,
                    });
                    progressed = true;
                }
            }
        }
        progressed
    }

    #[cfg(feature = "beam")]
    fn advance_offline_target_transfer(
        &mut self,
        home: &mut crate::offline_evacuation::MigrationHome,
    ) -> bool {
        use crate::offline_evacuation::{MigrationEnvelope, TargetMigration};
        let Some(target) = home.target.take() else {
            return false;
        };
        match target {
            TargetMigration::Reply(reply) => match reply.retry(
                self.host_op_router
                    .as_ref()
                    .map(|router| router.activity.as_ref()),
                home.home,
            ) {
                Ok(()) => true,
                Err(reply) => {
                    home.target = Some(TargetMigration::Reply(reply));
                    false
                }
            },
            TargetMigration::Undo {
                custody,
                migration,
                reply,
            } => match custody.into_original_transfer(self.state.term_domain_lease()) {
                Ok(flight) => {
                    match reply.complete(
                        MigrationEnvelope::Refused { flight, migration },
                        self.host_op_router
                            .as_ref()
                            .map(|router| router.activity.as_ref()),
                        home.home,
                    ) {
                        Ok(()) => true,
                        Err(reply) => {
                            home.target = Some(TargetMigration::Reply(reply));
                            false
                        }
                    }
                }
                Err((_error, custody)) => {
                    home.target = Some(TargetMigration::Undo {
                        custody,
                        migration,
                        reply,
                    });
                    false
                }
            },
            TargetMigration::FinishArrival {
                installation,
                mut migration,
                reply,
            } => {
                match self
                    .residents
                    .finish_migration_installation(installation, &mut migration)
                {
                    Ok(ack) => match reply.complete(
                        MigrationEnvelope::Installed(ack),
                        self.host_op_router
                            .as_ref()
                            .map(|router| router.activity.as_ref()),
                        home.home,
                    ) {
                        Ok(()) => true,
                        Err(reply) => {
                            home.target = Some(TargetMigration::Reply(reply));
                            false
                        }
                    },
                    Err((_error, installation)) => {
                        home.target = Some(TargetMigration::FinishArrival {
                            installation,
                            migration,
                            reply,
                        });
                        false
                    }
                }
            }
            TargetMigration::Offer(offer) => {
                let crate::offline_evacuation::MigrationOffer {
                    flight,
                    mut migration,
                    membership,
                    origin,
                    reply,
                } = offer;
                let installed = match migration.prepare_activation() {
                    Ok(activation) => {
                        match self.residents.prepare_migration_flight_seat(
                            &activation,
                            &flight,
                            membership,
                        ) {
                            Ok(seat) => {
                                match seat.restore_and_install(
                                    flight,
                                    self.state.term_domain_lease(),
                                    &origin,
                                    activation,
                                ) {
                                    Ok(installation) => Ok(installation),
                                    Err((error, custody, activation)) => {
                                        tracing::debug!(
                                            ?error,
                                            "target owner restore retained original custody"
                                        );
                                        drop(activation);
                                        Err(custody)
                                    }
                                }
                            }
                            Err(_) => {
                                drop(activation);
                                Err(crate::resident_store::ResidentBodyOwnerRefusedCustody::Transfer(flight))
                            }
                        }
                    }
                    Err(_) => Err(
                        crate::resident_store::ResidentBodyOwnerRefusedCustody::Transfer(flight),
                    ),
                };
                home.target = Some(match installed {
                    Ok(installation) => TargetMigration::FinishArrival {
                        installation,
                        migration,
                        reply,
                    },
                    Err(custody) => TargetMigration::Undo {
                        custody,
                        migration,
                        reply,
                    },
                });
                true
            }
        }
    }

    /// Drive original owner-transfer custody outside every execution lease.
    #[cfg(feature = "beam")]
    pub(crate) fn service_offline_owner_transfers(
        &mut self,
        allow_new_withdrawal: bool,
        halt: &crate::environment::SharedHaltCell,
    ) {
        let Some(mut home) = self.migration_home.take() else {
            return;
        };
        self.service_migration_home(&mut home, allow_new_withdrawal, halt);
        self.migration_home = Some(home);
    }

    // Keep the transfer frame out of the ordinary path without a migration home.
    #[cfg(feature = "beam")]
    #[inline(never)]
    fn service_migration_home(
        &mut self,
        home: &mut crate::offline_evacuation::MigrationHome,
        allow_new_withdrawal: bool,
        halt: &crate::environment::SharedHaltCell,
    ) {
        for _ in 0..4 {
            let progressed = self.drain_offline_migration_lane(home)
                | self.advance_offline_target_transfer(home)
                | self.advance_offline_source_transfer(home);
            if !progressed {
                break;
            }
        }
        let online = self
            .vm_registries
            .as_ref()
            .map(|vm| vm.online_schedulers.load(Ordering::Acquire))
            .unwrap_or(1);
        if halt.is_pending() {
            // Halt cancels unstarted handoffs. These nominations own only PID
            // transport; the original bodies remain under ordinary shutdown.
            // A temporary trace pause retains requests instead.
            home.binding_nominations.clear();
        }
        if allow_new_withdrawal
            && home.source.is_none()
            && let Some(pid) = home.binding_nominations.pop_front()
        {
            match self.residents.binding_migration_destination(&pid) {
                Ok(Some(destination)) => {
                    let retry = self
                        .begin_resident_owner_transfer(home, pid.clone(), destination, halt)
                        .is_err();
                    // A pre-withdrawal refusal leaves no source custody. Its
                    // reserved FIFO slot retains the original nomination.
                    if retry && home.source.is_none() {
                        home.binding_nominations.push_front(pid);
                    }
                }
                Err(_) => home.binding_nominations.push_front(pid),
                Ok(None) => {} // The original process already closed or settled.
            }
        }
        if allow_new_withdrawal
            && self.online_transitions.is_some()
            && home.home >= online
            && home.source.is_none()
            && let Ok(Some(pid)) = self.residents.migration_candidate()
        {
            let _ = self.begin_resident_owner_transfer(home, pid, 0, halt);
        }
        if !home.has_pending_custody()
            && let Some(transitions) = self.online_transitions.clone()
            && let Some(request) = transitions.home_request(home.home)
        {
            let ready = home.home < request.target()
                || matches!(self.residents.migration_candidate(), Ok(None));
            if ready && self.publish_dist_outbox_before_owner_transfer() {
                let _ = transitions.acknowledge_home(home.home, request);
            }
        }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn has_pending_owner_transfer(&self) -> bool {
        self.migration_home
            .as_ref()
            .is_some_and(|home| home.has_pending_custody())
            || self.retained_spawn_child_request.is_some()
            || self
                .online_transitions
                .as_ref()
                .is_some_and(|owner| owner.has_pending_request())
            || (self.online_transitions.is_some()
                && self.vm_registries.as_ref().is_some_and(|vm| {
                    self.residents.home() >= vm.online_schedulers.load(Ordering::Acquire)
                })
                && matches!(
                    self.residents.migration_candidate(),
                    Ok(Some(_)) | Err(crate::resident_store::ResidentSeatError::RecoveryPending)
                ))
    }

    #[cfg(feature = "beam")]
    pub(crate) fn install_migration_home(
        &mut self,
        home: Box<crate::offline_evacuation::MigrationHome>,
    ) {
        self.migration_home = Some(home);
    }

    #[cfg(feature = "beam")]
    pub(crate) fn install_online_transitions(
        &mut self,
        transitions: Arc<crate::offline_evacuation::SchedulerOnlineTransitions>,
    ) {
        self.online_transitions = Some(transitions);
    }
}
