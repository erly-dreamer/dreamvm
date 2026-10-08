//! The `file_io_server` streaming device.
//!
//! OTP's `file_server_2` answers `{open, Name, ModeList}` by spawning a
//! `file_io_server` process that owns one open file handle and serves the
//! `io_request` / `file_request` protocols against it. `file:open/2` returns
//! that device pid; `file:read_line/1`, `file:read/2`, `file:write/2`,
//! `file:close/1` (and the `path_consult` / `consult` / `net_adm:host_file`
//! paths that build on them) all drive the device by sending
//! `{io_request, From, ReplyAs, Req}` / `{file_request, From, ReplyAs, Req}`
//! and matching `{io_reply, ReplyAs, Reply}` / `{file_reply, ReplyAs, Reply}`.
//!
//! In erly's sans-io substrate model the device is a spawned local pid with
//! its own mailbox; [`crate::FileHost`] owns the device state and the driver
//! routes the device pid's mailbox events back through
//! [`crate::FileHost::handle_device_event`]. This module holds the per-device
//! state machine ([`FileIoDevice`]) and the mode parsing ([`OpenModes`]); it
//! performs no substrate I/O itself -- it decodes a request and produces a
//! [`DeviceAction`] (a reply term plus a stop flag) that the host dispatches.
//!
//! Reference: `kernel/src/file_io_server.erl` (the device gen_server:
//! `server_loop/1`, `io_request/2`, `file_request/2`, `get_line/4`,
//! `get_chars/3`, `put_chars/3`, `setopts/2`, `parse_options/1`).

use std::io::{Read, Seek, SeekFrom, Write};

use erly_etf::{BigInt, Sign, Term};
use erly_symbols::{Atom, Pid, Ref};

// ---------------------------------------------------------------------------
// OpenModes
// ---------------------------------------------------------------------------

/// The read mode of an opened device: `list` (charlists) or `binary`.
///
/// `file_io_server` defaults to `list` and switches to `binary` when the
/// `binary` mode is present. Reference: `file_io_server.erl` `parse_options/4`
/// (lines 121-124).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadMode {
    /// Reads return charlists (lists of codepoint integers).
    List,
    /// Reads return binaries.
    Binary,
}

/// The unicode (encoding) mode of an opened device.
///
/// `file_io_server` defaults to `latin1` and accepts `{encoding, E}` /
/// `latin1` / `unicode` (the latter two expand to `{encoding, _}`). This
/// device implements `latin1` and `unicode` (UTF-8); the utf16 / utf32
/// encodings are deferred. Reference:
/// `file_io_server.erl` `valid_enc/1` (lines 146-165).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnicodeMode {
    /// Bytes are codepoints 0..=255; reads/writes are 1 byte per char.
    Latin1,
    /// UTF-8 on disk.
    Unicode,
}

/// The parsed `{open, Name, ModeList}` mode list.
///
/// Mirrors `file_io_server:parse_options/1` (lines 117-135): it resolves the
/// `ReadMode` (list/binary), the `UnicodeMode` (latin1/unicode), and the
/// access intent (read / write / append). A `ModeList` that is not a proper
/// list, or that names an unsupported / invalid encoding, is carried as an
/// error so the host replies faithfully (`{error, einval}` for a non-list
/// mode per `file_server.erl:105`; `{error, badarg}` for an invalid encoding
/// per `file_io_server.erl` `valid_enc(_) -> {error, badarg}`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenModes {
    /// A well-formed mode list.
    Parsed {
        /// `list` (default) or `binary`.
        read_mode: ReadMode,
        /// `latin1` (default) or `unicode`.
        unic: UnicodeMode,
        /// The file is opened for reading.
        read: bool,
        /// The file is opened for writing.
        write: bool,
        /// The file is opened for appending (implies write, seek-to-end).
        append: bool,
    },
    /// The `ModeList` argument was not a proper list (`file_server.erl:105`
    /// `{open, _Name, _Mode}` -> `{error, einval}`).
    NotAList,
    /// A `{encoding, E}` named an unsupported or invalid encoding
    /// (`file_io_server.erl` `valid_enc(_) -> {error, badarg}`), or named a
    /// utf16 / utf32 encoding this device does not yet implement (deferred).
    BadEncoding,
}

impl OpenModes {
    /// Parse a `ModeList` term per `file_io_server:parse_options/1`.
    pub fn parse(mode_term: &Term) -> OpenModes {
        let Some(modes) = collect_proper_list(mode_term) else {
            return OpenModes::NotAList;
        };
        let mut read_mode = ReadMode::List;
        let mut unic = UnicodeMode::Latin1;
        let mut read = false;
        let mut write = false;
        let mut append = false;
        for m in &modes {
            match m {
                Term::Atom(a) => match a.as_str() {
                    "read" => read = true,
                    "write" => write = true,
                    "append" => {
                        append = true;
                        write = true;
                    }
                    "binary" => read_mode = ReadMode::Binary,
                    // `latin1` / `unicode` are shorthand for `{encoding, _}`
                    // (file_io_server.erl expand_encoding/1, lines 137-144).
                    "latin1" => unic = UnicodeMode::Latin1,
                    "unicode" => unic = UnicodeMode::Unicode,
                    // Other atoms (`raw`, `exclusive`, `delayed_write`,
                    // `read_ahead`, `compressed`, `sync`, ...) do not change
                    // the read/encoding mode the device serves; the boot path
                    // never relies on their side effects, so they are accepted
                    // and ignored here. See the scope doc deferral.
                    _ => {}
                },
                Term::Tuple(pair) if pair.len() == 2 => {
                    if let Term::Atom(k) = &pair[0]
                        && k.as_str() == "encoding"
                    {
                        match parse_encoding(&pair[1]) {
                            Some(u) => unic = u,
                            None => return OpenModes::BadEncoding,
                        }
                    }
                    // Other 2-tuples (`{read_ahead, N}`, `{delayed_write,
                    // N, T}` is a 3-tuple) are accepted and ignored.
                }
                // Other shapes are ignored (no effect on what the device
                // serves), matching parse_options/4's pass-through clause.
                _ => {}
            }
        }
        OpenModes::Parsed {
            read_mode,
            unic,
            read,
            write,
            append,
        }
    }
}

/// Resolve a `{encoding, E}` value to a [`UnicodeMode`], mirroring
/// `file_io_server:valid_enc/1`. `latin1` -> Latin1; `utf8` / `unicode` ->
/// Unicode. utf16 / utf32 are valid in OTP but deferred here (treated as a
/// bad encoding so the open faithfully fails rather than silently misbehaving).
fn parse_encoding(enc: &Term) -> Option<UnicodeMode> {
    match enc {
        Term::Atom(a) => match a.as_str() {
            "latin1" => Some(UnicodeMode::Latin1),
            "utf8" | "unicode" => Some(UnicodeMode::Unicode),
            _ => None,
        },
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// FileIoDevice
// ---------------------------------------------------------------------------

enum FileBacking {
    Host(std::fs::File),
    Immutable(std::io::Cursor<Vec<u8>>),
}

impl Read for FileBacking {
    fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Host(file) => file.read(bytes),
            Self::Immutable(bytes_source) => bytes_source.read(bytes),
        }
    }
}

impl Seek for FileBacking {
    fn seek(&mut self, position: SeekFrom) -> std::io::Result<u64> {
        match self {
            Self::Host(file) => file.seek(position),
            Self::Immutable(bytes) => bytes.seek(position),
        }
    }
}

impl Write for FileBacking {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        match self {
            Self::Host(file) => file.write(bytes),
            Self::Immutable(_) => Err(std::io::Error::from_raw_os_error(libc::EBADF)),
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Self::Host(file) => file.flush(),
            Self::Immutable(_) => Ok(()),
        }
    }
}

impl FileBacking {
    fn sync_all(&self) -> std::io::Result<()> {
        match self {
            Self::Host(file) => file.sync_all(),
            Self::Immutable(_) => Ok(()),
        }
    }
}

/// One open file's device state: its backing and the read buffer / mode.
///
/// Mirrors `file_io_server.erl`'s `#state{handle, owner, mref, buf,
/// read_mode, unic}` minus `owner` / `mref`: the owner monitor lives in the
/// host's device map (the host owns the monitor and the owner pid -- it
/// allocated both at `{open, ...}` time), so the device does not duplicate
/// them. The device is pure-by-construction over the request protocol; it
/// never reaches back to the substrate.
pub struct FileIoDevice {
    /// The original open handle or immutable virtual bytes and cursor.
    file: FileBacking,
    /// Bytes read from the file but not yet consumed by a request, in the
    /// file's on-disk encoding (`file_io_server.erl` `#state.buf`).
    buf: Vec<u8>,
    /// `list` or `binary` read mode (mutable via `setopts`).
    read_mode: ReadMode,
    /// `latin1` or `unicode` encoding (mutable via `setopts`).
    unic: UnicodeMode,
    /// Whether the device was opened for writing (gates `put_chars`).
    write: bool,
    /// Whether EOF has been reached on the underlying handle.
    eof: bool,
    /// The in-flight `get_until` loop state, if a `get_until` request has
    /// yielded an apply and is awaiting its result. `None` between requests.
    ///
    /// One `get_until` is outstanding per device at a time -- the caller blocks
    /// awaiting the single io_reply, exactly as OTP's `file_io_server` serves
    /// one io_request per `server_loop` iteration. The loop state lives in the
    /// device (alongside `buf` / `eof` / the file handle it reads), mirroring
    /// OTP where it threads through `#state` across the `get_chars_*` recursion.
    get_until: Option<GetUntilState>,
}

