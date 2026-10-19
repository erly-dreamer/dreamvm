//! In-VM `ram_file_drv` linked-in driver.
//!
//! OTP's `ram_file` module (`lib/kernel/src/ram_file.erl`) backs
//! `file:open(Bin, [ram, ...])` and `erl_tar:extract({binary, _}, ...)`. It
//! does not touch the filesystem: it opens an in-memory byte buffer via
//! `erlang:open_port({spawn, "ram_file_drv"}, Opts)` and drives it with a
//! binary command protocol over `port_command/2`, receiving each reply as a
//! `{Port, {data, Reply}}` mailbox message.
//!
//! DREAM has no loadable `.so` drivers, so, like `trace_ip_drv`, this driver is
//! implemented in-VM. `open_port` recognises the `{spawn, "ram_file_drv"}`
//! name and creates a [`RamFilePort`] instead of forking a shell.
//! `port_command/2` feeds command bytes to [`RamFilePort::command`], which
//! mutates the in-memory buffer and queues a reply; the scheduler's drain loop
//! delivers each queued reply to the owner.
//!
//! ## Wire protocol (OTP `ram_file_drv`)
//!
//! Each command is a binary whose first byte is the op code. Replies are
//! delivered as a port `data` payload. Critically, even when the port is opened
//! with `binary`, the reply is an improper list with a binary tail for data
//! replies (`[Code, S0, S1, S2, S3 | <<Data>>]`) and a flat list for number /
//! ok / error replies. This matches `ram_file.erl`'s `get_response/1`, which
//! pattern-matches `{Port, {data, [Response | Rest]}}`: a list head regardless
//! of the open mode.
//!
//! Op codes and reply codes are the `RAM_FILE_*` defines in `ram_file.erl`.
//! `ram_file.erl` always sends a four-byte size for `READ`. For a raw
//! `port_command/2` with fewer size bytes, OTP's C driver reads past the
//! supplied command buffer, so it has no defined result to use as a
//! compatibility oracle. DREAM defines the safe boundary behavior instead:
//! after checking read permission, a truncated size produces
//! `[1 | "einval"]` without reading data or moving the cursor. Bytes after
//! the first complete size word are ignored.
//!
//! Positional read and write commands carry a signed 32-bit position, matching
//! OTP's `get_int32` decoder. Negative positions, including `i32::MIN`, return
//! `[1 | "einval"]` before permission checks, indexing, buffer growth, or
//! mutation. Nonnegative positions are converted to `usize` only after that
//! validation. Scalar and vector `ram_file:pread` / `pwrite` calls share these
//! raw command handlers.

/// Op code: open with initial data (`<<1, Mode:32, Data/binary>>`).
const RAM_FILE_OPEN: u8 = 1;
/// Op code: read `Sz` bytes from the cursor (`<<2, Sz:32>>`).
const RAM_FILE_READ: u8 = 2;
/// Op code: seek (`<<3, Offset:32, Whence:32>>`).
const RAM_FILE_LSEEK: u8 = 3;
/// Op code: write at the cursor (`<<4, Bytes/binary>>`).
const RAM_FILE_WRITE: u8 = 4;
/// Op code: fsync (no-op for RAM) (`<<9>>`).
const RAM_FILE_FSYNC: u8 = 9;
/// Op code: truncate at the cursor (`<<14>>`).
const RAM_FILE_TRUNCATE: u8 = 14;
/// Op code: positional read (`<<17, At:32, Sz:32>>`).
const RAM_FILE_PREAD: u8 = 17;
/// Op code: positional write (`<<18, At:32, Bytes/binary>>`).
const RAM_FILE_PWRITE: u8 = 18;
/// Op code: fdatasync (no-op for RAM) (`<<19>>`).
const RAM_FILE_FDATASYNC: u8 = 19;
/// Op code: return a full copy of the buffer (`<<30>>`).
const RAM_FILE_GET: u8 = 30;
/// Op code: return the buffer size (`<<37>>`).
const RAM_FILE_SIZE: u8 = 37;
/// Op code: `posix_fadvise` hint, no-op for RAM (`<<38, ...>>`).
const RAM_FILE_ADVISE: u8 = 38;
/// Op code: `posix_fallocate` hint, no-op for RAM (`<<39, ...>>`).
const RAM_FILE_ALLOCATE: u8 = 39;

/// Open-mode bit: readable.
const RAM_FILE_MODE_READ: u32 = 1;
/// Open-mode bit: writable.
const RAM_FILE_MODE_WRITE: u32 = 2;

/// Seek whence: from the start of the buffer.
const RAM_FILE_SEEK_SET: u32 = 0;
/// Seek whence: from the current cursor.
const RAM_FILE_SEEK_CUR: u32 = 1;
/// Seek whence: from the end of valid data.
const RAM_FILE_SEEK_END: u32 = 2;

/// Reply code: success, no payload.
const RAM_FILE_RESP_OK: u8 = 0;
/// Reply code: error, payload is the POSIX error name (e.g. `"ebadf"`).
const RAM_FILE_RESP_ERROR: u8 = 1;
/// Reply code: data, payload is `<<Size:32, Bytes/binary>>`.
const RAM_FILE_RESP_DATA: u8 = 2;
/// Reply code: a single 32-bit number (`<<N:32>>`).
const RAM_FILE_RESP_NUMBER: u8 = 3;

/// Compact inline representation for RAM file reply heads (up to 7 bytes).
#[derive(Copy, Clone, Default, PartialEq, Eq)]
pub struct RamReplyHead {
    bytes: [u8; 7],
    len: u8,
}

impl RamReplyHead {
    /// Create an empty reply head.
    pub const fn new() -> Self {
        Self {
            bytes: [0; 7],
            len: 0,
        }
    }

    /// Construct a reply head from a byte slice (at most 7 bytes).
    ///
    /// # Panics
    ///
    /// Panics if `slice.len() > 7`.
    pub fn from_slice(slice: &[u8]) -> Self {
        assert!(slice.len() <= 7, "reply head cannot exceed 7 bytes");
        let mut bytes = [0; 7];
        bytes[..slice.len()].copy_from_slice(slice);
        Self {
            bytes,
            len: slice.len() as u8,
        }
    }

    /// View the reply head bytes as a slice.
    pub fn as_slice(&self) -> &[u8] {
        &self.bytes[..self.len as usize]
    }
}

impl std::ops::Deref for RamReplyHead {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        self.as_slice()
    }
}

impl std::fmt::Debug for RamReplyHead {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.as_slice().fmt(f)
    }
}

impl PartialEq<[u8]> for RamReplyHead {
    fn eq(&self, other: &[u8]) -> bool {
        self.as_slice() == other
    }
}

