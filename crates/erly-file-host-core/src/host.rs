//! [`FileHost`]: the substrate-generic `file_server_2` host.
//!
//! Registers `file_server_2` on a [`NodeSubstrate`], routes inbound
//! `SubstrateEvent::GenCall` envelopes for the `prim_file` / `file_server_2`
//! request set, serves them against a sandbox [`FileRoot`] via `std::fs`,
//! encodes the OTP wire reply, and answers via
//! [`NodeSubstrate::reply_gen_call`].
//!
//! Generic over `S: NodeSubstrate` (ADR 0034). Never bound to a concrete
//! `erly-node`; DREAM consumes this crate directly without pulling in
//! `erly-node-blocking` or `erly-node-tokio`.
//!
//! Reference: `kernel/src/file_server.erl` (request set),
//! `prim_file_nif.c` (the underlying stat) and `prim_file:read_info_1/3`
//! (the `{time, T}` calendar/posix rendering).

use erly_etf::Term;
use erly_file::{FileInfo, FileTimeFormat, PosixError};
use erly_node_substrate::{NodeSubstrate, SpawnOptions, SubstrateEvent};
use erly_symbols::{Atom, Pid};

use crate::config::{FileHostConfig, FileRoot};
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
/// acceptable at v0.x for the boot-path workload (whole-file reads, infrequent
/// `list_dir`); see the scope doc (Design notes: "Blocking file I/O on the
/// drive thread").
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
}

impl<M> FileHost<M> {
    /// Spawn the host as `file_server_2` on the given substrate.
    ///
    /// This is the `with_substrate` constructor (the ADR-0034-canonical shape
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

        let reply = self.dispatch(request);
        substrate
            .reply_gen_call(&envelope, reply)
            .map_err(FileHostError::Substrate)
    }

    // -----------------------------------------------------------------------
    // Internal dispatch
    // -----------------------------------------------------------------------

    /// Dispatch a decoded `FileRequest` to the appropriate `std::fs` handler
    /// and encode the reply term.
    fn dispatch(&mut self, request: FileRequest) -> Term {
        match request {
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

            // write_file_info: deferred-with-engineering-reason. Setting
            // atime/mtime requires the `filetime` crate or libc `utimensat`;
            // there is no std API. The boot path never calls write_file_info.
            // Reply {error, enotsup} so a gen_server:call peer fails fast
            // instead of hanging on an unanswered request.
            FileRequest::WriteFileInfo => encode_posix_error(&PosixError::Enotsup),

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
