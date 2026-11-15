//! Port open: identity reservation, unpublished host objects, and the commit that publishes them.

use super::*;

/// Reserved identity and table slot for one selected lexical `open_port/2`.
///
/// The port identity is available to the upper process-term transaction before
/// any child, descriptor wrapper, listener, or in-VM driver becomes live. The
/// guard keeps the exact table borrowed between reservation and host
/// preparation, so the reserved slot cannot be consumed by an interleaving
/// open.
#[doc(hidden)]
#[must_use = "a prepared port-open identity must prepare or release its table borrow"]
pub struct PreparedPortOpenIdentity<'table> {
    pub(super) table: &'table mut PortTable,
    pub(super) port: DreamPort,
    pub(super) owner: DreamPid,
    pub(super) target: crate::ResidentPortOpen,
    pub(super) live_reservation: SelectedPortLiveReservation,
    pub(super) slot_credit: Option<SelectedPortOpenSlotCredit>,
}

/// Host-complete but unpublished selected port open.
///
/// Construction may spawn a child or bind a listener, but this carrier is
/// created only after the upper frame has prepared the exact destination and
/// lexical continuation. Commit only inserts into a pre-reserved table slot.
#[doc(hidden)]
#[must_use = "a host-complete port open must commit or retire unpublished"]
pub struct PreparedPortOpenCommit<'table> {
    pub(super) table: &'table mut PortTable,
    port: DreamPort,
    owner: DreamPid,
    slot: PreparedPortOpenSlot,
    live_reservation: SelectedPortLiveReservation,
    slot_credit: Option<SelectedPortOpenSlotCredit>,
}

// Keep the unpublished host object inline: open preparation returns typed
// host failures, and boxing would add an allocation after host construction
// before the pre-reserved, allocation-free table publication.
#[allow(clippy::large_enum_variant)]
enum PreparedPortOpenSlot {
    Os(Port),
    Ram(RamFilePort),
    Inet(InetDriverPort),
    Tracer { tracer: IpTracerPort, name: String },
}

pub(super) struct SelectedPortOpenSlotCredit {
    counts: Arc<[CacheAligned<AtomicUsize>; 4]>,
    kind: SelectedPortSlotKind,
}

impl Drop for SelectedPortOpenSlotCredit {
    fn drop(&mut self) {
        let old = self.counts[self.kind as usize].fetch_sub(1, Ordering::AcqRel);
        assert!(old > 0, "an original open slot credit retires once");
    }
}

/// The original unpublished open reservation without a table loan.
#[doc(hidden)]
#[must_use = "the original open reservation must prepare or retire"]
pub struct DetachedPreparedPortOpenIdentity {
    table_identity: Arc<Notify>,
    port: DreamPort,
    owner: DreamPid,
    target: crate::ResidentPortOpen,
    live_reservation: SelectedPortLiveReservation,
    slot_credit: SelectedPortOpenSlotCredit,
}

/// The original host-complete unpublished open, retained across callbacks.
#[doc(hidden)]
#[must_use = "the original completed open must publish or retire offloan"]
pub struct DetachedPreparedPortOpenCommit {
    table_identity: Arc<Notify>,
    port: DreamPort,
    owner: DreamPid,
    slot: PreparedPortOpenSlot,
    live_reservation: SelectedPortLiveReservation,
    slot_credit: SelectedPortOpenSlotCredit,
}

impl DetachedPreparedPortOpenIdentity {
    /// Borrow the original reserved Port identity.
    #[must_use]
    pub fn port(&self) -> &DreamPort {
        &self.port
    }

    /// Rejoin the exact original table before the once-only host effect.
    /// # Errors
    /// Returns this unchanged reservation when the supplied table is foreign.
    #[allow(
        clippy::result_large_err,
        reason = "refusal returns the original reservation"
    )]
    pub fn attach(self, table: &mut PortTable) -> Result<PreparedPortOpenIdentity<'_>, Self> {
        if !Arc::ptr_eq(&self.table_identity, &table.data_notify)
            || !Arc::ptr_eq(&self.slot_credit.counts, &table.open_slot_credits)
            || self.port.local_parts(&table.identity_domain).is_none()
        {
            return Err(self);
        }
        Ok(PreparedPortOpenIdentity {
            table,
            port: self.port,
            owner: self.owner,
            target: self.target,
            live_reservation: self.live_reservation,
            slot_credit: Some(self.slot_credit),
        })
    }
}

