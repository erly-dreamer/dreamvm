//! `dreamvm:` module: DREAM-native observability BIFs.
//!
//! The `dreamvm:` namespace is first-party (not an OTP module): it exposes
//! DREAM's own runtime introspection. It adds `dreamvm:resource_info/0,1`, a
//! live view of the NIF resource types registered via `#[resource]` and their
//! host-process-wide live-instance counts (the count each type's allocations
//! bumps at construction and decrements at drop; see `dreamvm_resources`).
//!
//! This is a diagnostic surface, not a BEAM-compat one: there is no OTP
//! `erlang:resource_info` to differentially match. It is a purely additive
//! extension (pure-BEAM code never calls `dreamvm:*`).

use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallInstallRejection,
    NativeExitBuild, NativeOutcome,
};

use dreamvm_error::{
    MailboxAwaitStart, MailboxMessagePath, MailboxMessageResumeContext, MailboxResumeContext,
    MailboxResumeDisposition, MailboxResumeRecipe, ResumeFailure as MailboxResumeFailure,
};
use dreamvm_resources::{resource_info_all, resource_info_one};
use dreamvm_term::Pid;

use dreamvm_term::{RegionSetTermBuildRejection, RegionSetTermProjectionRejection};
use erly_symbols::Atom;

/// Enumerate native process identities in immutable pages of at most 256 rows.
/// Pass the returned continuation to `dreamvm:native_info/1` to resume the same
/// snapshot. Later process starts and exits do not change its remaining rows.
///
/// stability: experimental

#[dreamvm_bif_macro::bif(
    module = "dreamvm",
    name = "native_info",
    arity = 0,
    cost = 1,
    wants_process = true
)]
pub fn bif_native_info_0_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut dreamvm_process::ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    stage_native_info(
        caller,
        call,
        args,
        process,
        dreamvm_process::process_bif::SelectedNativeInfoQuery::Enumerate,
    )
}

/// Read native-only process metadata, or resume an immutable enumeration.
/// Dead, foreign, and ordinary BEAM PIDs return `undefined`. Malformed,
/// closed, wrong-type, and foreign-VM continuations raise `badarg`.
///
/// stability: experimental

#[dreamvm_bif_macro::bif(
    module = "dreamvm",
    name = "native_info",
    arity = 1,
    cost = 1,
    wants_process = true
)]
pub fn bif_native_info_1_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut dreamvm_process::ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    use dreamvm_process::process_bif::{
        SelectedNativeInfoQuery as Query, SelectedNativeInfoSnapshot,
    };
    let parsed = args.with_term_ref(0, |value| {
        if let Some(pid) = value.with_pid(Clone::clone)? {
            return Ok(Some(Query::Pid(pid)));
        }
        if value.tuple_arity()? != Some(3) {
            return Ok(None);
        }
        let tag = value
            .with_tuple_element(0, |tag| tag.as_atom())?
            .transpose()?;
        if !matches!(tag, Some(Some(ref tag)) if tag.as_str() == "$dreamvm_native_info_cont") {
            return Ok(None);
        }
        let retained = value
            .with_tuple_element(1, |value| value.retain_resource())?
            .transpose()?;
        let Some(Some(retained)) = retained else {
            return Ok(None);
        };
        let Ok(snapshot) =
            dreamvm_resources::Resource::<SelectedNativeInfoSnapshot>::from_resource_ref(&retained)
        else {
            return Ok(None);
        };
        let valid = snapshot
            .with_value(|snapshot| snapshot.belongs_to(process.identity_domain()))
            .unwrap_or(false);
        if !valid {
            return Ok(None);
        }
        let offset = value.with_tuple_element(2, |value| value.as_small())?;
        let Some(Some(offset)) = offset else {
            return Ok(None);
        };
        let Ok(offset) = usize::try_from(offset) else {
            return Ok(None);
        };
        Ok::<_, RegionSetTermProjectionRejection>(Some(Query::Continue { snapshot, offset }))
    });
    let query = match parsed {
        Ok(Ok(Some(query))) => query,
        Ok(Ok(None)) => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("invalid native-info input leaves the exception terminal available");
        }
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return call
                .raise(ExceptionSpec::SystemLimit)
                .expect("native-info allocation refusal leaves the exception terminal available");
        }
        _ => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("failed native-info projection leaves the exception terminal available");
        }
    };
    stage_native_info(caller, call, args, process, query)
}

