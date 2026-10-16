//! Inet port connect staging and the connected-delivery credit it holds.

use super::*;

// Capacity for one original port delivery obligation across its target wait.
// This is storage credit in the existing delivery FIFO, not live membership.
pub(super) struct PendingPortDeliveryCredit {
    pub(super) reserved: Arc<AtomicUsize>,
    pub(super) armed: bool,
}

impl PendingPortDeliveryCredit {
    pub(super) fn consume(mut self, table: &PortTable) {
        assert!(
            Arc::ptr_eq(&self.reserved, &table.pending_port_delivery_credits),
            "original delivery credit belongs to this exact table queue"
        );
        self.armed = false;
        let previous = self.reserved.fetch_sub(1, Ordering::AcqRel);
        assert!(
            previous > 0,
            "one delivery consumes one admitted queue credit"
        );
    }
}

impl Drop for PendingPortDeliveryCredit {
    fn drop(&mut self) {
        if self.armed {
            let previous = self.reserved.fetch_sub(1, Ordering::AcqRel);
            assert!(
                previous > 0,
                "one canceled delivery releases one queue credit"
            );
        }
    }
}

/// Allocation-complete selected port-owner replacement.
#[doc(hidden)]
#[must_use = "a prepared port connect must commit or release its reservation"]
pub struct PreparedPortConnect {
    pub(super) port_id: u64,
    pub(super) port: DreamPort,
    pub(super) old_owner: DreamPid,
    pub(super) new_owner: DreamPid,
    pub(super) deliver_connected: bool,
    pub(super) delivery_credit: Option<PendingPortDeliveryCredit>,
    pub(super) link: Option<crate::port_id::PreparedSelectedPortLink>,
    pub(super) target_source: Option<dreamvm_bif_inet::PreparedClassicTargetConnect>,
    pub(super) target_profiled: Option<bool>,
    pub(super) profile_activity: Arc<crate::profile_activity::PortActivityToken>,
}

/// Original preadmitted Connected delivery retained until its SEND trace settles.
#[doc(hidden)]
#[must_use = "the original acknowledgement must publish or retire its queue credit"]
pub struct PreparedPortConnectedDelivery {
    port: DreamPort,
    owner: DreamPid,
    credit: PendingPortDeliveryCredit,
}

impl PreparedPortConnectedDelivery {
    /// Publish the exact acknowledgement without allocation.
    ///
    /// # Panics
    /// Panics if called against another table or without its original queue seat.
    pub fn commit(self, table: &mut PortTable) {
        let Self {
            port,
            owner,
            credit,
        } = self;
        credit.consume(table);
        assert!(table.pending_port_deliveries.len() < table.pending_port_deliveries.capacity());
        table
            .pending_port_deliveries
            .push_back(SelectedPortDeliveryEntry::Driver(SelectedPortDelivery {
                port,
                owner,
                binary_mode: false,
                owner_linked: false,
                message: PortMessage::Connected,
            }));
    }

    /// Retire the unchanged acknowledgement and credit after restoring loans.
    ///
    /// # Errors
    /// Returns the original retirement incident.
    pub fn retire(self) -> std::thread::Result<()> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self)))
    }
}

/// One live port-info driver callback retained until its result installs.
#[doc(hidden)]
#[must_use = "a prepared port-info callback must commit or release its reservation"]
pub struct PreparedPortInfoActivity {
    pub(super) profile_activity: Arc<crate::profile_activity::PortActivityToken>,
}

impl PreparedPortInfoActivity {
    /// Record this original callback while retaining its token for separate retirement.
    #[doc(hidden)]
    pub fn activate(&self) -> bool {
        self.profile_activity.activate()
    }

    /// Record the immediate callback after the destination installs.
    pub fn commit(self) -> bool {
        self.profile_activity.activate()
    }
}

struct PreparedPrimitivePortConnectEffect {
    source: dreamvm_bif_inet::PreparedClassicTargetConnect,
    link: crate::port_id::PreparedSelectedPortLink,
    target: DreamPid,
    add_link: bool,
    expected_owner: Option<DreamPid>,
    activity: Arc<crate::profile_activity::PortActivityToken>,
}

