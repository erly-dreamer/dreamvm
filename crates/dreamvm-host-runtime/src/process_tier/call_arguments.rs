//! Process-call and import argument custody for native process homes.

use super::*;

pub(super) const TASK_BRIDGE_DELIVERY_WORK_BUDGET: usize = 64;

pub(crate) fn retire_native_home_value<T>(value: T) {
    let Some(incident) = std::panic::catch_unwind(AssertUnwindSafe(|| drop(value))).err() else {
        return;
    };
    if let Err(replacement) = std::panic::catch_unwind(AssertUnwindSafe(|| drop(incident))) {
        std::mem::forget(replacement);
    }
}

pub(super) fn retire_selected_task_bridge_payload(source: OwnedTerm) {
    retire_native_home_value(source);
}

// The external call owns these sources even before its first poll or startup
// readiness. Cancellation retires known fields independently, without encoding.
pub(super) struct BorrowedCallSources<D, R> {
    pub(super) destination: Option<D>,
    pub(super) request: Option<R>,
}

impl<D, R> BorrowedCallSources<D, R> {
    pub(super) fn into_parts(mut self) -> (D, R) {
        (
            self.destination
                .take()
                .expect("one original call destination"),
            self.request.take().expect("one original call request"),
        )
    }
}

impl<D, R> Drop for BorrowedCallSources<D, R> {
    fn drop(&mut self) {
        retire_native_home_value(self.destination.take());
        retire_native_home_value(self.request.take());
    }
}

// Ordinary gen_server:call/3 arguments. Destinations use normal BEAM values,
// including {via, Module, Name}; the gen path owns their resolution.
pub(super) struct ProcessCallArguments<D, R> {
    destination: D,
    request: R,
    timeout_millis: u128,
}

impl<D: Encode, R: Encode> Encode for ProcessCallArguments<D, R> {
    fn owned_role_count(&self) -> usize {
        self.destination
            .owned_role_count()
            .saturating_add(self.request.owned_role_count())
    }

    fn encode<'build>(
        &self,
        context: &mut dreamvm_nif::EncodeContext<'build, '_>,
    ) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
        let destination = self.destination.encode(context)?;
        let request = self.request.encode(context)?;
        let timeout = match u64::try_from(self.timeout_millis) {
            Ok(millis) => context.unsigned(millis)?,
            Err(_) => self.timeout_millis.encode(context)?,
        };
        let nil = context.nil()?;
        let tail = context.cons(timeout, nil)?;
        let tail = context.cons(request, tail)?;
        context.cons(destination, tail)
    }
}

struct ProcessRequestEnvelope<'a, R> {
    caller: &'a DreamPid,
    reference: &'a DreamRef,
    request: &'a R,
}

impl<R: Encode> Encode for ProcessRequestEnvelope<'_, R> {
    fn owned_role_count(&self) -> usize {
        self.request.owned_role_count()
    }

    fn encode<'build>(
        &self,
        context: &mut dreamvm_nif::EncodeContext<'build, '_>,
    ) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
        let gen_call = context.atom(Atom::known("$gen_call"))?;
        let caller = context.pid(self.caller.clone())?;
        let alias = context.atom(Atom::known("alias"))?;
        let reference = context.reference(self.reference.clone())?;
        let tag = context.cons(alias, reference)?;
        let from = context.tuple(&[caller, tag])?;
        let request = self.request.encode(context)?;
        context.tuple(&[gen_call, from, request])
    }
}

pub(crate) enum ProcessRequestDestination {
    Direct(dreamvm_node_substrate::SendDest),
    Resolve {
        module: Atom,
        name: dreamvm_nif::EncodeRecipe,
    },
}

pub(crate) fn process_request_destination(
    destination: Dest,
    effects: &RuntimeHostEffects,
) -> Result<ProcessRequestDestination, dreamvm_messaging::ProcessCallError> {
    use dreamvm_messaging::ProcessCallError;
    use dreamvm_node_substrate::SendDest;

    Ok(match destination {
        Dest::Pid(pid) if pid.local_parts(effects.identity_domain()).is_some() => {
            ProcessRequestDestination::Direct(SendDest::LocalPid(pid))
        }
        Dest::Pid(pid) => ProcessRequestDestination::Direct(SendDest::RemotePid(pid)),
        Dest::Name(name) => ProcessRequestDestination::Direct(SendDest::LocalName(name)),
        Dest::NameOnNode(name, node) if node == effects.live_node() => {
            ProcessRequestDestination::Direct(SendDest::LocalName(name))
        }
        Dest::NameOnNode(name, node) => {
            ProcessRequestDestination::Direct(SendDest::RemoteName { node, name })
        }
        Dest::Global(name) => ProcessRequestDestination::Resolve {
            module: Atom::known("global"),
            name,
        },
        Dest::Via(module, name) => ProcessRequestDestination::Resolve { module, name },
        Dest::Alias(_) => {
            return Err(ProcessCallError::Unroutable(
                dreamvm_messaging::UnroutableDest,
            ));
        }
    })
}