/// The suspended state of a `get_until` loop awaiting a VM-apply result.
///
/// Mirrors the arguments OTP's `get_chars(io_lib, get_until, {Mod,Func,Xtra},
/// OutEnc, State)` threads through `get_chars_empty` / `get_chars_apply` /
/// `get_chars_notempty` (file_io_server.erl:573-678) across the apply
/// trampoline. The apply target is ALWAYS `io_lib:get_until`; the request's
/// `{Mod, Func, XtraArgs}` is the *user tokenizer* `io_lib:get_until` itself
/// drives, bundled as `get_until`'s 4th argument (file_io_server.erl:362-364,
/// `io_lib.erl:1632/1638`). So these three fields are the user tokenizer, not
/// the apply target.
struct GetUntilState {
    /// Matches the apply-result re-delivered by the substrate to this device.
    token: u64,
    /// The request `Enc` (`OutEnc`): the encoding the tokenizer sees its data
    /// in, and the 3rd argument passed to each `io_lib:get_until` apply.
    out_enc: UnicodeMode,
    /// The user tokenizer module `Mod` (e.g. `erl_scan`). NOT the apply target:
    /// it is bundled into the `{Mod, Func, Xtra}` 4th argument of the
    /// `io_lib:get_until` apply.
    tok_module: Atom,
    /// The user tokenizer function `Func` (e.g. `tokens`). Bundled into the
    /// `{Mod, Func, Xtra}` 4th argument; also the `{error, Func}` reason on a
    /// raise (`err_func(io_lib, get_until, {_,F,_}) -> F`, file_io_server.erl
    /// :697-699).
    tok_function: Atom,
    /// The user tokenizer extra argument `XtraArgs` (e.g. `[1]` for
    /// `erl_scan:tokens`). Bundled into the `{Mod, Func, Xtra}` 4th argument.
    tok_xtra: Term,
    /// On-disk (`InEnc`) bytes of an incomplete trailing multibyte sequence
    /// left over from the last chunk conversion, prepended to the next read.
    /// Always empty for a latin1 on-disk file (no incomplete sequences).
    new_buff: Vec<u8>,
    /// The request `From`: where the single final io_reply is sent.
    to: Pid,
    /// The request `ReplyAs` tag echoed in the final io_reply.
    reply_as: Term,
}

/// What a device request produced: either an immediate reply, or a yield to the
/// VM to evaluate one tokenizer apply (the `get_until` trampoline).
///
/// Every non-`get_until` request and every terminal `get_until` step produce
/// [`DeviceOutcome::Reply`]; only a `get_until` step that needs the VM to apply
/// `io_lib:get_until(...)` produces [`DeviceOutcome::Apply`]. The host dispatches a
/// `Reply` (send the reply term, maybe tear down) and an `Apply` (call
/// [`NodeSubstrate::request_apply`](erly_node_substrate::NodeSubstrate::request_apply)).
pub(crate) enum DeviceOutcome {
    /// Deliver `reply` to the caller (and stop the device if `stop`).
    Reply(DeviceAction),
    /// Yield: ask the VM to evaluate one tokenizer apply, then resume.
    Apply(ApplyRequest),
}

/// A `get_until` apply the device yields to the VM.
///
/// The host turns this into
/// [`NodeSubstrate::request_apply`](erly_node_substrate::NodeSubstrate::request_apply);
/// the result comes back as an apply-result message that resumes the loop via
/// [`FileIoDevice::resume_get_until`].
pub(crate) struct ApplyRequest {
    /// The module to apply: always `io_lib` (file_io_server.erl:364).
    pub(crate) module: Atom,
    /// The function to apply: always `get_until` (file_io_server.erl:364).
    pub(crate) function: Atom,
    /// The apply arguments `[Continuation, Data1, Enc, {Mod, Func, XtraArgs}]`
    /// -- the 4th element bundles the user tokenizer per `io_lib:get_until/4`
    /// (`io_lib.erl:1638`).
    pub(crate) args: Vec<Term>,
    /// The token the apply-result must echo back.
    pub(crate) token: u64,
}

/// What the host should do after the device handled one request: deliver
/// `reply` (already a fully-formed `{io_reply, ...}` / `{file_reply, ...}`
/// payload term) and, if `stop` is set, tear the device down.
pub struct DeviceAction {
    /// The reply payload (the `Reply` in `{io_reply, ReplyAs, Reply}`).
    pub reply: Term,
    /// The reply-protocol tag: `io_reply` or `file_reply`.
    pub reply_kind: ReplyKind,
    /// The pid to send the reply to (the request's `From`).
    pub to: Pid,
    /// The `ReplyAs` tag echoed back in the reply tuple.
    pub reply_as: Term,
    /// Whether the device should be stopped (closed / fatal error).
    pub stop: bool,
}

/// Which reply protocol a [`DeviceAction`] belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplyKind {
    /// `{io_reply, ReplyAs, Reply}` -- answer to an `io_request`.
    Io,
    /// `{file_reply, ReplyAs, Reply}` -- answer to a `file_request`.
    File,
}

/// Default read chunk for binary mode (`?READ_SIZE_BINARY`, 8 KiB).
const READ_SIZE_BINARY: usize = 8 * 1024;
/// Default read chunk for list mode (`?READ_SIZE_LIST`, 128 bytes).
const READ_SIZE_LIST: usize = 128;
/// Maximum incomplete UTF-8 prefix carried across two read chunks.
const MAX_UTF8_CARRY: usize = 3;
/// Bound scratch capacity retained after a `get_until` chunk is converted.
const MAX_RETAINED_READ_BUFFER: usize = 16 * 1024;

impl FileIoDevice {
    /// Open `abs_path` with `modes` (already mode-checked: this is only called
    /// for an [`OpenModes::Parsed`]). Returns the OS error on failure so the
    /// host can encode `{error, Posix}`.
    pub(crate) fn open(
        abs_path: &std::path::Path,
        read_mode: ReadMode,
        unic: UnicodeMode,
        read: bool,
        write: bool,
        append: bool,
    ) -> std::io::Result<FileIoDevice> {
        let mut opts = std::fs::OpenOptions::new();
        // OTP `raw_file_io:open` semantics: read implied when neither write
        // nor append is named (the common `file:open(F, [read])` boot path).
        let reading = read || (!write && !append);
        opts.read(reading);
        if write {
            opts.write(true);
            if !append {
                // `write` (not `append`) truncates iff the file is created
                // fresh / overwritten -- OTP opens with O_CREAT|O_TRUNC for a
                // plain `write` mode. We mirror that with create+truncate.
                opts.create(true).truncate(true);
            }
        }
        if append {
            opts.append(true).create(true);
        }
        let file = opts.open(abs_path)?;
        Ok(FileIoDevice {
            file: FileBacking::Host(file),
            buf: Vec::new(),
            read_mode,
            unic,
            write,
            eof: false,
            get_until: None,
        })
    }

    /// Use the original immutable bytes with the ordinary device protocol.
    pub(crate) fn from_immutable(bytes: Vec<u8>, read_mode: ReadMode, unic: UnicodeMode) -> Self {
        Self {
            file: FileBacking::Immutable(std::io::Cursor::new(bytes)),
            buf: Vec::new(),
            read_mode,
            unic,
            write: false,
            eof: false,
            get_until: None,
        }
    }

    /// Decode and serve one `{io_request, From, ReplyAs, Request}` /
    /// `{file_request, From, ReplyAs, Request}` message.
    ///
    /// Returns `None` if `message` is not a device request envelope (the host
    /// ignores it, matching `server_loop/1`'s catch-all `_ -> server_loop`).
    /// Otherwise returns the [`DeviceOutcome`] the host must dispatch: an
    /// immediate `Reply`, or an `Apply` yield for a `get_until` request that
    /// needs the VM to run its tokenizer step.
    ///
    /// `token` is pre-allocated by the host for a possible `get_until` yield;
    /// non-yielding requests ignore it.
    pub(crate) fn handle_message(&mut self, message: &Term, token: u64) -> Option<DeviceOutcome> {
        let els = match message {
            Term::Tuple(e) if e.len() == 4 => e,
            _ => return None,
        };
        let kind = match &els[0] {
            Term::Atom(a) if a.as_str() == "io_request" => ReplyKind::Io,
            Term::Atom(a) if a.as_str() == "file_request" => ReplyKind::File,
            _ => return None,
        };
        let to = match &els[1] {
            Term::Pid(p) => p.clone(),
            // `is_pid(From)` guard in server_loop/1 (lines 188, 202).
            _ => return None,
        };
        let reply_as = els[2].clone();
        let request = &els[3];

        // `get_until` is the one request that can yield to the VM. It is served
        // only at the top level of an io_request (not inside a `{requests, ...}`
        // batch, which has no suspend point); a batched get_until falls through
        // to the unknown-request reply, matching that the boot path never nests
        // get_until in a batch.
        if kind == ReplyKind::Io
            && let Some(gu) = parse_get_until(request)
        {
            return Some(self.start_get_until(token, gu, to, reply_as));
        }

        let (reply, stop) = match kind {
            ReplyKind::Io => self.io_request(request),
            ReplyKind::File => self.file_request(request),
        };
        Some(DeviceOutcome::Reply(DeviceAction {
            reply,
            reply_kind: kind,
            to,
            reply_as,
            stop,
        }))
    }

    // -----------------------------------------------------------------------
    // io_request
    // -----------------------------------------------------------------------

    /// Serve one io_request body, returning `(reply_payload, stop)`.
    ///
    /// Reference: `file_io_server.erl` `io_request/2` (lines 340-408).
    fn io_request(&mut self, request: &Term) -> (Term, bool) {
        if let Term::Tuple(t) = request
            && let Some(Term::Atom(tag)) = t.first()
        {
            match (tag.as_str(), t.len()) {
                // `{get_line, OutEnc, Prompt}` (R13+) and bc `{get_line, Prompt}`.
                ("get_line", 3) => return self.get_line(),
                ("get_line", 2) => return self.get_line(),
                // `{get_chars, OutEnc, Prompt, N}` and bc `{get_chars, Prompt, N}`.
                ("get_chars", 4) => return self.get_chars(&t[3]),
                ("get_chars", 3) => return self.get_chars(&t[2]),
                // `{put_chars, Enc, Chars}` and bc `{put_chars, Chars}`.
                ("put_chars", 3) => return self.put_chars(&t[2]),
                ("put_chars", 2) => return self.put_chars(&t[1]),
                // `{setopts, Opts}`.
                ("setopts", 2) => return self.setopts(&t[1]),
                // `{requests, [Req]}` -- batch, short-circuit on first failure.
                ("requests", 2) => return self.io_requests(&t[1]),
                _ => {}
            }
        }
        if let Term::Atom(a) = request
            && a.as_str() == "getopts"
        {
            return (self.getopts(), false);
        }
        // Unknown request: `{error, {request, Unknown}}` and break the batch
        // (file_io_server.erl:405-408).
        (
            tuple(vec![
                atom("error"),
                tuple(vec![atom("request"), request.clone()]),
            ]),
            false,
        )
    }

