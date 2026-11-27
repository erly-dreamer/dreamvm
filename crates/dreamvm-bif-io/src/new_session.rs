//! Starting spawned port programs in a new session.
//!
//! OTP's `erl_child_setup` (`erts/emulator/sys/unix/erl_child_setup.c`) calls
//! `setsid()` in every forked port child after redirecting its descriptors and
//! before `exec`, and ignores the result. A port program therefore leads its
//! own session and process group: it has no controlling terminal, terminal
//! signals such as Ctrl-C or `SIGHUP` do not reach it, and a process-group kill
//! of the VM leaves it running until its port closes.
//!
//! `Command::process_group(0)` is not equivalent: it creates a process group
//! inside the VM's session, which keeps the controlling terminal reachable.
//! A new session needs a `pre_exec` hook, which is this module's only
//! `unsafe` operation. It lives outside `port`, which forbids `unsafe` code.
#![allow(unsafe_code)]

use std::os::unix::process::CommandExt;
use std::process::Command;

/// Makes `cmd`'s child call `setsid()` between `fork` and `exec`.
///
/// `pre_exec` hooks run in registration order, so a hook added after
/// `command_fds::CommandFdExt::fd_mappings` runs after its descriptor
/// redirection, as OTP's `setsid` follows its `dup2` calls.
pub(crate) fn start_in_new_session(cmd: &mut Command) {
    // SAFETY: the hook runs in the forked child, where only async-signal-safe
    // operations are sound. It makes one `setsid` system call through rustix,
    // which allocates nothing, takes no locks, and touches no state shared with
    // the parent. A freshly forked child is never a process-group leader, so
    // `setsid` cannot fail with `EPERM`; like OTP, any failure is ignored and
    // the program still runs.
    unsafe {
        cmd.pre_exec(|| {
            let _ = rustix::process::setsid();
            Ok(())
        });
    }
}