pub(crate) fn prepare_process_request_source<R: Encode>(
    effects: &RuntimeHostEffects,
    mailbox: &NativeMailbox,
    pid: &DreamPid,
    reference: &DreamRef,
    request: R,
) -> Result<dreamvm_nif::EncodeRecipeTransfer, dreamvm_messaging::ProcessCallError> {
    use dreamvm_messaging::ProcessCallError;

    if mailbox.ensure_live().is_err() {
        retire_native_home_value(request);
        return Err(ProcessCallError::Closed);
    }

    let envelope = ProcessRequestEnvelope {
        caller: pid,
        reference,
        request: &request,
    };
    let encoded = dreamvm_nif::EncodeRecipe::try_from_borrowed_in(
        &envelope,
        effects.identity_domain(),
    );
    let retirement = std::panic::catch_unwind(AssertUnwindSafe(|| drop(request)));
    if let Err(incident) = retirement {
        if let Ok(recipe) = encoded {
            retire_native_home_value(recipe);
        }
        close_after_request_source_panic(mailbox, effects, pid, incident);
        return Err(ProcessCallError::Closed);
    }

    match encoded {
        Ok(recipe) => Ok(recipe.into_transfer()),
        Err(failure) => {
            let (roles, rejection, incident) = failure.into_parts();
            retire_native_home_value(roles);
            if let Some(incident) = incident {
                close_after_request_source_panic(mailbox, effects, pid, incident);
                Err(ProcessCallError::Closed)
            } else if rejection.is_some() {
                Err(ProcessCallError::EncodingUnavailable)
            } else {
                unreachable!("a failed request encode retains a rejection or panic")
            }
        }
    }
}

fn close_after_request_source_panic(
    mailbox: &NativeMailbox,
    effects: &RuntimeHostEffects,
    pid: &DreamPid,
    incident: Box<dyn std::any::Any + Send>,
) {
    mailbox.close();
    if let Err(source) = effects.send_selected_native_exit_source(
        pid.clone(),
        SelectedNativeExitSource::system_limit(),
    ) {
        crate::retire_selected_native_exit_source(source);
    }
    retire_native_home_value(incident);
}

pub(crate) fn process_request_deadline(
    timeout: dreamvm_messaging::Timeout,
) -> Option<std::time::Instant> {
    timeout
        .duration()
        .and_then(|duration| std::time::Instant::now().checked_add(duration))
}

impl<D: Encode, R: Encode> dreamvm_nif::imports::ProcessImportArguments
    for ProcessCallArguments<D, R>
{
    fn retire(self) -> std::thread::Result<()> {
        let Self {
            destination,
            request,
            timeout_millis: _,
        } = self;
        let mut incident = None;
        for retirement in [
            std::panic::catch_unwind(AssertUnwindSafe(|| drop(destination))),
            std::panic::catch_unwind(AssertUnwindSafe(|| drop(request))),
        ] {
            retain_process_argument_incident(&mut incident, retirement);
        }
        match incident {
            Some(incident) => Err(incident),
            None => Ok(()),
        }
    }
}

pub(super) fn retain_process_argument_incident(
    first: &mut Option<Box<dyn std::any::Any + Send>>,
    retirement: std::thread::Result<()>,
) {
    if let Err(incident) = retirement {
        if first.is_none() {
            *first = Some(incident);
        } else {
            retire_native_home_value(incident);
        }
    }
}

/// Seal under the original VM identity before any execution lease or await.
/// Original sources and fresh roles retire independently on every refusal.
pub(crate) fn prepare_original_process_arguments<
    A: dreamvm_nif::imports::ProcessImportArguments,
>(
    effects: &RuntimeHostEffects,
    mailbox: Option<&NativeMailbox>,
    pid: &DreamPid,
    source: A,
) -> Result<dreamvm_nif::EncodeRecipeTransfer, dreamvm_messaging::ProcessApplyError> {
    use dreamvm_messaging::ProcessApplyError as Failure;
    let Some(mailbox) = mailbox.filter(|mailbox| mailbox.ensure_live().is_ok()) else {
        let retired = std::panic::catch_unwind(AssertUnwindSafe(|| source.retire()));
        retire_native_home_value(retired);
        return Err(Failure::Closed);
    };
    #[cfg(feature = "beam")]
    let domain = Some(effects.identity_domain());
    #[cfg(not(feature = "beam"))]
    let domain = None;
    use dreamvm_nif::imports::ProcessImportPreparationError as Preparation;
    match dreamvm_nif::imports::prepare_process_import_arguments(source, domain) {
        Ok(recipe) => Ok(recipe),
        Err(Preparation::Unavailable) => Err(Failure::Unavailable),
        Err(Preparation::Arguments) => Err(Failure::Arguments),
        Err(Preparation::Resources) => Err(Failure::Resources),
        Err(Preparation::Incident(incident)) => {
            mailbox.close();
            if let Err(source) = effects.send_selected_native_exit_source(
                pid.clone(),
                SelectedNativeExitSource::system_limit(),
            ) {
                crate::retire_selected_native_exit_source(source);
            }
            retire_native_home_value(incident);
            Err(Failure::Closed)
        }
    }
}