fn stage_native_info<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut dreamvm_process::ProcessBifContext<'_>,
    query: dreamvm_process::process_bif::SelectedNativeInfoQuery,
) -> NativeOutcome<'call> {
    if process.current_pid() != Some(caller) {
        return call
            .raise(ExceptionSpec::RustPanic)
            .expect("mismatched native-info caller leaves the exception terminal available");
    }
    let outcome = call
        .return_atom(args, Atom::known("ok"))
        .unwrap_or_else(|rejection| {
            let exception = match rejection {
                NativeCallInstallRejection::Allocation
                | NativeCallInstallRejection::Build(
                    RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
                ) => ExceptionSpec::SystemLimit,
                _ => ExceptionSpec::RustPanic,
            };
            call.raise(exception)
                .expect("refused native-info terminal remains available")
        });
    if matches!(&outcome, NativeOutcome::Return(_)) {
        process
            .select_native_info(query)
            .expect("one process BIF stages at most one effect");
    }
    outcome
}

fn selected_get_state_target(args: BifArgs<'_>) -> Result<Pid, ()> {
    args.with_term_ref(0, |target| target.with_pid(Clone::clone))
        .map_err(|_| ())?
        .map_err(|_| ())?
        .ok_or(())
}

fn selected_get_state_timeout(args: BifArgs<'_>) -> Result<Option<u64>, ()> {
    args.with_term_ref(1, |timeout| {
        if let Some(milliseconds) = timeout.as_small() {
            return u64::try_from(milliseconds).map(Some).map_err(|_| ());
        }
        match timeout.as_atom().map_err(|_| ())? {
            Some(value) if value.as_str() == "infinity" => Ok(None),
            Some(_) | None => Err(()),
        }
    })
    .map_err(|_| ())?
}

fn build_selected_get_state_undefined<'build>(
    builder: &mut dreamvm_term::TermBuilder<'build>,
    roots: dreamvm_term::TermBuildRootCohort<'build>,
) -> Result<(), dreamvm_term::RegionSetTermBuildRejection> {
    if !roots.is_empty() {
        return Err(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm);
    }
    let value = builder.atom(Atom::known("undefined"))?;
    builder.select_result(value)
}

fn build_selected_get_state_busy<'build>(
    builder: &mut dreamvm_term::TermBuilder<'build>,
    roots: dreamvm_term::TermBuildRootCohort<'build>,
) -> Result<(), dreamvm_term::RegionSetTermBuildRejection> {
    if !roots.is_empty() {
        return Err(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm);
    }
    let value = builder.atom(Atom::known("$busy"))?;
    builder.select_result(value)
}

fn build_selected_get_state_interrupted<'build>(
    builder: &mut dreamvm_term::TermBuilder<'build>,
    roots: dreamvm_term::TermBuildRootCohort<'build>,
) -> Result<(), dreamvm_term::RegionSetTermBuildRejection> {
    if !roots.is_empty() {
        return Err(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm);
    }
    let value = builder.atom(Atom::known("interrupted"))?;
    builder.select_result(value)
}

