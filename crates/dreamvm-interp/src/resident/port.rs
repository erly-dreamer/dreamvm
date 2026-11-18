//! Resident port requests and holders.

use crate::*;

pub(crate) fn selected_port_bang_operation(
    args: BifArgs<'_>,
    index: usize,
) -> Result<dreamvm_port::ResidentPortBang, ResidentStatelessBifFailure> {
    let decoded = args
        .with_term_ref(index, |message| {
            let decode = || -> Result<dreamvm_port::ResidentPortBang, ()> {
                let Some(message) = message
                    .with_tuple(|message| {
                        if message.arity() != 2 {
                            return Ok(dreamvm_port::ResidentPortBang::BadSignal);
                        }
                        let connected = message
                            .with_element(0, |value| value.with_pid(Clone::clone).map_err(|_| ()))
                            .map_err(|_| ())?
                            .map_err(|_| ())?
                            .ok_or(())?;
                        message
                            .with_element(1, |operation| {
                                if let Some(atom) = operation.as_atom().map_err(|_| ())?
                                    && atom.as_str() == "close"
                                {
                                    return Ok(dreamvm_port::ResidentPortBang::Close { connected });
                                }
                                let Some(operation) = operation
                                    .with_tuple(|operation| {
                                        if operation.arity() != 2 {
                                            return Ok(dreamvm_port::ResidentPortBang::BadSignal);
                                        }
                                        let tag = operation
                                            .with_element(0, |value| {
                                                value.as_atom().map_err(|_| ())
                                            })
                                            .map_err(|_| ())?
                                            .map_err(|_| ())?;
                                        let Some(tag) = tag else {
                                            return Ok(dreamvm_port::ResidentPortBang::BadSignal);
                                        };
                                        match tag.as_str() {
                                            "command" => {
                                                Ok(dreamvm_port::ResidentPortBang::Command {
                                                    connected,
                                                })
                                            }
                                            "connect" => {
                                                let new_owner = operation
                                                    .with_element(1, |value| {
                                                        value.with_pid(Clone::clone).map_err(|_| ())
                                                    })
                                                    .map_err(|_| ())?
                                                    .map_err(|_| ())?
                                                    .ok_or(())?;
                                                Ok(dreamvm_port::ResidentPortBang::Connect {
                                                    connected,
                                                    new_owner,
                                                })
                                            }
                                            _ => Ok(dreamvm_port::ResidentPortBang::BadSignal),
                                        }
                                    })
                                    .map_err(|_| ())?
                                else {
                                    return Ok(dreamvm_port::ResidentPortBang::BadSignal);
                                };
                                operation
                            })
                            .map_err(|_| ())?
                    })
                    .map_err(|_| ())?
                else {
                    return Ok(dreamvm_port::ResidentPortBang::BadSignal);
                };
                message
            };
            decode()
        })
        .map_err(|_| ResidentStatelessBifFailure::ForeignOperand)?;
    decoded.map_err(|_| ResidentStatelessBifFailure::Dispatch)
}

// Public TCP births and canonical UDP receives preserve OTP backend
// selection. Native Resource receivers retain their provider, and module
// sockets keep their own handler.
pub(crate) fn selected_socket_backend_wrapper(
    module: &str,
    function: &str,
    arity: usize,
    args: BifArgs<'_>,
) -> bool {
    if module == "gen_tcp" && matches!((function, arity), ("listen", 2) | ("connect", 2..=4)) {
        return true;
    }
    if matches!(
        (module, function, arity),
        (
            "gen_udp" | "inet_udp" | "inet6_udp" | "local_udp",
            "recv",
            2 | 3
        )
    ) && args
        .with_term_ref(0, |value| value.as_port().ok().flatten().is_some())
        .unwrap_or(false)
    {
        return true;
    }
    if !matches!(module, "gen_tcp" | "inet") {
        return false;
    }
    let atom_is = |value: dreamvm_bif_traits::TermRef<'_>, expected: &str| {
        value
            .as_atom()
            .ok()
            .flatten()
            .is_some_and(|atom| atom.as_str() == expected)
    };
    args.with_term_ref(0, |value| {
        value
            .with_tuple(|tuple| {
                tuple.arity() == 3
                    && tuple
                        .with_element(0, |tag| atom_is(tag, "$inet"))
                        .unwrap_or(false)
                    && tuple
                        .with_element(1, |handler| handler.as_atom().ok().flatten().is_some())
                        .unwrap_or(false)
            })
            .ok()
            .flatten()
            .unwrap_or(false)
    })
    .unwrap_or(false)
}

/// Leave failed `local_tcp` function heads to their loaded OTP clauses.
/// These guards only decide whether the canonical host birth is reachable.
pub(crate) fn selected_local_tcp_listen_head(args: BifArgs<'_>) -> bool {
    args.with_term_ref(0, |port| port.as_small() == Some(0))
        .unwrap_or(false)
}

pub(crate) fn selected_local_tcp_connect_head(args: BifArgs<'_>, arity: usize) -> bool {
    let local_address = args
        .with_term_ref(0, |address| {
            address
                .with_tuple(|tuple| {
                    tuple.arity() == 2
                        && tuple
                            .with_element(0, |tag| {
                                tag.as_atom()
                                    .ok()
                                    .flatten()
                                    .is_some_and(|atom| atom.as_str() == "local")
                            })
                            .unwrap_or(false)
                })
                .ok()
                .flatten()
                .unwrap_or(false)
        })
        .unwrap_or(false);
    let zero_port = args
        .with_term_ref(1, |port| port.as_small() == Some(0))
        .unwrap_or(false);
    let valid_timeout = arity != 4
        || args
            .with_term_ref(3, |timeout| {
                timeout.as_small().is_some_and(|value| value >= 0)
                    || timeout
                        .as_atom()
                        .ok()
                        .flatten()
                        .is_some_and(|atom| atom.as_str() == "infinity")
            })
            .unwrap_or(false);
    local_address && zero_port && valid_timeout
}

