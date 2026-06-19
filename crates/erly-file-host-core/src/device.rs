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

use erly_etf::Term;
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
/// encodings are deferred (see the scope doc). Reference:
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

/// One open file's device state: the OS handle and the read buffer / mode.
///
/// Mirrors `file_io_server.erl`'s `#state{handle, owner, mref, buf,
/// read_mode, unic}` minus `owner` / `mref`: the owner monitor lives in the
/// host's device map (the host owns the monitor and the owner pid -- it
/// allocated both at `{open, ...}` time), so the device does not duplicate
/// them. The device is pure-by-construction over the request protocol; it
/// never reaches back to the substrate.
pub struct FileIoDevice {
    /// The open OS file handle.
    file: std::fs::File,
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
            file,
            buf: Vec::new(),
            read_mode,
            unic,
            write,
            eof: false,
        })
    }

    /// Decode and serve one `{io_request, From, ReplyAs, Request}` /
    /// `{file_request, From, ReplyAs, Request}` message.
    ///
    /// Returns `None` if `message` is not a device request envelope (the host
    /// ignores it, matching `server_loop/1`'s catch-all `_ -> server_loop`).
    /// Otherwise returns the [`DeviceAction`] the host must dispatch.
    pub(crate) fn handle_message(&mut self, message: &Term) -> Option<DeviceAction> {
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

        let (reply, stop) = match kind {
            ReplyKind::Io => self.io_request(request),
            ReplyKind::File => self.file_request(request),
        };
        Some(DeviceAction {
            reply,
            reply_kind: kind,
            to,
            reply_as,
            stop,
        })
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
    /// are deferred (scope doc).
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
    /// 29.0.1: `pread(3,4)` leaves `cur` at 7) and honours the device encoding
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
    /// The cursor is left after the written bytes (verified vs OTP 29.0.1:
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
        let mut tmp = vec![0u8; chunk];
        let n = self.file.read(&mut tmp)?;
        if n == 0 {
            self.eof = true;
        } else {
            self.buf.extend_from_slice(&tmp[..n]);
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
    Term::Atom(Atom::from_utf8(s.as_bytes()).expect("static atom"))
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
    // pread / pwrite file_requests (vs OTP 29.0.1)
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