    /// `{requests, [Req]}` -- process sub-requests until one fails.
    /// Reference: `io_request_loop/2` (lines 413-423).
    fn io_requests(&mut self, list: &Term) -> (Term, bool) {
        let Some(subs) = collect_proper_list(list) else {
            return (
                tuple(vec![
                    atom("error"),
                    tuple(vec![atom("request"), list.clone()]),
                ]),
                false,
            );
        };
        let mut last = (atom("ok"), false);
        for sub in &subs {
            let (reply, stop) = self.io_request(sub);
            let failed = stop || is_error_reply(&reply);
            last = (reply, stop);
            if failed {
                break;
            }
        }
        last
    }

    /// `get_line` -- read up to and including the next `\n` (or EOF).
    ///
    /// Reference: `file_io_server.erl` `io_request({get_line, ...})`
    /// (lines 369-380) and `get_line/4` (lines 456-474). On EOF with an empty
    /// buffer, replies the atom `eof`.
    fn get_line(&mut self) -> (Term, bool) {
        loop {
            if let Some(nl) = self.buf.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = self.buf.drain(..=nl).collect();
                return (self.cast(line), false);
            }
            if self.eof {
                if self.buf.is_empty() {
                    return (atom("eof"), false);
                }
                let line = std::mem::take(&mut self.buf);
                return (self.cast(line), false);
            }
            match self.fill() {
                Ok(()) => {}
                Err(e) => return (posix_error_term(&e), true),
            }
        }
    }

    /// `{get_chars, _Enc, _Prompt, N}` -- read exactly `N` characters (or to
    /// EOF). `N` counts characters: in latin1 that is bytes; in unicode that
    /// is codepoints.
    ///
    /// Reference: `file_io_server.erl` `get_chars/3` (lines 493-571). On EOF
    /// with nothing buffered, replies the atom `eof`.
    fn get_chars(&mut self, n_term: &Term) -> (Term, bool) {
        let n = match n_term {
            Term::SmallInteger(v) => *v as usize,
            Term::Integer(v) if *v >= 0 => *v as usize,
            // `get_chars(_N, ...)` non-integer clause -> `{error, get_chars}`
            // (file_io_server.erl:570-571).
            _ => return (tuple(vec![atom("error"), atom("get_chars")]), false),
        };
        if n == 0 {
            return (self.cast(Vec::new()), false);
        }
        loop {
            if let Some(byte_len) = self.char_prefix_len(n) {
                let taken: Vec<u8> = self.buf.drain(..byte_len).collect();
                return (self.cast(taken), false);
            }
            if self.eof {
                if self.buf.is_empty() {
                    return (atom("eof"), false);
                }
                let taken = std::mem::take(&mut self.buf);
                return (self.cast(taken), false);
            }
            match self.fill() {
                Ok(()) => {}
                Err(e) => return (posix_error_term(&e), true),
            }
        }
    }

    /// `{put_chars, _Enc, Chars}` -- write chardata to the file.
    ///
    /// Reference: `file_io_server.erl` `put_chars/3` (lines 426-454). On a
    /// device not opened for writing, the OS write fails (`ebadf`), which we
    /// surface as `{error, ebadf}` matching `?CALL_FD(Handle, write, ...)`.
    fn put_chars(&mut self, chars: &Term) -> (Term, bool) {
        if !self.write {
            // OTP gets ebadf back from the raw fd write on a read-only handle.
            return (tuple(vec![atom("error"), atom("ebadf")]), true);
        }
        let Some(bytes) = chardata_to_bytes(chars, self.unic) else {
            // `unicode:characters_to_binary` failure -> no_translation
            // (file_io_server.erl:446-453). We surface the same shape.
            return (
                tuple(vec![
                    atom("error"),
                    tuple(vec![
                        atom("no_translation"),
                        atom("unicode"),
                        atom("unicode"),
                    ]),
                ]),
                true,
            );
        };
        match self.file.write_all(&bytes) {
            Ok(()) => (atom("ok"), false),
            Err(e) => (posix_error_term(&e), true),
        }
    }

    /// `{setopts, Opts}` -- change `binary` / `encoding` for subsequent reads.
    /// Reference: `file_io_server.erl` `setopts/2` (lines 705-737).
    fn setopts(&mut self, opts: &Term) -> (Term, bool) {
        let Some(list) = collect_proper_list(opts) else {
            return (tuple(vec![atom("error"), atom("enotsup")]), false);
        };
        let mut new_read_mode = self.read_mode;
        let mut new_unic = self.unic;
        for o in &list {
            match o {
                Term::Atom(a) => match a.as_str() {
                    "binary" => new_read_mode = ReadMode::Binary,
                    "list" => new_read_mode = ReadMode::List,
                    "latin1" => new_unic = UnicodeMode::Latin1,
                    "unicode" => new_unic = UnicodeMode::Unicode,
                    _ => return (tuple(vec![atom("error"), atom("enotsup")]), false),
                },
                Term::Tuple(pair) if pair.len() == 2 => match &pair[0] {
                    Term::Atom(k) if k.as_str() == "binary" => {
                        new_read_mode = match &pair[1] {
                            Term::Atom(b) if b.as_str() == "true" => ReadMode::Binary,
                            Term::Atom(b) if b.as_str() == "false" => ReadMode::List,
                            _ => return (tuple(vec![atom("error"), atom("enotsup")]), false),
                        };
                    }
                    Term::Atom(k) if k.as_str() == "encoding" => match parse_encoding(&pair[1]) {
                        Some(u) => new_unic = u,
                        None => return (tuple(vec![atom("error"), atom("badarg")]), false),
                    },
                    _ => return (tuple(vec![atom("error"), atom("enotsup")]), false),
                },
                _ => return (tuple(vec![atom("error"), atom("enotsup")]), false),
            }
        }
        self.read_mode = new_read_mode;
        self.unic = new_unic;
        (atom("ok"), false)
    }

    /// `getopts` -- report the current `binary` / `encoding` options.
    /// Reference: `file_io_server.erl` `getopts/1` (lines 739-742).
    fn getopts(&self) -> Term {
        let binary = tuple(vec![
            atom("binary"),
            atom(if self.read_mode == ReadMode::Binary {
                "true"
            } else {
                "false"
            }),
        ]);
        let encoding = tuple(vec![
            atom("encoding"),
            atom(match self.unic {
                UnicodeMode::Latin1 => "latin1",
                UnicodeMode::Unicode => "unicode",
            }),
        ]);
        proper_list(vec![binary, encoding])
    }

    // -----------------------------------------------------------------------
    // file_request
    // -----------------------------------------------------------------------

    /// Serve one file_request body, returning `(reply_payload, stop)`.
    ///
    /// Reference: `file_io_server.erl` `file_request/2` (lines 231-329). The
    /// core path implements `close`, `{position, At}`, `{pread, At, Sz}`,
    /// `{pwrite, At, Data}`, and `datasync` / `sync`; the remaining
    /// file_requests (`advise` / `allocate` / `truncate` / `read_handle_info`)
    /// are deferred.
    fn file_request(&mut self, request: &Term) -> (Term, bool) {
        if let Term::Atom(a) = request {
            match a.as_str() {
                // `close` -> close the handle and stop (lines 298-305).
                "close" => return (atom("ok"), true),
                "datasync" | "sync" => {
                    return match self.file.sync_all() {
                        Ok(()) => (atom("ok"), false),
                        Err(e) => (posix_error_term(&e), true),
                    };
                }
                _ => {}
            }
        }
        if let Term::Tuple(t) = request
            && let Some(Term::Atom(tag)) = t.first()
        {
            match (tag.as_str(), t.len()) {
                ("position", 2) => return self.position(&t[1]),
                ("pread", 3) => return self.pread(&t[1], &t[2]),
                ("pwrite", 3) => return self.pwrite(&t[1], &t[2]),
                _ => {}
            }
        }
        // Unknown / deferred file_request: `{error, enotsup}` and break the
        // batch. (OTP would clause-error; we degrade to a typed reply so a
        // `gen_server`-style caller fails fast rather than hangs.)
        (tuple(vec![atom("error"), atom("enotsup")]), false)
    }

    /// `{pread, At, Sz}` -- seek to `At`, then read `Sz` characters.
    ///
    /// Reference: `file_io_server.erl` `file_request({pread,At,Sz})`
    /// (lines 243-267): `position(Handle, At, Buf)` then `get_chars(Sz, ...)`,
    /// wrapping a `list`/`binary` reply in `{ok, Reply}` and passing `eof`
    /// through unchanged. The seek leaves the cursor moved (verified vs OTP
    /// 29.0.5: `pread(3,4)` leaves `cur` at 7) and honours the device encoding
    /// (`Sz` *characters*, not bytes, so a unicode-mode `pread(0,3)` over
    /// `<<"ab",195,169,"cd">>` returns `[97,98,233]` and advances 4 bytes).
    fn pread(&mut self, at: &Term, sz: &Term) -> (Term, bool) {
        // Seek first; a seek error (e.g. negative absolute offset -> einval)
        // surfaces as the pread reply, matching OTP's `{error, _} = Reply`.
        let (seek_reply, stop) = self.position(at);
        if stop || !is_ok_tuple(&seek_reply) {
            return (seek_reply, stop);
        }
        let (data, stop) = self.get_chars(sz);
        if stop {
            return (data, stop);
        }
        // `eof` passes through; a `{error, get_chars}` from a bad `Sz` also
        // passes through. A successful read is wrapped `{ok, Reply}`.
        match &data {
            Term::Atom(a) if a.as_str() == "eof" => (data, false),
            Term::Tuple(t) if matches!(t.first(), Some(Term::Atom(a)) if a.as_str() == "error") => {
                (data, false)
            }
            _ => (tuple(vec![atom("ok"), data]), false),
        }
    }

    /// `{pwrite, At, Data}` -- seek to `At`, then write `Data`.
    ///
    /// Reference: `file_io_server.erl` `file_request({pwrite,At,Data})`
    /// (lines 269-281): `position(Handle, At, Buf)` then `put_chars(Data, ...)`.
    /// The cursor is left after the written bytes (verified vs OTP 29.0.5:
    /// `pwrite(2,<<"XY">>)` leaves `cur` at 4); writing past EOF extends the
    /// file with a hole.
    fn pwrite(&mut self, at: &Term, data: &Term) -> (Term, bool) {
        let (seek_reply, stop) = self.position(at);
        if stop || !is_ok_tuple(&seek_reply) {
            return (seek_reply, stop);
        }
        self.put_chars(data)
    }

    /// `{position, At}` -- seek the handle, accounting for the read buffer.
    /// Reference: `file_io_server.erl` `file_request({position, At})`
    /// (lines 306-313) and `position/3` (lines 957-964).
    fn position(&mut self, at: &Term) -> (Term, bool) {
        // The buffer holds bytes already read past the OS cursor; a relative
        // seek must compensate. We clear the buffer on any seek (std_reply).
        let buffered = self.buf.len() as i64;
        let seek = match decode_position(at) {
            Some(s) => s,
            None => return (tuple(vec![atom("error"), atom("badarg")]), false),
        };
        let target = match seek {
            Seek2::Bof(off) => SeekFrom::Start(off),
            Seek2::Cur(off) => SeekFrom::Current(off - buffered),
            Seek2::Eof(off) => SeekFrom::End(off),
        };
        self.buf.clear();
        self.eof = false;
        match self.file.seek(target) {
            Ok(pos) => (tuple(vec![atom("ok"), Term::Integer(pos as i32)]), false),
            Err(e) => (posix_error_term(&e), false),
        }
    }

    // -----------------------------------------------------------------------
    // Shared read / encode helpers
    // -----------------------------------------------------------------------

    /// Read one more chunk from the file into the buffer, setting `eof` on a
    /// zero-length read. The chunk size matches OTP's `read_size/1`.
    fn fill(&mut self) -> std::io::Result<()> {
        let chunk = match self.read_mode {
            ReadMode::Binary => READ_SIZE_BINARY,
            ReadMode::List => READ_SIZE_LIST,
        };
        let buffered = self.buf.len();
        self.buf.resize(buffered + chunk, 0);
        match self.file.read(&mut self.buf[buffered..]) {
            Ok(0) => {
                self.buf.truncate(buffered);
                self.eof = true;
            }
            Ok(n) => self.buf.truncate(buffered + n),
            Err(error) => {
                self.buf.truncate(buffered);
                return Err(error);
            }
        }
        Ok(())
    }

    /// The byte length of the first `n` characters in the buffer, or `None` if
    /// the buffer does not yet hold `n` complete characters (so the caller
    /// reads more). For latin1, a character is one byte. For unicode (UTF-8),
    /// a character may span 1-4 bytes; an incomplete trailing sequence makes
    /// this return `None` so `fill` is retried.
    fn char_prefix_len(&self, n: usize) -> Option<usize> {
        match self.unic {
            UnicodeMode::Latin1 => {
                if self.buf.len() >= n {
                    Some(n)
                } else {
                    None
                }
            }
            UnicodeMode::Unicode => {
                let mut chars = 0;
                let mut i = 0;
                while chars < n {
                    if i >= self.buf.len() {
                        return None;
                    }
                    let len = utf8_seq_len(self.buf[i])?;
                    if i + len > self.buf.len() {
                        // Incomplete trailing sequence: need more bytes.
                        return None;
                    }
                    i += len;
                    chars += 1;
                }
                Some(i)
            }
        }
    }

    /// Cast a freshly-read byte slice to the reply shape dictated by the
    /// current `read_mode` / `unic`: a binary (binary mode) or a charlist
    /// (list mode). Reference: `file_io_server.erl` `cast/4` (lines 769-789).
    fn cast(&self, bytes: Vec<u8>) -> Term {
        match (self.read_mode, self.unic) {
            (ReadMode::Binary, _) => Term::Binary(bytes),
            (ReadMode::List, UnicodeMode::Latin1) => {
                proper_list(bytes.into_iter().map(Term::SmallInteger).collect())
            }
            (ReadMode::List, UnicodeMode::Unicode) => {
                // UTF-8 -> codepoint charlist. Invalid sequences are lossily
                // mapped to U+FFFD (the boot path is well-formed UTF-8; a
                // strict no_translation path is deferred with the utf16/32
                // work in the scope doc).
                let s = String::from_utf8_lossy(&bytes);
                proper_list(s.chars().map(|c| codepoint_term(c as u32)).collect())
            }
        }
    }

    // -----------------------------------------------------------------------
    // get_until (the VM-apply trampoline)
    // -----------------------------------------------------------------------

    /// Start a `get_until` loop: stash the loop state, take the first `Data0`
    /// (the existing device buffer if non-empty, else the first read chunk),
    /// and yield the first apply.
    ///
    /// Reference: `file_io_server.erl` `get_chars/5` (lines 573-576) -- an empty
    /// buffer reads a chunk first (`get_chars_empty`); a non-empty buffer is
    /// applied directly with the buffer cleared (`get_chars_apply`).
    fn start_get_until(
        &mut self,
        token: u64,
        gu: GetUntilReq,
        to: Pid,
        reply_as: Term,
    ) -> DeviceOutcome {
        self.get_until = Some(GetUntilState {
            token,
            out_enc: gu.out_enc,
            tok_module: gu.module,
            tok_function: gu.function,
            tok_xtra: gu.xtra,
            new_buff: Vec::new(),
            to,
            reply_as,
        });
        let data = if !self.buf.is_empty() {
            DataIn::Bytes(std::mem::take(&mut self.buf))
        } else {
            match self.read_chunk() {
                Ok(Some(bytes)) => DataIn::Bytes(bytes),
                Ok(None) => DataIn::Eof,
                Err(e) => return self.get_until_io_error(&e),
            }
        };
        self.emit_apply(atom("start"), data)
    }

    /// Resume a `get_until` loop with the result of one apply, returning the
    /// next [`DeviceOutcome`] -- a terminal `Reply` or the next `Apply` -- or
    /// `None` if `token` does not match the in-flight loop (a stale / duplicate
    /// result with no loop to resume).
    ///
    /// Reference: `file_io_server.erl` `get_chars_apply/7` (lines 615-678):
    /// `{stop, Result, Buf}` replies `Result` verbatim and saves `Buf`;
    /// `{'EXIT', Reason}` stops with `{error, err_func}` (`err_func` is the
    /// tokenizer function, lines 697-699); any other term is a continuation that
    /// reads the next chunk and applies again.
    pub(crate) fn resume_get_until(&mut self, token: u64, result: &Term) -> Option<DeviceOutcome> {
        match &self.get_until {
            Some(gu) if gu.token == token => {}
            _ => return None,
        }

        // `{stop, Result, Buf}` -- terminal. Save `Buf` (converted back to the
        // on-disk encoding, plus carried incomplete bytes), reply `Result`.
        if let Term::Tuple(t) = result
            && t.len() == 3
            && matches!(&t[0], Term::Atom(a) if a.as_str() == "stop")
        {
            let reply = t[1].clone();
            self.save_stop_buf(&t[2]);
            let (to, reply_as) = self.take_get_until_caller();
            return Some(DeviceOutcome::Reply(DeviceAction {
                reply,
                reply_kind: ReplyKind::Io,
                to,
                reply_as,
                stop: false,
            }));
        }

        // `{'EXIT', Reason}` -- the apply raised under `catch`. Reply
        // `{error, Func}` and stop the device.
        if let Term::Tuple(t) = result
            && t.len() == 2
            && matches!(&t[0], Term::Atom(a) if a.as_str() == "EXIT")
        {
            return Some(self.get_until_err_func_stop());
        }

        // Otherwise `result` is a continuation `S1`: read the next chunk
        // (prepending the carried incomplete bytes) and apply again. On EOF,
        // apply with `eof` -- unless an incomplete trailing sequence remains,
        // which is an invalid_unicode error (`{error, Func}` + stop).
        let carried = std::mem::take(&mut self.get_until.as_mut().expect("in flight").new_buff);
        match self.read_chunk() {
            Ok(Some(mut chunk)) => {
                prepend_bytes(&mut chunk, &carried);
                Some(self.emit_apply(result.clone(), DataIn::Bytes(chunk)))
            }
            Ok(None) if carried.is_empty() => Some(self.emit_apply(result.clone(), DataIn::Eof)),
            // EOF mid-multibyte-sequence: invalid_unicode (file_io_server.erl
            // get_chars_notempty eof clause, lines 603-609).
            Ok(None) => Some(self.get_until_err_func_stop()),
            Err(e) => Some(self.get_until_io_error(&e)),
        }
    }

    /// Build the next apply yield from one `Data0` (a read chunk or EOF):
    /// convert the chunk to `Data1` (charlist / binary in the output encoding),
    /// store the incomplete-trailing remainder as the carried `new_buff`, and
    /// emit the apply.
    ///
    /// The apply target is ALWAYS `io_lib:get_until`; the request's user
    /// tokenizer `{Mod, Func, XtraArgs}` is bundled as the 4th argument that
    /// `io_lib:get_until` itself drives -- args
    /// `[S, Data1, Enc, {Mod, Func, XtraArgs}]` (file_io_server.erl:364,
    /// `io_lib.erl:1638`). Emitting `Mod:Func` directly (e.g.
    /// `erl_scan:tokens/4`) raises `function_clause` on a real VM, since the
    /// tokenizer has no `get_until`-shaped /4 -- only `io_lib:get_until` does.
    fn emit_apply(&mut self, s_term: Term, data: DataIn) -> DeviceOutcome {
        let (token, out_enc, tok_module, tok_function, tok_xtra) = {
            let gu = self.get_until.as_ref().expect("in flight");
            (
                gu.token,
                gu.out_enc,
                gu.tok_module.clone(),
                gu.tok_function.clone(),
                gu.tok_xtra.clone(),
            )
        };
        let enc_atom = match out_enc {
            UnicodeMode::Latin1 => atom("latin1"),
            UnicodeMode::Unicode => atom("unicode"),
        };
        let (data1, new_buff) = match data {
            DataIn::Eof => (atom("eof"), Vec::new()),
            DataIn::Bytes(bytes) => {
                // `convert_chunk` returns only owned terms and an owned copy of
                // any incomplete suffix. Nothing it returns borrows `bytes`,
                // so the allocation can immediately become the next read's
                // scratch buffer.
                let converted = self.convert_chunk(&bytes, out_enc);
                self.recycle_read_buffer(bytes);
                converted
            }
        };
        self.get_until.as_mut().expect("in flight").new_buff = new_buff;
        // The user tokenizer `{Mod, Func, XtraArgs}` becomes get_until's 4th arg.
        let xtra = tuple(vec![
            Term::Atom(tok_module),
            Term::Atom(tok_function),
            tok_xtra,
        ]);
        DeviceOutcome::Apply(ApplyRequest {
            module: atom_name("io_lib"),
            function: atom_name("get_until"),
            args: vec![s_term, data1, enc_atom, xtra],
            token,
        })
    }

    /// Convert one freshly-read on-disk chunk into the tokenizer `Data1` plus
    /// the incomplete-trailing remainder (`NewBuff`), per `get_chars_apply`'s
    /// `Data0 -> {Data1, NewBuff}` split (file_io_server.erl:615-657).
    ///
    /// `out_enc` is the request `Enc` the tokenizer sees its data in; the
    /// on-disk encoding is the device's own `unic` (`InEnc`). A latin1 on-disk
    /// file never leaves an incomplete remainder; a utf8 file splits off a
    /// trailing partial multibyte sequence so it carries to the next chunk.
    fn convert_chunk(&self, data: &[u8], out_enc: UnicodeMode) -> (Term, Vec<u8>) {
        match self.unic {
            UnicodeMode::Latin1 => {
                let data1 = match self.read_mode {
                    ReadMode::List => {
                        proper_list(data.iter().map(|&b| codepoint_term(u32::from(b))).collect())
                    }
                    ReadMode::Binary => Term::Binary(encode_codepoints(
                        data.iter().copied().map(u32::from),
                        out_enc,
                    )),
                };
                (data1, Vec::new())
            }
            UnicodeMode::Unicode => {
                let split = split_complete_utf8(data);
                let (complete, rest) = data.split_at(split);
                let data1 = match self.read_mode {
                    ReadMode::List => {
                        let s = String::from_utf8_lossy(complete);
                        proper_list(s.chars().map(|c| codepoint_term(u32::from(c))).collect())
                    }
                    ReadMode::Binary => {
                        let s = String::from_utf8_lossy(complete);
                        Term::Binary(encode_codepoints(s.chars().map(u32::from), out_enc))
                    }
                };
                (data1, rest.to_vec())
            }
        }
    }

    /// Save a terminal `{stop, _, Buf}`'s leftover `Buf`: convert it from the
    /// output encoding back to on-disk bytes and append the carried incomplete
    /// bytes, restoring the device buffer for the next request
    /// (file_io_server.erl:660-667).
    fn save_stop_buf(&mut self, buf_term: &Term) {
        let out_enc = self.get_until.as_ref().expect("in flight").out_enc;
        let in_enc = self.unic;
        let mut bytes = chardata_to_indisk(buf_term, out_enc, in_enc);
        let carried = &self.get_until.as_ref().expect("in flight").new_buff;
        bytes.extend_from_slice(carried);
        self.buf = bytes;
    }

    /// Clear the in-flight loop and return its caller `(From, ReplyAs)`.
    fn take_get_until_caller(&mut self) -> (Pid, Term) {
        let gu = self.get_until.take().expect("in flight");
        (gu.to, gu.reply_as)
    }

    /// Terminal `{error, Func}` + stop reply for the EXIT / invalid_unicode
    /// paths (`err_func(io_lib, get_until, {_,F,_}) -> F`, line 697-699).
    ///
    // TODO(KA-3 follow-on): for the invalid_unicode path OTP emits a
    // location-precise `{error, {Loc, file_io_server, invalid_unicode}, Loc}`
    // when `Mod:Func` is `io_lib:get_until` over `{erl_scan, tokens, _}`
    // (file_io_server.erl:682-694, via `erl_scan:continuation_location`, a VM
    // call). We emit OTP's own catch-all `{error, err_func}` instead -- the
    // pragmatic v0.6 shape; the location-precise variant is not a consult/dets
    // correctness gate and needs the VM-apply seam to resolve the location.
    fn get_until_err_func_stop(&mut self) -> DeviceOutcome {
        // `err_func(io_lib, get_until, {_, Func, _}) -> Func`: the reason is the
        // user tokenizer function (e.g. `tokens`), not the `get_until` wrapper.
        let func = self
            .get_until
            .as_ref()
            .expect("in flight")
            .tok_function
            .clone();
        let (to, reply_as) = self.take_get_until_caller();
        DeviceOutcome::Reply(DeviceAction {
            reply: tuple(vec![atom("error"), Term::Atom(func)]),
            reply_kind: ReplyKind::Io,
            to,
            reply_as,
            stop: true,
        })
    }

    /// Terminal posix-error + stop reply for a read failure during the loop
    /// (`{stop, Reason, Error, State}` in the `get_chars_*` read clauses).
    fn get_until_io_error(&mut self, e: &std::io::Error) -> DeviceOutcome {
        let (to, reply_as) = self.take_get_until_caller();
        DeviceOutcome::Reply(DeviceAction {
            reply: posix_error_term(e),
            reply_kind: ReplyKind::Io,
            to,
            reply_as,
            stop: true,
        })
    }

    /// Read one more chunk from the file, returning `None` on EOF (and setting
    /// `eof`). During an in-flight `get_until`, `buf` has no semantic buffered
    /// bytes, so it doubles as bounded scratch storage. [`Self::emit_apply`]
    /// returns the consumed allocation after conversion for the next read.
    fn read_chunk(&mut self) -> std::io::Result<Option<Vec<u8>>> {
        debug_assert!(
            self.buf.is_empty(),
            "get_until reads only after consuming the semantic device buffer"
        );
        let chunk = match self.read_mode {
            ReadMode::Binary => READ_SIZE_BINARY,
            ReadMode::List => READ_SIZE_LIST,
        };
        let scratch_len = chunk + MAX_UTF8_CARRY;
        if self.buf.capacity() < scratch_len {
            self.buf.reserve_exact(scratch_len);
        }
        self.buf.resize(chunk, 0);
        match self.file.read(&mut self.buf) {
            Ok(0) => {
                self.buf.clear();
                self.eof = true;
                Ok(None)
            }
            Ok(n) => {
                self.buf.truncate(n);
                Ok(Some(std::mem::take(&mut self.buf)))
            }
            Err(error) => {
                self.buf.clear();
                Err(error)
            }
        }
    }

    /// Return a converted chunk allocation to the device's scratch buffer.
    ///
    /// Ordinary chunks are at most 8 KiB plus a three-byte UTF-8 carry.
    /// Dropping larger allocations prevents a large semantic buffer consumed
    /// at `get_until` start from becoming permanently retained scratch.
    fn recycle_read_buffer(&mut self, mut bytes: Vec<u8>) {
        debug_assert!(self.buf.is_empty());
        bytes.clear();
        if bytes.capacity() <= MAX_RETAINED_READ_BUFFER {
            self.buf = bytes;
        }
    }
}