impl PartialEq<Vec<u8>> for RamReplyHead {
    fn eq(&self, other: &Vec<u8>) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl PartialEq<RamReplyHead> for Vec<u8> {
    fn eq(&self, other: &RamReplyHead) -> bool {
        self.as_slice() == other.as_slice()
    }
}

/// A queued reply to be delivered to the port owner as `{Port, {data, Reply}}`.
///
/// The reply head bytes are always delivered as a list (matching
/// `ram_file.erl`'s `get_response/1`). When [`Self::binary_tail`] is `Some`,
/// the tail is delivered as a binary forming an improper list
/// (`[h0, h1, ... | <<tail>>]`), exactly as `driver_output_binary` does for a
/// binary-mode port. In list mode the tail bytes are appended to the head as
/// ordinary list elements (a proper list).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RamReply {
    /// The leading bytes (reply code plus any fixed-width header), always a
    /// list head.
    pub head: RamReplyHead,
    /// The variable-length data tail, delivered as the binary improper-list
    /// tail in binary mode or as list elements in list mode.
    pub binary_tail: Option<Vec<u8>>,
}

impl RamReply {
    /// An OK reply (`[0]`).
    fn ok() -> Self {
        RamReply {
            head: RamReplyHead::from_slice(&[RAM_FILE_RESP_OK]),
            binary_tail: None,
        }
    }

    /// An error reply: `[1 | "posixname"]` (the error name as list bytes).
    fn error(name: &str) -> Self {
        let mut bytes = [0u8; 7];
        bytes[0] = RAM_FILE_RESP_ERROR;
        let name_bytes = name.as_bytes();
        let len = 1 + name_bytes.len();
        debug_assert!(len <= 7);
        bytes[1..len].copy_from_slice(name_bytes);
        RamReply {
            head: RamReplyHead {
                bytes,
                len: len as u8,
            },
            binary_tail: None,
        }
    }

    /// A number reply: `[3, b0, b1, b2, b3]` (32-bit big-endian).
    fn number(n: i64) -> Self {
        let v = (n as u32).to_be_bytes();
        RamReply {
            head: RamReplyHead {
                bytes: [RAM_FILE_RESP_NUMBER, v[0], v[1], v[2], v[3], 0, 0],
                len: 5,
            },
            binary_tail: None,
        }
    }

    /// A data reply: head `[2, s0, s1, s2, s3]`, binary tail `<<Data>>`.
    fn data(bytes: Vec<u8>) -> Self {
        let s = (bytes.len() as u32).to_be_bytes();
        RamReply {
            head: RamReplyHead {
                bytes: [RAM_FILE_RESP_DATA, s[0], s[1], s[2], s[3], 0, 0],
                len: 5,
            },
            binary_tail: Some(bytes),
        }
    }
}

/// State for one in-memory `ram_file_drv` port.
///
/// Mirrors the C `RamFile` struct: a growable byte buffer (`buf`), the
/// valid-data length (`end`), and the read/write cursor (`cur`). The mode
/// flags gate read / write access. Unlike the C driver we do not track a
/// separate allocation `size`; the `Vec` grows on demand, and `end` is the
/// authoritative valid length.
pub struct RamFilePort {
    /// Shared count for selected immediate driver callbacks on this port.
    pub(crate) profile_active_workers: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// Original open command, including any arguments after the driver name.
    pub(crate) name: String,
    /// Open-mode flags (`RAM_FILE_MODE_READ` / `RAM_FILE_MODE_WRITE`), set by
    /// the `RAM_FILE_OPEN` command. Zero until opened.
    flags: u32,
    /// The in-memory file contents (valid bytes are `buf[..end]`).
    buf: Vec<u8>,
    /// Valid-data length (the logical file size). `buf.len()` may be larger
    /// after a truncate (we keep the allocation), so `end` is authoritative.
    end: usize,
    /// The current read/write cursor.
    cur: usize,
    /// Whether the owning port was opened in binary mode (the `binary`
    /// open-port option). Governs how the data-reply tail is delivered.
    pub binary_mode: bool,
    /// Replies queued for delivery to the owner's mailbox, in order.
    pending: Vec<RamReply>,
    /// Selected unit-test fault for one exact transactional preflight seam.
    #[cfg(test)]
    fail_next_prepare: Option<RamFilePrepareFault>,
}

/// Predictable selected RAM-file command storage rejection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RamFilePrepareError {
    Storage,
}

#[derive(Clone, Copy)]
enum RamFilePrepareFaultKind {
    Pending,
    ReplyHead,
    ReplyTail,
    Buffer,
}

/// One selected test-only allocation seam.
#[cfg(test)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RamFilePrepareFault {
    Pending,
    ReplyHead,
    ReplyTail,
    Buffer,
}

#[cfg(test)]
impl RamFilePrepareFaultKind {
    fn test_fault(self) -> Option<RamFilePrepareFault> {
        Some(match self {
            Self::Pending => RamFilePrepareFault::Pending,
            Self::ReplyHead => RamFilePrepareFault::ReplyHead,
            Self::ReplyTail => RamFilePrepareFault::ReplyTail,
            Self::Buffer => RamFilePrepareFault::Buffer,
        })
    }
}

/// Allocation-complete selected RAM-file mutation and reply.
#[must_use = "a prepared RAM-file command must commit under its unchanged driver authority"]
pub(crate) struct PreparedRamFileCommand<'command> {
    mutation: PreparedRamFileMutation<'command>,
    reply: RamReply,
}

enum PreparedRamFileMutation<'command> {
    None,
    Open {
        flags: u32,
        buffer: Vec<u8>,
    },
    Cursor {
        position: usize,
    },
    Write {
        at: usize,
        data: &'command [u8],
        cursor: Option<usize>,
    },
    Truncate,
}

impl PreparedRamFileCommand<'_> {
    /// Commit the already-reserved state change and append its reply.
    pub(crate) fn commit(self, file: &mut RamFilePort) {
        let Self { mutation, reply } = self;
        match mutation {
            PreparedRamFileMutation::None => {}
            PreparedRamFileMutation::Open { flags, buffer } => {
                file.flags = flags;
                file.end = buffer.len();
                file.cur = 0;
                file.buf = buffer;
            }
            PreparedRamFileMutation::Cursor { position } => file.cur = position,
            PreparedRamFileMutation::Write { at, data, cursor } => {
                file.write_at(at, data);
                if let Some(cursor) = cursor {
                    file.cur = cursor;
                }
            }
            PreparedRamFileMutation::Truncate => {
                if file.end > file.cur {
                    file.buf[file.cur..file.end].fill(0);
                }
                // A cursor seeked past EOF extends the file with zeros, so
                // `end <= buf.len()` keeps holding for every read.
                if file.cur > file.buf.len() {
                    file.buf.resize(file.cur, 0);
                }
                file.end = file.cur;
            }
        }
        debug_assert!(file.pending.len() < file.pending.capacity());
        file.pending.push(reply);
    }
}

impl RamFilePort {
    /// Create a fresh, unopened ram_file port.
    ///
    /// `binary_mode` reflects the `binary` open-port option. The buffer is
    /// empty until the first `RAM_FILE_OPEN` command arrives.
    pub fn new(binary_mode: bool) -> Self {
        Self::with_name(binary_mode, "ram_file_drv".to_owned())
    }

    fn with_name(binary_mode: bool, name: String) -> Self {
        RamFilePort {
            profile_active_workers: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            name,
            flags: 0,
            buf: Vec::new(),
            end: 0,
            cur: 0,
            binary_mode,
            pending: Vec::new(),
            #[cfg(test)]
            fail_next_prepare: None,
        }
    }

