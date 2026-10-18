//! Kernel I/O processes and custom `-user` starts.

use super::*;

/// Register the kernel I/O processes used before user startup.
///
/// Dispatches `dreamvm_user_io:ensure_kernel_io/0` through the boot executor.
/// That function spawns + registers a lightweight io_server under
/// `standard_error` (routing output to host stderr) and, when no `user` is yet
/// registered, under `user` (routing to host stdout), plus a minimal
/// `user_drv`-shaped responder (when no `user_drv` is yet registered) that
/// answers `shell:start_interactive/1`'s raw-mode probe with OTP's
/// `{error, enotsup}` / `ok` instead of the `noproc` crash a missing `user_drv`
/// would cause (the path `etop:start/1` exercises). All three are `whereis`
/// guarded so the call is idempotent.
///
/// # Why this exists
///
/// Non-interactive launch modes still need live `user` and `standard_error`
/// names because tools such as `erlc`, `escript`, and Elixir's I/O setup route
/// ordinary io_server requests through them. `dreamvm_user_io` supplies that
/// no-TTY protocol. Interactive launch modes start OTP's full
/// `user_drv`/`group` stack over DREAM's native `prim_tty` implementation.
pub(super) fn register_kernel_io_processes(
    scheduler: &mut Scheduler,
    boot_distribution: Option<&mut DistributionRuntime>,
) -> Result<(), DaemonError> {
    use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript};
    use erly_symbols::Atom;

    // OTP's `-user <Mod>` boot flag selects the user-process module:
    // `user_sup:check_flags/3` maps `{user, [User]}` -> `{list_to_atom(User),
    // start, []}` and `start_user/3` does `apply(Mod, start, [])`
    // (lib/kernel/src/user_sup.erl). A common case is `peer:start/0`:
    // `peer:start(#{connection => standard_io})` re-execs this binary with
    // `-user peer` so the child's `user` process is peer's stdio control
    // io_server (it reads the fd0 control stream and writes `{started, node()}`
    // back to the origin). DREAM's default non-interactive `user` is
    // `dreamvm_user_io`;
    // honour a custom, loadable `-user <Mod>` by yielding the `user` slot to it.
    //
    // `init_args().get("user")` is `Some([["peer"]])` for `-user peer` and
    // `None` for a default boot (the `dreamvm_user_io` default is a get_argument
    // intercept fallback, not a real init-args flag). The default and the
    // explicit `-user dreamvm_user_io` cases both stay on the byte-identical
    // `ensure_kernel_io/0` path.
    let user_mod: Option<String> = custom_user_mod(scheduler);

    // For a custom `-user <Mod>` the `user` slot is left free here and filled
    // later by `start_custom_user_process` (post-shim): the custom user process
    // (peer's stdio control io_server) opens a `{fd, 0, 1}` port whose handshake
    // write only reaches fd1 from the post-boot scheduler-drive context, not
    // from this early kernel-io boot script.
    let function: &[u8] = if user_mod.is_some() {
        b"ensure_kernel_io_no_user"
    } else {
        b"ensure_kernel_io"
    };

    let script = BootScript {
        name: "kernel_io".into(),
        version: "1.0".into(),
        instructions: vec![BootInstruction::Apply(ApplyEntry {
            module: Atom::from_utf8(b"dreamvm_user_io").expect("static atom"),
            function: Atom::from_utf8(function).expect("static atom"),
            args: vec![],
        })],
    };

    run_boot_executor_with_distribution(scheduler, &script, boot_distribution, false)
        .map_err(|e| DaemonError::load(format!("kernel IO bring-up: {e}")))?;
    dreamvm_sched::controllers::boot_executor::admit_boot_init_identity(scheduler)
        .map_err(|e| DaemonError::load(format!("init identity admission: {e}")))?;

    match user_mod.as_deref() {
        Some(module) => daemon_note!(
            "dreamvm daemon: kernel IO tree registered (standard_error + user_drv; \
             user deferred to {module}:start/0 per -user flag)"
        ),
        None => daemon_note!(
            "dreamvm daemon: kernel IO tree registered (standard_error + user + user_drv)"
        ),
    }
    Ok(())
}