// ---------------------------------------------------------------------------
// get_until parsing + apply-result protocol
// ---------------------------------------------------------------------------

/// The data handed to one tokenizer apply: a freshly-read on-disk chunk, or EOF.
enum DataIn {
    /// End of file: the apply receives the atom `eof` as its `Data`.
    Eof,
    /// On-disk bytes (already including any prepended carried remainder).
    Bytes(Vec<u8>),
}

/// Prepend an incomplete UTF-8 suffix from the prior read to a fresh chunk.
///
/// `read_chunk` reserves [`MAX_UTF8_CARRY`] spare bytes, so the normal path
/// shifts in place rather than allocating a second combined buffer.
fn prepend_bytes(bytes: &mut Vec<u8>, prefix: &[u8]) {
    if prefix.is_empty() {
        return;
    }
    let old_len = bytes.len();
    bytes.reserve(prefix.len());
    bytes.resize(old_len + prefix.len(), 0);
    bytes.copy_within(..old_len, prefix.len());
    bytes[..prefix.len()].copy_from_slice(prefix);
}

/// A parsed `get_until` io_request.
///
/// `module` / `function` / `xtra` are the request's *user tokenizer*
/// `{Mod, Func, XtraArgs}` -- NOT the apply target. The apply target is always
/// `io_lib:get_until`, which drives this tokenizer (file_io_server.erl:362-364);
/// `emit_apply` bundles these three into `get_until`'s 4th argument.
struct GetUntilReq {
    /// The request `Enc` (`OutEnc`).
    out_enc: UnicodeMode,
    /// The user tokenizer module `Mod` (e.g. `erl_scan`).
    module: Atom,
    /// The user tokenizer function `Func` (e.g. `tokens`).
    function: Atom,
    /// The user tokenizer extra argument `XtraArgs` (e.g. `[1]`).
    xtra: Term,
}