impl dreamvm_resources::inet_control::SelectedPrimitivePortConnectEffect
    for PreparedPrimitivePortConnectEffect
{
    fn serve(
        &mut self,
        target: &DreamPid,
        deliveries: &Arc<dreamvm_resources::socket_delivery::SocketDeliveryRegistry>,
    ) -> dreamvm_resources::inet_control::SelectedPrimitivePortConnectOutcome {
        if target != &self.target {
            return dreamvm_resources::inet_control::SelectedPrimitivePortConnectOutcome::default();
        }
        let link = &mut self.link;
        let mut linked = false;
        if !self.source.commit_with_graph(
            deliveries,
            target,
            self.expected_owner.as_ref(),
            |update| link.commit_target_owner(self.add_link, &mut linked, update),
        ) {
            return dreamvm_resources::inet_control::SelectedPrimitivePortConnectOutcome::default();
        }
        let activation =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.activity.activate()));
        let (profiled, incident) = match activation {
            Ok(profiled) => (profiled, None),
            Err(incident) => (self.activity.captured_activation(), Some(incident)),
        };
        dreamvm_resources::inet_control::SelectedPrimitivePortConnectOutcome {
            accepted: true,
            linked,
            profiled,
            incident,
        }
    }
}

/// Original accepted connect receipt and its unexecuted observer source.
#[doc(hidden)]
pub struct SelectedPortConnectCommit {
    linked: bool,
    target_profiled: Option<bool>,
    profile_activity: Arc<crate::profile_activity::PortActivityToken>,
}

impl SelectedPortConnectCommit {
    /// Complete the original observer outside registry and graph guards.
    #[doc(hidden)]
    pub fn finish_callbacks(
        self,
    ) -> dreamvm_resources::inet_control::SelectedPrimitivePortConnectOutcome {
        let Self {
            linked,
            target_profiled,
            profile_activity,
        } = self;
        let mut incident = None;
        let profiled = match target_profiled {
            Some(profiled) => profiled,
            None => match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                profile_activity.activate()
            })) {
                Ok(profiled) => profiled,
                Err(first) => {
                    incident = Some(first);
                    profile_activity.captured_activation()
                }
            },
        };
        if let Err(later) =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(profile_activity)))
        {
            if incident.is_none() {
                incident = Some(later);
            } else if let Err(secondary) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(later)))
            {
                std::mem::forget(secondary);
            }
        }
        dreamvm_resources::inet_control::SelectedPrimitivePortConnectOutcome {
            accepted: true,
            linked,
            profiled,
            incident,
        }
    }
}

impl PreparedPortConnect {
    /// Original target identity retained by this connect.
    #[doc(hidden)]
    #[must_use]
    pub fn target(&self) -> &DreamPid {
        &self.new_owner
    }

    /// Original canonical port retained by this connect.
    #[doc(hidden)]
    #[must_use]
    pub fn port(&self) -> &DreamPort {
        &self.port
    }

