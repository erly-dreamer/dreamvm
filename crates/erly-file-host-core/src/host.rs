//! [`FileHost`]: the substrate-generic `file_server_2` host.
//!
//! Registers `file_server_2` on a [`NodeSubstrate`], routes inbound
//! `SubstrateEvent::GenCall` envelopes for the `prim_file` / `file_server_2`
//! request set, serves them against a sandbox [`FileRoot`] via `std::fs`,
//! encodes the OTP wire reply, and answers via
//! [`NodeSubstrate::reply_gen_call`].
//!
//! Generic over `S: NodeSubstrate`. Never bound to a concrete
//! `erly-node`; DREAM consumes this crate directly without pulling in
//! `erly-node-blocking` or `erly-node-tokio`.
//!
//! Reference: `kernel/src/file_server.erl` (request set),
//! `prim_file_nif.c` (the underlying stat) and `prim_file:read_info_1/3`
//! (the `{time, T}` calendar/posix rendering).

use std::collections::HashMap;

use erly_etf::Term;
use erly_file::{FileInfo, FileTimeFormat, PosixError};
use erly_node_substrate::{NodeSubstrate, SendTarget, SpawnOptions, SubstrateEvent};
use erly_symbols::{Atom, MonitorTarget, Pid};

use crate::config::{FileHostConfig, FileRoot};
use crate::device::{
    DeviceOutcome, DeviceRef, FileIoDevice, OpenModes, build_reply, open_error_reply,
    open_ok_reply, parse_apply_result,
};
use crate::encoding::{
    encode_badarg, encode_file_info_ok, encode_list_dir_all_ok, encode_list_dir_ok, encode_ok,
    encode_posix_error, encode_read_file_ok, encode_read_link_all_reply, encode_read_link_reply,
    path_to_charlist,
};
use crate::error::FileHostError;
use crate::fs_ops;
use crate::request::{FileRequest, TimeOption, decode_request};

// ---------------------------------------------------------------------------
// FileHost
// ---------------------------------------------------------------------------

/// A substrate-generic `file_server_2` host.
///
/// Registers itself as `file_server_2` on the provided [`NodeSubstrate`] and
/// handles inbound [`SubstrateEvent::GenCall`] envelopes for the
/// `prim_file` / `file_server_2` request surface.
///
/// Filesystem I/O is synchronous (`std::fs`) on the drive thread. This is
/// acceptable for the boot-path workload (whole-file reads, infrequent
/// `list_dir`).
///
/// Unrecognised request shapes produce **no reply**, matching OTP's
/// `file_server_2` catch-all (`{noreply, State}` in `file_server.erl`).
///
/// # Why parameterized by the mailbox type `M`, not the substrate `S`
///
/// The host owns a registered named pid (`file_server_2`) and must hold that
/// pid's mailbox to receive inbound gen_calls. The natural shape would be
/// `FileHost<S: NodeSubstrate>` storing `S::Mailbox` -- but that breaks the
/// tokio runtime: `erly-node-tokio` implements `NodeSubstrate` on a
/// **transient** `NodeSubstrateGuard<'a>` (a lock guard re-acquired per drive
/// iteration), so `FileHost<NodeSubstrateGuard<'a>>` would be bound to a single
/// lock acquisition's lifetime and could never persist. Parameterizing by the
/// mailbox type `M` (which carries no lifetime: `Mailbox` for blocking,
/// `AsyncMailbox` for tokio, `()` for a foreign stub) keeps the host
/// long-lived while the substrate-touching methods stay generic over any
/// `S: NodeSubstrate<Mailbox = M>` acquired transiently at call time. This is
/// the pattern every mailbox-owning substrate-generic host must use; the
/// spike's `EchoHost<S>` stored-mailbox shape is blocking-only.
pub struct FileHost<M> {
    pid: Pid,
    mailbox: M,
    root: FileRoot,
    config: FileHostConfig,
    /// Live `file_io_server` streaming devices, keyed by the device pid.
    ///
    /// `file_server_2`'s `{open, Name, ModeList}` spawns one entry here per
    /// open file; the device serves the `io_request` / `file_request` protocol
    /// against its owned handle until `close` (or the owner going down). The
    /// host owns the device's owner-monitor ref ([`DeviceEntry::owner_mref`])
    /// so it can demonitor on teardown and recognise the owner's `'DOWN'`.
    /// Mirrors OTP, where each `file_io_server` is a distinct process the
    /// `file_server` does not track -- erly's foreign-substrate model has no
    /// per-process driver, so the host routes device-pid mailbox events back
    /// in via [`handle_device_event`](Self::handle_device_event), and this map
    /// is the device-pid -> state lookup that routing needs.
    devices: HashMap<Pid, DeviceEntry>,
    /// Monotonic source of `get_until` apply tokens. Each `get_until` yield
    /// gets a fresh token the substrate echoes back in its apply-result, so the
    /// device matches the result to the suspended loop (one outstanding per
    /// device; the token also guards against a stale / duplicate result).
    next_token: u64,
}