/// Parse a `{get_until, Enc, Prompt, Mod, Func, Xtra}` (6-tuple) or the
/// pre-R13 bc `{get_until, Prompt, Mod, Func, Xtra}` (5-tuple, default
/// `Enc = latin1`) io_request. Reference: `file_io_server.erl:362-364` and the
/// bc clause `:395-396`. Returns `None` for any other shape (including an
/// unrecognised `Enc` atom), so a non-`get_until` request falls through to the
/// ordinary io_request path.
fn parse_get_until(request: &Term) -> Option<GetUntilReq> {
    let Term::Tuple(t) = request else {
        return None;
    };
    let Some(Term::Atom(tag)) = t.first() else {
        return None;
    };
    if tag.as_str() != "get_until" {
        return None;
    }
    let (enc, mod_i, func_i, xtra_i) = match t.len() {
        6 => (Some(&t[1]), 3, 4, 5),
        5 => (None, 2, 3, 4),
        _ => return None,
    };
    let out_enc = match enc {
        None => UnicodeMode::Latin1,
        Some(e) => enc_to_unicode_mode(e)?,
    };
    let Term::Atom(module) = &t[mod_i] else {
        return None;
    };
    let Term::Atom(function) = &t[func_i] else {
        return None;
    };
    Some(GetUntilReq {
        out_enc,
        module: module.clone(),
        function: function.clone(),
        xtra: t[xtra_i].clone(),
    })
}