/// Parse classic birth under the existing qualified native argument lender.
/// No descriptor is opened and no provider registry is published here.
/// Modern module socket forms retain ordinary dispatcher ownership.
#[doc(hidden)]
pub fn prepare_classic_birth_recipe(
    module: &str,
    function: &str,
    arity: usize,
    args: BifArgs<'_>,
) -> Option<ResidentPortCallRecipe> {
    use dreamvm_bif_inet::{ClassicBirthFailure, ClassicBirthPlan, ClassicTcpFamily};
    if selected_socket_backend_wrapper(module, function, arity, args) {
        return None;
    }
    let parsed = match (module, function, arity) {
        ("inet_tcp" | "inet6_tcp" | "local_tcp", "listen", 2) => {
            if module == "local_tcp" && !selected_local_tcp_listen_head(args) {
                return None;
            }
            let family = match module {
                "inet6_tcp" => ClassicTcpFamily::Inet6,
                "local_tcp" => ClassicTcpFamily::Local,
                _ => ClassicTcpFamily::Inet,
            };
            ClassicBirthPlan::tcp_listen(args, family)
                .map(Some)
                .map_err(ClassicBirthFailure::Raise)
        }
        ("inet_tcp" | "inet6_tcp" | "local_tcp", "connect", 3 | 4) => {
            if module == "local_tcp" && !selected_local_tcp_connect_head(args, arity) {
                return None;
            }
            let family = match module {
                "inet6_tcp" => ClassicTcpFamily::Inet6,
                "local_tcp" => ClassicTcpFamily::Local,
                _ => ClassicTcpFamily::Inet,
            };
            ClassicBirthPlan::tcp_connect(args, arity, family).map_err(ClassicBirthFailure::Raise)
        }
        ("gen_udp", "open", 1 | 2) | ("inet_udp", "open", 1 | 2) => {
            ClassicBirthPlan::udp_open(args, arity, module == "inet_udp").map(Some)
        }
        _ => return None,
    };
    match parsed {
        Ok(Some(plan)) => Some(ResidentPortCallRecipe::ClassicBirth(plan)),
        Ok(None) => None,
        Err(failure) => Some(ResidentPortCallRecipe::ClassicBirthFailure(failure)),
    }
}

/// Argument-owning roles which the scheduler materializes for one selected
/// lexical port call.
///
/// Scalar identities and decoded byte cohorts are already owned by the
/// recipe. Only arbitrary resident values remain as X-prefix ordinals until
/// settlement opens the sole running root inventory.
#[doc(hidden)]
#[must_use = "a resident port call recipe must settle or retire"]
#[allow(
    clippy::large_enum_variant,
    reason = "retain the complete lexical birth recipe before fallible scheduler admission"
)]
pub enum ResidentPortCallRecipe {
    /// Parsed dormant classic socket birth. The original X-prefix remains rooted
    /// until the scheduler admits its canonical seat and publishes the result.
    ClassicBirth(dreamvm_bif_inet::ClassicBirthPlan),
    /// Source-free parse failure, built by the original selected port terminal.
    ClassicBirthFailure(dreamvm_bif_inet::ClassicBirthFailure),
    /// A fully decoded rootless terminal, with no port-table body.
    Immediate(dreamvm_port::ResidentPortSettlementPlan),
    /// A call whose complete input is already host-valued.
    Ready(dreamvm_port::ResidentPortCall),
    /// `open_port/2`, retaining both structured arguments until scheduler
    /// detachment closes the lexical read session.
    OpenOwned {
        name_argument: usize,
        options_argument: usize,
    },
    /// Private `port_command/3`, retaining all argument roles so the scheduler can
    /// validate options before it classifies the target, as OTP does.
    CommandOwned {
        target_argument: usize,
        data_argument: usize,
        options_argument: usize,
    },
    /// Options and exact original target are already qualified. Bounded
    /// source-detach retries retain them without resolving a replacement name.
    BoundCommand {
        port: dreamvm_term::Port,
        home: usize,
        data_argument: usize,
        policy: dreamvm_port::ResidentPortCommandPolicy,
    },
    /// `port_control/3`, retaining only the iodata role.
    ControlOwned {
        target: ResidentPortTarget,
        operation: u32,
        data_argument: usize,
    },
    Close {
        target: ResidentPortTarget,
    },
    Connect {
        target: ResidentPortTarget,
        new_owner: Pid,
    },
    Info {
        target: ResidentPortTarget,
        /// `Err(())` keeps a live port's invalid item in the driver callback.
        item: Result<Option<dreamvm_port::ResidentPortInfoItem>, ()>,
    },
    GetData {
        target: ResidentPortTarget,
    },
    /// `port_set_data/2`, retaining its value at the lexical argument slot.
    SetData {
        target: ResidentPortTarget,
        source_argument: usize,
    },
    /// `link(Port[, Options])`, retaining identity and validated caller options.
    Link {
        port: dreamvm_term::Port,
        priority: bool,
    },
    /// `unlink(Port)`, carrying only the validated port identity.
    Unlink {
        port: dreamvm_term::Port,
    },
    /// `exit(Port, Reason)`, retaining its reason at the lexical argument slot.
    Exit {
        port: dreamvm_term::Port,
        reason_argument: usize,
    },
    /// `monitor(port, PortOrName)`, retaining only the decoded target role.
    Monitor {
        target: ResidentPortTarget,
    },
    /// `demonitor(Ref[, Options])` for one process-owned port monitor.
    Demonitor {
        reference: dreamvm_term::Ref,
        options: dreamvm_port::ResidentPortDemonitorOptions,
    },
}