/// A live device plus the host-owned bookkeeping for its owner monitor.
struct DeviceEntry {
    /// The per-open file state machine ([`FileIoDevice`]).
    device: FileIoDevice,
    /// The monitor ref the host holds on the device's owner, so the owner
    /// going down tears the device down (OTP `file_io_server.erl:84` monitors
    /// the owner; the DOWN clause at line 216 stops the device).
    owner_mref: DeviceRef,
}

impl<M> FileHost<M> {
    /// Spawn the host as `file_server_2` on the given substrate.
    ///
    /// This is the `with_substrate` constructor (the canonical shape
    /// for generic hosts). Mirrors the spike's `EchoHost::start` but is named
    /// `with_substrate` to signal that it wires into an existing substrate
    /// rather than creating one. Generic over any `S: NodeSubstrate` whose
    /// `Mailbox` is this host's `M`, so the returned host outlives the
    /// (possibly transient) substrate borrow.
    ///
    /// Internally this calls `spawn_local_named` to atomically allocate the
    /// pid and register the name in one step, eliminating the window where a
    /// two-step `spawn_local` + `register` leaves an orphan pid when
    /// `register` fails.
    ///
    /// # Errors
    ///
    /// Returns `FileHostError::Substrate(e)` if `spawn_local_named` fails
    /// (e.g. the name `file_server_2` is already taken).
    pub fn with_substrate<S: NodeSubstrate<Mailbox = M>>(
        substrate: &mut S,
        root: FileRoot,
        config: FileHostConfig,
    ) -> Result<Self, FileHostError<S::Error>> {
        let options = SpawnOptions { trap_exit: false };
        let name = Atom::from_utf8(b"file_server_2").expect("static atom");
        let (pid, mailbox) = substrate
            .spawn_local_named(name, options)
            .map_err(FileHostError::Substrate)?;
        Ok(Self {
            pid,
            mailbox,
            root,
            config,
            devices: HashMap::new(),
            next_token: 0,
        })
    }

    /// The host's own pid (its registered process identity).
    pub fn pid(&self) -> &Pid {
        &self.pid
    }

    /// The mailbox handle (mutable).
    ///
    /// A real driver reads this to produce [`SubstrateEvent`]s; the stub
    /// test driver feeds synthetic events directly via [`handle_event`](Self::handle_event).
    ///
    /// Matches every other host in the fleet (`erly-code-host-blocking`,
    /// `erly-pg-host-blocking`, etc.) so phase-2 `-blocking`/`-tokio` bridges
    /// can call `try_recv`/`recv` on the mailbox.
    pub fn mailbox(&mut self) -> &mut M {
        &mut self.mailbox
    }

    /// Handle one driver-fed event.
    ///
    /// On `SubstrateEvent::GenCall { envelope }`, decodes the request, serves
    /// it, and replies via `substrate.reply_gen_call`. Non-GenCall events are
    /// silently ignored (matching OTP's `gen_server` default clause).
    ///
    /// Unrecognised request shapes produce no reply (`file_server.erl` catch-all).
    ///
    /// # Errors
    ///
    /// Returns `FileHostError::Substrate(e)` only if `reply_gen_call` fails.
    /// Filesystem errors are encoded as `{error, PosixAtom}` reply terms and
    /// are never lifted into `FileHostError`.
    pub fn handle_event<S: NodeSubstrate<Mailbox = M>>(
        &mut self,
        substrate: &mut S,
        event: SubstrateEvent,
    ) -> Result<(), FileHostError<S::Error>> {
        let SubstrateEvent::GenCall { envelope } = event else {
            // Not a gen_call -- silently ignore.
            return Ok(());
        };

        let Some(request) = decode_request(&envelope.request) else {
            // Unrecognised request: OTP file_server_2 returns {noreply, State}.
            // Send no reply; return Ok.
            return Ok(());
        };

        // `{open, ...}` is the one request that needs the substrate (it spawns
        // a device pid and monitors the owner), so it is served here rather
        // than in the substrate-free `dispatch`. The owner is the gen_call
        // caller (`envelope.from_pid`); OTP's `file_io_server` is owned by and
        // monitors exactly that caller (`file.erl:open/2` ->
        // `file_server_2 ! {open, ...}` -> the device is spawned with the
        // caller as owner).
        let reply = match request {
            FileRequest::Open { path, modes } => {
                self.open_device(substrate, &envelope.from_pid, path, modes)?
            }
            other => self.dispatch(other),
        };
        substrate
            .reply_gen_call(&envelope, reply)
            .map_err(FileHostError::Substrate)
    }