/// Resolve a `get_until` `Enc` atom to a [`UnicodeMode`] (`latin1` / `unicode`
/// / `utf8`). The device implements latin1 and utf8; utf16 / utf32 are deferred.
fn enc_to_unicode_mode(enc: &Term) -> Option<UnicodeMode> {
    match enc {
        Term::Atom(a) => match a.as_str() {
            "latin1" => Some(UnicodeMode::Latin1),
            "unicode" | "utf8" => Some(UnicodeMode::Unicode),
            _ => None,
        },
        _ => None,
    }
}

/// The byte length of the longest prefix of `data` containing only complete
/// UTF-8 sequences; `data[len..]` is an incomplete trailing multibyte sequence
/// (or empty), carried to the next read. Stray continuation / invalid bytes are
/// consumed into the prefix (one byte each) so the lossy decode in
/// [`FileIoDevice::convert_chunk`] makes progress, matching the device's
/// existing lenient unicode read path.
fn split_complete_utf8(data: &[u8]) -> usize {
    let mut i = 0;
    while i < data.len() {
        let len = utf8_seq_len(data[i]).unwrap_or(1);
        if len > 1 && i + len > data.len() {
            break;
        }
        i += len;
    }
    i
}

/// Convert tokenizer leftover chardata (`Buf`, in `out_enc`) back to on-disk
/// `in_enc` bytes (`unicode:characters_to_binary(Buf, OutEnc, InEnc)`,
/// file_io_server.erl:660-667).
fn chardata_to_indisk(buf: &Term, out_enc: UnicodeMode, in_enc: UnicodeMode) -> Vec<u8> {
    let mut cps = Vec::new();
    collect_chardata_codepoints(buf, out_enc, &mut cps);
    encode_codepoints(cps, in_enc)
}

/// Flatten chardata (a deep list of codepoints and `enc`-encoded binaries) into
/// a codepoint sequence.
fn collect_chardata_codepoints(term: &Term, enc: UnicodeMode, out: &mut Vec<u32>) {
    match term {
        Term::Nil => {}
        Term::SmallInteger(n) => out.push(u32::from(*n)),
        Term::Integer(n) if *n >= 0 => out.push(*n as u32),
        Term::Binary(bytes) => match enc {
            UnicodeMode::Latin1 => out.extend(bytes.iter().map(|&b| u32::from(b))),
            UnicodeMode::Unicode => {
                out.extend(String::from_utf8_lossy(bytes).chars().map(|c| c as u32))
            }
        },
        Term::List { elements, tail } => {
            for e in elements {
                collect_chardata_codepoints(e, enc, out);
            }
            collect_chardata_codepoints(tail, enc, out);
        }
        _ => {}
    }
}

/// Encode a codepoint sequence into `enc` bytes. In latin1, a codepoint > 255
/// (which a well-formed boot-path leftover never produces) maps lossily to `?`.
///
/// Takes an iterator rather than a slice so callers that already have the
/// codepoints as a lazy sequence -- a byte scan, a `chars()` walk -- do not
/// have to materialise a `Vec<u32>` on the way in.
fn encode_codepoints(cps: impl IntoIterator<Item = u32>, enc: UnicodeMode) -> Vec<u8> {
    let mut out = Vec::new();
    for cp in cps {
        match enc {
            UnicodeMode::Latin1 => out.push(if cp <= u8::MAX as u32 { cp as u8 } else { b'?' }),
            UnicodeMode::Unicode => {
                if let Some(c) = char::from_u32(cp) {
                    let mut b = [0u8; 4];
                    out.extend_from_slice(c.encode_utf8(&mut b).as_bytes());
                }
            }
        }
    }
    out
}

/// The message tag a substrate uses to re-deliver a `get_until` apply result to
/// a device pid: `{'$file_io_apply_result', Token, Result}`.
const APPLY_RESULT_TAG: &str = "$file_io_apply_result";

/// Build the apply-result message a substrate re-delivers to a device pid after
/// evaluating one `get_until` apply.
///
/// The canonical wire shape `{'$file_io_apply_result', Token, Result}` shared by
/// every substrate (DREAM, the test mock) so the host's
/// [`FileHost::handle_device_event`](crate::FileHost::handle_device_event)
/// routes it to the suspended loop regardless of which substrate produced it.
/// `result` is the apply's outcome: the returned term, or `{'EXIT', Reason}` if
/// it raised under `catch`. `token` is the value the host passed to
/// [`NodeSubstrate::request_apply`](erly_node_substrate::NodeSubstrate::request_apply).
pub fn apply_result_message(token: u64, result: Term) -> Term {
    Term::Tuple(vec![atom(APPLY_RESULT_TAG), token_to_term(token), result])
}

/// Parse an apply-result message into `(token, result)`; `None` if `message` is
/// not a `{'$file_io_apply_result', Token, Result}` envelope.
pub(crate) fn parse_apply_result(message: &Term) -> Option<(u64, Term)> {
    let Term::Tuple(t) = message else {
        return None;
    };
    if t.len() != 3 {
        return None;
    }
    match &t[0] {
        Term::Atom(a) if a.as_str() == APPLY_RESULT_TAG => {}
        _ => return None,
    }
    let token = term_to_token(&t[1])?;
    Some((token, t[2].clone()))
}

/// Encode a token as the smallest integer term that holds it.
fn token_to_term(token: u64) -> Term {
    if token <= u8::MAX as u64 {
        Term::SmallInteger(token as u8)
    } else if token <= i32::MAX as u64 {
        Term::Integer(token as i32)
    } else {
        Term::BigInt(u64_to_bigint(token))
    }
}

/// Decode a token term produced by [`token_to_term`] (or any non-negative
/// integer term a substrate re-delivers).
///
/// `erly_etf::term_to_u64` covers the same three integer shapes with the
/// same rejections: negative `Integer`, negative-signed `BigInt`, and any
/// `BigInt` wider than eight digits all yield `None`, as does a non-integer
/// term. `Sign` has exactly the two variants `Positive` and `Negative`, so
/// the guard this used to spell as `b.sign == Sign::Positive` and the
/// canonical helper's `b.sign != Sign::Negative` accept the same set --
/// including a zero-valued `BigInt`.
fn term_to_token(term: &Term) -> Option<u64> {
    erly_etf::term_to_u64(term)
}

/// Little-endian base-256 [`BigInt`] of a `u64` (positive).
fn u64_to_bigint(mut n: u64) -> BigInt {
    let mut digits = Vec::new();
    while n > 0 {
        digits.push((n & 0xff) as u8);
        n >>= 8;
    }
    BigInt {
        sign: Sign::Positive,
        digits,
    }
}

// ---------------------------------------------------------------------------
// reply helpers
// ---------------------------------------------------------------------------

/// `true` if `t` is an `{ok, _}` 2-tuple (the success shape `position` returns).
fn is_ok_tuple(t: &Term) -> bool {
    matches!(t, Term::Tuple(elems)
        if elems.len() == 2
            && matches!(elems.first(), Some(Term::Atom(a)) if a.as_str() == "ok"))
}

// ---------------------------------------------------------------------------
// position decoding
// ---------------------------------------------------------------------------

/// A decoded `position` argument, normalised to one of three seek bases.
enum Seek2 {
    /// From the beginning of the file (`bof` / a bare integer offset).
    Bof(u64),
    /// Relative to the current position (`cur`).
    Cur(i64),
    /// Relative to the end of the file (`eof`).
    Eof(i64),
}