/// Allocation-free lexical classification of a port designator.
#[doc(hidden)]
pub enum ResidentPortTarget {
    Port(dreamvm_term::Port),
    Registered(Atom),
}

impl ResidentPortCallRecipe {
    /// Retire one unpublished recipe under destructor containment.
    ///
    /// # Errors
    ///
    /// Returns a contained panic payload if retiring a recipe source panics.
    pub fn retire(self) -> std::thread::Result<()> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self)))
    }
}

#[allow(
    clippy::large_enum_variant,
    reason = "reuse the existing inventoried detach storage without another allocation"
)]
pub(crate) enum ResidentPortSourceStage {
    Detaching(dreamvm_gc::ProcessOwnedTermCohortDetachSession),
    PreparedOpenResult(ProcessWord),
}

impl ResidentPortSourceStage {
    pub(crate) fn root_count(&self) -> usize {
        match self {
            Self::Detaching(detach) => detach.root_count(),
            Self::PreparedOpenResult(_) => 1,
        }
    }

    pub(crate) fn visit_roots_mut<'roots>(
        &'roots mut self,
        mut visit: impl FnMut(&'roots mut ProcessWord),
    ) {
        match self {
            Self::Detaching(detach) => detach.visit_roots_mut(visit),
            Self::PreparedOpenResult(root) => visit(root),
        }
    }

    fn as_detach_mut(&mut self) -> Option<&mut dreamvm_gc::ProcessOwnedTermCohortDetachSession> {
        match self {
            Self::Detaching(detach) => Some(detach),
            Self::PreparedOpenResult(_) => None,
        }
    }
}

pub(crate) struct ResidentPortSourceHolder {
    pub(crate) resume_ip: usize,
    pub(crate) argument: usize,
    pub(crate) detach: Option<ResidentPortSourceStage>,
    pub(crate) source: Option<dreamvm_term::OwnedTerm>,
}

impl Drop for ResidentPortSourceHolder {
    fn drop(&mut self) {
        contain_inline_owned_drop(self.source.take());
        contain_inline_owned_drop(self.detach.take());
    }
}

crate::resident_owner_transfer::cold_custody_box! {
    pub(crate) struct ResidentPortSourceOwner(pub(crate) ResidentPortSourceHolder);
}

pub(crate) struct ResidentCompletedReturnHolder {
    pub(crate) root: ProcessWord,
    pub(crate) detach: Option<dreamvm_gc::ProcessOwnedTermCohortDetachSession>,
    pub(crate) source: Option<dreamvm_term::OwnedTerm>,
}

crate::resident_owner_transfer::cold_custody_box! {
    pub(crate) struct ResidentCompletedReturnOwner(pub(crate) ResidentCompletedReturnHolder);
}

/// One decoded selected port call plus its exact lexical continuation.
///
/// The carrier owns no process word, raw resident handle, or port-table
/// borrow. Destination capacity is reserved before construction, and the
/// body has not run while this package is in flight.
#[doc(hidden)]
#[must_use = "a selected port request must settle exactly once"]
pub struct ResidentPortSettlementRequest {
    pub(crate) resume_ip: usize,
    pub(crate) continuation_ip: Option<usize>,
    pub(crate) destination: Register,
    pub(crate) prepared_destination: ResidentOperandDestination,
    pub(crate) tail: bool,
    /// Keep the decoded call's exact module generation alive through handoff.
    pub(crate) _retained_owner: ExecutionModuleDispatchBorrow,
    pub(crate) argument_count: usize,
    pub(crate) callee: (erly_symbols::Atom, erly_symbols::Atom),
    pub(crate) recipe: Box<Option<ResidentPortCallRecipe>>,
    pub(crate) _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

crate::resident_owner_transfer::cold_custody_box! {
    pub(crate) struct ParkedPortRequestOwner(pub(crate) ResidentPortSettlementRequest);
}

/// One request-qualified port argument held across complete-root admission.
///
/// The inert word is private to this move-only carrier. Its source slot stays
/// borrowed by the scheduler's complete inventory until detachment finishes,
/// so the carrier cannot authorize a stale or unrooted projection.
#[doc(hidden)]
#[must_use = "a prepared port argument must detach or retire"]
pub struct PreparedResidentPortArgumentDetach {
    word: ProcessWord,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

/// One request-qualified port-call argument prepared for pinning.
///
/// The inert word is private to this move-only carrier. The scheduler creates
/// it before entering the complete running root inventory, then consumes it
/// inside that inventory if an exception frame needs the original argument.
#[doc(hidden)]
#[must_use = "a prepared port argument pin must be consumed or retired"]
pub struct PreparedResidentPortArgumentPin {
    word: ProcessWord,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

impl PreparedResidentPortArgumentDetach {
    /// Detach the exact prepared argument while its source inventory is held.
    ///
    /// # Errors
    ///
    /// Returns `TerminalInstall` if source validation or detached-owner
    /// preparation fails in the supplied process owner.
    pub fn detach(
        self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
        retirement: &mut Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
    ) -> Result<dreamvm_term::OwnedTerm, ResidentStatelessBifFailure> {
        scope
            .detach_owned_term(lease, self.word, retirement)
            .result
            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)
    }