fn build_selected_get_state_invalid_reply<'build>(
    builder: &mut dreamvm_term::TermBuilder<'build>,
    roots: dreamvm_term::TermBuildRootCohort<'build>,
) -> Result<(), dreamvm_term::RegionSetTermBuildRejection> {
    let message = builder.existing(
        roots
            .get(0)
            .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?,
    )?;
    if roots.get(1).is_some() {
        return Err(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm);
    }
    let error = builder.atom(Atom::known("error"))?;
    let invalid_reply = builder.atom(Atom::known("invalid_reply"))?;
    let reason = builder.tuple(&[invalid_reply, message])?;
    let result = builder.tuple(&[error, reason])?;
    builder.select_result(result)
}

struct SelectedGetStateMailboxRecipe;

impl MailboxResumeRecipe for SelectedGetStateMailboxRecipe {
    fn resume_message(
        self: Box<Self>,
        context: &mut MailboxMessageResumeContext<'_>,
    ) -> Result<MailboxResumeDisposition, MailboxResumeFailure> {
        if context.tuple_arity(MailboxMessagePath::root())? == Some(5)
            && context.atom_identity(MailboxMessagePath::tuple(0))? == Some(Atom::known("DOWN"))
        {
            return context.return_rootless(self, build_selected_get_state_undefined);
        }
        if context.tuple_arity(MailboxMessagePath::root())? == Some(2)
            && context.tuple_arity(MailboxMessagePath::tuple(1))? == Some(2)
        {
            match context.atom_identity(MailboxMessagePath::tuple2(1, 0))? {
                Some(tag) if tag.as_str() == "ok" => {
                    return context.return_message_role(self, MailboxMessagePath::tuple2(1, 1));
                }
                Some(tag) if tag.as_str() == "error" => {
                    return context.return_message_role(self, MailboxMessagePath::tuple(1));
                }
                Some(_) | None => {}
            }
        }
        context.return_message_role_build(
            self,
            MailboxMessagePath::root(),
            build_selected_get_state_invalid_reply,
        )
    }

    fn resume_timed_out(
        self: Box<Self>,
        context: &mut MailboxResumeContext<'_>,
    ) -> Result<MailboxResumeDisposition, MailboxResumeFailure> {
        context.return_rootless(self, build_selected_get_state_busy)
    }

    fn resume_interrupted(
        self: Box<Self>,
        context: &mut MailboxResumeContext<'_>,
    ) -> Result<MailboxResumeDisposition, MailboxResumeFailure> {
        context.return_rootless(self, build_selected_get_state_interrupted)
    }
}

/// `dreamvm_native:get_state/1` -- inspect a native process without turning a
/// busy diagnostic endpoint into a caller crash.
///
/// The request uses the same `{system, From, get_state}` protocol as
/// `sys:get_state/1`. A successful `{ok, State}` reply returns `State`
/// directly. A process that does not reply within five seconds returns
/// `'$busy'`; a process that is already gone or exits while being inspected
/// returns `undefined`.
///
/// The reply route is an OTP-style alias monitor. Finishing or timing out the
/// call removes that alias, so a late reply is dropped instead of becoming an
/// unrelated mailbox message.
///
/// stability: experimental

#[dreamvm_bif_macro::bif(
    module = "dreamvm_native",
    name = "get_state",
    arity = 1,
    cost = 3,
    wants_process = true
)]
pub fn bif_dreamvm_native_get_state_1_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut dreamvm_process::ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    if process.current_pid() != Some(caller) {
        return call
            .raise(ExceptionSpec::RustPanic)
            .expect("a mismatched get_state caller leaves the exception terminal available");
    }
    let target = match selected_get_state_target(args) {
        Ok(target) => target,
        Err(()) => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("an invalid get_state target leaves the exception terminal available");
        }
    };
    if target == *caller {
        return NativeOutcome::ExitBuild(NativeExitBuild::CallingSelf);
    }
    NativeOutcome::MailboxAwaitStart(MailboxAwaitStart::new(
        target,
        Some(5_000),
        Box::new(SelectedGetStateMailboxRecipe),
    ))
}

/// `dreamvm_native:get_state/2` uses the same process-owned mailbox recipe as
/// `get_state/1`, with an explicit non-negative timeout in milliseconds or
/// `infinity`.
///
/// stability: experimental