/// Decode a `file:position/2` `Location`: an integer (bof offset), `bof` /
/// `cur` / `eof`, or `{Base, Offset}`. Reference: `file.erl` position spec and
/// `prim_file` `position`.
fn decode_position(at: &Term) -> Option<Seek2> {
    match at {
        Term::SmallInteger(n) => Some(Seek2::Bof(*n as u64)),
        Term::Integer(n) if *n >= 0 => Some(Seek2::Bof(*n as u64)),
        Term::Atom(a) => match a.as_str() {
            "bof" => Some(Seek2::Bof(0)),
            "cur" => Some(Seek2::Cur(0)),
            "eof" => Some(Seek2::Eof(0)),
            _ => None,
        },
        Term::Tuple(t) if t.len() == 2 => {
            let off = term_to_i64(&t[1])?;
            match &t[0] {
                Term::Atom(a) => match a.as_str() {
                    "bof" if off >= 0 => Some(Seek2::Bof(off as u64)),
                    "cur" => Some(Seek2::Cur(off)),
                    "eof" => Some(Seek2::Eof(off)),
                    _ => None,
                },
                _ => None,
            }
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// term helpers
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Term {
    Term::Atom(atom_name(s))
}

/// A bare [`Atom`] from a static string (for fields typed `Atom`, not `Term`).
fn atom_name(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("static atom")
}

fn tuple(els: Vec<Term>) -> Term {
    Term::Tuple(els)
}

/// Build a proper list term from elements (`[]` for empty).
fn proper_list(elements: Vec<Term>) -> Term {
    if elements.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements,
            tail: Box::new(Term::Nil),
        }
    }
}

/// Encode a Unicode codepoint as the smallest integer term (`SmallInteger`
/// for 0..=255, else `Integer`).
fn codepoint_term(cp: u32) -> Term {
    if cp <= u8::MAX as u32 {
        Term::SmallInteger(cp as u8)
    } else {
        Term::Integer(cp as i32)
    }
}

/// Whether a reply payload is an `{error, _}` tuple (used to short-circuit a
/// `{requests, ...}` batch). Reference: `io_request_loop/2`.
fn is_error_reply(reply: &Term) -> bool {
    matches!(reply, Term::Tuple(t) if t.len() == 2 && matches!(&t[0], Term::Atom(a) if a.as_str() == "error"))
}

/// Map a `std::io::Error` to an `{error, PosixAtom}` term, reusing the host's
/// posix mapping.
fn posix_error_term(e: &std::io::Error) -> Term {
    let posix = crate::posix::io_error_to_posix(e);
    crate::encoding::encode_posix_error(&posix)
}

/// The UTF-8 sequence length implied by a leading byte (1-4), or `None` for a
/// continuation / invalid leading byte.
fn utf8_seq_len(b: u8) -> Option<usize> {
    if b < 0x80 {
        Some(1)
    } else if b >> 5 == 0b110 {
        Some(2)
    } else if b >> 4 == 0b1110 {
        Some(3)
    } else if b >> 3 == 0b11110 {
        Some(4)
    } else {
        // Continuation byte or invalid leading byte: treat as 1 so a lossy
        // read still makes progress rather than stalling.
        Some(1)
    }
}

/// Flatten chardata (deep iolist of codepoints / binaries) to on-disk bytes in
/// the device's encoding. latin1 emits bytes 0..=255; unicode emits UTF-8.
/// Returns `None` if a codepoint exceeds the latin1 range (the no_translation
/// path) or the term is not chardata.
fn chardata_to_bytes(term: &Term, unic: UnicodeMode) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    flatten_chardata(term, unic, &mut out)?;
    Some(out)
}

fn flatten_chardata(term: &Term, unic: UnicodeMode, out: &mut Vec<u8>) -> Option<()> {
    match term {
        Term::Nil => {}
        Term::Binary(bytes) => out.extend_from_slice(bytes),
        Term::SmallInteger(n) => push_codepoint(u32::from(*n), unic, out)?,
        Term::Integer(n) if *n >= 0 => push_codepoint(*n as u32, unic, out)?,
        Term::List { elements, tail } => {
            if !matches!(**tail, Term::Nil) {
                return None;
            }
            for e in elements {
                flatten_chardata(e, unic, out)?;
            }
        }
        _ => return None,
    }
    Some(())
}

fn push_codepoint(cp: u32, unic: UnicodeMode, out: &mut Vec<u8>) -> Option<()> {
    match unic {
        UnicodeMode::Latin1 => {
            if cp <= u8::MAX as u32 {
                out.push(cp as u8);
                Some(())
            } else {
                // > 255 cannot be represented in latin1: no_translation.
                None
            }
        }
        UnicodeMode::Unicode => {
            let c = char::from_u32(cp)?;
            let mut b = [0u8; 4];
            out.extend_from_slice(c.encode_utf8(&mut b).as_bytes());
            Some(())
        }
    }
}

/// Collect a proper list's elements; `None` for an improper / non-list term.
fn collect_proper_list(term: &Term) -> Option<Vec<Term>> {
    let mut result = Vec::new();
    let mut cur = term;
    loop {
        match cur {
            Term::Nil => return Some(result),
            Term::List { elements, tail } => {
                result.extend(elements.iter().cloned());
                cur = tail;
            }
            _ => return None,
        }
    }
}

/// Decode a signed integer term (`SmallInteger` / `Integer`) to `i64`.
fn term_to_i64(t: &Term) -> Option<i64> {
    match t {
        Term::SmallInteger(n) => Some(i64::from(*n)),
        Term::Integer(n) => Some(i64::from(*n)),
        _ => None,
    }
}

/// Build the wire reply tuple `{io_reply | file_reply, ReplyAs, Reply}` for a
/// [`DeviceAction`].
pub(crate) fn build_reply(action: &DeviceAction) -> Term {
    let tag = match action.reply_kind {
        ReplyKind::Io => "io_reply",
        ReplyKind::File => "file_reply",
    };
    Term::Tuple(vec![
        atom(tag),
        action.reply_as.clone(),
        action.reply.clone(),
    ])
}

/// Encode a device pid into the `{ok, DevicePid}` open reply.
pub(crate) fn open_ok_reply(device_pid: &Pid) -> Term {
    Term::Tuple(vec![atom("ok"), Term::Pid(device_pid.clone())])
}

/// The reply tag a device monitor uses internally is carried by the host; this
/// helper exists so the host can build the `{error, _}` open reply uniformly.
pub(crate) fn open_error_reply(reason: Term) -> Term {
    Term::Tuple(vec![atom("error"), reason])
}

// Keep `Ref` import used even though monitors live in the host map: the host
// passes the device's monitor ref alongside the device. Re-exported for the
// host module's signatures.
pub(crate) use ref_alias::DeviceRef;

mod ref_alias {
    use super::Ref;
    /// Alias so the host's device map can store the monitor ref with a name
    /// that reads at the call site.
    pub(crate) type DeviceRef = Ref;
}