    /// Project and detach one nested tuple role from the prepared argument.
    ///
    /// # Errors
    ///
    /// Returns `Dispatch` if a tuple child is absent, or `TerminalInstall`
    /// if source projection or detached-owner preparation fails.
    pub fn detach_tuple_path(
        self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
        path: &[usize],
        retirement: &mut Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
    ) -> Result<dreamvm_term::OwnedTerm, ResidentStatelessBifFailure> {
        let mut word = self.word;
        for &index in path {
            let mut child = scope.nil();
            if !scope
                .project_tuple_element_into(word, index, &mut child)
                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?
            {
                return Err(ResidentStatelessBifFailure::Dispatch);
            }
            word = child;
        }
        scope
            .detach_owned_term(lease, word, retirement)
            .result
            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)
    }
}

impl PreparedResidentPortArgumentPin {
    /// Pin the exact prepared argument while its source inventory is held.
    ///
    /// # Errors
    ///
    /// Returns `TerminalInstall` if the source cannot be validated or pinned
    /// in the supplied process owner.
    pub fn pin(
        self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    ) -> Result<dreamvm_term::RegionSetPinnedTerm, ResidentStatelessBifFailure> {
        scope
            .with_term_ref(self.word, |value| {
                dreamvm_gc::ProcessTermScope::pin_term_ref(&value)
            })
            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?
            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)
    }
}

impl core::fmt::Debug for ResidentPortSettlementRequest {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("ResidentPortSettlementRequest")
            .field("resume_ip", &self.resume_ip)
            .field("continuation_ip", &self.continuation_ip)
            .field("destination", &self.destination)
            .field("tail", &self.tail)
            .field("argument_count", &self.argument_count)
            .finish_non_exhaustive()
    }
}

/// Allocation-complete continuation credit for one selected port terminal.
///
/// Only [`ProcessImpl::arm_direct_port_call`] constructs this package. Its
/// destination and continuation coordinates have already been validated, so
/// the final slot write and IP or tail transition are one infallible consume.
#[doc(hidden)]
#[must_use = "an armed selected port call must commit or abort exactly once"]
pub struct ArmedResidentPortSettlementRequest {
    pub(crate) request: ResidentPortSettlementRequest,
}

impl ArmedResidentPortSettlementRequest {
    /// Retire the original armed metadata after its invoking task is gone.
    /// The task's terminal cleanup owns the original result root and tail credit.
    ///
    /// # Errors
    /// Returns a contained panic payload from the original request owner.
    #[doc(hidden)]
    pub fn retire(self) -> std::thread::Result<()> {
        self.request.retire()
    }
}

impl ResidentPortSettlementRequest {
    /// Original instruction coordinate for an exact parked host completion.
    #[doc(hidden)]
    #[must_use]
    pub fn resume_ip(&self) -> usize {
        self.resume_ip
    }

    /// Split the purpose recipe from its private call coordinates.
    ///
    /// # Panics
    ///
    /// Panics if the request's recipe was already taken without restoration.
    #[doc(hidden)]
    pub fn into_recipe(self) -> (Self, ResidentPortCallRecipe) {
        let mut request = self;
        let recipe = request
            .recipe
            .take()
            .expect("a selected port request releases its recipe once");
        (request, recipe)
    }

    /// Restore the original purpose recipe for a bounded source retry.
    ///
    /// # Panics
    ///
    /// Panics if the request still owns a recipe.
    #[doc(hidden)]
    pub fn restore_recipe(mut self, recipe: ResidentPortCallRecipe) -> Self {
        assert!(self.recipe.is_none());
        *self.recipe = Some(recipe);
        self
    }

    /// Retire an unpublished request under destructor containment.
    ///
    /// # Errors
    ///
    /// Returns a contained panic payload if retiring the request panics.
    pub fn retire(self) -> std::thread::Result<()> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self)))
    }
}

/// One lower portable-hash outcome or an OTP `badarg` source classification.
#[doc(hidden)]
#[allow(
    clippy::large_enum_variant,
    reason = "progress is returned by value at each bounded step; boxing would allocate per advance"
)]
pub enum ResidentYieldingPortableHashAdvance {
    Progress(dreamvm_term::RegionSetPortableHashProgress),
    Badarg,
}

pub(crate) struct ResidentYieldingPortableHash {
    pub(crate) identity: Option<(
        dreamvm_error::YieldingRootId,
        dreamvm_error::YieldingPortableHashAlgorithm,
    )>,
    pub(crate) session: Option<dreamvm_term::RegionSetPortableHashSession>,
    pub(crate) semantic_root_admission: bool,
}

impl ResidentYieldingPortableHash {
    pub(crate) const fn new() -> Self {
        Self {
            identity: None,
            session: None,
            semantic_root_admission: false,
        }
    }

    pub(crate) fn clear(&mut self) {
        self.identity = None;
        self.session = None;
        self.semantic_root_admission = false;
    }
}

