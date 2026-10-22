//! Descriptor-local OTP socket options and their selected result publication.

use super::*;

pub(super) fn set<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(registry) = current_prim_socket_registry() else {
        return selected_socket_raise(call, ExceptionSpec::SystemLimit);
    };
    let key = match selected_socket_key(args, &registry) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    if registry.get(&key).is_none() && registry.closed_info(&key).is_none() {
        return selected_socket_raise(call, ExceptionSpec::Badarg);
    }
    let native = match selected_socket_option_number(args, 4) {
        Ok(Some(native)) => native,
        Ok(None) => return selected_socket_raise(call, ExceptionSpec::Badarg),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let option = match selected_socket_option_number(args, 2) {
        Ok(Some(option)) => option,
        Ok(None) => return selected_socket_integer_range(call, args, 2),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let level = match selected_option_level(args) {
        Ok(level) => level,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    if matches!(&level, SelectedOptionLevel::IntegerRange) {
        return selected_socket_integer_range(call, args, 1);
    }
    if matches!(&level, SelectedOptionLevel::Otp) && native != 0 {
        return selected_socket_raise(call, ExceptionSpec::Badarg);
    }
    if matches!(&level, SelectedOptionLevel::Otp)
        && native == 0
        && !matches!(
            option,
            1001 | 1002 | 1003 | 1004 | 1006 | 1007 | 1009 | 1010 | 1011
        )
    {
        if registry.get(&key).is_none() && registry.closed_info(&key).is_none() {
            return selected_socket_raise(call, ExceptionSpec::Badarg);
        }
        return invalid_option(option);
    }
    let Some(slot) = registry.get(&key) else {
        return if registry.closed_info(&key).is_some() {
            selected_open_result(call, args, "error", "closed")
        } else {
            selected_socket_raise(call, ExceptionSpec::Badarg)
        };
    };
    match level {
        SelectedOptionLevel::Native(level) => {
            return if native == 0 {
                selected_plain_set(call, args, Arc::clone(&slot), level, option)
            } else {
                selected_native_set(call, args, Arc::clone(&slot), level, option)
            };
        }
        SelectedOptionLevel::IntegerRange => return selected_socket_integer_range(call, args, 1),
        SelectedOptionLevel::Otp if native == 0 => {}
        SelectedOptionLevel::Otp => return selected_socket_raise(call, ExceptionSpec::Badarg),
    }
    if matches!(option, 1001 | 1002 | 1006 | 1007) {
        return set_scalar(call, args, &slot, option);
    }
    if option == 1010 {
        return set_registry(call, args, &slot);
    }
    if option == 1009 {
        let Some(caller) = async_bif::owning_pid_attribution() else {
            return selected_socket_raise(call, ExceptionSpec::NoRuntime);
        };
        if caller.local_parts(&registry.identity_domain).is_none() {
            return selected_socket_raise(call, ExceptionSpec::NoRuntime);
        }
        return socket_meta_selected::start_set(slot, caller);
    }
    if option == 1003 {
        return selected_set_controller(call, args, &registry, key, &slot);
    }
    if option == 1011 {
        let state = slot.state.lock().expect("socket slot poisoned");
        if matches!(&*state, SockState::Closed) {
            return selected_open_result(call, args, "error", "closed");
        }
        let value = match selected_socket_atom_arg(args, 3) {
            Ok(Some(value)) if value.as_str() == "true" => true,
            Ok(Some(value)) if value.as_str() == "false" => false,
            Ok(_) => return selected_open_result(call, args, "invalid", "value"),
            Err(exception) => return selected_socket_raise(call, exception),
        };
        let outcome = call
            .return_atom(args, Atom::known("ok"))
            .unwrap_or_else(|failure| {
                selected_socket_raise(call, selected_socket_install_failure(failure))
            });
        if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
            slot.otp
                .lock()
                .expect("socket otp options poisoned")
                .select_read = value;
        }
        return outcome;
    }
    if option != 1004 {
        return selected_open_result(call, args, "invalid", "socket_option");
    }
    let state = slot.state.lock().expect("socket slot poisoned");
    if matches!(&*state, SockState::Closed) {
        return selected_open_result(call, args, "error", "closed");
    }
    let value = match args.with_term_ref(3, selected_rcvbuf_value) {
        Ok(Ok(value)) => value,
        Ok(Err(exception)) => return selected_socket_raise(call, exception),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_socket_raise(call, ExceptionSpec::SystemLimit);
        }
        Err(_) => return selected_socket_raise(call, ExceptionSpec::RustPanic),
    };
    let Some((reads, size)) = value else {
        return selected_open_result(call, args, "invalid", "value");
    };
    let outcome = match call.return_atom(args, Atom::known("ok")) {
        Ok(outcome) => outcome,
        Err(failure) => {
            return selected_socket_raise(call, selected_socket_install_failure(failure));
        }
    };
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        let mut otp = slot.otp.lock().expect("socket otp options poisoned");
        otp.rnum = reads;
        otp.rbufsz = size;
    }
    drop(state);
    outcome
}