    // -----------------------------------------------------------------------
    // Streaming device: open + per-device event routing
    // -----------------------------------------------------------------------

    /// Serve `{open, Name, ModeList}`: spawn a `file_io_server` device, open
    /// the file, monitor the owner, and return the `{ok, DevicePid}` /
    /// `{error, Reason}` reply.
    ///
    /// Mode-list outcomes follow OTP faithfully:
    /// - [`OpenModes::NotAList`] -> `{error, einval}` (`file_server.erl:105`,
    ///   the `{open, _Name, _Mode}` non-list clause).
    /// - [`OpenModes::BadEncoding`] -> `{error, badarg}`
    ///   (`file_io_server.erl` `valid_enc(_) -> {error, badarg}`).
    /// - [`OpenModes::Parsed`] -> resolve the path against the sandbox root,
    ///   `std::fs`-open the handle; on success spawn the device pid, monitor
    ///   the owner, stash the [`DeviceEntry`], and reply `{ok, DevicePid}`; on
    ///   an OS open error reply `{error, Posix}` (no device is spawned).
    ///
    /// # Errors
    ///
    /// Returns `FileHostError::Substrate` only if a substrate op (`spawn_local`
    /// / `monitor`) fails; the device-open filesystem error is an
    /// `{error, Posix}` reply term, not a host error.
    fn open_device<S: NodeSubstrate<Mailbox = M>>(
        &mut self,
        substrate: &mut S,
        owner: &Pid,
        path: std::path::PathBuf,
        modes: OpenModes,
    ) -> Result<Term, FileHostError<S::Error>> {
        let (read_mode, unic, read, write, append) = match modes {
            OpenModes::NotAList => {
                return Ok(open_error_reply(atom_term("einval")));
            }
            OpenModes::BadEncoding => {
                return Ok(open_error_reply(atom_term("badarg")));
            }
            OpenModes::Parsed {
                read_mode,
                unic,
                read,
                write,
                append,
            } => (read_mode, unic, read, write, append),
        };

        // Sandbox-resolve before opening (same correctness bound the whole-file
        // read surface uses). A traversal outside the root surfaces as a posix
        // error reply, never a real escape. `encode_posix_error` already emits
        // the full `{error, Posix}` tuple OTP's `file:open` returns.
        let abs = match self.root.resolve(&path) {
            Ok(p) => p,
            Err(e) => return Ok(encode_posix_error(&e)),
        };

        // A write open is a write op: gate it behind the read-only config the
        // same way the whole-file write surface is gated. OTP's `file:open`
        // with a write mode against a read-only mount gets `eacces`; we apply
        // the same answer for the host's read-only stance.
        if (write || append) && self.config.read_only {
            return Ok(encode_posix_error(&PosixError::Eacces));
        }

        let device = match FileIoDevice::open(&abs, read_mode, unic, read, write, append) {
            Ok(d) => d,
            Err(e) => {
                let posix = crate::posix::io_error_to_posix(&e);
                return Ok(encode_posix_error(&posix));
            }
        };

        // The file opened: now allocate the device pid and monitor the owner.
        // Order matters -- spawn first so a spawn failure leaves no orphan
        // monitor, monitor second so the owner-DOWN teardown is wired before
        // the device pid is observable to any peer.
        let (device_pid, _device_mailbox) = substrate
            .spawn_local(SpawnOptions { trap_exit: false })
            .map_err(FileHostError::Substrate)?;
        let owner_mref =
            match substrate.monitor(device_pid.clone(), MonitorTarget::Pid(owner.clone())) {
                Ok(r) => r,
                Err(e) => {
                    // Monitor failed: reclaim the just-spawned device slot so we do
                    // not leak a process on the error path, then surface the error.
                    substrate.terminate_local(&device_pid);
                    return Err(FileHostError::Substrate(e));
                }
            };

        self.devices
            .insert(device_pid.clone(), DeviceEntry { device, owner_mref });
        Ok(open_ok_reply(&device_pid))
    }