// Preserve inline scheduler handoffs without allocating on the Err path.
#[allow(clippy::result_large_err)]
impl ProcessImpl {
    #[doc(hidden)]
    pub fn direct_port_source_ready(
        &self,
        request: &ResidentPortSettlementRequest,
    ) -> Result<bool, ResidentStatelessBifFailure> {
        self.validate_direct_port_call(request)?;
        Ok(self
            .cold
            .resident_port_source
            .as_ref()
            .is_some_and(|holder| holder.source.is_some()))
    }

    #[doc(hidden)]
    pub fn cancel_direct_port_source(&mut self) {
        let (source, parked) = match self.cold.as_mut_opt() {
            Some(cold) => (
                cold.resident_port_source.take(),
                cold.parked_port_request.take(),
            ),
            None => (None, None),
        };
        contain_inline_owned_drop(source);
        contain_inline_owned_drop(parked);
    }

    /// Park the original port recipe without decoding or publishing its effect.
    #[doc(hidden)]
    pub fn park_direct_port_request(
        &mut self,
        request: ResidentPortSettlementRequest,
    ) -> Result<(), ResidentStatelessBifFailure> {
        self.validate_direct_port_call(&request)?;
        if self.cold.parked_port_request.is_some() {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        self.cold.ensure_mut().parked_port_request =
            Some(ParkedPortRequestOwner::new_boxed(request));
        Ok(())
    }

    #[doc(hidden)]
    pub fn direct_port_source_installed(
        &self,
        request: &ResidentPortSettlementRequest,
        argument: usize,
    ) -> Result<bool, ResidentStatelessBifFailure> {
        self.validate_direct_port_call(request)?;
        match self.cold.resident_port_source.as_ref() {
            Some(holder)
                if holder.resume_ip != request.resume_ip || holder.argument != argument =>
            {
                Err(ResidentStatelessBifFailure::StaleRequest)
            }
            holder => Ok(holder.is_some()),
        }
    }

    #[doc(hidden)]
    pub fn start_direct_port_source_detach(
        &mut self,
        request: &ResidentPortSettlementRequest,
        argument: usize,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        Result<(), dreamvm_gc::ProcessOwnedTermCohortDetachFailure>,
        ResidentStatelessBifFailure,
    > {
        if self.direct_port_source_installed(request, argument)? {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        let word = self.direct_port_argument_word(request, argument)?;
        let detach = match heap_scope.start_owned_term_cohort_detach(lease, vec![word]) {
            Ok(detach) => detach,
            Err(failure) => return Ok(Err(failure)),
        };
        self.cold.ensure_mut().resident_port_source = Some(ResidentPortSourceOwner::new_boxed(
            ResidentPortSourceHolder {
                resume_ip: request.resume_ip,
                argument,
                detach: Some(ResidentPortSourceStage::Detaching(detach)),
                source: None,
            },
        ));
        Ok(Ok(()))
    }

    #[doc(hidden)]
    pub fn with_direct_port_source_detach_mut<R>(
        &mut self,
        request: &ResidentPortSettlementRequest,
        use_detach: impl FnOnce(&mut dreamvm_gc::ProcessOwnedTermCohortDetachSession) -> R,
    ) -> Result<R, ResidentStatelessBifFailure> {
        self.validate_direct_port_call(request)?;
        let detach = self
            .cold
            .as_mut_opt()
            .and_then(|cold| cold.resident_port_source.as_mut())
            .and_then(|holder| holder.detach.as_mut())
            .and_then(ResidentPortSourceStage::as_detach_mut)
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        Ok(use_detach(detach))
    }

    #[doc(hidden)]
    pub fn take_direct_port_source_detach(
        &mut self,
        request: &ResidentPortSettlementRequest,
    ) -> Result<dreamvm_gc::ProcessOwnedTermCohortDetachSession, ResidentStatelessBifFailure> {
        self.validate_direct_port_call(request)?;
        let holder = self
            .cold
            .as_mut_opt()
            .and_then(|cold| cold.resident_port_source.as_mut())
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        if !matches!(holder.detach, Some(ResidentPortSourceStage::Detaching(_))) {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        let Some(ResidentPortSourceStage::Detaching(detach)) = holder.detach.take() else {
            unreachable!("the original qualified stage remains installed");
        };
        Ok(detach)
    }

    #[doc(hidden)]
    pub fn finish_direct_port_source_detach(
        &mut self,
        request: &ResidentPortSettlementRequest,
        cohort: dreamvm_term::OwnedTermCohort,
    ) -> Result<(), ResidentStatelessBifFailure> {
        self.validate_direct_port_call(request)?;
        if cohort.len() != 1 {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        let holder = self
            .cold
            .as_mut_opt()
            .and_then(|cold| cold.resident_port_source.as_mut())
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        if holder.detach.is_some() || holder.source.is_some() {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        holder.source = cohort.into_terms().next();
        Ok(())
    }

    #[doc(hidden)]
    pub fn take_direct_port_source(
        &mut self,
        request: &ResidentPortSettlementRequest,
    ) -> Result<Option<dreamvm_term::OwnedTerm>, ResidentStatelessBifFailure> {
        self.validate_direct_port_call(request)?;
        let Some(cold) = self.cold.as_mut_opt() else {
            return Ok(None);
        };
        let Some(holder) = cold.resident_port_source.as_mut() else {
            return Ok(None);
        };
        let source = holder.source.take();
        if source.is_some() {
            cold.resident_port_source = None;
        }
        Ok(source)
    }

    /// Retain the admitted open result in the original inventoried Port source.
    /// The destination and continuation remain unchanged while callbacks park.
    /// # Errors
    /// Returns the original unconsumed build if the request or source is stale.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal returns the original admitted result"
    )]
    pub fn retain_direct_port_open_result(
        &mut self,
        request: &ResidentPortSettlementRequest,
        result: dreamvm_gc::ProcessBuiltTerm,
    ) -> Result<(), (ResidentStatelessBifFailure, dreamvm_gc::ProcessBuiltTerm)> {
        if let Err(failure) = self.validate_direct_port_call(request) {
            return Err((failure, result));
        }
        if self.cold.resident_port_source.is_some() {
            return Err((ResidentStatelessBifFailure::StaleRequest, result));
        }
        let mut result = result;
        let literal_area_admissions = result.take_literal_area_admission_custody();
        let mut root = self.nil_word;
        result.publish_into(&mut root);
        self.cold.ensure_mut().resident_port_source = Some(ResidentPortSourceOwner::new_boxed(
            ResidentPortSourceHolder {
                resume_ip: request.resume_ip,
                argument: usize::MAX,
                detach: Some(ResidentPortSourceStage::PreparedOpenResult(root)),
                source: None,
            },
        ));
        drop(literal_area_admissions);
        Ok(())
    }

    /// Publish the same admitted result after the original start callbacks.
    /// # Errors
    /// Returns the original armed continuation if its retained source is stale.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal returns the original armed continuation"
    )]
    pub fn finish_direct_port_open_result(
        &mut self,
        armed: ArmedResidentPortSettlementRequest,
    ) -> Result<
        (),
        (
            ResidentStatelessBifFailure,
            ArmedResidentPortSettlementRequest,
        ),
    > {
        if let Err(failure) = self.validate_direct_port_open_result(&armed) {
            return Err((failure, armed));
        }
        let mut holder = self
            .cold
            .as_mut_opt()
            .and_then(|cold| cold.resident_port_source.take())
            .expect("qualified original source");
        let Some(ResidentPortSourceStage::PreparedOpenResult(result)) = holder.detach.take() else {
            unreachable!("qualified original result stage");
        };
        self.commit_direct_port_word(armed, result);
        Ok(())
    }

    fn validate_direct_port_open_result(
        &self,
        armed: &ArmedResidentPortSettlementRequest,
    ) -> Result<(), ResidentStatelessBifFailure> {
        self.validate_direct_port_call(&armed.request)?;
        let Some(holder) = self.cold.resident_port_source.as_ref() else {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        };
        if holder.resume_ip != armed.request.resume_ip
            || holder.argument != usize::MAX
            || holder.source.is_some()
            || !matches!(
                holder.detach,
                Some(ResidentPortSourceStage::PreparedOpenResult(_))
            )
        {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        Ok(())
    }

    /// Publish an original host-start error after its scheduling Out completes.
    /// The preadmitted successful-result root remains installed until the error
    /// atom resolves, so refusal conserves both the result seat and continuation.
    ///
    /// # Errors
    /// Returns the original continuation on qualification or atom refusal.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal conserves the original armed continuation"
    )]
    pub fn finish_direct_port_open_error(
        &mut self,
        armed: ArmedResidentPortSettlementRequest,
        scope: &dreamvm_gc::ProcessTermScope<'_>,
        atom: &dreamvm_term::AtomIndex,
    ) -> Result<
        (),
        (
            ResidentStatelessBifFailure,
            ArmedResidentPortSettlementRequest,
        ),
    > {
        if let Err(failure) = self.validate_direct_port_open_result(&armed) {
            return Err((failure, armed));
        }
        let word = match self.prepare_direct_port_atom_return(scope, atom) {
            Ok(word) => word,
            Err(failure) => return Err((failure, armed)),
        };
        // This holder contains only the exact inventoried result word. Its
        // original build owners were already retired before the start episode.
        drop(
            self.cold
                .as_mut_opt()
                .and_then(|cold| cold.resident_port_source.take()),
        );
        self.commit_direct_port_word(armed, word);
        Ok(())
    }

    /// Qualify the original callee and X prefix before building its exception.
    ///
    /// # Errors
    /// Returns the original direct port request qualification refusal.
    #[doc(hidden)]
    pub fn direct_port_exception_origin(
        &self,
        request: &ResidentPortSettlementRequest,
    ) -> Result<(erly_symbols::Atom, erly_symbols::Atom, usize), ResidentStatelessBifFailure> {
        self.validate_direct_port_call(request)?;
        Ok((
            request.callee.0.clone(),
            request.callee.1.clone(),
            request.argument_count,
        ))
    }

    fn validate_direct_port_call(
        &self,
        request: &ResidentPortSettlementRequest,
    ) -> Result<(), ResidentStatelessBifFailure> {
        if self.ip != request.resume_ip
            || self.gates.resident_stateless_bif().is_some()
            || request.argument_count > self.x_regs.len()
        {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        Ok(())
    }

    /// Arm the exact continuation credit before a selected port terminal or
    /// pending trap can become visible.
    #[doc(hidden)]
    pub fn arm_direct_port_call(
        &mut self,
        request: ResidentPortSettlementRequest,
    ) -> Result<
        ArmedResidentPortSettlementRequest,
        (ResidentStatelessBifFailure, ResidentPortSettlementRequest),
    > {
        if let Err(failure) = self.validate_direct_port_call(&request) {
            return Err((failure, request));
        }
        if request.tail {
            if request.continuation_ip.is_some()
                || self.direct_tail_return_pending
                || self.direct_tail_return_after_yielding
            {
                return Err((ResidentStatelessBifFailure::StaleRequest, request));
            }
        } else if request.continuation_ip.is_none() {
            return Err((ResidentStatelessBifFailure::StaleRequest, request));
        }
        #[cfg(feature = "test-observability")]
        if take_test_direct_port_call_arm_refusal() {
            return Err((ResidentStatelessBifFailure::TerminalInstall, request));
        }
        if request.tail {
            self.direct_tail_return_pending = true;
        }
        Ok(ArmedResidentPortSettlementRequest { request })
    }

    /// Withdraw an armed port continuation before terminal publication.
    #[doc(hidden)]
    pub fn abort_direct_port_call(
        &mut self,
        armed: ArmedResidentPortSettlementRequest,
    ) -> std::thread::Result<()> {
        self.disarm_direct_port_call(armed).retire()
    }

    /// Restore the same request after an uncommitted publication is revoked.
    #[doc(hidden)]
    pub fn disarm_direct_port_call(
        &mut self,
        armed: ArmedResidentPortSettlementRequest,
    ) -> ResidentPortSettlementRequest {
        let request = armed.request;
        debug_assert!(self.validate_direct_port_call(&request).is_ok());
        if request.tail {
            assert!(self.direct_tail_return_pending);
            assert!(!self.direct_tail_return_after_yielding);
            self.direct_tail_return_pending = false;
        }
        request
    }

    fn direct_port_argument_word(
        &self,
        request: &ResidentPortSettlementRequest,
        index: usize,
    ) -> Result<ProcessWord, ResidentStatelessBifFailure> {
        self.validate_direct_port_call(request)?;
        self.x_regs
            .get(index)
            .copied()
            .filter(|_| index < request.argument_count)
            .ok_or(ResidentStatelessBifFailure::StaleRequest)
    }

    /// Prepare one purpose-selected port-call argument for later detachment
    /// under the scheduler's sole running root inventory.
    #[doc(hidden)]
    pub fn prepare_direct_port_argument_detach(
        &self,
        request: &ResidentPortSettlementRequest,
        argument: usize,
    ) -> Result<PreparedResidentPortArgumentDetach, ResidentStatelessBifFailure> {
        let word = self.direct_port_argument_word(request, argument)?;
        Ok(PreparedResidentPortArgumentDetach {
            word,
            _thread_bound: core::marker::PhantomData,
        })
    }

    /// Check whether a retained direct port argument is the immediate empty
    /// list (`[]`) without opening a root-inventory detachment pass.
    #[doc(hidden)]
    pub fn is_direct_port_nil_argument(
        &self,
        request: &ResidentPortSettlementRequest,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        argument: usize,
    ) -> Result<bool, ResidentStatelessBifFailure> {
        let word = self.direct_port_argument_word(request, argument)?;
        scope
            .with_term_ref(word, |value| {
                value.class() == Ok(dreamvm_term::LexicalTermClass::Nil)
            })
            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)
    }

    /// Classify a retained port target after any earlier private BIF checks.
    /// The lexical read returns only a rootless identity, never a term view.
    #[doc(hidden)]
    pub fn classify_direct_port_target_argument(
        &self,
        request: &ResidentPortSettlementRequest,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        argument: usize,
    ) -> Result<Option<ResidentPortTarget>, ResidentStatelessBifFailure> {
        let word = self.direct_port_argument_word(request, argument)?;
        scope
            .with_term_ref(word, |value| {
                if let Ok(Some(port)) = value.as_port() {
                    Some(ResidentPortTarget::Port(port))
                } else {
                    value
                        .as_atom()
                        .ok()
                        .flatten()
                        .map(ResidentPortTarget::Registered)
                }
            })
            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)
    }