pub(super) fn get<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(registry) = current_prim_socket_registry() else {
        return selected_socket_raise(call, ExceptionSpec::SystemLimit);
    };
    let key = match selected_socket_key(args, &registry) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    if registry.get(&key).is_none() && registry.closed_info(&key).is_none() {
        return selected_socket_raise(call, ExceptionSpec::Badarg);
    }
    let option = match selected_socket_option_number(args, 2) {
        Ok(Some(option)) => option,
        Ok(None) => return selected_socket_integer_range(call, args, 2),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let level = match selected_option_level(args) {
        Ok(level) => level,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    if matches!(&level, SelectedOptionLevel::IntegerRange) {
        return selected_socket_integer_range(call, args, 1);
    }
    if matches!(&level, SelectedOptionLevel::Otp) && option == 1010 {
        if let Some(slot) = registry.get(&key) {
            return return_boolean(
                call,
                args,
                slot.registry.use_registry.load(Ordering::Acquire),
            );
        }
        if let Some(closed) = registry.closed_info(&key) {
            return return_boolean(call, args, closed.use_registry);
        }
        return selected_socket_raise(call, ExceptionSpec::Badarg);
    }
    if matches!(&level, SelectedOptionLevel::Otp)
        && !matches!(
            option,
            1001 | 1002 | 1003 | 1004 | 1006 | 1007 | 1008 | 1009 | 1011 | 1999
        )
    {
        if registry.get(&key).is_none() && registry.closed_info(&key).is_none() {
            return selected_socket_raise(call, ExceptionSpec::Badarg);
        }
        return invalid_option(option);
    }
    let Some(slot) = registry.get(&key) else {
        return if registry.closed_info(&key).is_some() {
            selected_open_result(call, args, "error", "closed")
        } else {
            selected_socket_raise(call, ExceptionSpec::Badarg)
        };
    };
    match level {
        SelectedOptionLevel::Native(level) => {
            return selected_plain_get(call, args, &slot, level, option);
        }
        SelectedOptionLevel::IntegerRange => return selected_socket_integer_range(call, args, 1),
        SelectedOptionLevel::Otp => {}
    }
    if matches!(option, 1001 | 1002 | 1003 | 1006 | 1007 | 1999) {
        return get_scalar(call, args, &slot, option);
    }
    if option == 1009 {
        return socket_meta_selected::start_get(slot);
    }
    if option == 1008 {
        let fd = {
            let state = slot.state.lock().expect("socket slot poisoned");
            if matches!(&*state, SockState::Closed) {
                return selected_open_result(call, args, "error", "closed");
            }
            slot.origin.reported_fd().unwrap_or(slot.primary_fd)
        };
        return call
            .return_built(args, &[], move |builder| {
                let ok = builder.atom(Atom::known("ok"))?;
                let fd = builder.signed_integer(i64::from(fd))?;
                let result = builder.tuple(&[ok, fd])?;
                builder.select(result)
            })
            .unwrap_or_else(|failure| {
                selected_socket_raise(call, selected_socket_install_failure(failure))
            });
    }
    if option == 1011 {
        let select_read = {
            let state = slot.state.lock().expect("socket slot poisoned");
            if matches!(&*state, SockState::Closed) {
                return selected_open_result(call, args, "error", "closed");
            }
            slot.otp
                .lock()
                .expect("socket otp options poisoned")
                .select_read
        };
        return call
            .return_built(args, &[], move |builder| {
                let ok = builder.atom(Atom::known("ok"))?;
                let value =
                    builder.atom(Atom::known(if select_read { "true" } else { "false" }))?;
                let result = builder.tuple(&[ok, value])?;
                builder.select(result)
            })
            .unwrap_or_else(|failure| {
                selected_socket_raise(call, selected_socket_install_failure(failure))
            });
    }
    if option != 1004 {
        return selected_open_result(call, args, "invalid", "socket_option");
    }
    let (reads, size) = {
        let state = slot.state.lock().expect("socket slot poisoned");
        if matches!(&*state, SockState::Closed) {
            return selected_open_result(call, args, "error", "closed");
        }
        let otp = slot.otp.lock().expect("socket otp options poisoned");
        (otp.rnum, otp.rbufsz)
    };
    call.return_built(args, &[], move |builder| {
        let size = match i64::try_from(size) {
            Ok(size) => builder.signed_integer(size)?,
            Err(_) => builder.bigint(num_bigint::BigInt::from(size))?,
        };
        let value = if reads == 0 {
            size
        } else {
            let reads = builder.signed_integer(i64::from(reads))?;
            builder.tuple(&[reads, size])?
        };
        let ok = builder.atom(Atom::known("ok"))?;
        let result = builder.tuple(&[ok, value])?;
        builder.select(result)
    })
    .unwrap_or_else(|failure| selected_socket_raise(call, selected_socket_install_failure(failure)))
}

fn return_boolean<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    value: bool,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.return_built(args, &[], |builder| {
        let ok = builder.atom(Atom::known("ok"))?;
        let value = builder.atom(Atom::known(if value { "true" } else { "false" }))?;
        let result = builder.tuple(&[ok, value])?;
        builder.select(result)
    })
    .unwrap_or_else(|failure| selected_socket_raise(call, selected_socket_install_failure(failure)))
}