    /// Create a selected linked port with its exact OTP-visible open name.
    pub(crate) fn with_open_name(binary_mode: bool, name: String) -> Self {
        Self::with_name(binary_mode, name)
    }

    /// Process one binary command, queueing exactly one reply.
    ///
    /// Empty commands and unknown op codes are ignored with no reply, matching
    /// the C driver (`rfile_command` falls through the `switch` and lets the
    /// caller hang). For DREAM we still queue nothing; the caller's `receive`
    /// would block, which is the same observable behaviour.
    ///
    /// OTP: `rfile_command`.
    pub fn command(&mut self, cmd: &[u8]) -> bool {
        let Some((&op, args)) = cmd.split_first() else {
            return false; // empty command: C driver does `count--` then reads garbage
        };
        let reply = match op {
            RAM_FILE_OPEN => self.op_open(args),
            RAM_FILE_READ => self.op_read(args),
            RAM_FILE_LSEEK => self.op_lseek(args),
            RAM_FILE_WRITE => self.op_write(args),
            RAM_FILE_PREAD => self.op_pread(args),
            RAM_FILE_PWRITE => self.op_pwrite(args),
            RAM_FILE_TRUNCATE => self.op_truncate(),
            RAM_FILE_GET => self.op_get(),
            RAM_FILE_SIZE => RamReply::number(self.end as i64),
            RAM_FILE_FSYNC | RAM_FILE_FDATASYNC => self.op_sync(),
            RAM_FILE_ADVISE | RAM_FILE_ALLOCATE => self.op_advise_allocate(),
            _ => return false, // unknown op: no reply (C driver hangs the caller)
        };
        self.pending.push(reply);
        true
    }

