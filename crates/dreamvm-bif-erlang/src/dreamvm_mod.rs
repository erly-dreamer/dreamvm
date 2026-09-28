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

#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_bif_traits::EnvOps;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_bif_traits::NativeSpawnError;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallInstallRejection,
    NativeExitBuild, NativeOutcome,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_error::Exception;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_error::NativeOutcome;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::{
    MailboxAwaitStart, MailboxMessagePath, MailboxMessageResumeContext, MailboxResumeContext,
    MailboxResumeDisposition, MailboxResumeRecipe, ResumeFailure as MailboxResumeFailure,
};
#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
use dreamvm_process::ProcessTable;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_resources::{ApplicationBuildInfo, NativeCrate, build_info};
use dreamvm_resources::{resource_info_all, resource_info_one};
use dreamvm_term::Pid;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{OffHeapTerm, Term};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{RegionSetTermBuildRejection, RegionSetTermProjectionRejection};
use erly_symbols::Atom;

/// An untabled, content-addressed atom term from a first-party name. No interner
/// (the name is compile-time / registry data, bounded by the type set, never by
/// input), so it needs no atom table.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn atom(name: &str) -> Term {
    Term::atom(Atom::known(name))
}

/// A UTF-8 binary term from a Rust string. The `dreamvm:build_info/0` payload
/// carries hashes, crate names, and version strings as binaries (the modern
/// Elixir-facing convention) rather than charlists or atoms -- 64-char hex
/// hashes have no business in the atom table.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn binary(s: &str) -> Term {
    Term::binary(s.as_bytes().to_vec())
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_get_state_target(args: BifArgs<'_>) -> Result<Pid, ()> {
    args.with_term_ref(0, |target| target.with_pid(Clone::clone))
        .map_err(|_| ())?
        .map_err(|_| ())?
        .ok_or(())
}

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedGetStateMailboxRecipe;

#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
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

/// `dreamvm:resource_info/0` -- a map `#{ResourceName => LiveCount}` over every
/// registered NIF resource label in this host process.
///
/// Keys are the atoms each type declared as its `#[resource]` name; values are
/// the host-process-wide live-allocation counts. Independent DREAM VMs in the
/// same process see the same snapshot. Types with zero live instances still
/// appear (they are registered at link time), so the key set is stable across
/// calls -- useful for a leak watch (`dreamvm:resource_info()` before/after). If
/// linked Rust types declare the same resource name, their counts are added.
///
/// stability: candidate
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "dreamvm", name = "resource_info", arity = 0, cost = 1)]
pub fn bif_dreamvm_resource_info_0() -> Result<Term, Exception> {
    let pairs = resource_info_all()
        .into_iter()
        .map(|(name, count)| (atom(name), Term::int(count as i64)))
        .collect();
    Ok(Term::map_from_pairs(pairs))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_resource_info_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected resource_info call leaves the exception terminal available")
}

#[cfg(feature = "term-heap-kernel-migration")]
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
/// keys and counts without constructing resident or owning `Term` values.
///
/// stability: candidate
#[cfg(feature = "term-heap-kernel-migration")]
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
            let value = builder.bigint(num_bigint::BigInt::from(count))?;
            pairs.push((Atom::known(name), value));
        }
        let map = builder.ordered_atom_map(&pairs)?;
        builder.select(map)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => selected_resource_info_install_failure(call, rejection),
    }
}

/// `dreamvm:resource_info/1` -- the host-process-wide live-instance count for a
/// single resource label named by an atom, or the atom `undefined` if no such
/// label is registered.
///
/// A non-atom argument is `badarg` (a type error on the caller's part); an
/// atom naming an unregistered label is a legitimate query that answers
/// `undefined` rather than raising.
///
/// stability: candidate
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "dreamvm", name = "resource_info", arity = 1, cost = 1)]
pub fn bif_dreamvm_resource_info_1(type_name: Term) -> Result<Term, Exception> {
    let name = type_name
        .as_atom()
        .ok_or_else(Exception::badarg_no_interner)?;
    match resource_info_one(name.atom().as_str()) {
        Some(count) => Ok(Term::int(count as i64)),
        None => Ok(atom("undefined")),
    }
}