    /// Prepare one direct port argument for pinning inside the running root
    /// inventory.
    #[doc(hidden)]
    pub fn prepare_direct_port_argument_pin(
        &self,
        request: &ResidentPortSettlementRequest,
        argument: usize,
    ) -> Result<PreparedResidentPortArgumentPin, ResidentStatelessBifFailure> {
        let word = self.direct_port_argument_word(request, argument)?;
        Ok(PreparedResidentPortArgumentPin {
            word,
            _thread_bound: core::marker::PhantomData,
        })
    }

    fn commit_direct_port_word(
        &mut self,
        armed: ArmedResidentPortSettlementRequest,
        value: ProcessWord,
    ) {
        let request = armed.request;
        debug_assert!(self.validate_direct_port_call(&request).is_ok());
        match request.prepared_destination {
            ResidentOperandDestination::X {
                index,
                required_len,
            } => {
                if self.x_regs.len() < required_len {
                    debug_assert!(self.x_regs.capacity() >= required_len);
                    self.x_regs.resize(required_len, self.nil_word);
                }
                *self
                    .x_regs
                    .get_mut(index)
                    .expect("an armed selected port X destination retains its reserved slot") =
                    value;
            }
            ResidentOperandDestination::Y { physical_index } => {
                *self
                    .y_stack
                    .get_mut(physical_index)
                    .expect("an armed selected port Y destination retains its validated slot") =
                    value;
            }
        }
        self.commit_direct_port_continuation(request);
    }