    /// Prepare one selected command without changing semantic file state.
    ///
    /// The complete reply, pending slot, and any new file-buffer capacity are
    /// owned or reserved before this returns. Commit therefore changes flags,
    /// buffer bytes, cursor, valid length, and the pending queue without an
    /// allocation point between them.
    pub(crate) fn prepare_command<'command>(
        &mut self,
        cmd: &'command [u8],
    ) -> Result<Option<PreparedRamFileCommand<'command>>, RamFilePrepareError> {
        let Some((&op, args)) = cmd.split_first() else {
            return Ok(None);
        };
        if !matches!(
            op,
            RAM_FILE_OPEN
                | RAM_FILE_READ
                | RAM_FILE_LSEEK
                | RAM_FILE_WRITE
                | RAM_FILE_PREAD
                | RAM_FILE_PWRITE
                | RAM_FILE_TRUNCATE
                | RAM_FILE_GET
                | RAM_FILE_SIZE
                | RAM_FILE_FSYNC
                | RAM_FILE_FDATASYNC
                | RAM_FILE_ADVISE
                | RAM_FILE_ALLOCATE
        ) {
            return Ok(None);
        }
        self.reserve_selected_pending_reply()?;
        let (mutation, reply) = match op {
            RAM_FILE_OPEN => self.prepare_selected_open(args)?,
            RAM_FILE_READ => self.prepare_selected_read(args)?,
            RAM_FILE_LSEEK => self.prepare_selected_lseek(args)?,
            RAM_FILE_WRITE => self.prepare_selected_write(args)?,
            RAM_FILE_PREAD => self.prepare_selected_pread(args)?,
            RAM_FILE_PWRITE => self.prepare_selected_pwrite(args)?,
            RAM_FILE_TRUNCATE => self.prepare_selected_truncate()?,
            RAM_FILE_GET => self.prepare_selected_get()?,
            RAM_FILE_SIZE => (
                PreparedRamFileMutation::None,
                self.try_selected_number(self.end as i64)?,
            ),
            RAM_FILE_FSYNC | RAM_FILE_FDATASYNC => {
                let reply = if self.flags == 0 {
                    self.try_selected_error("ebadf")?
                } else {
                    self.try_selected_ok()?
                };
                (PreparedRamFileMutation::None, reply)
            }
            RAM_FILE_ADVISE | RAM_FILE_ALLOCATE => {
                let reply = if self.flags == 0 {
                    self.try_selected_error("ebadf")?
                } else {
                    self.try_selected_ok()?
                };
                (PreparedRamFileMutation::None, reply)
            }
            _ => unreachable!("the selected RAM-file opcode was classified above"),
        };
        Ok(Some(PreparedRamFileCommand { mutation, reply }))
    }

    fn prepare_selected_open<'command>(
        &mut self,
        args: &'command [u8],
    ) -> Result<(PreparedRamFileMutation<'command>, RamReply), RamFilePrepareError> {
        if args.len() < 4 {
            return Ok((
                PreparedRamFileMutation::None,
                self.try_selected_error("einval")?,
            ));
        }
        let data = &args[4..];
        let mut buffer = Vec::new();
        self.maybe_fail_selected_prepare(RamFilePrepareFaultKind::Buffer)?;
        buffer
            .try_reserve_exact(data.len())
            .map_err(|_| RamFilePrepareError::Storage)?;
        buffer.extend_from_slice(data);
        let reply = self.try_selected_number(0)?;
        Ok((
            PreparedRamFileMutation::Open {
                flags: read_u32(args, 0),
                buffer,
            },
            reply,
        ))
    }

    fn prepare_selected_read<'command>(
        &mut self,
        args: &'command [u8],
    ) -> Result<(PreparedRamFileMutation<'command>, RamReply), RamFilePrepareError> {
        if self.flags & RAM_FILE_MODE_READ == 0 {
            return Ok((
                PreparedRamFileMutation::None,
                self.try_selected_error("ebadf")?,
            ));
        }
        if args.len() < 4 {
            return Ok((
                PreparedRamFileMutation::None,
                self.try_selected_error("einval")?,
            ));
        }
        let data = self.try_selected_read_bytes(self.cur, read_u32(args, 0) as usize)?;
        let position = self
            .cur
            .checked_add(data.len())
            .ok_or(RamFilePrepareError::Storage)?;
        let reply = self.try_selected_data(data)?;
        Ok((PreparedRamFileMutation::Cursor { position }, reply))
    }

    fn prepare_selected_pread<'command>(
        &mut self,
        args: &'command [u8],
    ) -> Result<(PreparedRamFileMutation<'command>, RamReply), RamFilePrepareError> {
        if args.len() < 8 {
            let reason = if self.flags & RAM_FILE_MODE_READ == 0 {
                "ebadf"
            } else {
                "einval"
            };
            return Ok((
                PreparedRamFileMutation::None,
                self.try_selected_error(reason)?,
            ));
        }
        let at = read_i32(args, 0);
        if at < 0 {
            return Ok((
                PreparedRamFileMutation::None,
                self.try_selected_error("einval")?,
            ));
        }
        if self.flags & RAM_FILE_MODE_READ == 0 {
            return Ok((
                PreparedRamFileMutation::None,
                self.try_selected_error("ebadf")?,
            ));
        }
        let data = self.try_selected_read_bytes(at as usize, read_u32(args, 4) as usize)?;
        Ok((PreparedRamFileMutation::None, self.try_selected_data(data)?))
    }

    fn prepare_selected_write<'command>(
        &mut self,
        data: &'command [u8],
    ) -> Result<(PreparedRamFileMutation<'command>, RamReply), RamFilePrepareError> {
        if self.flags & RAM_FILE_MODE_WRITE == 0 {
            return Ok((
                PreparedRamFileMutation::None,
                self.try_selected_error("ebadf")?,
            ));
        }
        let needed = self
            .cur
            .checked_add(data.len())
            .ok_or(RamFilePrepareError::Storage)?;
        self.reserve_selected_buffer(needed)?;
        let reply = self.try_selected_number(data.len() as i64)?;
        Ok((
            PreparedRamFileMutation::Write {
                at: self.cur,
                data,
                cursor: Some(needed),
            },
            reply,
        ))
    }

    fn prepare_selected_pwrite<'command>(
        &mut self,
        args: &'command [u8],
    ) -> Result<(PreparedRamFileMutation<'command>, RamReply), RamFilePrepareError> {
        if args.len() < 4 {
            let reason = if self.flags & RAM_FILE_MODE_WRITE == 0 {
                "ebadf"
            } else {
                "einval"
            };
            return Ok((
                PreparedRamFileMutation::None,
                self.try_selected_error(reason)?,
            ));
        }
        let at = read_i32(args, 0);
        if at < 0 {
            return Ok((
                PreparedRamFileMutation::None,
                self.try_selected_error("einval")?,
            ));
        }
        if self.flags & RAM_FILE_MODE_WRITE == 0 {
            return Ok((
                PreparedRamFileMutation::None,
                self.try_selected_error("ebadf")?,
            ));
        }
        let at = at as usize;
        let data = &args[4..];
        let needed = at
            .checked_add(data.len())
            .ok_or(RamFilePrepareError::Storage)?;
        self.reserve_selected_buffer(needed)?;
        let reply = self.try_selected_number(data.len() as i64)?;
        Ok((
            PreparedRamFileMutation::Write {
                at,
                data,
                cursor: None,
            },
            reply,
        ))
    }

    fn prepare_selected_lseek<'command>(
        &mut self,
        args: &'command [u8],
    ) -> Result<(PreparedRamFileMutation<'command>, RamReply), RamFilePrepareError> {
        if self.flags == 0 {
            return Ok((
                PreparedRamFileMutation::None,
                self.try_selected_error("ebadf")?,
            ));
        }
        if args.len() < 8 {
            return Ok((
                PreparedRamFileMutation::None,
                self.try_selected_error("einval")?,
            ));
        }
        let offset = read_u32(args, 0) as i32 as i64;
        let base = match read_u32(args, 4) {
            RAM_FILE_SEEK_SET => 0_i64,
            RAM_FILE_SEEK_CUR => i64::try_from(self.cur).unwrap_or(i64::MAX),
            RAM_FILE_SEEK_END => i64::try_from(self.end).unwrap_or(i64::MAX),
            _ => {
                return Ok((
                    PreparedRamFileMutation::None,
                    self.try_selected_error("einval")?,
                ));
            }
        };
        let Some(position) = base.checked_add(offset).filter(|position| *position >= 0) else {
            return Ok((
                PreparedRamFileMutation::None,
                self.try_selected_error("einval")?,
            ));
        };
        let position = usize::try_from(position).map_err(|_| RamFilePrepareError::Storage)?;
        Ok((
            PreparedRamFileMutation::Cursor { position },
            self.try_selected_number(position as i64)?,
        ))
    }

    fn prepare_selected_truncate<'command>(
        &mut self,
    ) -> Result<(PreparedRamFileMutation<'command>, RamReply), RamFilePrepareError> {
        if self.flags & RAM_FILE_MODE_WRITE == 0 {
            return Ok((
                PreparedRamFileMutation::None,
                self.try_selected_error("eacces")?,
            ));
        }
        self.reserve_selected_buffer(self.cur)?;
        Ok((PreparedRamFileMutation::Truncate, self.try_selected_ok()?))
    }

    fn prepare_selected_get<'command>(
        &mut self,
    ) -> Result<(PreparedRamFileMutation<'command>, RamReply), RamFilePrepareError> {
        let data = self.try_selected_read_bytes(0, self.end)?;
        Ok((PreparedRamFileMutation::None, self.try_selected_data(data)?))
    }

    fn reserve_selected_pending_reply(&mut self) -> Result<(), RamFilePrepareError> {
        self.maybe_fail_selected_prepare(RamFilePrepareFaultKind::Pending)?;
        self.pending
            .try_reserve(1)
            .map_err(|_| RamFilePrepareError::Storage)
    }

    fn reserve_selected_buffer(&mut self, needed: usize) -> Result<(), RamFilePrepareError> {
        if needed <= self.buf.len() {
            return Ok(());
        }
        self.maybe_fail_selected_prepare(RamFilePrepareFaultKind::Buffer)?;
        self.buf
            .try_reserve(needed - self.buf.len())
            .map_err(|_| RamFilePrepareError::Storage)
    }

    fn try_selected_read_bytes(
        &mut self,
        at: usize,
        len: usize,
    ) -> Result<Vec<u8>, RamFilePrepareError> {
        let take = if at >= self.end {
            0
        } else {
            len.min(self.end - at)
        };
        if take != 0 {
            self.maybe_fail_selected_prepare(RamFilePrepareFaultKind::ReplyTail)?;
        }
        let mut data = Vec::new();
        data.try_reserve_exact(take)
            .map_err(|_| RamFilePrepareError::Storage)?;
        if take != 0 {
            data.extend_from_slice(&self.buf[at..at + take]);
        }
        Ok(data)
    }

    fn try_selected_ok(&mut self) -> Result<RamReply, RamFilePrepareError> {
        self.try_selected_reply(&[RAM_FILE_RESP_OK], None)
    }

    fn try_selected_error(&mut self, name: &str) -> Result<RamReply, RamFilePrepareError> {
        let mut bytes = [0_u8; 1];
        bytes[0] = RAM_FILE_RESP_ERROR;
        self.try_selected_reply_parts(&bytes, name.as_bytes(), None)
    }

    fn try_selected_number(&mut self, number: i64) -> Result<RamReply, RamFilePrepareError> {
        let value = (number as u32).to_be_bytes();
        self.try_selected_reply(
            &[RAM_FILE_RESP_NUMBER, value[0], value[1], value[2], value[3]],
            None,
        )
    }

    fn try_selected_data(&mut self, data: Vec<u8>) -> Result<RamReply, RamFilePrepareError> {
        let size = (data.len() as u32).to_be_bytes();
        self.try_selected_reply(
            &[RAM_FILE_RESP_DATA, size[0], size[1], size[2], size[3]],
            Some(data),
        )
    }

    fn try_selected_reply(
        &mut self,
        head: &[u8],
        binary_tail: Option<Vec<u8>>,
    ) -> Result<RamReply, RamFilePrepareError> {
        self.try_selected_reply_parts(head, &[], binary_tail)
    }

    fn try_selected_reply_parts(
        &mut self,
        first: &[u8],
        second: &[u8],
        binary_tail: Option<Vec<u8>>,
    ) -> Result<RamReply, RamFilePrepareError> {
        self.maybe_fail_selected_prepare(RamFilePrepareFaultKind::ReplyHead)?;
        let capacity = first
            .len()
            .checked_add(second.len())
            .ok_or(RamFilePrepareError::Storage)?;
        if capacity > 7 {
            return Err(RamFilePrepareError::Storage);
        }
        let mut bytes = [0u8; 7];
        bytes[..first.len()].copy_from_slice(first);
        bytes[first.len()..capacity].copy_from_slice(second);
        let head = RamReplyHead {
            bytes,
            len: capacity as u8,
        };
        Ok(RamReply { head, binary_tail })
    }

    fn maybe_fail_selected_prepare(
        &mut self,
        point: RamFilePrepareFaultKind,
    ) -> Result<(), RamFilePrepareError> {
        #[cfg(test)]
        if self.fail_next_prepare == point.test_fault() {
            self.fail_next_prepare = None;
            return Err(RamFilePrepareError::Storage);
        }
        let _ = point;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn fail_next_prepare_for_test(&mut self, fault: RamFilePrepareFault) {
        self.fail_next_prepare = Some(fault);
    }

    /// `RAM_FILE_OPEN`: `<<Mode:32, Data/binary>>`. Installs the initial buffer
    /// and replies with a (conventionally ignored) number `0`.
    fn op_open(&mut self, args: &[u8]) -> RamReply {
        if args.len() < 4 {
            return RamReply::error("einval");
        }
        self.flags = read_u32(args, 0);
        let data = &args[4..];
        self.buf = data.to_vec();
        self.end = data.len();
        self.cur = 0;
        // OTP replies `numeric_reply(f, 0)` -- the value is documented unused.
        RamReply::number(0)
    }

    /// `RAM_FILE_READ`: `<<Sz:32, _Trailing/binary>>`. Reads up to `Sz` bytes
    /// from the cursor.
    ///
    /// Read permission is checked before command shape. A readable port
    /// rejects a truncated size word with `einval` and leaves the cursor
    /// unchanged. This is DREAM's resilience contract for malformed raw
    /// driver commands; OTP's C driver reads four bytes without first checking
    /// the supplied length.
    fn op_read(&mut self, args: &[u8]) -> RamReply {
        if self.flags & RAM_FILE_MODE_READ == 0 {
            return RamReply::error("ebadf");
        }
        if args.len() < 4 {
            return RamReply::error("einval");
        }
        let len = read_u32(args, 0) as usize;
        let bytes = self.read_at(self.cur, len);
        self.cur += bytes.len();
        RamReply::data(bytes)
    }

    /// `RAM_FILE_PREAD`: `<<At:32/signed, Sz:32>>`. Positional read (cursor
    /// unchanged). Negative positions are rejected before access checks or
    /// conversion to the host's unsigned indexing domain.
    fn op_pread(&mut self, args: &[u8]) -> RamReply {
        if args.len() < 8 {
            // Preserve DREAM's existing safe malformed-command ordering. OTP
            // reads past truncated raw commands, so this case has no oracle.
            if self.flags & RAM_FILE_MODE_READ == 0 {
                return RamReply::error("ebadf");
            }
            return RamReply::error("einval");
        }
        let at = read_i32(args, 0);
        if at < 0 {
            return RamReply::error("einval");
        }
        if self.flags & RAM_FILE_MODE_READ == 0 {
            return RamReply::error("ebadf");
        }
        let len = read_u32(args, 4) as usize;
        RamReply::data(self.read_at(at as usize, len))
    }

    /// `RAM_FILE_WRITE`: `<<Bytes/binary>>`. Writes at the cursor, growing the
    /// buffer; replies with the byte count written.
    fn op_write(&mut self, args: &[u8]) -> RamReply {
        if self.flags & RAM_FILE_MODE_WRITE == 0 {
            return RamReply::error("ebadf");
        }
        let n = args.len();
        self.write_at(self.cur, args);
        self.cur += n;
        RamReply::number(n as i64)
    }

    /// `RAM_FILE_PWRITE`: `<<At:32/signed, Bytes/binary>>`. Positional write
    /// (cursor unchanged); replies with the byte count written. Negative
    /// positions are rejected before access checks, allocation, or mutation.
    fn op_pwrite(&mut self, args: &[u8]) -> RamReply {
        if args.len() < 4 {
            // Preserve DREAM's existing safe malformed-command ordering. OTP
            // reads past truncated raw commands, so this case has no oracle.
            if self.flags & RAM_FILE_MODE_WRITE == 0 {
                return RamReply::error("ebadf");
            }
            return RamReply::error("einval");
        }
        let at = read_i32(args, 0);
        if at < 0 {
            return RamReply::error("einval");
        }
        if self.flags & RAM_FILE_MODE_WRITE == 0 {
            return RamReply::error("ebadf");
        }
        let data = &args[4..];
        self.write_at(at as usize, data);
        RamReply::number(data.len() as i64)
    }

    /// `RAM_FILE_LSEEK`: `<<Offset:32, Whence:32>>`. Moves the cursor; replies
    /// with the new absolute position.
    fn op_lseek(&mut self, args: &[u8]) -> RamReply {
        if self.flags == 0 {
            return RamReply::error("ebadf");
        }
        if args.len() < 8 {
            return RamReply::error("einval");
        }
        // The offset is a signed 32-bit value (relative seeks can go backward).
        let offset = read_u32(args, 0) as i32 as i64;
        let whence = read_u32(args, 4);
        let base = match whence {
            RAM_FILE_SEEK_SET => 0,
            RAM_FILE_SEEK_CUR => self.cur as i64,
            RAM_FILE_SEEK_END => self.end as i64,
            _ => return RamReply::error("einval"),
        };
        let pos = base + offset;
        if pos < 0 {
            return RamReply::error("einval");
        }
        self.cur = pos as usize;
        RamReply::number(self.cur as i64)
    }

    /// `RAM_FILE_TRUNCATE`: drops everything from the cursor onward.
    fn op_truncate(&mut self) -> RamReply {
        if self.flags & RAM_FILE_MODE_WRITE == 0 {
            return RamReply::error("eacces");
        }
        // Zero the dropped region to match the C driver, then move `end`. A
        // cursor seeked past EOF zero-extends the buffer so reads stay in range.
        if self.end > self.cur {
            for b in &mut self.buf[self.cur..self.end] {
                *b = 0;
            }
        }
        if self.cur > self.buf.len() {
            self.buf.resize(self.cur, 0);
        }
        self.end = self.cur;
        RamReply::ok()
    }

    /// `RAM_FILE_GET`: returns a full copy of the valid buffer.
    fn op_get(&self) -> RamReply {
        RamReply::data(self.buf[..self.end].to_vec())
    }

    /// `RAM_FILE_FSYNC` / `RAM_FILE_FDATASYNC`: no-op for RAM, but requires an
    /// open file (non-zero flags), matching the C driver's `EBADF` guard.
    fn op_sync(&self) -> RamReply {
        if self.flags == 0 {
            RamReply::error("ebadf")
        } else {
            RamReply::ok()
        }
    }

    /// `RAM_FILE_ADVISE` / `RAM_FILE_ALLOCATE`: advisory no-ops, gated on an
    /// open file (the C driver replies OK without touching the buffer).
    fn op_advise_allocate(&self) -> RamReply {
        if self.flags == 0 {
            RamReply::error("ebadf")
        } else {
            RamReply::ok()
        }
    }

    /// Read up to `len` bytes starting at `at`, clamped to valid data
    /// (`[at, end)`). Returns an empty vector at or past EOF.
    fn read_at(&self, at: usize, len: usize) -> Vec<u8> {
        if at >= self.end {
            return Vec::new();
        }
        let avail = self.end - at;
        let take = len.min(avail);
        self.buf[at..at + take].to_vec()
    }

    /// Write `data` at `at`, growing the buffer with zero fill as needed and
    /// extending `end` if the write runs past it.
    fn write_at(&mut self, at: usize, data: &[u8]) {
        let needed = at + data.len();
        if needed > self.buf.len() {
            if at > self.buf.len() {
                self.buf.resize(at, 0);
            }
            let overlap = (self.buf.len() - at).min(data.len());
            if overlap > 0 {
                self.buf[at..at + overlap].copy_from_slice(&data[..overlap]);
            }
            if overlap < data.len() {
                self.buf.extend_from_slice(&data[overlap..]);
            }
        } else {
            self.buf[at..needed].copy_from_slice(data);
        }
        if needed > self.end {
            self.end = needed;
        }
    }

    /// Drain all queued replies, leaving the queue empty without reallocating.
    pub fn drain_pending(&mut self) -> std::vec::Drain<'_, RamReply> {
        self.pending.drain(..)
    }

    /// Take all queued replies, leaving the queue empty. Called by the
    /// scheduler drain to deliver `{Port, {data, Reply}}` to the owner.
    pub fn take_pending(&mut self) -> Vec<RamReply> {
        std::mem::take(&mut self.pending)
    }

    /// Whether this port has queued replies awaiting delivery.
    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Number of replies queued for delivery.
    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }
}