fn control_size(value: TermRef<'_>, default: usize) -> Result<Option<usize>, ExceptionSpec> {
    if value
        .as_atom()
        .map_err(selected_option_projection_failure)?
        .is_some_and(|atom| atom.as_str() == "default")
    {
        return Ok(Some(default));
    }
    match value
        .integer_sign_magnitude()
        .map_err(selected_option_projection_failure)?
    {
        RegionSetIntegerSignMagnitude::Nonnegative(size) if size > 0 => {
            if libc::c_ulong::try_from(size).is_err() {
                return Ok(None);
            }
            Ok(usize::try_from(size).ok())
        }
        _ => Ok(None),
    }
}

fn set_scalar<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    slot: &Slot,
    option: i32,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let state = slot.state.lock().expect("socket slot poisoned");
    if matches!(&*state, SockState::Closed) {
        return selected_open_result(call, args, "error", "closed");
    }
    let value = if matches!(option, 1001 | 1002) {
        match selected_socket_atom_arg(args, 3) {
            Ok(Some(atom)) if atom.as_str() == "true" => 1,
            Ok(Some(atom)) if atom.as_str() == "false" => 0,
            Ok(_) => return selected_open_result(call, args, "invalid", "value"),
            Err(exception) => return selected_socket_raise(call, exception),
        }
    } else {
        let default = if option == 1006 {
            OTP_RECV_CTRL_BUFFER_SIZE_DEFAULT
        } else {
            OTP_SEND_CTRL_BUFFER_SIZE_DEFAULT
        };
        match args.with_term_ref(3, |value| control_size(value, default)) {
            Ok(Ok(Some(value))) => value,
            Ok(Ok(None)) => return selected_open_result(call, args, "invalid", "value"),
            Ok(Err(exception)) => return selected_socket_raise(call, exception),
            Err(BifArgAccessRejection::Projection(
                RegionSetTermProjectionRejection::Allocation,
            )) => return selected_socket_raise(call, ExceptionSpec::SystemLimit),
            Err(_) => return selected_socket_raise(call, ExceptionSpec::RustPanic),
        }
    };
    let outcome = call
        .return_atom(args, Atom::known("ok"))
        .unwrap_or_else(|failure| {
            selected_socket_raise(call, selected_socket_install_failure(failure))
        });
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        let mut otp = slot.otp.lock().expect("socket otp options poisoned");
        match option {
            1001 => otp.debug = value != 0,
            1002 => otp.iow = value != 0,
            1006 => otp.rctrlsz = value,
            1007 => otp.wctrlsz = value,
            _ => unreachable!("scalar setter receives one supported OTP option"),
        }
    }
    drop(state);
    outcome
}