/// Return one registered resource label's exact count, or `undefined`.
///
/// The lexical argument is borrowed only long enough to copy its atom
/// identity. A non-atom is `badarg` and never enters the resource registry.
///
/// stability: candidate
#[cfg(feature = "term-heap-kernel-migration")]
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
        let count = builder.bigint(num_bigint::BigInt::from(count))?;
        builder.select(count)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => selected_resource_info_install_failure(call, rejection),
    }
}

/// `dreamvm:build_info/0` -- describe an assembled executable's inputs.
///
/// A binary built with `dreamvm build` records its manifest, resolved lockfile,
/// application archives, and compiled-in native crates before the CLI runs.
/// This BIF projects that record as a map:
///
/// ```erlang
/// #{generated => true,
///   runtime_profile => <<"elixir">>,
///   otp_archive_sha256 => <<"...">> | undefined,
///   elixir_archive_sha256 => <<"...">> | undefined,
///   rust_target => <<"x86_64-unknown-linux-gnu">>,
///   manifest_sha256 => <<"...">>,
///   lockfile_sha256 => <<"...">>,
///   application_bundle_sha256 => <<"...">> | undefined,
///   applications => [#{name => <<"my_app">>, version => <<"1.2.3">>, sha256 => <<"...">>}],
///   natives => [#{name => <<"ex_tokenize_native">>,
///                 source => <<"1.3.0">>,
///                 rustler_shim => false}]}
/// ```
///
/// A plain distribution binary reports `generated => false`, `undefined`
/// hashes, and empty application and native lists. This is a DREAM extension;
/// OTP has no corresponding BIF.
///
/// stability: experimental
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "dreamvm", name = "build_info", arity = 0, cost = 1)]
pub fn bif_dreamvm_build_info_0() -> Result<Term, Exception> {
    let pairs = match build_info() {
        None => vec![
            (atom("generated"), atom("false")),
            (atom("runtime_profile"), atom("undefined")),
            (atom("otp_archive_sha256"), atom("undefined")),
            (atom("elixir_archive_sha256"), atom("undefined")),
            (atom("rust_target"), atom("undefined")),
            (atom("manifest_sha256"), atom("undefined")),
            (atom("lockfile_sha256"), atom("undefined")),
            (atom("application_bundle_sha256"), atom("undefined")),
            (atom("applications"), Term::nil()),
            (atom("natives"), Term::nil()),
        ],
        Some(info) => vec![
            (atom("generated"), atom("true")),
            (atom("runtime_profile"), binary(&info.runtime_profile)),
            (
                atom("otp_archive_sha256"),
                info.otp_archive_sha256
                    .as_deref()
                    .map(binary)
                    .unwrap_or_else(|| atom("undefined")),
            ),
            (
                atom("elixir_archive_sha256"),
                info.elixir_archive_sha256
                    .as_deref()
                    .map(binary)
                    .unwrap_or_else(|| atom("undefined")),
            ),
            (atom("rust_target"), binary(&info.rust_target)),
            (atom("manifest_sha256"), binary(&info.manifest_sha256)),
            (atom("lockfile_sha256"), binary(&info.lockfile_sha256)),
            (
                atom("application_bundle_sha256"),
                info.application_bundle_sha256
                    .as_deref()
                    .map(binary)
                    .unwrap_or_else(|| atom("undefined")),
            ),
            (atom("applications"), application_list(&info.applications)),
            (atom("natives"), native_list(&info.natives)),
        ],
    };
    Ok(Term::map_from_pairs(pairs))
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "dreamvm",
    name = "blocking_pool_info",
    arity = 0,
    cost = 2,
    wants_process = true
)]
pub fn bif_dreamvm_blocking_pool_info_0(
    _caller: &Pid,
    _table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    let accounting = &crate::vm_registries::current_or_fallback().blocking_pool;
    let in_flight = accounting.in_flight();
    let pool_size = match accounting.pool_size() {
        Some(n) => Term::int(n as i64),
        None => atom("unknown"),
    };
    let pairs = vec![
        (atom("in_flight"), Term::int(in_flight as i64)),
        (atom("pool_size"), pool_size),
    ];
    Ok(Term::map_from_pairs(pairs))
}