/// Read a 32-bit big-endian value at byte offset `off`. Out-of-range bytes read
/// as zero; the callers pre-validate length where it matters.
fn read_u32(buf: &[u8], off: usize) -> u32 {
    let mut v = 0u32;
    for i in 0..4 {
        v = (v << 8) | *buf.get(off + i).unwrap_or(&0) as u32;
    }
    v
}

/// Read a signed 32-bit big-endian value at byte offset `off`.
///
/// OTP's `get_int32` returns a signed value for RAM-file positions. Positional
/// commands must preserve that sign until after rejecting negatives; casting
/// the raw word directly to `usize` turns them into multi-gigabyte offsets.
fn read_i32(buf: &[u8], off: usize) -> i32 {
    read_u32(buf, off) as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_selected_state(
        file: &RamFilePort,
        flags: u32,
        buffer: &[u8],
        end: usize,
        cursor: usize,
    ) {
        assert_eq!(file.flags, flags);
        assert_eq!(file.buf, buffer);
        assert_eq!(file.end, end);
        assert_eq!(file.cur, cursor);
        assert!(file.pending.is_empty());
    }

    #[test]
    fn selected_open_storage_rejection_preserves_the_previous_file() {
        let mut file = RamFilePort::new(true);
        file.flags = RAM_FILE_MODE_READ;
        file.buf = b"old".to_vec();
        file.end = 3;
        file.cur = 2;
        file.fail_next_prepare_for_test(RamFilePrepareFault::Buffer);
        let mut command = vec![RAM_FILE_OPEN];
        command.extend_from_slice(&RAM_FILE_MODE_WRITE.to_be_bytes());
        command.extend_from_slice(b"replacement");

        assert!(matches!(
            file.prepare_command(&command),
            Err(RamFilePrepareError::Storage)
        ));
        assert_selected_state(&file, RAM_FILE_MODE_READ, b"old", 3, 2);
    }

    #[test]
    fn selected_read_reply_rejection_does_not_advance_the_cursor() {
        let mut file = RamFilePort::new(true);
        file.flags = RAM_FILE_MODE_READ;
        file.buf = b"abcdef".to_vec();
        file.end = 6;
        file.cur = 1;
        file.fail_next_prepare_for_test(RamFilePrepareFault::ReplyTail);
        let mut command = vec![RAM_FILE_READ];
        command.extend_from_slice(&3_u32.to_be_bytes());

        assert!(matches!(
            file.prepare_command(&command),
            Err(RamFilePrepareError::Storage)
        ));
        assert_selected_state(&file, RAM_FILE_MODE_READ, b"abcdef", 6, 1);
    }

    #[test]
    fn selected_write_growth_rejection_preserves_bytes_and_cursor() {
        let mut file = RamFilePort::new(true);
        file.flags = RAM_FILE_MODE_WRITE;
        file.buf = b"abc".to_vec();
        file.end = 3;
        file.cur = 3;
        file.fail_next_prepare_for_test(RamFilePrepareFault::Buffer);
        let mut command = vec![RAM_FILE_WRITE];
        command.extend_from_slice(b"growth");

        assert!(matches!(
            file.prepare_command(&command),
            Err(RamFilePrepareError::Storage)
        ));
        assert_selected_state(&file, RAM_FILE_MODE_WRITE, b"abc", 3, 3);
    }

    #[test]
    fn selected_get_and_pread_rejection_preserve_the_file() {
        for command in [vec![RAM_FILE_GET], {
            let mut command = vec![RAM_FILE_PREAD];
            command.extend_from_slice(&1_i32.to_be_bytes());
            command.extend_from_slice(&2_u32.to_be_bytes());
            command
        }] {
            let mut file = RamFilePort::new(true);
            file.flags = RAM_FILE_MODE_READ;
            file.buf = b"abcd".to_vec();
            file.end = 4;
            file.cur = 3;
            file.fail_next_prepare_for_test(RamFilePrepareFault::ReplyTail);

            assert!(matches!(
                file.prepare_command(&command),
                Err(RamFilePrepareError::Storage)
            ));
            assert_selected_state(&file, RAM_FILE_MODE_READ, b"abcd", 4, 3);
        }
    }

    #[test]
    fn selected_pending_and_reply_head_rejection_are_precommit() {
        for fault in [RamFilePrepareFault::Pending, RamFilePrepareFault::ReplyHead] {
            let mut file = RamFilePort::new(true);
            file.flags = RAM_FILE_MODE_READ;
            file.buf = b"stable".to_vec();
            file.end = 6;
            file.cur = 4;
            file.fail_next_prepare_for_test(fault);

            assert!(matches!(
                file.prepare_command(&[RAM_FILE_SIZE]),
                Err(RamFilePrepareError::Storage)
            ));
            assert_selected_state(&file, RAM_FILE_MODE_READ, b"stable", 6, 4);
        }
    }

    /// The `erl_tar:extract({binary, _}, [memory])` path: open read-only,
    /// SIZE, READ, LSEEK. Confirms the exact reply shapes probed from OTP.
    #[test]
    fn read_only_open_read_size_lseek() {
        let mut f = RamFilePort::new(true);
        // OPEN read-only (mode 1) with initial data "abcdefXYZ".
        let mut open = vec![RAM_FILE_OPEN];
        open.extend_from_slice(&RAM_FILE_MODE_READ.to_be_bytes());
        open.extend_from_slice(b"abcdefXYZ");
        f.command(&open);
        // OTP: OPEN replies number 0.
        assert_eq!(f.take_pending(), vec![RamReply::number(0)]);

        // SIZE -> number 9.
        f.command(&[RAM_FILE_SIZE]);
        assert_eq!(f.take_pending(), vec![RamReply::number(9)]);

        // READ 4 -> data "abcd" (improper-list tail).
        let mut read = vec![RAM_FILE_READ];
        read.extend_from_slice(&4u32.to_be_bytes());
        f.command(&read);
        assert_eq!(f.take_pending(), vec![RamReply::data(b"abcd".to_vec())]);

        // LSEEK to set 6 -> number 6.
        let mut seek = vec![RAM_FILE_LSEEK];
        seek.extend_from_slice(&6u32.to_be_bytes());
        seek.extend_from_slice(&RAM_FILE_SEEK_SET.to_be_bytes());
        f.command(&seek);
        assert_eq!(f.take_pending(), vec![RamReply::number(6)]);

        // READ 100 from pos 6 -> "XYZ" (EOF-clamped).
        let mut read2 = vec![RAM_FILE_READ];
        read2.extend_from_slice(&100u32.to_be_bytes());
        f.command(&read2);
        assert_eq!(f.take_pending(), vec![RamReply::data(b"XYZ".to_vec())]);

        // READ at EOF -> empty data (ram_file maps this to `eof`).
        let mut read3 = vec![RAM_FILE_READ];
        read3.extend_from_slice(&4u32.to_be_bytes());
        f.command(&read3);
        assert_eq!(f.take_pending(), vec![RamReply::data(Vec::new())]);
    }

    /// The data-reply head matches OTP's probed `[2,0,0,0,4 | <<"abcd">>]`.
    #[test]
    fn data_reply_wire_shape() {
        let r = RamReply::data(b"abcd".to_vec());
        assert_eq!(r.head, vec![2, 0, 0, 0, 4]);
        assert_eq!(r.binary_tail, Some(b"abcd".to_vec()));
    }

    /// Number reply matches OTP's probed `[3,0,0,0,9]`.
    #[test]
    fn number_reply_wire_shape() {
        let r = RamReply::number(9);
        assert_eq!(r.head, vec![3, 0, 0, 0, 9]);
        assert_eq!(r.binary_tail, None);
    }

    /// Read on a write-only file is `EBADF`.
    #[test]
    fn read_without_read_flag_is_ebadf() {
        let mut f = RamFilePort::new(true);
        let mut open = vec![RAM_FILE_OPEN];
        open.extend_from_slice(&RAM_FILE_MODE_WRITE.to_be_bytes());
        f.command(&open);
        f.take_pending();
        let mut read = vec![RAM_FILE_READ];
        read.extend_from_slice(&4u32.to_be_bytes());
        f.command(&read);
        assert_eq!(f.take_pending(), vec![RamReply::error("ebadf")]);
    }

    #[test]
    fn truncated_read_sizes_are_einval_without_moving_cursor() {
        let mut f = RamFilePort::new(true);
        let mut open = vec![RAM_FILE_OPEN];
        open.extend_from_slice(&RAM_FILE_MODE_READ.to_be_bytes());
        open.extend_from_slice(b"secret");
        f.command(&open);
        f.take_pending();

        let size = 2u32.to_be_bytes();
        for supplied in 0..4 {
            let mut read = vec![RAM_FILE_READ];
            read.extend_from_slice(&size[..supplied]);
            assert!(f.command(&read));
            assert_eq!(f.take_pending(), vec![RamReply::error("einval")]);
            assert_eq!(f.cur, 0, "payload length {supplied} moved the cursor");
        }
    }

    #[test]
    fn unreadable_read_rejects_truncated_size_as_ebadf() {
        let mut unopened = RamFilePort::new(true);
        assert!(unopened.command(&[RAM_FILE_READ]));
        assert_eq!(unopened.take_pending(), vec![RamReply::error("ebadf")]);
        assert_eq!(unopened.cur, 0);

        let mut write_only = RamFilePort::new(true);
        let mut open = vec![RAM_FILE_OPEN];
        open.extend_from_slice(&RAM_FILE_MODE_WRITE.to_be_bytes());
        open.extend_from_slice(b"secret");
        write_only.command(&open);
        write_only.take_pending();
        assert!(write_only.command(&[RAM_FILE_READ, 0, 0, 0]));
        assert_eq!(write_only.take_pending(), vec![RamReply::error("ebadf")]);
        assert_eq!(write_only.cur, 0);
    }

    #[test]
    fn read_accepts_exact_size_word_and_ignores_trailing_bytes() {
        let mut f = RamFilePort::new(true);
        let mut open = vec![RAM_FILE_OPEN];
        open.extend_from_slice(&RAM_FILE_MODE_READ.to_be_bytes());
        open.extend_from_slice(b"abcdef");
        f.command(&open);
        f.take_pending();

        let mut exact = vec![RAM_FILE_READ];
        exact.extend_from_slice(&2u32.to_be_bytes());
        assert!(f.command(&exact));
        assert_eq!(f.take_pending(), vec![RamReply::data(b"ab".to_vec())]);
        assert_eq!(f.cur, 2);

        let mut trailing = vec![RAM_FILE_READ];
        trailing.extend_from_slice(&2u32.to_be_bytes());
        trailing.extend_from_slice(b"ignored");
        assert!(f.command(&trailing));
        assert_eq!(f.take_pending(), vec![RamReply::data(b"cd".to_vec())]);
        assert_eq!(f.cur, 4);
    }

    /// Write then GET round-trips the buffer, and SIZE tracks the high-water
    /// mark.
    #[test]
    fn write_get_size_round_trip() {
        let mut f = RamFilePort::new(true);
        let mut open = vec![RAM_FILE_OPEN];
        open.extend_from_slice(&RAM_FILE_MODE_READ_WRITE().to_be_bytes());
        f.command(&open);
        f.take_pending();

        let mut write = vec![RAM_FILE_WRITE];
        write.extend_from_slice(b"hello");
        f.command(&write);
        assert_eq!(f.take_pending(), vec![RamReply::number(5)]);

        // PWRITE " world" at offset 5.
        let mut pwrite = vec![RAM_FILE_PWRITE];
        pwrite.extend_from_slice(&5u32.to_be_bytes());
        pwrite.extend_from_slice(b" world");
        f.command(&pwrite);
        assert_eq!(f.take_pending(), vec![RamReply::number(6)]);

        f.command(&[RAM_FILE_SIZE]);
        assert_eq!(f.take_pending(), vec![RamReply::number(11)]);

        f.command(&[RAM_FILE_GET]);
        assert_eq!(
            f.take_pending(),
            vec![RamReply::data(b"hello world".to_vec())]
        );
    }

    #[test]
    fn positional_offsets_use_signed_i32_without_negative_write_growth() {
        let mut f = RamFilePort::new(true);
        let mut open = vec![RAM_FILE_OPEN];
        open.extend_from_slice(&RAM_FILE_MODE_READ_WRITE().to_be_bytes());
        open.extend_from_slice(b"abc");
        f.command(&open);
        f.take_pending();

        let original = f.buf.clone();
        let original_capacity = f.buf.capacity();
        for at in [-1_i32, i32::MIN] {
            let mut pread = vec![RAM_FILE_PREAD];
            pread.extend_from_slice(&at.to_be_bytes());
            pread.extend_from_slice(&1_u32.to_be_bytes());
            assert!(f.command(&pread));
            assert_eq!(f.take_pending(), vec![RamReply::error("einval")]);

            let mut pwrite = vec![RAM_FILE_PWRITE];
            pwrite.extend_from_slice(&at.to_be_bytes());
            pwrite.extend_from_slice(b"x");
            assert!(f.command(&pwrite));
            assert_eq!(f.take_pending(), vec![RamReply::error("einval")]);

            assert_eq!(f.buf, original, "position {at} mutated the buffer");
            assert_eq!(
                f.buf.capacity(),
                original_capacity,
                "position {at} changed the allocation"
            );
            assert_eq!(f.end, 3);
            assert_eq!(f.cur, 0);
        }

        // Zero and the largest signed protocol position remain valid. The
        // maximum read is safely beyond EOF and must not allocate.
        let mut at_zero = vec![RAM_FILE_PREAD];
        at_zero.extend_from_slice(&0_i32.to_be_bytes());
        at_zero.extend_from_slice(&1_u32.to_be_bytes());
        f.command(&at_zero);
        assert_eq!(f.take_pending(), vec![RamReply::data(b"a".to_vec())]);

        let mut at_max = vec![RAM_FILE_PREAD];
        at_max.extend_from_slice(&i32::MAX.to_be_bytes());
        at_max.extend_from_slice(&1_u32.to_be_bytes());
        f.command(&at_max);
        assert_eq!(f.take_pending(), vec![RamReply::data(Vec::new())]);
        assert_eq!(f.buf.capacity(), original_capacity);

        let mut write_zero = vec![RAM_FILE_PWRITE];
        write_zero.extend_from_slice(&0_i32.to_be_bytes());
        write_zero.extend_from_slice(b"z");
        f.command(&write_zero);
        assert_eq!(f.take_pending(), vec![RamReply::number(1)]);
        assert_eq!(&f.buf[..f.end], b"zbc");
    }

    #[test]
    fn negative_positional_offsets_precede_open_mode_errors() {
        let mut f = RamFilePort::new(true);

        let mut pread = vec![RAM_FILE_PREAD];
        pread.extend_from_slice(&(-1_i32).to_be_bytes());
        pread.extend_from_slice(&1_u32.to_be_bytes());
        f.command(&pread);
        assert_eq!(f.take_pending(), vec![RamReply::error("einval")]);

        let mut pwrite = vec![RAM_FILE_PWRITE];
        pwrite.extend_from_slice(&(-1_i32).to_be_bytes());
        pwrite.extend_from_slice(b"x");
        f.command(&pwrite);
        assert_eq!(f.take_pending(), vec![RamReply::error("einval")]);
        assert!(f.buf.is_empty());
        assert_eq!(f.buf.capacity(), 0);
    }

    /// Truncate drops bytes from the cursor onward.
    #[test]
    fn truncate_at_cursor() {
        let mut f = RamFilePort::new(true);
        let mut open = vec![RAM_FILE_OPEN];
        open.extend_from_slice(&RAM_FILE_MODE_READ_WRITE().to_be_bytes());
        open.extend_from_slice(b"hello world");
        f.command(&open);
        f.take_pending();

        // Seek to 5, truncate.
        let mut seek = vec![RAM_FILE_LSEEK];
        seek.extend_from_slice(&5u32.to_be_bytes());
        seek.extend_from_slice(&RAM_FILE_SEEK_SET.to_be_bytes());
        f.command(&seek);
        f.take_pending();

        f.command(&[RAM_FILE_TRUNCATE]);
        assert_eq!(f.take_pending(), vec![RamReply::ok()]);

        f.command(&[RAM_FILE_SIZE]);
        assert_eq!(f.take_pending(), vec![RamReply::number(5)]);
    }

    /// Truncating after seeking past EOF zero-extends the file, as the C
    /// driver's over-allocated buffer does, instead of leaving `end` beyond the
    /// buffer for the next read to index out of range.
    #[test]
    fn truncate_after_seeking_past_eof_zero_extends() {
        let seek_past_eof = |f: &mut RamFilePort| {
            let mut seek = vec![RAM_FILE_LSEEK];
            seek.extend_from_slice(&100u32.to_be_bytes());
            seek.extend_from_slice(&RAM_FILE_SEEK_SET.to_be_bytes());
            f.command(&seek);
            f.take_pending();
        };
        let rewind_and_read = |f: &mut RamFilePort| {
            let mut seek = vec![RAM_FILE_LSEEK];
            seek.extend_from_slice(&0u32.to_be_bytes());
            seek.extend_from_slice(&RAM_FILE_SEEK_SET.to_be_bytes());
            f.command(&seek);
            f.take_pending();
            let mut read = vec![RAM_FILE_READ];
            read.extend_from_slice(&10u32.to_be_bytes());
            f.command(&read);
            f.take_pending()
        };
        let mut expected = b"abc".to_vec();
        expected.resize(10, 0);

        let open = |f: &mut RamFilePort| {
            let mut open = vec![RAM_FILE_OPEN];
            open.extend_from_slice(&RAM_FILE_MODE_READ_WRITE().to_be_bytes());
            open.extend_from_slice(b"abc");
            f.command(&open);
            f.take_pending();
        };

        let mut legacy = RamFilePort::new(true);
        open(&mut legacy);
        seek_past_eof(&mut legacy);
        legacy.command(&[RAM_FILE_TRUNCATE]);
        assert_eq!(legacy.take_pending(), vec![RamReply::ok()]);
        assert_eq!(
            rewind_and_read(&mut legacy),
            vec![RamReply::data(expected.clone())]
        );

        let mut selected = RamFilePort::new(true);
        open(&mut selected);
        seek_past_eof(&mut selected);
        selected
            .prepare_command(&[RAM_FILE_TRUNCATE])
            .expect("truncate prepares")
            .expect("truncate is a command")
            .commit(&mut selected);
        assert_eq!(selected.take_pending(), vec![RamReply::ok()]);
        assert_eq!(selected.end, 100);
        assert!(selected.buf.len() >= selected.end);
        assert_eq!(rewind_and_read(&mut selected)[0], RamReply::data(expected));
    }

    /// Read-write open mode bits (test helper).
    #[allow(non_snake_case)]
    fn RAM_FILE_MODE_READ_WRITE() -> u32 {
        RAM_FILE_MODE_READ | RAM_FILE_MODE_WRITE
    }

    /// An empty command and an unknown op queue no reply (the C driver hangs
    /// the caller; we leave nothing pending).
    #[test]
    fn empty_and_unknown_commands_queue_no_reply() {
        let mut f = RamFilePort::new(true);
        f.command(&[]);
        assert!(!f.has_pending());
        f.command(&[200]); // unknown op
        assert!(!f.has_pending());
    }
}