impl DetachedPreparedPortOpenCommit {
    /// Rejoin the exact original table for allocation-free publication.
    /// # Errors
    /// Returns this unchanged completed source when the table is foreign.
    #[allow(
        clippy::result_large_err,
        reason = "refusal returns the original completed source"
    )]
    pub fn attach(self, table: &mut PortTable) -> Result<PreparedPortOpenCommit<'_>, Self> {
        if !Arc::ptr_eq(&self.table_identity, &table.data_notify)
            || !Arc::ptr_eq(&self.slot_credit.counts, &table.open_slot_credits)
            || self.port.local_parts(&table.identity_domain).is_none()
        {
            return Err(self);
        }
        Ok(PreparedPortOpenCommit {
            table,
            port: self.port,
            owner: self.owner,
            slot: self.slot,
            live_reservation: self.live_reservation,
            slot_credit: Some(self.slot_credit),
        })
    }
}

impl<'table> PreparedPortOpenIdentity<'table> {
    /// Move the same reservation out of its table loan for callback parking.
    pub fn detach(self) -> DetachedPreparedPortOpenIdentity {
        let Self {
            table,
            port,
            owner,
            target,
            live_reservation,
            slot_credit,
        } = self;
        let slot_credit = slot_credit.unwrap_or_else(|| {
            let kind = match &target {
                crate::ResidentPortOpen::Spawn(_)
                | crate::ResidentPortOpen::FileDescriptor { .. }
                | crate::ResidentPortOpen::FileTracer { .. } => SelectedPortSlotKind::Os,
                crate::ResidentPortOpen::RamFile { .. } => SelectedPortSlotKind::Ram,
                crate::ResidentPortOpen::InetDriver { .. } => SelectedPortSlotKind::Inet,
                crate::ResidentPortOpen::IpTracer { .. } => SelectedPortSlotKind::Tracer,
            };
            table.open_slot_credits[kind as usize].fetch_add(1, Ordering::AcqRel);
            SelectedPortOpenSlotCredit {
                counts: Arc::clone(&table.open_slot_credits),
                kind,
            }
        });
        DetachedPreparedPortOpenIdentity {
            table_identity: Arc::clone(&table.data_notify),
            port,
            owner,
            target,
            live_reservation,
            slot_credit,
        }
    }

    /// Borrow the same original table for prepublication trace admission.
    /// The original unpublished Port must remain unpublished through this loan.
    #[doc(hidden)]
    pub fn table_for_traces(&mut self) -> &mut PortTable {
        &mut *self.table
    }

    /// Borrow the original driver name before host effects or Live publication.
    #[doc(hidden)]
    #[must_use]
    pub fn trace_driver_name(&self) -> &str {
        match &self.target {
            crate::ResidentPortOpen::Spawn(config)
            | crate::ResidentPortOpen::FileDescriptor { config, .. }
            | crate::ResidentPortOpen::FileTracer { config, .. } => config.port_name(),
            crate::ResidentPortOpen::RamFile { name, .. }
            | crate::ResidentPortOpen::InetDriver { name, .. }
            | crate::ResidentPortOpen::IpTracer { name, .. } => name,
        }
    }

    /// Borrow the fresh VM identity before any host or table-visible effect.
    pub fn port(&self) -> &DreamPort {
        &self.port
    }

    /// Prepare the host-side port object without publishing the table slot.
    ///
    /// The upper frame calls this only after it has built the destination term
    /// and armed the exact lexical continuation. Failure drops every
    /// unpublished host resource and leaves the table unchanged.
    ///
    /// # Errors
    ///
    /// Reports the host open, spawn, descriptor setup, or listener failure as
    /// a typed port-open error. No live table slot is published on refusal.
    pub fn prepare_host(
        self,
        handle: &tokio::runtime::Handle,
    ) -> Result<PreparedPortOpenCommit<'table>, crate::ResidentPortOpenError> {
        use crate::ResidentPortOpen::{
            FileDescriptor, FileTracer, InetDriver, IpTracer, RamFile, Spawn,
        };