/// Read this VM's blocking pool accounting without constructing an owning
/// term graph. The selected process row retains the old caller context.
#[cfg(feature = "term-heap-kernel-migration")]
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

/// `dreamvm:native_types/0` -- every native child type this binary can spawn.
///
/// A list of atoms, the key set `dreamvm:spawn_native/2,3` accepts. Empty on a
/// node with no native host installed (a plain `dreamvm` daemon with no
/// compiled-in native crates), which is the honest answer, not an error.
///
/// stability: experimental
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "dreamvm",
    name = "native_types",
    arity = 0,
    cost = 1,
    wants_env = true
)]
pub fn bif_dreamvm_native_types_0(env: &mut dyn EnvOps) -> Result<Term, Exception> {
    let mut list = Term::nil();
    for ty in env.native_types().iter().rev() {
        list = Term::cons(atom(ty), list);
    }
    Ok(list)
}

/// `dreamvm:spawn_native/2` -- start a native (Rust) child process, linked to
/// the caller. `dreamvm:spawn_native/3` additionally registers a name.
///
/// ```erlang
/// {ok, Pid} = dreamvm:spawn_native(my_planner, InitArgs).
/// {ok, Pid} = dreamvm:spawn_native(my_planner, InitArgs, planner).
/// ```
///
/// This is THE user-facing door onto every native-process substrate v0.8 built:
/// before it, the gen_server / supervisor / async / thread homes were reachable
/// only from the Rust embedding API's own in-process `Scheduler`, so an Elixir
/// or Erlang app running in the shipped daemon could not put a Rust process in
/// its supervision tree at all.
///
/// It is `start_link`-shaped on purpose -- the child is linked to the caller
/// INSIDE the spawn factory, before the reply is sent -- so it drops straight
/// into an OTP supervisor's child spec:
///
/// ```elixir
/// %{id: :planner, start: {:dreamvm, :spawn_native, [:my_planner, [], :planner]}}
/// ```
///
/// Errors follow the OTP start contract rather than raising: `{error,
/// {already_started, Pid}}` on a name collision, `{error, Reason}` on an `init`
/// failure. Two conditions DO raise, because they are caller bugs rather than
/// start failures: a non-atom type (`badarg`), and an unknown type
/// (`{unknown_native_type, Type, Known}` -- the message names every type the
/// binary registers, because the cause is a typo or a native crate that was
/// never linked in). A node with no native host installed answers `notsup`.
/// Fiber homes acknowledge body init before returning success. Their body runs
/// on later scheduler slots while an off-scheduler bridge waits, so the
/// scheduler thread never blocks. The daemon's pre-relocation boot phase is the
/// one explicit exception: the design forbids polling a fiber before the
/// scheduler reaches its final OS thread, so boot-time fiber children
/// acknowledge after pid/name/link creation and begin running after relocation.
///
/// stability: experimental
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "dreamvm",
    name = "spawn_native",
    arity = 2,
    cost = 100,
    wants_env = true
)]
pub fn bif_dreamvm_spawn_native_2(
    env: &mut dyn EnvOps,
    native_type: Term,
    init_args: Term,
) -> Result<NativeOutcome, Exception> {
    spawn_native(env, native_type, init_args, None)
}

/// `dreamvm:spawn_native/3` -- [`bif_dreamvm_spawn_native_2`] with a registered
/// name, applied to the child atomically BEFORE its `init` runs (OTP's
/// `gen:init_it` contract).
///
/// stability: experimental
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "dreamvm",
    name = "spawn_native",
    arity = 3,
    cost = 100,
    wants_env = true
)]
pub fn bif_dreamvm_spawn_native_3(
    env: &mut dyn EnvOps,
    native_type: Term,
    init_args: Term,
    name: Term,
) -> Result<NativeOutcome, Exception> {
    let name = name
        .as_atom()
        .ok_or_else(Exception::badarg_no_interner)?
        .atom()
        .clone();
    spawn_native(env, native_type, init_args, Some(name))
}