    /// Route one mailbox event for a spawned device pid back into its device.
    ///
    /// erly's foreign-substrate model has no per-process driver loop, so the
    /// caller's drive loop reads each device pid's mailbox and hands the
    /// resulting [`SubstrateEvent`] here, keyed by the device pid the event was
    /// delivered to. The host looks the device up and:
    ///
    /// - [`SubstrateEvent::Message`] -> decode the `{io_request, ...}` /
    ///   `{file_request, ...}` envelope, serve it against the open handle, send
    ///   the `{io_reply, ...}` / `{file_reply, ...}` back to the request's
    ///   `From`, and -- if the request was `close` or a fatal error -- tear the
    ///   device down (demonitor the owner, `terminate_local` the device pid).
    /// - [`SubstrateEvent::MonitorDown`] whose ref matches the device's owner
    ///   monitor -> the owner died; stop the device (OTP
    ///   `file_io_server.erl:216`).
    ///
    /// Any other event, an unknown device pid, or a message that is not a
    /// device-request envelope is a silent no-op (matching
    /// `file_io_server:server_loop/1`'s catch-all `_ -> server_loop`).
    ///
    /// # Errors
    ///
    /// Returns `FileHostError::Substrate` only if a substrate op (`send`,
    /// `demonitor`, ...) fails.
    pub fn handle_device_event<S: NodeSubstrate<Mailbox = M>>(
        &mut self,
        substrate: &mut S,
        device_pid: &Pid,
        event: SubstrateEvent,
    ) -> Result<(), FileHostError<S::Error>> {
        match event {
            SubstrateEvent::Message(message) => {
                self.device_message(substrate, device_pid, &message)
            }
            SubstrateEvent::MonitorDown { ref_, .. } => {
                // Owner went down: if the ref is this device's owner monitor,
                // tear the device down (OTP file_io_server.erl:216 DOWN clause).
                if let Some(entry) = self.devices.get(device_pid)
                    && entry.owner_mref == ref_
                {
                    self.devices.remove(device_pid);
                    substrate.terminate_local(device_pid);
                }
                Ok(())
            }
            // Any other event for a device pid is ignored (server_loop catch-all).
            _ => Ok(()),
        }
    }

    /// Serve one device-pid mailbox message: either a `{io_request, ...}` /
    /// `{file_request, ...}` request envelope, or a `get_until` apply-result
    /// re-delivered by the substrate. Dispatch the resulting
    /// [`DeviceOutcome`] -- send a reply (and tear the device down on
    /// `close` / fatal error), or yield the next apply.
    fn device_message<S: NodeSubstrate<Mailbox = M>>(
        &mut self,
        substrate: &mut S,
        device_pid: &Pid,
        message: &Term,
    ) -> Result<(), FileHostError<S::Error>> {
        // An apply-result `{'$file_io_apply_result', Token, Result}` resumes a
        // suspended `get_until` loop (the VM-apply trampoline). A result for an
        // unknown device or a non-matching token is a silent no-op.
        if let Some((token, result)) = parse_apply_result(message) {
            let outcome = {
                let Some(entry) = self.devices.get_mut(device_pid) else {
                    return Ok(());
                };
                entry.device.resume_get_until(token, &result)
            };
            return match outcome {
                Some(outcome) => self.dispatch_outcome(substrate, device_pid, outcome),
                None => Ok(()),
            };
        }

        // A pre-allocated token for a possible `get_until` yield; ignored by
        // every other request. Allocated unconditionally so a get_until always
        // has a fresh token (gaps from non-yielding requests are harmless).
        let token = self.next_token;
        self.next_token = self.next_token.wrapping_add(1);

        let outcome = {
            let Some(entry) = self.devices.get_mut(device_pid) else {
                // Unknown device pid: no-op (server_loop catch-all).
                return Ok(());
            };
            match entry.device.handle_message(message, token) {
                Some(outcome) => outcome,
                // Not a device-request envelope: ignored (server_loop catch-all).
                None => return Ok(()),
            }
        };
        self.dispatch_outcome(substrate, device_pid, outcome)
    }