// Caller-side custody while the existing readiness receipt is outstanding.
pub(crate) struct PendingProcessApply {
    target: Option<dreamvm_messaging::ProcessApplyTarget>,
    arguments: Option<dreamvm_node_substrate::ProcessApplyArguments>,
}

impl PendingProcessApply {
    pub(crate) fn new(
        target: dreamvm_messaging::ProcessApplyTarget,
        arguments: dreamvm_node_substrate::ProcessApplyArguments,
    ) -> Self {
        Self {
            target: Some(target),
            arguments: Some(arguments),
        }
    }

    pub(crate) fn into_parts(
        mut self,
    ) -> (
        dreamvm_messaging::ProcessApplyTarget,
        dreamvm_node_substrate::ProcessApplyArguments,
    ) {
        (
            self.target.take().expect("one original apply target"),
            self.arguments.take().expect("one original argument owner"),
        )
    }
}

impl Drop for PendingProcessApply {
    fn drop(&mut self) {
        if let Some(target) = self.target.take() {
            retire_native_home_value(target);
        }
        if let Some(arguments) = self.arguments.take() {
            retire_process_apply_arguments(arguments);
        }
    }
}

// Retire each known owner independently after publication has been refused.
pub(crate) fn retire_process_apply_arguments(
    arguments: dreamvm_node_substrate::ProcessApplyArguments,
) {
    use dreamvm_node_substrate::ProcessApplyArguments;
    match arguments {
        ProcessApplyArguments::Owned(roles) => {
            for role in roles {
                retire_native_home_value(role);
            }
        }
        ProcessApplyArguments::Encoded { source, .. } => retire_native_home_value(source),
        ProcessApplyArguments::Prepared { recipe, .. } => {
            drop(dreamvm_nif::imports::PreparedProcessImport::new(*recipe));
        }
    }
}

// Borrowed inputs end here; only the original recipe crosses suspension.
pub(crate) fn prepare_process_call_arguments<D: Encode, R: Encode>(
    effects: &RuntimeHostEffects,
    mailbox: &NativeMailbox,
    pid: &DreamPid,
    destination: D,
    request: R,
    timeout: Duration,
) -> Result<dreamvm_node_substrate::ProcessApplyArguments, crate::CallError> {
    let recipe = prepare_original_process_arguments(
        effects,
        Some(mailbox),
        pid,
        ProcessCallArguments {
            destination,
            request,
            timeout_millis: timeout.as_millis(),
        },
    )
    .map_err(crate::CallError::Apply)?;
    Ok(dreamvm_node_substrate::ProcessApplyArguments::Prepared {
        arity: 3,
        recipe: Box::new(recipe),
    })
}

pub(crate) fn process_import_target(
    registration: &dreamvm_nif::imports::BeamImportRegistration,
) -> dreamvm_messaging::ProcessApplyTarget {
    dreamvm_messaging::ProcessApplyTarget::Mfa {
        module: erly_symbols::Atom::known(registration.module),
        function: erly_symbols::Atom::known(registration.function),
    }
}

pub(crate) fn process_import_arguments(
    registration: &dreamvm_nif::imports::BeamImportRegistration,
    recipe: dreamvm_nif::EncodeRecipeTransfer,
) -> dreamvm_node_substrate::ProcessApplyArguments {
    dreamvm_node_substrate::ProcessApplyArguments::Prepared {
        arity: registration.arity as usize,
        recipe: Box::new(recipe),
    }
}

pub(crate) fn process_call_arguments<D: Encode + Send + 'static, R: Encode + Send + 'static>(
    destination: D,
    request: R,
    timeout: Duration,
) -> dreamvm_node_substrate::ProcessApplyArguments {
    dreamvm_node_substrate::ProcessApplyArguments::Encoded {
        arity: 3,
        source: dreamvm_nif::EncodeSource::from_owned(ProcessCallArguments {
            destination,
            request,
            timeout_millis: timeout.as_millis(),
        }),
    }
}

pub(crate) fn process_call_target() -> dreamvm_messaging::ProcessApplyTarget {
    dreamvm_messaging::ProcessApplyTarget::Mfa {
        module: Atom::known("gen_server"),
        function: Atom::known("call"),
    }
}

pub(crate) fn decode_service_init_delivery<T: Decode>(
    source: OwnedTerm,
    reply_scope: &dreamvm_messaging::ReplyScope,
) -> Delivery<T> {
    drive_selected_task_bridge_delivery(source, KernelMask::EMPTY, reply_scope)
}