/// The shared body of `spawn_native/2,3`.
///
/// The first production consumer of the `Env` facade: `self_pid` names the link
/// target, `native_spawner` reaches the installed C1 seam, and (for the named
/// form) `whereis` answers OTP's `{already_started, Pid}` before a request is
/// ever issued.
///
/// Returns a TRAP, never a synchronous pid: the child factory needs
/// `&mut Scheduler`, which only exists at a slot boundary, and this BIF is
/// running INSIDE a slot. See `dreamvm_bif_traits::NativeSpawner`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn spawn_native(
    env: &mut dyn EnvOps,
    native_type: Term,
    init_args: Term,
    name: Option<Atom>,
) -> Result<NativeOutcome, Exception> {
    let ty = native_type
        .as_atom()
        .ok_or_else(Exception::badarg_no_interner)?
        .atom()
        .as_str()
        .to_owned();

    // The name defaults to the TYPE atom: a native child type is a singleton
    // service unless the caller says otherwise, which is what a supervision-tree
    // entry wants. Two `spawn_native/2`s of one type therefore collide, exactly
    // as two `start_link`s of a named gen_server do -- pass a name to /3 for
    // multiple instances.
    let name = name.unwrap_or_else(|| Atom::known(&ty));

    // OTP's gen:init_it checks the name BEFORE starting anything. Answering here
    // (rather than letting the factory's register fail) means a collision costs
    // no spawn and no scheduler round-trip.
    if let Some(existing) = env.whereis(&name) {
        return Ok(NativeOutcome::Return(error_tuple(Term::tuple2(
            atom("already_started"),
            Term::pid(existing),
        ))));
    }

    let init_args = OffHeapTerm::detach(&init_args);
    let spawn = match env.request_native_spawn(&ty, init_args, Some(name)) {
        Ok(spawn) => spawn,
        Err(NativeSpawnError::NotSupported) => {
            return Ok(NativeOutcome::Return(error_tuple(atom("notsup"))));
        }
        Err(NativeSpawnError::UnknownType { requested, known }) => {
            let known_list = known
                .iter()
                .rev()
                .fold(Term::nil(), |acc, k| Term::cons(atom(k), acc));
            return Err(Exception::error(Term::tuple3(
                atom("unknown_native_type"),
                atom(&requested),
                known_list,
            )));
        }
        Err(NativeSpawnError::SchedulerGone) => {
            return Ok(NativeOutcome::Return(error_tuple(atom("shutdown"))));
        }
    };

    // Park the caller. The scheduler drains the request at its next slot
    // boundary, runs the factory under `&mut Scheduler`, and answers here.
    let fut: std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<Term, Exception>> + Send + 'static>,
    > = Box::pin(await_native_spawn(spawn));
    Ok(NativeOutcome::Trap(fut))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
async fn await_native_spawn(
    spawn: dreamvm_bif_traits::NativeSpawnFuture,
) -> Result<Term, Exception> {
    // The VM polls this future from a synchronous scheduler drive. Disable
    // Tokio's cooperative budget for the receiver while preserving its normal
    // wake behavior for off-slot callers that await it directly.
    Ok(match tokio::task::unconstrained(spawn).await {
        Ok(pid) => Term::tuple2(atom("ok"), Term::pid(pid)),
        Err(reason) => error_tuple(reason.into_term()),
    })
}

/// `{error, Reason}` -- the OTP start-function failure shape.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn error_tuple(reason: Term) -> Term {
    Term::tuple2(atom("error"), reason)
}