fn get_scalar<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    slot: &Slot,
    option: i32,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let state = slot.state.lock().expect("socket slot poisoned");
    if matches!(&*state, SockState::Closed) {
        return selected_open_result(call, args, "error", "closed");
    }
    if option == 1003 {
        let owner = slot.owner.lock().expect("socket owner poisoned");
        let Some(owner) = owner.as_ref() else {
            return selected_socket_raise(call, ExceptionSpec::RustPanic);
        };
        return call
            .return_built(args, &[], |builder| {
                let ok = builder.atom(Atom::known("ok"))?;
                let owner = builder.pid(owner.clone())?;
                let result = builder.tuple(&[ok, owner])?;
                builder.select(result)
            })
            .unwrap_or_else(|failure| {
                selected_socket_raise(call, selected_socket_install_failure(failure))
            });
    }
    if option == 1999 {
        let domain = match slot.domain {
            SockDomain::Inet => "inet",
            SockDomain::Inet6 => "inet6",
            SockDomain::Local => "local",
        };
        return selected_open_result(call, args, "ok", domain);
    }
    let otp = slot.otp.lock().expect("socket otp options poisoned");
    match option {
        1001 => return_boolean(call, args, otp.debug),
        1002 => return_boolean(call, args, otp.iow),
        1006 | 1007 => {
            let size = if option == 1006 {
                otp.rctrlsz
            } else {
                otp.wctrlsz
            };
            call.return_built(args, &[], |builder| {
                let ok = builder.atom(Atom::known("ok"))?;
                let size = match i64::try_from(size) {
                    Ok(size) => builder.signed_integer(size)?,
                    Err(_) => builder.bigint(num_bigint::BigInt::from(size))?,
                };
                let result = builder.tuple(&[ok, size])?;
                builder.select(result)
            })
            .unwrap_or_else(|failure| {
                selected_socket_raise(call, selected_socket_install_failure(failure))
            })
        }
        _ => unreachable!("scalar getter receives one supported OTP option"),
    }
}

fn set_registry<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    slot: &Slot,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let state = slot.state.lock().expect("socket slot poisoned");
    if matches!(&*state, SockState::Closed) || slot.closing.load(Ordering::Acquire) {
        return selected_open_result(call, args, "error", "closed");
    }
    match selected_socket_atom_arg(args, 3) {
        Ok(Some(atom)) if atom.as_str() == "true" => {}
        Ok(_) => return selected_open_result(call, args, "invalid", "value"),
        Err(exception) => return selected_socket_raise(call, exception),
    }
    let notification = if !slot.registry.use_registry.load(Ordering::Acquire) {
        match prepare_socket_registry_notification(
            call,
            &slot.registry.registry_inbox,
            true,
            &slot.registry.socket_ref,
        ) {
            Ok(notification) => Some(notification),
            Err(exception) => return selected_socket_raise(call, exception),
        }
    } else {
        None
    };
    let outcome = call
        .return_atom(args, Atom::known("ok"))
        .unwrap_or_else(|failure| {
            selected_socket_raise(call, selected_socket_install_failure(failure))
        });
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_))
        && !slot.registry.use_registry.swap(true, Ordering::AcqRel)
    {
        notification
            .expect("the descriptor lock protects registry enabling")
            .commit(call);
    }
    drop(state);
    outcome
}

use dreamvm_error::{
    YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep,
    YieldingMapSnapshotId, YieldingResumeContext, YieldingResumeFailure, YieldingRootId,
    YieldingRootSeed,
};

/// The encoded option is a scalar fact, so an exception needs no retained graph.
fn invalid_option<'call>(option: i32) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(YieldingBifStart::new(InvalidOption(
        option,
    )))
}

struct InvalidOption(i32);
impl YieldingBifSeed for InvalidOption {
    fn root_seed_count(&self) -> usize {
        0
    }
    fn root_seed(&self, _: usize) -> Option<YieldingRootSeed> {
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
        Ok(self)
    }
}
impl YieldingBifContinuation for InvalidOption {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        context.raise_error(&[], |builder, _| {
            let invalid = builder.atom(Atom::known("invalid"))?;
            let option_tag = builder.atom(Atom::known("otp_socket_option"))?;
            let option = builder.signed_integer(i64::from(self.0))?;
            let detail = builder.tuple(&[option_tag, option])?;
            let reason = builder.tuple(&[invalid, detail])?;
            builder.select_result(reason)
        })?;
        Ok(YieldingBifStep::Complete { reductions: 1 })
    }
}