    /// Dispatch a [`DeviceOutcome`]: deliver a `Reply` (and tear the device down
    /// if it stopped), or issue the `Apply` yield via
    /// [`NodeSubstrate::request_apply`].
    fn dispatch_outcome<S: NodeSubstrate<Mailbox = M>>(
        &mut self,
        substrate: &mut S,
        device_pid: &Pid,
        outcome: DeviceOutcome,
    ) -> Result<(), FileHostError<S::Error>> {
        match outcome {
            DeviceOutcome::Reply(action) => {
                let reply = build_reply(&action);
                let to = action.to.clone();
                let stop = action.stop;

                // Route the {io_reply | file_reply, ...} back to the request's
                // `From`.
                let target = if substrate.is_local_pid(&to) {
                    SendTarget::LocalPid(to)
                } else {
                    SendTarget::RemotePid(to)
                };
                substrate
                    .send(target, reply)
                    .map_err(FileHostError::Substrate)?;

                if stop {
                    // close / fatal error: demonitor the owner, reclaim the slot.
                    if let Some(entry) = self.devices.remove(device_pid) {
                        let _ = substrate.demonitor(device_pid.clone(), entry.owner_mref);
                    }
                    substrate.terminate_local(device_pid);
                }
                Ok(())
            }
            DeviceOutcome::Apply(req) => {
                // Yield the single `catch Mod:Func(...)` step to the VM; the
                // result comes back as an apply-result message that resumes the
                // loop. The device stays live awaiting it.
                substrate
                    .request_apply(
                        device_pid.clone(),
                        req.token,
                        req.module,
                        req.function,
                        req.args,
                    )
                    .map_err(FileHostError::Substrate)
            }
        }
    }

    // -----------------------------------------------------------------------
    // Internal dispatch
    // -----------------------------------------------------------------------