    /// Move only the original weak permission and graph credit into the target
    /// signal. The origin retains this same result/acknowledgement token.
    /// # Errors
    /// Returns the original completion producer before source withdrawal if
    /// the exact one-element effect carrier cannot be admitted.
    /// # Panics
    /// Panics if this token has already lent its original target effect.
    #[doc(hidden)]
    pub fn prepare_target_grant(
        &mut self,
        ack: dreamvm_resources::inet_control::SelectedPrimitivePortConnectAck,
    ) -> Result<
        dreamvm_resources::inet_control::SelectedPrimitivePortConnectGrant,
        dreamvm_resources::inet_control::SelectedPrimitivePortConnectAck,
    > {
        let mut seat = Vec::new();
        if seat.try_reserve_exact(1).is_err() || seat.capacity() != 1 {
            return Err(ack);
        }
        let source = self
            .target_source
            .take()
            .expect("one primitive grant borrows its original weak source");
        let link = self
            .link
            .take()
            .expect("one primitive grant borrows its original graph credit");
        seat.push(PreparedPrimitivePortConnectEffect {
            source,
            link,
            target: self.new_owner.clone(),
            add_link: !self.deliver_connected,
            expected_owner: self.deliver_connected.then(|| self.old_owner.clone()),
            activity: Arc::clone(&self.profile_activity),
        });
        let effect: Box<[PreparedPrimitivePortConnectEffect; 1]> = seat
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| unreachable!("one admitted primitive effect seat"));
        Ok(dreamvm_resources::inet_control::SelectedPrimitivePortConnectGrant::new(effect, ack))
    }

    /// Retain the actual target callback profile result for origin publication.
    #[doc(hidden)]
    pub fn finish_target_outcome(
        &mut self,
        outcome: &dreamvm_resources::inet_control::SelectedPrimitivePortConnectOutcome,
    ) {
        if outcome.accepted {
            self.target_profiled = Some(outcome.profiled);
        }
    }

    /// Publish only the original bang acknowledgement after target acceptance.
    /// The source token stays in its task until postlease retirement.
    ///
    /// # Panics
    /// Panics if the original target has not accepted this effect.
    #[doc(hidden)]
    pub fn finish_target_publication(&mut self, table: &mut PortTable) -> bool {
        let profiled = self
            .target_profiled
            .expect("original target accepted before caller publication");
        if self.deliver_connected {
            self.delivery_credit
                .take()
                .expect("original bang retains its queue credit")
                .consume(table);
            debug_assert!(
                table.pending_port_deliveries.len() < table.pending_port_deliveries.capacity()
            );
            table
                .pending_port_deliveries
                .push_back(SelectedPortDeliveryEntry::Driver(SelectedPortDelivery {
                    port: self.port.clone(),
                    owner: self.old_owner.clone(),
                    binary_mode: false,
                    owner_linked: false,
                    message: PortMessage::Connected,
                }));
            self.deliver_connected = false;
        }
        profiled
    }

    /// Move the original Connected acknowledgement after its owner effect.
    ///
    /// # Panics
    /// Panics if the original target has not accepted or its credit was consumed.
    #[doc(hidden)]
    pub fn take_connected_delivery(&mut self) -> Option<PreparedPortConnectedDelivery> {
        assert!(
            self.target_profiled.is_some(),
            "accepted owner effect precedes ACK handoff"
        );
        if !std::mem::take(&mut self.deliver_connected) {
            return None;
        }
        Some(PreparedPortConnectedDelivery {
            port: self.port.clone(),
            owner: self.old_owner.clone(),
            credit: self
                .delivery_credit
                .take()
                .expect("original Connected queue credit"),
        })
    }

    /// Commit the original bang on its port home without a target link.
    /// The original token and acknowledgement credit remain retained until
    /// publication and postlease retirement.
    ///
    /// # Panics
    /// Panics if called for a BIF connect, against another table, or after its
    /// original graph or acknowledgement credit was consumed.
    #[doc(hidden)]
    pub fn commit_bang_at_home(
        &mut self,
        table: &mut PortTable,
    ) -> dreamvm_resources::inet_control::SelectedPrimitivePortConnectOutcome {
        let Some(committed) = self.commit_bang_canonical(table) else {
            return dreamvm_resources::inet_control::SelectedPrimitivePortConnectOutcome::default();
        };
        let outcome = committed.finish_callbacks();
        self.finish_target_outcome(&outcome);
        outcome
    }

    /// Commit only the original bang owner graph under the trace/Live fence.
    /// The existing receipt retains the same profile callback for offguard finish.
    ///
    /// # Panics
    /// Panics if this is not the original bang or its queue/graph credit was consumed.
    #[doc(hidden)]
    pub fn commit_bang_canonical(
        &mut self,
        table: &mut PortTable,
    ) -> Option<SelectedPortConnectCommit> {
        assert!(
            self.deliver_connected,
            "bang retains its original acknowledgement"
        );
        let credit = self
            .delivery_credit
            .as_ref()
            .expect("original bang acknowledgement credit");
        assert!(
            Arc::ptr_eq(&credit.reserved, &table.pending_port_delivery_credits),
            "original bang executes on its exact table queue",
        );
        let link = self.link.as_mut().expect("original bang graph credit");
        let accepted = if let Some(ClassicPortSeat::Live { resource, .. }) =
            table.classic_ports.get(&self.port_id)
        {
            resource.connect_bang_with_graph(&self.new_owner, &self.old_owner, |update| {
                link.commit_target_owner(false, &mut false, update)
            })
        } else {
            // Non-classic drivers retain their connected PID in this exact
            // Home table. Bang connect changes that owner without adding a link.
            link.commit_target_owner(false, &mut false, &mut || {
                if table.owner_snapshot(&self.port).ok().flatten().as_ref() != Some(&self.old_owner)
                {
                    return false;
                }
                if let Some(port) = table.ports.get_mut(&self.port_id) {
                    port.connect(self.new_owner.clone());
                } else if let Some((_, _, owner)) = table.ram_files.get_mut(&self.port_id) {
                    *owner = self.new_owner.clone();
                } else if let Some((_, _, owner, ..)) = table.inet_drivers.get_mut(&self.port_id) {
                    *owner = self.new_owner.clone();
                } else if let Some((_, _, owner, _)) = table.ip_tracers.get_mut(&self.port_id) {
                    *owner = self.new_owner.clone();
                } else {
                    return false;
                }
                true
            })
        };
        if !accepted {
            return None;
        }
        Some(SelectedPortConnectCommit {
            linked: false,
            target_profiled: None,
            profile_activity: Arc::clone(&self.profile_activity),
        })
    }

    /// Whether this original connect must be served at its proposed target.
    #[doc(hidden)]
    #[must_use]
    pub fn requires_target_service(&self) -> bool {
        self.target_source.is_some() && !self.deliver_connected
    }

    /// Replace the exact validated owner after the caller's terminal installs.
    /// Returns whether this callback captured a runnable-port profile edge.
    /// # Errors
    /// Returns the original dormant token if the classic provider closed or
    /// its exact delivery registration disappeared before owner publication.
    ///
    /// # Panics
    /// Panics if a prepared bang loses its original queue credit or commits
    /// against another table. Profile observers may also panic during activation.
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the original prepared token without another allocation"
    )]
    pub fn commit(self, table: &mut PortTable) -> Result<bool, Self> {
        let outcome = self.commit_canonical(table)?.finish_callbacks();
        if let Some(incident) = outcome.incident {
            std::panic::resume_unwind(incident);
        }
        Ok(outcome.profiled)
    }

    /// Commit only the original owner/link graph and acknowledgement.
    /// Original observer ownership remains in the returned receipt.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal preserves the original prepared connect"
    )]
    pub fn commit_canonical(
        self,
        table: &mut PortTable,
    ) -> Result<SelectedPortConnectCommit, Self> {
        if self.target_profiled.is_none()
            && let Some(ClassicPortSeat::Live { resource, .. }) =
                table.classic_ports.get(&self.port_id)
            && !resource.connect_owner(&self.new_owner)
        {
            return Err(self);
        }
        let Self {
            port_id,
            port,
            old_owner,
            new_owner,
            deliver_connected,
            delivery_credit,
            link,
            target_source: _,
            target_profiled,
            profile_activity,
        } = self;

        if target_profiled.is_some() {
            // Original target already committed owner and graph.
        } else if let Some(port) = table.ports.get_mut(&port_id) {
            port.connect(new_owner);
        } else if let Some((_, _, owner)) = table.ram_files.get_mut(&port_id) {
            *owner = new_owner;
        } else if let Some((_, _, owner, ..)) = table.inet_drivers.get_mut(&port_id) {
            *owner = new_owner;
        } else if let Some((_, _, owner, _)) = table.ip_tracers.get_mut(&port_id) {
            *owner = new_owner;
        } else if matches!(
            table.classic_ports.get(&port_id),
            Some(ClassicPortSeat::Live { .. })
        ) {
            // The same canonical resource owner committed above.
        } else {
            unreachable!("a prepared port connect retains one live table slot");
        }
        let linked = if let Some(link) = link
            && target_profiled.is_none()
            && !deliver_connected
        {
            link.commit()
        } else {
            false
        };
        if deliver_connected {
            delivery_credit
                .expect("original bang retains its queue credit")
                .consume(table);
            debug_assert!(
                table.pending_port_deliveries.len() < table.pending_port_deliveries.capacity()
            );
            table
                .pending_port_deliveries
                .push_back(SelectedPortDeliveryEntry::Driver(SelectedPortDelivery {
                    port,
                    owner: old_owner,
                    binary_mode: false,
                    owner_linked: false,
                    message: PortMessage::Connected,
                }));
        }
        Ok(SelectedPortConnectCommit {
            linked,
            target_profiled,
            profile_activity,
        })
    }
}