        let Self {
            table,
            port,
            owner,
            target,
            live_reservation,
            slot_credit,
        } = self;
        let slot = match target {
            Spawn(config) => {
                let signals = PortDeliverySignals::shared(
                    Arc::clone(&table.data_notify),
                    Arc::clone(&table.pending_messages),
                    Arc::clone(&table.io_accounting),
                );
                let signals = signals.with_profile_activity(Arc::clone(&table.profile_activity));
                let mut port_object = Port::spawn_with_pending_counter(
                    &config,
                    port.clone(),
                    owner.clone(),
                    handle,
                    signals,
                    &table.environment,
                )
                .map_err(Self::map_open_io)?;
                port_object.bind_profile_activity(Arc::clone(&table.profile_activity));
                PreparedPortOpenSlot::Os(port_object)
            }
            FileTracer { config, spec } => {
                let signals = PortDeliverySignals::shared(
                    Arc::clone(&table.data_notify),
                    Arc::clone(&table.pending_messages),
                    Arc::clone(&table.io_accounting),
                );
                let mut file = Port::open_trace_file(
                    &spec,
                    &config,
                    port.clone(),
                    owner.clone(),
                    handle,
                    signals,
                )
                .map_err(Self::map_open_io)?;
                file.bind_profile_activity(Arc::clone(&table.profile_activity));
                PreparedPortOpenSlot::Os(file)
            }
            FileDescriptor {
                input,
                output,
                config,
            } => {
                let signals = PortDeliverySignals::shared(
                    Arc::clone(&table.data_notify),
                    Arc::clone(&table.pending_messages),
                    Arc::clone(&table.io_accounting),
                );
                let signals = signals.with_profile_activity(Arc::clone(&table.profile_activity));
                let mut port_object = Port::open_fd_with_pending_counter(
                    input,
                    output,
                    &config,
                    port.clone(),
                    owner.clone(),
                    handle,
                    signals,
                )
                .map_err(Self::map_open_io)?;
                port_object.bind_profile_activity(Arc::clone(&table.profile_activity));
                PreparedPortOpenSlot::Os(port_object)
            }
            RamFile {
                binary_mode, name, ..
            } => PreparedPortOpenSlot::Ram(RamFilePort::with_open_name(binary_mode, name)),
            InetDriver {
                protocol,
                binary_mode,
                name,
                ..
            } => PreparedPortOpenSlot::Inet(
                InetDriverPort::new(protocol, name, binary_mode).with_activity_source(
                    dreamvm_resources::port_profile::PortActivitySource::new(
                        port.clone(),
                        Arc::clone(&table.profile_activity),
                    ),
                ),
            ),
            IpTracer {
                listen_port,
                queue_size,
                fill_always,
                name,
                ..
            } => {
                let listener =
                    std::net::TcpListener::bind((std::net::Ipv4Addr::UNSPECIFIED, listen_port))
                        .map_err(Self::map_open_io)?;
                let tracer = IpTracerPort::listen_selected(listener, queue_size, fill_always)
                    .map_err(Self::map_open_io)?;
                PreparedPortOpenSlot::Tracer { tracer, name }
            }
        };
        Ok(PreparedPortOpenCommit {
            table,
            port,
            owner,
            slot,
            live_reservation,
            slot_credit,
        })
    }

    fn map_open_io(error: std::io::Error) -> crate::ResidentPortOpenError {
        if error.kind() == std::io::ErrorKind::OutOfMemory {
            crate::ResidentPortOpenError::SystemLimit
        } else if let Some(errno) = error.raw_os_error() {
            crate::ResidentPortOpenError::Errno(errno)
        } else {
            crate::ResidentPortOpenError::Einval
        }
    }
}