    /// Dispatch a decoded `FileRequest` to the appropriate `std::fs` handler
    /// and encode the reply term.
    fn dispatch(&mut self, request: FileRequest) -> Term {
        match request {
            // `Open` needs the substrate (it spawns a device pid and monitors
            // the owner), so `handle_event` intercepts it before reaching here.
            // It can never arrive at the substrate-free `dispatch`.
            FileRequest::Open { .. } => {
                unreachable!("FileRequest::Open is served in handle_event, not dispatch")
            }
            // --- Read surface ---
            FileRequest::ReadFile(path) => match self.root.resolve(&path) {
                Err(e) => encode_posix_error(&e),
                Ok(abs) => match fs_ops::read_file(&abs) {
                    Ok(bytes) => encode_read_file_ok(bytes),
                    Err(e) => encode_posix_error(&e),
                },
            },
            FileRequest::ReadFileInfo { path, time } => match self.root.resolve(&path) {
                Err(e) => encode_posix_error(&e),
                Ok(abs) => read_info_reply(time, |fmt| fs_ops::read_file_info(&abs, fmt)),
            },
            FileRequest::ReadLinkInfo { path, time } => match self.root.resolve(&path) {
                Err(e) => encode_posix_error(&e),
                Ok(abs) => read_info_reply(time, |fmt| fs_ops::read_link_info(&abs, fmt)),
            },
            FileRequest::ReadLink(path) => match self.root.resolve(&path) {
                Err(e) => encode_posix_error(&e),
                Ok(abs) => match fs_ops::read_link(&abs) {
                    // Filesystem errors (enoent, einval-not-a-symlink) from the
                    // OS are posix errors. The encoding-level einval (undecodable
                    // UTF-8 target) is handled inside encode_read_link_reply.
                    Ok(raw) => encode_read_link_reply(&raw),
                    Err(e) => encode_posix_error(&e),
                },
            },
            FileRequest::ReadLinkAll(path) => match self.root.resolve(&path) {
                Err(e) => encode_posix_error(&e),
                Ok(abs) => match fs_ops::read_link(&abs) {
                    Ok(raw) => encode_read_link_all_reply(&raw),
                    Err(e) => encode_posix_error(&e),
                },
            },
            FileRequest::ListDir(path) => match self.root.resolve(&path) {
                Err(e) => encode_posix_error(&e),
                Ok(abs) => match fs_ops::list_dir(&abs) {
                    Ok(raw_names) => encode_list_dir_ok(&raw_names),
                    Err(e) => encode_posix_error(&e),
                },
            },
            FileRequest::ListDirAll(path) => match self.root.resolve(&path) {
                Err(e) => encode_posix_error(&e),
                Ok(abs) => match fs_ops::list_dir(&abs) {
                    Ok(raw_names) => encode_list_dir_all_ok(&raw_names),
                    Err(e) => encode_posix_error(&e),
                },
            },
            FileRequest::GetCwd => {
                // Return the effective root as a charlist.
                let charlist = path_to_charlist(self.root.path());
                Term::Tuple(vec![
                    Term::Atom(Atom::from_utf8(b"ok").expect("static atom")),
                    charlist,
                ])
            }

            // --- Write surface ---
            FileRequest::WriteFile { path, data } => {
                self.write_op(path, |abs| fs_ops::write_file(&abs, &data))
            }
            FileRequest::MakeDir(path) => self.write_op(path, |abs| fs_ops::make_dir(&abs)),
            FileRequest::DelDir(path) => self.write_op(path, |abs| fs_ops::del_dir(&abs)),
            FileRequest::Delete(path) => self.write_op(path, |abs| fs_ops::delete(&abs)),
            FileRequest::Rename { from, to } => {
                if self.config.read_only {
                    return encode_posix_error(&PosixError::Eacces);
                }
                let abs_from = match self.root.resolve(&from) {
                    Ok(p) => p,
                    Err(e) => return encode_posix_error(&e),
                };
                let abs_to = match self.root.resolve(&to) {
                    Ok(p) => p,
                    Err(e) => return encode_posix_error(&e),
                };
                match fs_ops::rename(&abs_from, &abs_to) {
                    Ok(()) => encode_ok(),
                    Err(e) => encode_posix_error(&e),
                }
            }
            FileRequest::MakeSymlink { existing, new } => {
                if self.config.read_only {
                    return encode_posix_error(&PosixError::Eacces);
                }
                // `existing` (the link target) is intentionally NOT
                // sandbox-resolved: it is stored literally so the OS creates
                // the link from `new` pointing to `existing` as supplied.
                // The trust-model section of the scope doc covers why this is
                // correct: the host is a correctness bound, not a security
                // sandbox; `existing` may legitimately point outside the root.
                let abs_new = match self.root.resolve(&new) {
                    Ok(p) => p,
                    Err(e) => return encode_posix_error(&e),
                };
                match fs_ops::make_symlink(&existing, &abs_new) {
                    Ok(()) => encode_ok(),
                    Err(e) => encode_posix_error(&e),
                }
            }
            FileRequest::MakeLink { existing, new } => {
                if self.config.read_only {
                    return encode_posix_error(&PosixError::Eacces);
                }
                let abs_existing = match self.root.resolve(&existing) {
                    Ok(p) => p,
                    Err(e) => return encode_posix_error(&e),
                };
                let abs_new = match self.root.resolve(&new) {
                    Ok(p) => p,
                    Err(e) => return encode_posix_error(&e),
                };
                match fs_ops::make_link(&abs_existing, &abs_new) {
                    Ok(()) => encode_ok(),
                    Err(e) => encode_posix_error(&e),
                }
            }
            // `set_cwd` is answered `{error, enotsup}` (deferred), not served.
            // A faithful `set_cwd` needs a *cwd* distinct from the immovable
            // sandbox *root*: relative paths would resolve against the cwd while
            // the root stays the escape boundary. Collapsing cwd into root (the
            // obvious shortcut) has broken semantics -- it irreversibly narrows
            // the sandbox (you could never reach a sibling or climb back, since
            // `..` would escape the new, smaller root). The boot path never sets
            // cwd, so rather than ship the broken rebind we answer `enotsup`
            // (so a `gen_server:call` peer fails fast instead of hanging) and
            // defer the cwd/root split. See the scope doc Out-of-scope section.
            FileRequest::SetCwd => encode_posix_error(&PosixError::Enotsup),

            // write_file_info: set `mode` (chmod), `uid`/`gid` (chown), and
            // `atime`/`mtime` (utime) from the inbound `#file_info{}` record.
            // The write gate applies first (erly's read-only stance); a
            // badarg-shaped record (`info: None`, decoded by `decode_request`)
            // answers `{error, badarg}` before touching the filesystem, matching
            // OTP's `write_file_info_1/3` `catch`. Reference:
            // `erts/preloaded/src/prim_file.erl` `write_file_info_1/3`.
            FileRequest::WriteFileInfo { path, info } => {
                if self.config.read_only {
                    return encode_posix_error(&PosixError::Eacces);
                }
                let Some(args) = info else {
                    return encode_badarg();
                };
                match self.root.resolve(&path) {
                    Err(e) => encode_posix_error(&e),
                    Ok(abs) => match fs_ops::write_file_info(&abs, &args) {
                        Ok(()) => encode_ok(),
                        Err(e) => encode_posix_error(&e),
                    },
                }
            }

            // altname: faithful {error, enotsup} on non-Windows platforms,
            // matching OTP's unix_prim_file.c `efile_altname` which
            // unconditionally returns ENOTSUP on Linux/macOS. On Windows,
            // altname returns the 8.3 short name; that platform is out of
            // domain for this host.
            FileRequest::Altname => encode_posix_error(&PosixError::Enotsup),
        }
    }