/// Honour OTP's `-user <Mod>` boot flag by applying `<Mod>:start/0` as the
/// `user` process, AFTER the early kernel-io bring-up and the erl-shim flags.
///
/// OTP's `user_sup:check_flags/3` maps `{user, [User]}` -> `{list_to_atom(User),
/// start, []}` and `start_user/3` does `apply(Mod, start, [])`
/// (`lib/kernel/src/user_sup.erl:124,105`). The headline case is `-user peer`:
/// `peer:start(#{connection => standard_io})` re-execs this binary with
/// `-user peer`, and `peer:start/0` spawns the stdio control io_server, registers
/// it as `user`, and writes `{started, node()}` back to the origin over a
/// `open_port({fd, 0, 1})` port (`lib/stdlib/src/peer.erl:1361,1441`).
///
/// # Why post-shim, not in `register_kernel_io_processes`
///
/// This runs at the same boot point as the `-eval`/`-s`/`-run` shim apply, after
/// the early kernel-io bring-up: a quiet user process (peer parks in `receive`
/// the instant its handshake is out) needs the boot driver kept alive long
/// enough for its io_server to register `user` and issue the handshake write --
/// `start_user_process/1` does that settle. The bytes reach fd1 via the
/// `{fd, 0, 1}` port write's flush (`Port::write`, `dreamvm-port`); without that
/// flush the lone handshake sat in `tokio::io::stdout()`'s buffer and the origin
/// timed out.
///
/// `peer:start/0` wraps its body in `catch _:_ -> erlang:halt(1)`, so a failure
/// to bring up the control channel halts the child loudly (the origin's
/// `peer:start/1` then surfaces it). The apply returning the channel-handler pid
/// is the success path; any boot-script error is surfaced as a daemon load error.
///
/// The apply is dispatched through `dreamvm_user_io:start_user_process/1`, which
/// applies `<Mod>:start/0` and then keeps the boot driver alive (short timer
/// ticks) until the spawned user process has registered `user` and had a slot to
/// issue its startup handshake write. See `start_user_process/1`.
pub(super) fn start_custom_user_process(
    scheduler: &mut Scheduler,
    user_mod: &str,
) -> Result<(), DaemonError> {
    use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript};
    use dreamvm_sched::BootExecutor;
    use erly_symbols::Atom;

    let mod_atom = Atom::from_utf8(user_mod.as_bytes())
        .map_err(|_| DaemonError::load("-user <Mod> start: atom table exhausted"))?;

    let script = BootScript {
        name: "user_process".into(),
        version: "1.0".into(),
        instructions: vec![BootInstruction::Apply(ApplyEntry {
            module: Atom::from_utf8(b"dreamvm_user_io").expect("static atom"),
            function: Atom::from_utf8(b"start_user_process").expect("static atom"),
            args: vec![erly_etf::Term::Atom(mod_atom)],
        })],
    };

    BootExecutor::new(scheduler)
        .run(&script)
        .map_err(|e| DaemonError::load(format!("-user {user_mod} start: {e}")))?;

    daemon_note!("dreamvm daemon: user process started via {user_mod}:start/0 (-user flag)");
    Ok(())
}