/// Build the `natives` list: a proper list of
/// `#{name => B, source => B, rustler_shim => boolean()}` maps in manifest
/// order. Folded from the tail so the emitted list preserves the declared
/// order.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn native_list(natives: &[NativeCrate]) -> Term {
    let mut list = Term::nil();
    for nc in natives.iter().rev() {
        let entry = Term::map_from_pairs(vec![
            (atom("name"), binary(&nc.name)),
            (atom("source"), binary(&nc.source)),
            (
                atom("rustler_shim"),
                atom(if nc.rustler_shim { "true" } else { "false" }),
            ),
        ]);
        list = Term::cons(entry, list);
    }
    list
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn application_list(applications: &[ApplicationBuildInfo]) -> Term {
    let mut list = Term::nil();
    for application in applications.iter().rev() {
        let entry = Term::map_from_pairs(vec![
            (atom("name"), binary(&application.name)),
            (atom("version"), binary(&application.version)),
            (atom("sha256"), binary(&application.sha256)),
        ]);
        list = Term::cons(entry, list);
    }
    list
}

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    use super::*;
    use dreamvm_term::ReprView;

    /// Look up `key` in a map term, returning its value.
    fn map_get(map: &Term, key: &str) -> Term {
        let wanted = atom(key);
        match map.view() {
            ReprView::Map(sm) => sm
                .as_slice()
                .iter()
                .find(|(k, _)| *k == wanted)
                .map(|(_, v)| v.clone())
                .unwrap_or_else(|| panic!("key {key:?} not in map")),
            other => panic!("expected a map, got {other:?}"),
        }
    }

    #[test]
    fn native_spawn_returns_the_exact_factory_reason() {
        let reason = Term::tuple2(atom("rejected"), Term::int(17));
        let (tx, rx) = tokio::sync::oneshot::channel();
        tx.send(Err(OffHeapTerm::detach(&reason)))
            .expect("receiver remains live");
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime builds");
        let spawn: dreamvm_bif_traits::NativeSpawnFuture =
            Box::pin(async move { rx.await.expect("native spawn producer remains live") });
        let reply = runtime
            .block_on(await_native_spawn(spawn))
            .expect("native spawn reply is a value");
        assert_eq!(reply, error_tuple(reason));
    }

    /// A VM using a host-lent runtime reports an unknown ceiling rather than
    /// guessing from Tokio's changing worker population.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn blocking_pool_info_reports_unknown_for_an_unspecified_runtime_ceiling() {
        use dreamvm_atom_table::AtomTable;
        use dreamvm_process::SpawnOpts;
        use std::sync::Arc;

        crate::set_current_vm(Arc::new(crate::VmRegistries::new()));
        let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
        let caller_key = table.spawn(SpawnOpts::default());
        let caller = table
            .resident_pid(&caller_key)
            .expect("spawned caller is resident");

        let info = bif_dreamvm_blocking_pool_info_0_inner(
            &caller,
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .expect("blocking_pool_info/0 never raises");
        assert_eq!(
            map_get(&info, "in_flight"),
            Term::int(0),
            "a quiet blocking pool has no in-flight work"
        );
        assert_eq!(
            map_get(&info, "pool_size"),
            atom("unknown"),
            "the VM composition supplied no trustworthy ceiling"
        );
        crate::clear_current_vm();
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn blocking_pool_info_does_not_count_an_unrelated_pending_trap() {
        use dreamvm_atom_table::AtomTable;
        use dreamvm_process::SpawnOpts;
        use std::sync::Arc;

        let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
        let caller_key = table.spawn(SpawnOpts::default());
        let caller = table
            .resident_pid(&caller_key)
            .expect("spawned caller is resident");
        let socket_waiter = table.spawn(SpawnOpts::default());
        let future: dreamvm_process::TrapFuture = Box::pin(async { Ok(Term::nil()) });
        assert!(table.install_pending_trap(&socket_waiter, future));
        assert_eq!(table.pending_trap_count(), 1, "the trap setup is real");

        let info = bif_dreamvm_blocking_pool_info_0_inner(
            &caller,
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .expect("blocking_pool_info/0 never raises");
        assert_eq!(
            map_get(&info, "in_flight"),
            Term::int(0),
            "an async pending trap is not blocking-pool work"
        );
    }

    /// Two live VMs can alternate on one OS thread and one local pid without
    /// sharing their runtime ceiling or active-work gauge.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn blocking_pool_info_alternates_between_known_and_unknown_vms() {
        use dreamvm_atom_table::AtomTable;
        use dreamvm_process::SpawnOpts;
        use std::sync::Arc;

        let mut known = crate::VmRegistries::new();
        known.blocking_pool = Arc::new(
            dreamvm_resources::blocking_pool::BlockingPoolAccounting::with_known_pool_size(7),
        );
        let known = Arc::new(known);
        let unknown = Arc::new(crate::VmRegistries::new());
        let unknown_accounting = Arc::clone(&unknown.blocking_pool);

        let mut known_table = ProcessTable::new(Arc::new(AtomTable::default()));
        let mut unknown_table = ProcessTable::new(Arc::new(AtomTable::default()));
        let known_key = known_table.spawn(SpawnOpts::default());
        let known_caller = known_table
            .resident_pid(&known_key)
            .expect("known caller is resident");
        let unknown_key = unknown_table.spawn(SpawnOpts::default());
        let unknown_caller = unknown_table
            .resident_pid(&unknown_key)
            .expect("unknown caller is resident");
        assert_eq!(
            known_caller, unknown_caller,
            "fresh nonode VMs deliberately collide on their first local pid"
        );

        crate::set_current_vm(Arc::clone(&known));
        let info = known.blocking_pool.run_tracked(|| {
            bif_dreamvm_blocking_pool_info_0_inner(
                &known_caller,
                &mut dreamvm_process::ResidentOps::bind(&mut known_table, None),
            )
            .expect("blocking_pool_info/0 never raises")
        });
        assert_eq!(map_get(&info, "pool_size"), Term::int(7));
        assert_eq!(map_get(&info, "in_flight"), Term::int(1));

        crate::set_current_vm(unknown);
        let info = unknown_accounting.run_tracked(|| {
            bif_dreamvm_blocking_pool_info_0_inner(
                &unknown_caller,
                &mut dreamvm_process::ResidentOps::bind(&mut unknown_table, None),
            )
            .expect("blocking_pool_info/0 never raises")
        });
        assert_eq!(map_get(&info, "pool_size"), atom("unknown"));
        assert_eq!(map_get(&info, "in_flight"), Term::int(1));

        crate::set_current_vm(known);
        let info = bif_dreamvm_blocking_pool_info_0_inner(
            &known_caller,
            &mut dreamvm_process::ResidentOps::bind(&mut known_table, None),
        )
        .expect("blocking_pool_info/0 never raises");
        assert_eq!(map_get(&info, "pool_size"), Term::int(7));
        assert_eq!(map_get(&info, "in_flight"), Term::int(0));
        crate::clear_current_vm();
    }

    // nextest isolates each test in its own process, so the build-info registry
    // is unstamped here: the BIF must report a plain, non-generated binary.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn build_info_reports_non_generated_binary_when_unstamped() {
        let info = bif_dreamvm_build_info_0_inner().expect("build_info/0 never raises");
        assert!(
            map_get(&info, "generated") == atom("false"),
            "an unstamped binary is not a `dreamvm build` output"
        );
        assert!(
            map_get(&info, "manifest_sha256") == atom("undefined"),
            "no manifest hash without a manifest"
        );
        assert_eq!(map_get(&info, "rust_target"), atom("undefined"));
        assert_eq!(map_get(&info, "otp_archive_sha256"), atom("undefined"));
        assert_eq!(map_get(&info, "elixir_archive_sha256"), atom("undefined"));
        assert!(
            map_get(&info, "application_bundle_sha256") == atom("undefined"),
            "no application hash without embedded applications"
        );
        assert_eq!(map_get(&info, "applications"), Term::nil());
        assert!(
            map_get(&info, "natives") == Term::nil(),
            "nothing third-party is compiled in"
        );
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn native_build_info_preserves_the_rustler_shim_choice() {
        let entries = native_list(&[
            NativeCrate {
                name: "ported".into(),
                source: "path:native/ported".into(),
                rustler_shim: true,
            },
            NativeCrate {
                name: "native".into(),
                source: "1.0.0".into(),
                rustler_shim: false,
            },
        ]);
        let values = match entries.view() {
            ReprView::Cons(first, tail) => match tail.view() {
                ReprView::Cons(second, tail) if tail.is_nil() => {
                    vec![first.clone(), second.clone()]
                }
                other => panic!("expected two native entries, got tail {other:?}"),
            },
            other => panic!("expected native list, got {other:?}"),
        };
        assert_eq!(map_get(&values[0], "rustler_shim"), atom("true"));
        assert_eq!(map_get(&values[1], "rustler_shim"), atom("false"));
    }
}