    /// Gate a write operation behind `config.read_only`.
    ///
    /// Resolves `path` relative to root, then calls `op(abs_path)`.
    /// Returns `{error, eacces}` without calling `op` when read-only.
    fn write_op(
        &self,
        path: std::path::PathBuf,
        op: impl FnOnce(std::path::PathBuf) -> Result<(), PosixError>,
    ) -> Term {
        if self.config.read_only {
            return encode_posix_error(&PosixError::Eacces);
        }
        match self.root.resolve(&path) {
            Err(e) => encode_posix_error(&e),
            Ok(abs) => match op(abs) {
                Ok(()) => encode_ok(),
                Err(e) => encode_posix_error(&e),
            },
        }
    }
}

// ---------------------------------------------------------------------------
// read_file_info / read_link_info reply
// ---------------------------------------------------------------------------

/// Build the reply for a `read_file_info` / `read_link_info` request, honouring
/// the decoded `{time, T}` option.
///
/// `stat` performs the underlying stat / lstat (already path-resolved) for a
/// given [`FileTimeFormat`]. This mirrors OTP `prim_file:read_info_1/3`'s
/// ordering: the stat runs FIRST, and `adjust_times` -- which is where an
/// unknown time atom raises `{error, badarg}` -- runs only on a successful
/// stat. So:
///
/// - [`TimeOption::Format`] -> stat with that format; on success encode the
///   `#file_info{}` tuple (calendar or posix times), on failure encode the
///   `{error, Posix}` filesystem error.
/// - [`TimeOption::Badarg`] -> stat (using `Posix`, the cheapest format, since
///   the result is discarded) to reproduce OTP's stat-first ordering; if the
///   stat FAILS, reply with that filesystem error (e.g. `{error, enoent}` on a
///   missing path -- OTP never reaches `adjust_times`); if the stat SUCCEEDS,
///   reply `{error, badarg}` (OTP's `adjust_times` clause error).
///
/// Reference: `erts/preloaded/src/prim_file.erl` `read_info_1/3`
/// (lines 657-668), `adjust_times/2` (lines 684-692).
fn read_info_reply(
    time: TimeOption,
    stat: impl Fn(FileTimeFormat) -> Result<FileInfo, PosixError>,
) -> Term {
    match time {
        TimeOption::Format(fmt) => match stat(fmt) {
            Ok(info) => encode_file_info_ok(&info),
            Err(e) => encode_posix_error(&e),
        },
        TimeOption::Badarg => match stat(FileTimeFormat::Posix) {
            // Stat succeeded: the failure is the unknown time atom -> badarg.
            Ok(_) => encode_badarg(),
            // Stat failed: the filesystem error wins (OTP never reaches
            // adjust_times), e.g. {error, enoent} on a missing path.
            Err(e) => encode_posix_error(&e),
        },
    }
}

// ---------------------------------------------------------------------------
// small term helper
// ---------------------------------------------------------------------------

/// Build an atom term from a static string (the `einval` / `badarg` open-error
/// reasons that are not POSIX errnos and so do not route through
/// `encode_posix_error`).
fn atom_term(s: &str) -> Term {
    Term::Atom(Atom::from_utf8(s.as_bytes()).expect("static atom"))
}