    fn commit_direct_port_continuation(&mut self, request: ResidentPortSettlementRequest) {
        debug_assert!(self.validate_direct_port_call(&request).is_ok());
        if request.tail {
            assert!(request.continuation_ip.is_none());
            assert!(self.direct_tail_return_pending);
            assert!(!self.direct_tail_return_after_yielding);
        } else {
            self.ip = request
                .continuation_ip
                .expect("an armed non-tail selected port call retains its continuation");
        }
    }

    /// Resolve one argument-return word before arming the terminal credit.
    #[doc(hidden)]
    pub fn prepare_direct_port_argument_return(
        &self,
        request: &ResidentPortSettlementRequest,
        index: usize,
    ) -> Result<ProcessWord, ResidentStatelessBifFailure> {
        self.direct_port_argument_word(request, index)
    }

    /// Resolve one immediate atom word before arming the terminal credit.
    #[doc(hidden)]
    pub fn prepare_direct_port_atom_return(
        &self,
        scope: &dreamvm_gc::ProcessTermScope<'_>,
        atom: &dreamvm_term::AtomIndex,
    ) -> Result<ProcessWord, ResidentStatelessBifFailure> {
        scope
            .atom(atom)
            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)
    }

    /// Publish a selected port argument return and consume its continuation.
    #[doc(hidden)]
    pub fn finish_direct_port_return_word(
        &mut self,
        armed: ArmedResidentPortSettlementRequest,
        value: ProcessWord,
    ) {
        self.commit_direct_port_word(armed, value);
    }

    /// Publish one selected port destination build and consume its continuation.
    #[doc(hidden)]
    pub fn finish_direct_port_return_build(
        &mut self,
        armed: ArmedResidentPortSettlementRequest,
        mut result: dreamvm_gc::ProcessBuiltTerm,
    ) {
        let literal_area_admissions = result.take_literal_area_admission_custody();
        let request = armed.request;
        debug_assert!(self.validate_direct_port_call(&request).is_ok());
        match request.prepared_destination {
            ResidentOperandDestination::X {
                index,
                required_len,
            } => {
                if self.x_regs.len() < required_len {
                    debug_assert!(self.x_regs.capacity() >= required_len);
                    self.x_regs.resize(required_len, self.nil_word);
                }
                result.publish_into(
                    self.x_regs
                        .get_mut(index)
                        .expect("an armed selected port X destination retains its reserved slot"),
                );
            }
            ResidentOperandDestination::Y { physical_index } => {
                result.publish_into(
                    self.y_stack
                        .get_mut(physical_index)
                        .expect("an armed selected port Y destination retains its validated slot"),
                );
            }
        }
        self.commit_direct_port_continuation(request);
        drop(literal_area_admissions);
    }

    /// Install a scheduler-built direct port BIF exception without advancing.
    ///
    /// The armed terminal owns the exact lexical request. A tail call's
    /// reserved return continuation is cancelled because exception unwinding,
    /// rather than the ordinary tail-return prologue, now owns control flow.
    #[doc(hidden)]
    pub fn finish_direct_port_exception(
        &mut self,
        armed: ArmedResidentPortSettlementRequest,
        exception: dreamvm_error::ResidentException,
    ) {
        let request = armed.request;
        debug_assert!(self.validate_direct_port_call(&request).is_ok());
        if request.tail {
            assert!(self.direct_tail_return_pending);
            assert!(!self.direct_tail_return_after_yielding);
            self.direct_tail_return_pending = false;
        }
        self.install_resident_exception(exception);
    }

    /// Consume one selected port continuation after the scheduler has
    /// installed its sole pending-trap authority.
    #[doc(hidden)]
    pub fn finish_direct_port_trap(&mut self, armed: ArmedResidentPortSettlementRequest) {
        self.commit_direct_port_continuation(armed.request);
    }

    pub(crate) fn advance_direct_process_bif_call(
        &mut self,
        call: &ResidentProcessBifCall,
    ) -> Result<usize, ResidentStatelessBifFailure> {
        self.validate_direct_process_bif_call(call)?;
        self.advance_validated_direct_process_bif_call(call)
    }

    pub(crate) fn advance_validated_direct_process_bif_call(
        &mut self,
        call: &ResidentProcessBifCall,
    ) -> Result<usize, ResidentStatelessBifFailure> {
        match call.site {
            ResidentStatelessBifSite::CallExt
            | ResidentStatelessBifSite::Bif
            | ResidentStatelessBifSite::GcBif => {
                if call.tail {
                    return Err(ResidentStatelessBifFailure::StaleRequest);
                }
                self.ip = call
                    .continuation_ip
                    .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
            }
            ResidentStatelessBifSite::CallExtOnly
            | ResidentStatelessBifSite::TailApply
            | ResidentStatelessBifSite::NifStartBifIntercept => {
                if !call.tail || call.continuation_ip.is_some() {
                    return Err(ResidentStatelessBifFailure::StaleRequest);
                }
                if self.direct_tail_return_pending || self.direct_tail_return_after_yielding {
                    return Err(ResidentStatelessBifFailure::StaleRequest);
                }
                self.direct_tail_return_pending = true;
            }
        }
        self.clear_materialized_process_bif_holder(call)?;
        Ok(self.ip)
    }

    pub(crate) fn clear_materialized_process_bif_holder(
        &mut self,
        call: &ResidentProcessBifCall,
    ) -> Result<(), ResidentStatelessBifFailure> {
        let Some(target) = call.materialized_target else {
            return Ok(());
        };
        let holder = self
            .gates
            .resident_stateless_bif_mut()
            .take()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        if holder.generation != target.generation
            || holder.target != ResidentBifTarget::InlineProcessBif(call.bif)
        {
            *self.gates.resident_stateless_bif_mut() = Some(holder);
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        self.retire_stateless_owner(holder);
        Ok(())
    }
}