/// Honour OTP's `-user <Mod>` boot flag on the DISTRIBUTED path by SPAWNING
/// `<Mod>:start/0` as a free-running BEAM process that the daemon serve loop
/// (`run_until_signal`) drives concurrently with the dist receive loop -- as
/// opposed to [`start_custom_user_process`], which pumps it to completion inline
/// on the boot driver.
///
/// # Why a concurrent spawn (the boot-concurrency fix)
///
/// A DEFAULT-DISTRIBUTION peer child (`peer:start(#{name => ...})` with no
/// `connection` option) re-execs this binary with `-user peer -origin
/// <Base64OriginPid>`. Its `peer:start/0` dist branch makes a SYNCHRONOUS
/// `gen_server:call(OriginProcess, {starting, node()})` over Erlang
/// distribution (`lib/stdlib/src/peer.erl::start_peer_channel_handler/0`, the
/// `{ok, [[Base64EncProc]]}` clause). Completing that call requires the daemon
/// serve loop to be live: the call's `monitor(OriginProcess)` parks a
/// BEAM-triggered connect request that `drain_beam_connect_requests` dials, the
/// gen_call message rides a `pending_dist_send` that `flush_pending_dist_sends`
/// flushes, and the `ok` reply arrives over `DreamNode::poll_all`. Driving the
/// `-user` process to completion BEFORE that loop starts (the
/// `start_custom_user_process` path) deadlocks -- none of those legs runs -- and
/// the origin's `peer:start_link/1` surfaces `{'EXIT', timeout}`.
///
/// Spawning instead leaves `dreamvm_user_io:start_user_process/1` (which applies
/// `<Mod>:start/0` and settles `user`) running in its own process. The boot
/// driver issues the `erlang:spawn/3` and returns; the spawned process is left
/// runnable for the immediately-following `run_until_signal` to drive. The
/// `erlang:spawn/3` indirection (rather than `Scheduler::spawn`) keeps the exact
/// auto-load + process-setup path `start_user_process` already exercises.
///
/// Used only on the distributed path; the non-distributed standard_io peer stays
/// on the synchronous [`start_custom_user_process`] path (no dist dependency).
pub(super) fn spawn_custom_user_process_concurrent(
    scheduler: &mut Scheduler,
    user_mod: &str,
) -> Result<(), DaemonError> {
    use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript};
    use dreamvm_sched::BootExecutor;
    use erly_symbols::Atom;

    let mod_atom = Atom::from_utf8(user_mod.as_bytes())
        .map_err(|_| DaemonError::load("-user <Mod> start: atom table exhausted"))?;

    // `erlang:spawn(dreamvm_user_io, start_user_process, [Mod])`: the boot
    // driver applies this inline, the spawn returns a pid immediately, and the
    // driver exits -- leaving `start_user_process(Mod)` runnable in its own
    // process for the serve loop to drive.
    let script = BootScript {
        name: "user_process_spawn".into(),
        version: "1.0".into(),
        instructions: vec![BootInstruction::Apply(ApplyEntry {
            module: Atom::from_utf8(b"erlang").expect("static atom"),
            function: Atom::from_utf8(b"spawn").expect("static atom"),
            args: vec![
                erly_etf::Term::Atom(Atom::from_utf8(b"dreamvm_user_io").expect("static atom")),
                erly_etf::Term::Atom(Atom::from_utf8(b"start_user_process").expect("static atom")),
                erly_etf::Term::List {
                    elements: vec![erly_etf::Term::Atom(mod_atom)],
                    tail: Box::new(erly_etf::Term::Nil),
                },
            ],
        })],
    };

    BootExecutor::new(scheduler)
        .run(&script)
        .map_err(|e| DaemonError::load(format!("-user {user_mod} spawn: {e}")))?;

    daemon_note!(
        "dreamvm daemon: user process spawned via {user_mod}:start/0 \
         (-user flag, concurrent with dist serve loop)"
    );
    Ok(())
}

/// Start an OTP remote shell after DREAM's native distribution transport is
/// ready to service the connection.
///
/// The boot-time `user_drv` is already alive in no-shell mode. Spawning the
/// `start_shell/1` call leaves its synchronous `gen_statem:call` runnable in a
/// BEAM process while the daemon enters `run_until_signal`; that loop drains
/// the resulting native connect request and carries the remote group protocol.
pub(super) fn spawn_remote_shell_concurrent(
    scheduler: &mut Scheduler,
    shell: &DeferredRemoteShell,
) -> Result<(), DaemonError> {
    use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript};
    use dreamvm_sched::BootExecutor;
    use erly_symbols::Atom;

    let atom = |name: &'static [u8]| Atom::from_utf8(name).expect("static atom");
    let (target, module, function, arguments) = match shell {
        DeferredRemoteShell::Erlang(target) => {
            let target_charlist = erly_etf::Term::List {
                elements: target
                    .chars()
                    .map(|codepoint| {
                        let codepoint = codepoint as u32;
                        if codepoint <= u8::MAX as u32 {
                            erly_etf::Term::SmallInteger(codepoint as u8)
                        } else {
                            erly_etf::Term::Integer(codepoint as i32)
                        }
                    })
                    .collect(),
                tail: Box::new(erly_etf::Term::Nil),
            };
            let args = erly_etf::Term::Map(vec![(
                erly_etf::Term::Atom(atom(b"initial_shell")),
                erly_etf::Term::Tuple(vec![erly_etf::Term::Atom(atom(b"remote")), target_charlist]),
            )]);
            (target, atom(b"user_drv"), atom(b"start_shell"), vec![args])
        }
        DeferredRemoteShell::Iex(target) => (
            target,
            atom(b"dreamvm_user_io"),
            atom(b"start_iex_shell"),
            Vec::new(),
        ),
    };
    let script = BootScript {
        name: "remsh_spawn".into(),
        version: "1.0".into(),
        instructions: vec![BootInstruction::Apply(ApplyEntry {
            module: atom(b"erlang"),
            function: atom(b"spawn"),
            args: vec![
                erly_etf::Term::Atom(module),
                erly_etf::Term::Atom(function),
                erly_etf::Term::List {
                    elements: arguments,
                    tail: Box::new(erly_etf::Term::Nil),
                },
            ],
        })],
    };

    BootExecutor::new(scheduler)
        .run(&script)
        .map_err(|e| DaemonError::load(format!("remote shell {target} spawn: {e}")))?;
    Ok(())
}