impl PreparedPortOpenCommit<'_> {
    /// Move the same reservation out of its table loan for callback parking.
    pub fn detach(self) -> DetachedPreparedPortOpenCommit {
        let Self {
            table,
            port,
            owner,
            slot,
            live_reservation,
            slot_credit,
        } = self;
        let slot_credit = slot_credit.unwrap_or_else(|| {
            let kind = match &slot {
                PreparedPortOpenSlot::Os(_) => SelectedPortSlotKind::Os,
                PreparedPortOpenSlot::Ram(_) => SelectedPortSlotKind::Ram,
                PreparedPortOpenSlot::Inet(_) => SelectedPortSlotKind::Inet,
                PreparedPortOpenSlot::Tracer { .. } => SelectedPortSlotKind::Tracer,
            };
            table.open_slot_credits[kind as usize].fetch_add(1, Ordering::AcqRel);
            SelectedPortOpenSlotCredit {
                counts: Arc::clone(&table.open_slot_credits),
                kind,
            }
        });
        DetachedPreparedPortOpenCommit {
            table_identity: Arc::clone(&table.data_notify),
            port,
            owner,
            slot,
            live_reservation,
            slot_credit,
        }
    }

    /// Publish the pre-reserved table slot without allocation.
    ///
    /// # Panics
    ///
    /// Panics if the prepared identity is foreign to its table or the fresh
    /// slot is already occupied, violating open-admission invariants.
    pub fn commit(self) -> DreamPort {
        self.commit_with_inheritance(|| {})
    }

    /// Commit original trace inheritance before the same Port becomes Live.
    /// The caller retains the original trace guard from preparation to commit.
    #[doc(hidden)]
    pub fn commit_with_trace(
        self,
        sessions: &mut dreamvm_trace::registry::SessionMap,
        birth: &mut dreamvm_trace::registry::PreparedSelectedPortTraceBirth,
    ) -> DreamPort {
        let domain = self.table.identity_domain.clone();
        self.commit_with_inheritance(|| sessions.commit_selected_port_trace_birth(birth, &domain))
    }

    fn commit_with_inheritance(self, inherit: impl FnOnce()) -> DreamPort {
        let Self {
            table,
            port,
            owner,
            slot,
            live_reservation,
            slot_credit,
        } = self;
        let key = port
            .local_parts(&table.identity_domain)
            .expect("a prepared selected port identity belongs to its table");
        let original_owner = owner.clone();
        match slot {
            PreparedPortOpenSlot::Os(port_object) => {
                let displaced = table.ports.insert(key, port_object);
                debug_assert!(displaced.is_none());
            }
            PreparedPortOpenSlot::Ram(ram_file) => {
                let displaced = table.ram_files.insert(key, (ram_file, port.clone(), owner));
                debug_assert!(displaced.is_none());
            }
            PreparedPortOpenSlot::Inet(driver) => {
                let displaced = table
                    .inet_drivers
                    .insert(key, (driver, port.clone(), owner, None));
                debug_assert!(displaced.is_none());
            }
            PreparedPortOpenSlot::Tracer { tracer, name } => {
                let displaced = table
                    .ip_tracers
                    .insert(key, (tracer, port.clone(), owner, name));
                debug_assert!(displaced.is_none());
            }
        }
        inherit();
        live_reservation.commit(key, &port, &original_owner);
        drop(slot_credit);
        port
    }
}