#[dreamvm_bif_macro::bif(
    module = "dreamvm_native",
    name = "get_state",
    arity = 2,
    cost = 3,
    wants_process = true
)]
pub fn bif_dreamvm_native_get_state_2_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut dreamvm_process::ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    if process.current_pid() != Some(caller) {
        return call
            .raise(ExceptionSpec::RustPanic)
            .expect("a mismatched get_state caller leaves the exception terminal available");
    }
    let target = match selected_get_state_target(args) {
        Ok(target) => target,
        Err(()) => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("an invalid get_state target leaves the exception terminal available");
        }
    };
    let timeout = match selected_get_state_timeout(args) {
        Ok(timeout) => timeout,
        Err(()) => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("an invalid get_state timeout leaves the exception terminal available");
        }
    };
    if target == *caller {
        return NativeOutcome::ExitBuild(NativeExitBuild::CallingSelf);
    }
    NativeOutcome::MailboxAwaitStart(MailboxAwaitStart::new(
        target,
        timeout,
        Box::new(SelectedGetStateMailboxRecipe),
    ))
}

fn selected_resource_info_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected resource_info call leaves the exception terminal available")
}

fn selected_resource_info_install_failure<'call>(
    call: &mut NativeCall<'call>,
    rejection: NativeCallInstallRejection,
) -> NativeOutcome<'call> {
    let exception = match rejection {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(
            RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
        ) => ExceptionSpec::SystemLimit,
        NativeCallInstallRejection::ForeignCall
        | NativeCallInstallRejection::ArgumentOutOfRange
        | NativeCallInstallRejection::TerminalAlreadyInstalled
        | NativeCallInstallRejection::BackendInvariant
        | NativeCallInstallRejection::Build(_) => ExceptionSpec::RustPanic,
    };
    selected_resource_info_exception(call, exception)
}

/// Return one host-process-wide snapshot as a canonical atom-keyed map.
///
/// The resource registry supplies unique labels in name order. Atom ordering
/// uses the same name order, so the lexical map builder receives exact sorted
/// keys and counts without constructing resident or owning `Term` values. Types
/// with zero live instances remain in the map, and independently linked types
/// with the same resource label contribute to one count.
///
/// stability: candidate

#[dreamvm_bif_macro::bif(module = "dreamvm", name = "resource_info", arity = 0, cost = 1)]
pub fn bif_dreamvm_resource_info_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let counts = resource_info_all();
    match call.return_built(args, &[], move |builder| {
        let mut pairs = Vec::new();
        pairs
            .try_reserve_exact(counts.len())
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        for (name, count) in counts {
            let value = builder.unsigned_integer(count as u64)?;
            pairs.push((Atom::known(name), value));
        }
        let map = builder.ordered_atom_map(&pairs)?;
        builder.select(map)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => selected_resource_info_install_failure(call, rejection),
    }
}

/// Return one registered resource label's exact count, or `undefined`.
///
/// The lexical argument is borrowed only long enough to copy its atom
/// identity. A non-atom is `badarg` and never enters the resource registry.
///
/// stability: candidate

#[dreamvm_bif_macro::bif(module = "dreamvm", name = "resource_info", arity = 1, cost = 1)]
pub fn bif_dreamvm_resource_info_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let name = match args.with_term_ref(0, |value| value.as_atom()) {
        Ok(Ok(Some(name))) => name,
        Ok(Ok(None)) => return selected_resource_info_exception(call, ExceptionSpec::Badarg),
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_resource_info_exception(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(_)) | Err(_) => {
            return selected_resource_info_exception(call, ExceptionSpec::RustPanic);
        }
    };
    let Some(count) = resource_info_one(name.as_str()) else {
        return match call.return_atom(args, Atom::known("undefined")) {
            Ok(outcome) => outcome,
            Err(rejection) => selected_resource_info_install_failure(call, rejection),
        };
    };
    match call.return_built(args, &[], move |builder| {
        let count = builder.unsigned_integer(count as u64)?;
        builder.select(count)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => selected_resource_info_install_failure(call, rejection),
    }
}