// ---------------------------------------------------------------------------
// Tests -- the pure mode / encoding / position decoding (the request-protocol
// behaviour is exercised end-to-end in `tests/device_tests.rs`).
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn atom_t(s: &'static [u8]) -> Term {
        Term::Atom(Atom::from_utf8(s).unwrap())
    }

    fn list_t(elems: Vec<Term>) -> Term {
        if elems.is_empty() {
            Term::Nil
        } else {
            Term::List {
                elements: elems,
                tail: Box::new(Term::Nil),
            }
        }
    }

    #[test]
    fn parse_defaults_list_latin1() {
        // file_io_server.erl parse_options/1 defaults: list, latin1.
        let modes = OpenModes::parse(&list_t(vec![atom_t(b"read")]));
        assert_eq!(
            modes,
            OpenModes::Parsed {
                read_mode: ReadMode::List,
                unic: UnicodeMode::Latin1,
                read: true,
                write: false,
                append: false,
            }
        );
    }

    #[test]
    fn parse_binary_switches_read_mode() {
        let modes = OpenModes::parse(&list_t(vec![atom_t(b"read"), atom_t(b"binary")]));
        assert!(matches!(
            modes,
            OpenModes::Parsed {
                read_mode: ReadMode::Binary,
                ..
            }
        ));
    }

    #[test]
    fn parse_append_implies_write() {
        // file_io_server / raw_file_io: append is a write intent.
        let modes = OpenModes::parse(&list_t(vec![atom_t(b"append")]));
        assert!(matches!(
            modes,
            OpenModes::Parsed {
                write: true,
                append: true,
                ..
            }
        ));
    }

    #[test]
    fn parse_encoding_unicode() {
        let modes = OpenModes::parse(&list_t(vec![
            atom_t(b"read"),
            Term::Tuple(vec![atom_t(b"encoding"), atom_t(b"utf8")]),
        ]));
        assert!(matches!(
            modes,
            OpenModes::Parsed {
                unic: UnicodeMode::Unicode,
                ..
            }
        ));
    }

    #[test]
    fn parse_bad_encoding_is_carried() {
        // valid_enc(_) -> {error, badarg}; we carry BadEncoding so the host
        // replies {error, badarg} faithfully.
        let modes = OpenModes::parse(&list_t(vec![
            atom_t(b"read"),
            Term::Tuple(vec![atom_t(b"encoding"), atom_t(b"utf16")]),
        ]));
        assert_eq!(modes, OpenModes::BadEncoding);
    }

    #[test]
    fn parse_non_list_mode_is_not_a_list() {
        // file_server.erl:104 -- a non-list Mode -> {error, einval}; we carry
        // NotAList for the host to map.
        let modes = OpenModes::parse(&atom_t(b"read"));
        assert_eq!(modes, OpenModes::NotAList);
    }

    #[test]
    fn apply_token_round_trips_across_integer_widths() {
        // The apply token round-trips through its wire term unchanged across the
        // SmallInteger / Integer / BigInt encodings so the device matches a
        // re-delivered result to the right suspended loop.
        for token in [
            0u64,
            255,
            256,
            i32::MAX as u64,
            i32::MAX as u64 + 1,
            u64::MAX,
        ] {
            let term = token_to_term(token);
            assert_eq!(term_to_token(&term), Some(token), "token {token}");
            // The public message builder carries the same token.
            let msg = apply_result_message(token, atom("ok"));
            assert_eq!(
                parse_apply_result(&msg),
                Some((token, atom("ok"))),
                "msg {token}"
            );
        }
    }

    #[test]
    fn split_complete_utf8_holds_back_incomplete_trailing_sequence() {
        // A complete 2-byte sequence is fully consumed.
        assert_eq!(split_complete_utf8(&[0xC3, 0xA9]), 2);
        // A leader with its continuation byte missing is held back entirely.
        assert_eq!(split_complete_utf8(&[b'a', 0xC3]), 1);
        // ASCII only -> all consumed.
        assert_eq!(split_complete_utf8(b"abc"), 3);
    }

    #[test]
    fn position_decodes_bof_cur_eof_and_pairs() {
        assert!(matches!(
            decode_position(&Term::SmallInteger(5)),
            Some(Seek2::Bof(5))
        ));
        assert!(matches!(
            decode_position(&atom_t(b"cur")),
            Some(Seek2::Cur(0))
        ));
        assert!(matches!(
            decode_position(&atom_t(b"eof")),
            Some(Seek2::Eof(0))
        ));
        assert!(matches!(
            decode_position(&Term::Tuple(vec![atom_t(b"cur"), Term::SmallInteger(3)])),
            Some(Seek2::Cur(3))
        ));
        // A {bof, Negative} is rejected (badarg upstream).
        assert!(decode_position(&Term::Tuple(vec![atom_t(b"bof"), Term::Integer(-1)])).is_none());
    }

    #[test]
    fn immutable_device_preserves_read_position_and_rejects_writes() {
        let mut device = FileIoDevice::from_immutable(
            b"alpha\nbeta\n".to_vec(),
            ReadMode::Binary,
            UnicodeMode::Latin1,
        );
        let mut first = [0; 6];
        device
            .file
            .read_exact(&mut first)
            .expect("read original bytes");
        assert_eq!(&first, b"alpha\n");
        assert_eq!(device.file.seek(SeekFrom::Start(0)).expect("rewind"), 0);
        let mut all = Vec::new();
        device
            .file
            .read_to_end(&mut all)
            .expect("read after rewind");
        assert_eq!(all, b"alpha\nbeta\n");
        assert!(!device.write);
        assert_eq!(
            device
                .file
                .write(b"changed")
                .expect_err("immutable backing")
                .raw_os_error(),
            Some(libc::EBADF)
        );
        device
            .file
            .seek(SeekFrom::Start(0))
            .expect("rewind unchanged backing");
        all.clear();
        device
            .file
            .read_to_end(&mut all)
            .expect("read unchanged bytes");
        assert_eq!(all, b"alpha\nbeta\n");
    }

    #[test]
    fn chardata_flattens_nested_iolist_latin1() {
        // A deep iolist of codepoints + binaries flattens to bytes (latin1).
        let term = list_t(vec![
            Term::SmallInteger(b'a'),
            Term::Binary(b"bc".to_vec()),
            list_t(vec![Term::SmallInteger(b'd')]),
        ]);
        assert_eq!(
            chardata_to_bytes(&term, UnicodeMode::Latin1),
            Some(b"abcd".to_vec())
        );
    }

    #[test]
    fn chardata_latin1_rejects_high_codepoint() {
        // > 255 cannot be represented in latin1 -> no_translation (None).
        let term = list_t(vec![Term::Integer(256)]);
        assert_eq!(chardata_to_bytes(&term, UnicodeMode::Latin1), None);
    }

    // -----------------------------------------------------------------------
    // pread / pwrite file_requests (vs OTP 29.0.5)
    // -----------------------------------------------------------------------

    /// Open a binary read-write device over a fresh temp file, then seed it with
    /// `body` *through the device* (a plain `write` open truncates on open, so
    /// the content is laid down via `pwrite` from offset 0 and the cursor is
    /// rewound to the start afterwards, matching the pre-test state a caller's
    /// `file:position(Fd, bof)` would establish).
    fn rw_device(body: &[u8]) -> (tempfile::TempDir, FileIoDevice) {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let path = dir.path().join("f.dat");
        let mut dev = FileIoDevice::open(
            &path,
            ReadMode::Binary,
            UnicodeMode::Latin1,
            true,
            true,
            false,
        )
        .expect("open device");
        let (reply, _) = dev.pwrite(&Term::SmallInteger(0), &Term::Binary(body.to_vec()));
        assert_eq!(reply, atom_t(b"ok"), "seed pwrite failed");
        let (pos, _) = dev.position(&atom_t(b"bof"));
        assert_eq!(pos, Term::Tuple(vec![atom_t(b"ok"), Term::Integer(0)]));
        (dir, dev)
    }

    #[test]
    fn get_until_chunk_buffer_reuses_allocation_with_utf8_carry() {
        let body = vec![b'x'; READ_SIZE_BINARY * 2 + 1];
        let (_dir, mut dev) = rw_device(&body);

        let mut first = dev.read_chunk().expect("first read").expect("first chunk");
        let allocation = first.as_ptr();
        assert_eq!(first.len(), READ_SIZE_BINARY);
        assert!(first.capacity() >= READ_SIZE_BINARY + MAX_UTF8_CARRY);

        let carried = [0xF0, 0x9F, 0x92];
        prepend_bytes(&mut first, &carried);
        assert_eq!(
            first.as_ptr(),
            allocation,
            "the reserved UTF-8 carry space must avoid reallocation"
        );
        assert_eq!(&first[..carried.len()], &carried);

        dev.recycle_read_buffer(first);
        assert_eq!(dev.buf.as_ptr(), allocation);
        let second = dev
            .read_chunk()
            .expect("second read")
            .expect("second chunk");
        assert_eq!(
            second.as_ptr(),
            allocation,
            "the next chunk must reuse the recycled allocation"
        );
        assert_eq!(second.len(), READ_SIZE_BINARY);
    }

    #[test]
    fn get_until_drops_oversized_scratch_capacity() {
        let (_dir, mut dev) = rw_device(b"");
        let oversized = Vec::with_capacity(MAX_RETAINED_READ_BUFFER + 1);

        dev.recycle_read_buffer(oversized);

        assert_eq!(
            dev.buf.capacity(),
            0,
            "oversized semantic buffers must not become retained scratch"
        );
    }

    fn pread_req(at: Term, sz: u8) -> Term {
        Term::Tuple(vec![atom_t(b"pread"), at, Term::SmallInteger(sz)])
    }

    fn pwrite_req(at: Term, data: &[u8]) -> Term {
        Term::Tuple(vec![atom_t(b"pwrite"), at, Term::Binary(data.to_vec())])
    }

    #[test]
    fn pread_reads_at_offset_and_advances_cursor() {
        // OTP: pread(3,4) -> {ok,<<"3456">>}, then cur == 7.
        let (_dir, mut dev) = rw_device(b"0123456789");
        let (reply, stop) = dev.file_request(&pread_req(Term::SmallInteger(3), 4));
        assert!(!stop);
        assert_eq!(
            reply,
            Term::Tuple(vec![atom_t(b"ok"), Term::Binary(b"3456".to_vec())])
        );
        // Cursor is left after the read (file_io_server does not restore it).
        let (pos, _) = dev.file_request(&Term::Tuple(vec![atom_t(b"position"), atom_t(b"cur")]));
        assert_eq!(pos, Term::Tuple(vec![atom_t(b"ok"), Term::Integer(7)]));
    }

    #[test]
    fn pread_at_or_past_eof_is_eof_atom() {
        // OTP: pread(10,5) and pread(20,5) both -> eof.
        let (_dir, mut dev) = rw_device(b"0123456789");
        let (at_eof, _) = dev.file_request(&pread_req(Term::SmallInteger(10), 5));
        assert_eq!(at_eof, atom_t(b"eof"));
        let (past_eof, _) = dev.file_request(&pread_req(Term::SmallInteger(20), 5));
        assert_eq!(past_eof, atom_t(b"eof"));
    }

    #[test]
    fn pread_negative_offset_surfaces_einval() {
        // OTP forwards a negative {bof,N} to lseek -> {error, einval}; the
        // device-layer decode rejects it as badarg before the seek, which is
        // the position()-path's reply. Either way it must be an {error, _}
        // reply, not a panic / wrong shape.
        let (_dir, mut dev) = rw_device(b"0123456789");
        let (reply, stop) = dev.file_request(&pread_req(
            Term::Tuple(vec![atom_t(b"bof"), Term::Integer(-1)]),
            4,
        ));
        assert!(!stop);
        match reply {
            Term::Tuple(ref t) if matches!(t.first(), Some(Term::Atom(a)) if a.as_str() == "error") =>
                {}
            other => panic!("expected {{error, _}}, got {other:?}"),
        }
    }

    #[test]
    fn pwrite_writes_at_offset_and_advances_cursor() {
        // OTP: pwrite(2,<<"XY">>) -> ok; content becomes "01XY456789"; cur == 4.
        let (_dir, mut dev) = rw_device(b"0123456789");
        let (reply, stop) = dev.file_request(&pwrite_req(Term::SmallInteger(2), b"XY"));
        assert!(!stop);
        assert_eq!(reply, atom_t(b"ok"));
        let (pos, _) = dev.file_request(&Term::Tuple(vec![atom_t(b"position"), atom_t(b"cur")]));
        assert_eq!(pos, Term::Tuple(vec![atom_t(b"ok"), Term::Integer(4)]));
        // Verify the bytes landed at offset 2.
        let (read_back, _) = dev.file_request(&pread_req(Term::SmallInteger(0), 10));
        assert_eq!(
            read_back,
            Term::Tuple(vec![atom_t(b"ok"), Term::Binary(b"01XY456789".to_vec())])
        );
    }

    #[test]
    fn pwrite_past_eof_extends_the_file() {
        // OTP: pwrite(12,<<"Z">>) over a 10-byte file -> size 13 (hole at 10-11).
        let (_dir, mut dev) = rw_device(b"0123456789");
        let (reply, _) = dev.file_request(&pwrite_req(Term::SmallInteger(12), b"Z"));
        assert_eq!(reply, atom_t(b"ok"));
        let (sz, _) = dev.file_request(&Term::Tuple(vec![atom_t(b"position"), atom_t(b"eof")]));
        assert_eq!(sz, Term::Tuple(vec![atom_t(b"ok"), Term::Integer(13)]));
    }
}