impl PortTable {
    /// Reserve the exact table slot and mint the identity for one selected
    /// lexical open without making any port live.
    ///
    /// The returned guard keeps the table borrowed. Its identity can therefore
    /// be installed into a private process destination before
    /// [`PreparedPortOpenIdentity::prepare_host`] starts a child, wraps a
    /// descriptor, binds a listener, or constructs an in-VM driver.
    #[doc(hidden)]
    pub fn prepare_selected_port_open(
        &mut self,
        target: crate::ResidentPortOpen,
        owner: DreamPid,
    ) -> Result<PreparedPortOpenIdentity<'_>, crate::ResidentPortOpenError> {
        if self.at_port_limit() {
            return Err(crate::ResidentPortOpenError::SystemLimit);
        }
        self.require_local_pid(&owner)
            .map_err(|_| crate::ResidentPortOpenError::Badarg)?;
        let kind = match &target {
            crate::ResidentPortOpen::Spawn(_)
            | crate::ResidentPortOpen::FileDescriptor { .. }
            | crate::ResidentPortOpen::FileTracer { .. } => SelectedPortSlotKind::Os,
            crate::ResidentPortOpen::RamFile { .. } => SelectedPortSlotKind::Ram,
            crate::ResidentPortOpen::InetDriver { .. } => SelectedPortSlotKind::Inet,
            crate::ResidentPortOpen::IpTracer { .. } => SelectedPortSlotKind::Tracer,
        };
        self.reserve_selected_port_slot(kind)
            .map_err(|_| crate::ResidentPortOpenError::SystemLimit)?;
        let live_reservation = self
            .id_gen
            .reserve_selected_port_live(self.home)
            .map_err(|_| crate::ResidentPortOpenError::SystemLimit)?
            .with_parallelism(target.parallelism());
        let port = self
            .identity_domain
            .mint_port(self.id_gen.next())
            .expect("port generator stays within OTP's numeric bound");
        Ok(PreparedPortOpenIdentity {
            table: self,
            port,
            owner,
            target,
            live_reservation,
            slot_credit: None,
        })
    }

    /// Open a new port from the given config.
    ///
    /// Issues a fresh VM-owned port ID, spawns the OS process, and
    /// inserts the port into the table.  The port's reader task receives a
    /// clone of `self.data_notify` and fires it on each channel send, so the
    /// scheduler can wake immediately when port data arrives.
    ///
    /// Returns the VM-owned port identifier on success, or an `std::io::Error`
    /// if the OS process could not be spawned.
    ///
    /// # Errors
    ///
    /// Returns `std::io::Error` with `ErrorKind::InvalidInput` (wrapping
    /// `PortIdentityError::NonLocalPid`) if `owner_pid` is not local to this
    /// table's identity domain. Otherwise propagates the `std::io::Error`
    /// from `Port::spawn_with_pending_counter` unchanged when the OS process
    /// cannot be spawned (fork/exec failure).
    ///
    /// # Panics
    ///
    /// Panics if `self.id_gen.next()` has produced `2^60` or more port
    /// numbers (`mint_port` returns `PortNumberOutOfRange`) -- not reachable
    /// in practice, the ID space far exceeds any process's lifetime -- or if
    /// this table's identity domain terminalizes between the `mint_port`
    /// call and the immediately following `local_parts` lookup two lines
    /// later. The latter only happens when the last VM runtime owner is
    /// dropped mid-call (an internal shutdown race on the domain's lifecycle,
    /// not something triggered by this function's own arguments).
    ///
    /// OTP: `open_port({spawn_executable, Path}, Opts)` and the `open_driver`
    /// port-open path.
    pub fn open_port(
        &mut self,
        config: &PortConfig,
        owner_pid: DreamPid,
        handle: &tokio::runtime::Handle,
    ) -> Result<DreamPort, std::io::Error> {
        self.require_local_pid(&owner_pid)
            .map_err(Self::invalid_owner)?;

        self.reserve_selected_port_slot(SelectedPortSlotKind::Os)
            .map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::OutOfMemory,
                    "port table storage exhausted",
                )
            })?;

        let live_reservation = self
            .id_gen
            .reserve_selected_port_live(self.home)
            .map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::OutOfMemory,
                    "port admission capacity exhausted",
                )
            })?
            .with_parallelism(config.parallelism);
        let dream_id = self
            .identity_domain
            .mint_port(self.id_gen.next())
            .expect("port generator stays within OTP's numeric bound");
        let notify = Arc::clone(&self.data_notify);
        let pending = Arc::clone(&self.pending_messages);
        let signals = PortDeliverySignals::shared(notify, pending, Arc::clone(&self.io_accounting));

        let signals = signals.with_profile_activity(Arc::clone(&self.profile_activity));
        let port = Port::spawn_with_pending_counter(
            config,
            dream_id.clone(),
            owner_pid,
            handle,
            signals,
            &self.environment,
        )?;

        let mut port = port;

        port.bind_profile_activity(Arc::clone(&self.profile_activity));
        let key = dream_id
            .local_parts(&self.identity_domain)
            .expect("newly minted port belongs to this table");
        self.ports.insert(key, port);

        live_reservation.commit(
            key,
            &dream_id,
            &self
                .ports
                .get(&key)
                .expect("published original port")
                .owner_pid,
        );
        Ok(dream_id)
    }

    /// Open a non-spawning `open_port({fd, In, Out}, Opts)` port.
    ///
    /// Issues a fresh port ID, resolves the inherited descriptors `in_fd` /
    /// `out_fd` to safe stdio handles (see [`Port::open_fd`]), and inserts the
    /// resulting port into the same map as spawn ports, so it reuses the
    /// reader-drain, write, close, and owner-exit machinery unchanged.
    ///
    /// Returns `std::io::Error` (`ErrorKind::Unsupported`) for any descriptor
    /// pair outside the safe standard set; the caller maps that to `badarg`.
    ///
    /// # Errors
    ///
    /// Returns `std::io::Error` if the OS descriptors cannot be wrapped or the
    /// port stream cannot be opened.
    ///
    /// # Panics
    ///
    /// Panics if `self.id_gen.next()` has produced `2^60` or more port
    /// numbers (`mint_port` returns `PortNumberOutOfRange`, not reachable in
    /// practice), or if this table's identity domain terminalizes between
    /// the `mint_port` call and the immediately following `local_parts`
    /// lookup two lines later -- an internal VM-shutdown race on the
    /// domain's lifecycle, not something triggered by this function's own
    /// arguments.
    ///
    /// OTP: the `fd` driver.
    pub fn open_fd_port(
        &mut self,
        in_fd: i64,
        out_fd: i64,
        config: &PortConfig,
        owner_pid: DreamPid,
        handle: &tokio::runtime::Handle,
    ) -> Result<DreamPort, std::io::Error> {
        self.require_local_pid(&owner_pid)
            .map_err(Self::invalid_owner)?;

        self.reserve_selected_port_slot(SelectedPortSlotKind::Os)
            .map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::OutOfMemory,
                    "port table storage exhausted",
                )
            })?;

        let live_reservation = self
            .id_gen
            .reserve_selected_port_live(self.home)
            .map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::OutOfMemory,
                    "port admission capacity exhausted",
                )
            })?
            .with_parallelism(config.parallelism);
        let dream_id = self
            .identity_domain
            .mint_port(self.id_gen.next())
            .expect("port generator stays within OTP's numeric bound");
        let notify = Arc::clone(&self.data_notify);
        let pending = Arc::clone(&self.pending_messages);
        let signals = PortDeliverySignals::shared(notify, pending, Arc::clone(&self.io_accounting));

        let signals = signals.with_profile_activity(Arc::clone(&self.profile_activity));
        let port = Port::open_fd_with_pending_counter(
            in_fd,
            out_fd,
            config,
            dream_id.clone(),
            owner_pid,
            handle,
            signals,
        )?;

        let mut port = port;

        port.bind_profile_activity(Arc::clone(&self.profile_activity));
        let key = dream_id
            .local_parts(&self.identity_domain)
            .expect("newly minted port belongs to this table");
        self.ports.insert(key, port);

        live_reservation.commit(
            key,
            &dream_id,
            &self
                .ports
                .get(&key)
                .expect("published original port")
                .owner_pid,
        );
        Ok(dream_id)
    }

    /// Register an in-VM `ram_file_drv` port and return its fresh VM-owned
    /// identifier.
    ///
    /// `binary_mode` reflects the `binary` open-port option (it governs how the
    /// data-reply tail is delivered to the owner). The buffer is empty until the
    /// first `RAM_FILE_OPEN` command arrives via [`Self::write`].
    ///
    /// OTP: `erlang:open_port({spawn, "ram_file_drv"}, Opts)`; `ram_file.erl`
    /// `ll_open`.
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalPid` if `owner_pid` is not local
    /// to this table's identity domain (an `External` pid, or a pid minted
    /// by a different `VmIdentityDomain`).
    ///
    /// # Panics
    ///
    /// Panics if `self.id_gen.next()` has produced `2^60` or more port
    /// numbers (`mint_port` returns `PortNumberOutOfRange`, not reachable in
    /// practice), or if this table's identity domain terminalizes between
    /// the `mint_port` call and the immediately following `local_parts`
    /// lookup two lines later -- an internal VM-shutdown race on the
    /// domain's lifecycle, not something triggered by this function's own
    /// arguments.
    pub fn register_ram_file(
        &mut self,
        binary_mode: bool,
        owner_pid: DreamPid,
    ) -> Result<DreamPort, PortIdentityError> {
        self.require_local_pid(&owner_pid)?;

        self.reserve_selected_port_slot(SelectedPortSlotKind::Ram)?;

        let live_reservation = self
            .id_gen
            .reserve_selected_port_live(self.home)
            .map_err(|_| PortIdentityError::Storage)?;
        let dream_id = self
            .identity_domain
            .mint_port(self.id_gen.next())
            .expect("port generator stays within OTP's numeric bound");
        self.ram_files.insert(
            dream_id
                .local_parts(&self.identity_domain)
                .expect("newly minted port belongs to this table"),
            (RamFilePort::new(binary_mode), dream_id.clone(), owner_pid),
        );

        live_reservation.commit(
            dream_id
                .local_parts(&self.identity_domain)
                .expect("newly minted port belongs to this table"),
            &dream_id,
            &self
                .ram_files
                .get(&dream_id.local_parts(&self.identity_domain).unwrap())
                .expect("original RAM port")
                .2,
        );
        Ok(dream_id)
    }
}