/// `dreamvm:blocking_pool_info/0` -- the in-flight dirty/offload trap count and
/// the offload pool size.
///
/// Returns `#{in_flight => N, pool_size => S | unknown}`.
///
/// `in_flight` is the number of DREAM blocking/offload closures currently
/// running on tokio blocking-pool threads. Accounting lives inside the blocking
/// closures, so unrelated async traps do not inflate the count and cancellation
/// releases the gauge only when the closure actually returns.
///
/// `pool_size` is the configured ceiling when DREAM built the runtime and passed
/// that exact value into this VM's accounting. Together with `in_flight`, it
/// shows how close this VM's DREAM work is to saturating that runtime pool.
///
/// It is `unknown` for an embedder-supplied or shared Tokio runtime unless the
/// host explicitly supplied a trustworthy cap through the composition seam.
/// Tokio exposes a momentary worker population, not the configured ceiling, so
/// DREAM does not relabel that changing value as a cap. `in_flight` still counts
/// only this VM's DREAM closures; unrelated host jobs are outside the gauge.
///
/// Cost class: O(1). Additive DREAM-native surface; pure-BEAM code never calls it.
///
/// stability: experimental -- the map is still growing (the `08-observability.md`
/// wait-profile fields are not in it yet), so the shape is not settled.

#[dreamvm_bif_macro::bif(
    module = "dreamvm",
    name = "blocking_pool_info",
    arity = 0,
    cost = 2,
    wants_process = true
)]
pub fn bif_dreamvm_blocking_pool_info_0_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    _process: &mut dreamvm_process::ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    let accounting = &crate::vm_registries::current_or_fallback().blocking_pool;
    let in_flight = accounting.in_flight() as i64;
    let pool_size = accounting.pool_size().map(|size| size as i64);
    match call.return_built(args, &[], move |builder| {
        let in_flight = builder.small(in_flight)?;
        let pool_size = match pool_size {
            Some(size) => builder.small(size)?,
            None => builder.atom(Atom::known("unknown"))?,
        };
        let map = builder.ordered_atom_map(&[
            (Atom::known("in_flight"), in_flight),
            (Atom::known("pool_size"), pool_size),
        ])?;
        builder.select(map)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => selected_resource_info_install_failure(call, rejection),
    }
}

// ---------------------------------------------------------------------------
// dreamvm:spawn_native -- the daemon's native-child front door (v0.8)
// ---------------------------------------------------------------------------

/// Start a registered Rust service with an arbitrary argument, using its type
/// atom as its registration name. Returns `{ok, Pid}` after initialization or
/// `{error, Reason}` if admission or initialization fails. An existing name
/// returns `{error, {already_started, Owner}}`. Unknown types raise
/// `{unknown_native_type, Type, KnownTypes}`. Non-atom type names raise `badarg`.
///
/// stability: experimental
#[dreamvm_bif_macro::bif(
    module = "dreamvm",
    name = "spawn_native",
    arity = 2,
    cost = 1,
    wants_process = true
)]
pub fn bif_spawn_native_2_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut dreamvm_process::ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    selected_spawn_native(caller, call, args, process, false)
}

/// Start a registered Rust service with an arbitrary argument and an explicit
/// registration name. Returns `{ok, Pid}` after initialization or `{error, Reason}`
/// on admission or initialization failure. Unknown types raise
/// `{unknown_native_type, Type, KnownTypes}`. Non-atom type or registration
/// names raise `badarg`.
///
/// stability: experimental
#[dreamvm_bif_macro::bif(
    module = "dreamvm",
    name = "spawn_native",
    arity = 3,
    cost = 1,
    wants_process = true
)]
pub fn bif_spawn_native_3_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut dreamvm_process::ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    selected_spawn_native(caller, call, args, process, true)
}