/// Remove the temporary `-noshell` inserted by `configure_init_args` after
/// user_sup has consumed it. The deferred-remsh condition excludes an
/// operator-supplied shell-control flag, so every `noshell` entry here is the
/// implementation-only one.
pub(super) fn clear_deferred_remsh_noshell(scheduler: &mut Scheduler) {
    pop_boot_only_init_flag(scheduler, "noshell");
}

/// Whether DREAM, rather than the booted `user_sup`, applies `<Mod>:start/0`
/// for a custom `-user <Mod>`, and therefore whether `configure_init_args`
/// appends the boot-only `-nouser` that keeps `user_sup` off it.
///
/// Only `peer` takes this route. Its synchronous
/// `gen_server:call(OriginProcess, {starting, node()})` needs the distribution
/// serve loop to carry the request and reply. The configured transport is
/// already bound during boot; `spawn_custom_user_process_concurrent` leaves
/// that call runnable when the serve loop begins, and
/// `start_custom_user_process` does it inline for a `standard_io` peer, which
/// has no dist dependency.
///
/// The Elixir family also passes a custom `-user`, and is deliberately NOT
/// deferred. `elixir:start/0` does not block on anything DREAM defers, and its
/// launchers order the rest of the Elixir CLI around `user_sup` having already
/// run: suppressing it there left `iex -S mix` with no `user` and no output.
/// Those launchers pass `-boot no_dot_erlang` themselves, so `user_sup` starts
/// their user process exactly as OTP does.
pub(super) fn defers_custom_user_start(custom_user_mod: Option<&str>) -> bool {
    custom_user_mod == Some(PEER_USER_MODULE)
}

/// Remove the temporary `-nouser` inserted by `configure_init_args` to keep a
/// custom `-user <Mod>` away from `user_sup` while the boot script ran.
///
/// Dropping it here (before any `-eval`/`-s`/`-run` MFA and before the deferred
/// `<Mod>:start/0`) restores the flag set the operator actually supplied, so
/// `init:get_arguments/0` reports `{user, [Mod]}` with no `{nouser, []}` -- what
/// `peer:start_peer_channel_handler/0` filters on when it hands a non-detached
/// peer's flags back to `user_sup:init/1`.
pub(super) fn clear_deferred_user_nouser(scheduler: &mut Scheduler) {
    pop_boot_only_init_flag(scheduler, "nouser");
}

/// Drop the last occurrence of an implementation-only init flag from both the
/// keyed and the ordered views, so `init:get_argument/1` and
/// `init:get_arguments/0` agree that it is gone.
pub(super) fn pop_boot_only_init_flag(scheduler: &mut Scheduler, flag: &str) {
    let current = Arc::clone(&*scheduler.init_args());
    let mut flags = current.flags.clone();
    if let Some(values) = flags.get_mut(flag) {
        values.pop();
        if values.is_empty() {
            flags.remove(flag);
        }
    }
    let mut ordered_flags = current.ordered_flags.clone();
    if let Some(index) = ordered_flags.iter().rposition(|(name, _)| name == flag) {
        ordered_flags.remove(index);
    }
    let mut updated = current.as_ref().clone();
    updated.flags = flags;
    updated.ordered_flags = ordered_flags;
    scheduler.set_init_args(updated);
}

/// Read the custom `-user <Mod>` flag (non-default) from the scheduler's init
/// args, if present. `None` for a default boot or an explicit
/// `-user dreamvm_user_io` (both stay on the built-in non-interactive path).
pub(super) fn custom_user_mod(scheduler: &Scheduler) -> Option<String> {
    selected_custom_user(
        scheduler
            .init_args()
            .ordered_flags
            .iter()
            .map(|(name, values)| (name.as_str(), values.as_slice())),
    )
    .filter(|module| *module != "dreamvm_user_io")
    .map(str::to_owned)
}

/// Follow user_sup:check_flags/3: the last matching selector owns startup.
pub(super) fn selected_custom_user<'a>(
    flags: impl DoubleEndedIterator<Item = (&'a str, &'a [String])> + Clone,
) -> Option<&'a str> {
    let detached = flags.clone().any(|(name, _)| name == "detached");
    flags
        .rev()
        .find_map(|(name, values)| match (name, values) {
            ("user", [module]) => Some(Some(module.as_str())),
            ("oldshell", []) if !detached => Some(None),
            ("nouser" | "noshell" | "noinput", []) | ("master", [_]) => Some(None),
            _ => None,
        })
        .flatten()
}