fn selected_spawn_native<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut dreamvm_process::ProcessBifContext<'_>,
    explicit_name: bool,
) -> NativeOutcome<'call> {
    if process.current_pid() != Some(caller) {
        return call
            .raise(ExceptionSpec::RustPanic)
            .expect("a mismatched native spawn caller retains its exception terminal");
    }
    let type_name = match selected_native_spawn_atom(args, 0) {
        Ok(atom) => atom,
        Err(exception) => return selected_resource_info_exception(call, exception),
    };
    let name = if explicit_name {
        match selected_native_spawn_atom(args, 2) {
            Ok(atom) => atom,
            Err(exception) => return selected_resource_info_exception(call, exception),
        }
    } else {
        type_name.clone()
    };
    let outcome = match call.return_atom(args, Atom::known("ok")) {
        Ok(outcome) => outcome,
        Err(rejection) => return selected_resource_info_install_failure(call, rejection),
    };
    if matches!(&outcome, NativeOutcome::Return(_)) {
        process
            .select_native_spawn(dreamvm_process::SelectedNativeSpawnRequest {
                type_name,
                name,
                arguments_argument: 1,
            })
            .expect("one selected native spawn call installs one effect");
    }
    outcome
}

fn selected_native_spawn_atom(args: BifArgs<'_>, index: usize) -> Result<Atom, ExceptionSpec> {
    match args.with_term_ref(index, |value| value.as_atom()) {
        Ok(Ok(Some(atom))) => Ok(atom),
        Ok(Ok(None)) => Err(ExceptionSpec::Badarg),
        Ok(Err(RegionSetTermProjectionRejection::Allocation)) => Err(ExceptionSpec::SystemLimit),
        Ok(Err(_)) | Err(_) => Err(ExceptionSpec::RustPanic),
    }
}

/// Project immutable launch input for the original loaded auth bootstrap.
///
/// This private boot bridge never reads managed cookie state. Cookie queries
/// continue through the actual registered auth process, including during init.
///
/// stability: internal
#[dreamvm_bif_macro::bif(
    module = "dreamvm_boot_driver",
    name = "auth_launch_initialization",
    arity = 0,
    cost = 1
)]
pub fn bif_auth_launch_initialization_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    use crate::vm_registries::{AuthLaunchInitialization, CookieProjectionError};
    let seed = {
        let vm = crate::vm_registries::current_or_fallback();
        let store = vm.cookies.read();
        match store {
            Ok(store) => store.auth_launch.get().cloned(),
            Err(_) => Some(Err(CookieProjectionError::Unavailable)),
        }
    };
    let seed = match seed {
        Some(Ok(seed)) => seed,
        Some(Err(error)) => {
            let spec = match error {
                CookieProjectionError::InvalidCookie => ExceptionSpec::Badarg,
                CookieProjectionError::Unavailable => ExceptionSpec::SystemLimit,
            };
            return call.raise(spec).expect("auth launch refusal terminal");
        }
        None => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("auth launch absent terminal");
        }
    };
    match call.return_built(args, &[], move |builder| {
        let value = match seed {
            AuthLaunchInitialization::Otp => builder.atom(Atom::known("otp"))?,
            AuthLaunchInitialization::Configured { cookie, peers } => {
                let cookie = builder.atom(cookie)?;
                let mut rows = builder.nil()?;
                for (node, cookie) in peers.iter().rev() {
                    let node = builder.atom(node.clone())?;
                    let cookie = builder.atom(cookie.clone())?;
                    let row = builder.tuple(&[node, cookie])?;
                    rows = builder.cons(row, rows)?;
                }
                builder.tuple(&[cookie, rows])?
            }
        };
        builder.select(value)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => selected_resource_info_install_failure(call, rejection),
    }
}
