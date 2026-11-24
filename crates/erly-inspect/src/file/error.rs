//! Error type for the sans-io `file` codec.
//!
//! The sans-io error captures codec-side failure modes only (decoder
//! shape mismatches, `{error, Reason}` replies from OTP, the
//! `FileTooLarge` memory cap). The blocking drive loop's failure modes
//! (`Connect`, `Adapter`, `RpcTimeout`, `NodeDown`) live in
//! `erly_inspect::file::blocking::FileClientError`, which wraps this type via
//! `From<FileError>`.
//!
//! `PosixError` carries the typed posix atom set from
//! `kernel/src/file.erl:315-333`. Unknown atoms surface as
//! `PosixError::Other(String)` for forward-compatibility; they are
//! never silently mapped to a default.
//!
//! `TermDescription` is re-exported from `erly-etf` so callers
//! pattern-matching on `UnexpectedReply` (and similar variants
//! carrying a description) can name the type without adding
//! `erly-etf` as a direct dependency.

use erly_etf::Term;

pub use erly_etf::TermDescription;
pub(crate) use erly_etf::describe_term;

// ---------------------------------------------------------------------------
// PosixError
// ---------------------------------------------------------------------------

/// A POSIX error atom as returned by `file:read_file/1`, `file:list_dir/1`,
/// or `file:read_file_info/1` in an `{error, Reason}` reply.
///
/// Covers the full `posix()` type from `kernel/src/file.erl:315-333`.
/// Unknown atoms surface as `Other(String)` rather than being silently
/// mapped to a default. This preserves information when OTP adds new posix
/// atoms in future releases.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PosixError {
    /// `eacces` -- permission denied.
    #[error("eacces")]
    Eacces,
    /// `eagain` -- resource temporarily unavailable.
    #[error("eagain")]
    Eagain,
    /// `ebadf` -- bad file descriptor.
    #[error("ebadf")]
    Ebadf,
    /// `ebadmsg` -- bad message.
    #[error("ebadmsg")]
    Ebadmsg,
    /// `ebusy` -- device or resource busy.
    #[error("ebusy")]
    Ebusy,
    /// `edeadlk` -- resource deadlock avoided.
    #[error("edeadlk")]
    Edeadlk,
    /// `edeadlock` -- alias for `edeadlk` on some platforms.
    #[error("edeadlock")]
    Edeadlock,
    /// `edquot` -- disk quota exceeded.
    #[error("edquot")]
    Edquot,
    /// `eexist` -- file exists.
    #[error("eexist")]
    Eexist,
    /// `efault` -- bad address.
    #[error("efault")]
    Efault,
    /// `efbig` -- file too large.
    #[error("efbig")]
    Efbig,
    /// `eftype` -- inappropriate file type or format.
    #[error("eftype")]
    Eftype,
    /// `eintr` -- interrupted system call.
    #[error("eintr")]
    Eintr,
    /// `einval` -- invalid argument.
    #[error("einval")]
    Einval,
    /// `eio` -- input/output error.
    #[error("eio")]
    Eio,
    /// `eisdir` -- is a directory.
    #[error("eisdir")]
    Eisdir,
    /// `eloop` -- too many levels of symbolic links.
    #[error("eloop")]
    Eloop,
    /// `emfile` -- too many open files.
    #[error("emfile")]
    Emfile,
    /// `emlink` -- too many links.
    #[error("emlink")]
    Emlink,
    /// `emultihop` -- multihop attempted.
    #[error("emultihop")]
    Emultihop,
    /// `enametoolong` -- file name too long.
    #[error("enametoolong")]
    Enametoolong,
    /// `enfile` -- too many open files in system.
    #[error("enfile")]
    Enfile,
    /// `enobufs` -- no buffer space available.
    #[error("enobufs")]
    Enobufs,
    /// `enodev` -- no such device.
    #[error("enodev")]
    Enodev,
    /// `enolck` -- no locks available.
    #[error("enolck")]
    Enolck,
    /// `enolink` -- link has been severed.
    #[error("enolink")]
    Enolink,
    /// `enoent` -- no such file or directory.
    #[error("enoent")]
    Enoent,
    /// `enomem` -- not enough memory.
    #[error("enomem")]
    Enomem,
    /// `enospc` -- no space left on device.
    #[error("enospc")]
    Enospc,
    /// `enosr` -- no STREAM resources.
    #[error("enosr")]
    Enosr,
    /// `enostr` -- not a STREAM.
    #[error("enostr")]
    Enostr,
    /// `enosys` -- function not implemented.
    #[error("enosys")]
    Enosys,
    /// `enotblk` -- block device required.
    #[error("enotblk")]
    Enotblk,
    /// `enotdir` -- not a directory.
    #[error("enotdir")]
    Enotdir,
    /// `enotsup` -- operation not supported.
    #[error("enotsup")]
    Enotsup,
    /// `enxio` -- no such device or address.
    #[error("enxio")]
    Enxio,
    /// `eopnotsupp` -- operation not supported on socket.
    #[error("eopnotsupp")]
    Eopnotsupp,
    /// `eoverflow` -- value too large to be stored in data type.
    #[error("eoverflow")]
    Eoverflow,
    /// `eperm` -- operation not permitted.
    #[error("eperm")]
    Eperm,
    /// `epipe` -- broken pipe.
    #[error("epipe")]
    Epipe,
    /// `erange` -- math result not representable.
    #[error("erange")]
    Erange,
    /// `erofs` -- read-only file system.
    #[error("erofs")]
    Erofs,
    /// `espipe` -- illegal seek.
    #[error("espipe")]
    Espipe,
    /// `esrch` -- no such process.
    #[error("esrch")]
    Esrch,
    /// `estale` -- stale file handle.
    #[error("estale")]
    Estale,
    /// `etxtbsy` -- text file busy.
    #[error("etxtbsy")]
    Etxtbsy,
    /// `exdev` -- cross-device link.
    #[error("exdev")]
    Exdev,
    /// A posix atom returned by OTP that this decoder does not recognise.
    ///
    /// Preserved verbatim rather than collapsed into the nearest known
    /// variant, so a future OTP release that adds a new posix atom does
    /// not silently lose information.
    #[error("{0}")]
    Other(String),
}

impl PosixError {
    /// Parse an atom string into a `PosixError`.
    ///
    /// Unknown atoms produce `PosixError::Other(atom_str.to_owned())` rather
    /// than an error, preserving the information for the caller.
    pub fn from_atom_str(s: &str) -> Self {
        match s {
            "eacces" => Self::Eacces,
            "eagain" => Self::Eagain,
            "ebadf" => Self::Ebadf,
            "ebadmsg" => Self::Ebadmsg,
            "ebusy" => Self::Ebusy,
            "edeadlk" => Self::Edeadlk,
            "edeadlock" => Self::Edeadlock,
            "edquot" => Self::Edquot,
            "eexist" => Self::Eexist,
            "efault" => Self::Efault,
            "efbig" => Self::Efbig,
            "eftype" => Self::Eftype,
            "eintr" => Self::Eintr,
            "einval" => Self::Einval,
            "eio" => Self::Eio,
            "eisdir" => Self::Eisdir,
            "eloop" => Self::Eloop,
            "emfile" => Self::Emfile,
            "emlink" => Self::Emlink,
            "emultihop" => Self::Emultihop,
            "enametoolong" => Self::Enametoolong,
            "enfile" => Self::Enfile,
            "enobufs" => Self::Enobufs,
            "enodev" => Self::Enodev,
            "enolck" => Self::Enolck,
            "enolink" => Self::Enolink,
            "enoent" => Self::Enoent,
            "enomem" => Self::Enomem,
            "enospc" => Self::Enospc,
            "enosr" => Self::Enosr,
            "enostr" => Self::Enostr,
            "enosys" => Self::Enosys,
            "enotblk" => Self::Enotblk,
            "enotdir" => Self::Enotdir,
            "enotsup" => Self::Enotsup,
            "enxio" => Self::Enxio,
            "eopnotsupp" => Self::Eopnotsupp,
            "eoverflow" => Self::Eoverflow,
            "eperm" => Self::Eperm,
            "epipe" => Self::Epipe,
            "erange" => Self::Erange,
            "erofs" => Self::Erofs,
            "espipe" => Self::Espipe,
            "esrch" => Self::Esrch,
            "estale" => Self::Estale,
            "etxtbsy" => Self::Etxtbsy,
            "exdev" => Self::Exdev,
            other => Self::Other(other.to_owned()),
        }
    }

    /// Return the OTP posix atom string for this error.
    ///
    /// This is the inverse of [`PosixError::from_atom_str`]: for any `p`,
    /// `PosixError::from_atom_str(p.to_atom_str()) == p`.
    ///
    /// For `PosixError::Other(s)`, returns `s.as_str()` verbatim.
    ///
    /// Used by the file-host encoding layer to build `{error, Atom}` reply
    /// terms without reimplementing the mapping.
    pub fn to_atom_str(&self) -> &str {
        match self {
            Self::Eacces => "eacces",
            Self::Eagain => "eagain",
            Self::Ebadf => "ebadf",
            Self::Ebadmsg => "ebadmsg",
            Self::Ebusy => "ebusy",
            Self::Edeadlk => "edeadlk",
            Self::Edeadlock => "edeadlock",
            Self::Edquot => "edquot",
            Self::Eexist => "eexist",
            Self::Efault => "efault",
            Self::Efbig => "efbig",
            Self::Eftype => "eftype",
            Self::Eintr => "eintr",
            Self::Einval => "einval",
            Self::Eio => "eio",
            Self::Eisdir => "eisdir",
            Self::Eloop => "eloop",
            Self::Emfile => "emfile",
            Self::Emlink => "emlink",
            Self::Emultihop => "emultihop",
            Self::Enametoolong => "enametoolong",
            Self::Enfile => "enfile",
            Self::Enobufs => "enobufs",
            Self::Enodev => "enodev",
            Self::Enolck => "enolck",
            Self::Enolink => "enolink",
            Self::Enoent => "enoent",
            Self::Enomem => "enomem",
            Self::Enospc => "enospc",
            Self::Enosr => "enosr",
            Self::Enostr => "enostr",
            Self::Enosys => "enosys",
            Self::Enotblk => "enotblk",
            Self::Enotdir => "enotdir",
            Self::Enotsup => "enotsup",
            Self::Enxio => "enxio",
            Self::Eopnotsupp => "eopnotsupp",
            Self::Eoverflow => "eoverflow",
            Self::Eperm => "eperm",
            Self::Epipe => "epipe",
            Self::Erange => "erange",
            Self::Erofs => "erofs",
            Self::Espipe => "espipe",
            Self::Esrch => "esrch",
            Self::Estale => "estale",
            Self::Etxtbsy => "etxtbsy",
            Self::Exdev => "exdev",
            Self::Other(s) => s.as_str(),
        }
    }
}

// ---------------------------------------------------------------------------
// FileError
// ---------------------------------------------------------------------------

/// Errors returned by the sans-io codec for the `file` BIF family.
///
/// Covers the failure modes that surface without I/O: the `{badrpc, Reason}`
/// remote-crash envelope (`BadRpc`), `{error, Reason}` replies from OTP,
/// decoder shape mismatches, and the `FileTooLarge` memory cap. The
/// blocking drive loop's failures (`Connect`, `Adapter`, `RpcTimeout`,
/// `NodeDown`) live in `erly_inspect::file::blocking::FileClientError`, which wraps
/// this type via `From<FileError>`.
#[derive(Debug, thiserror::Error)]
pub enum FileError {
    /// The remote node wrapped the reply in a `{badrpc, Reason}` envelope.
    ///
    /// OTP's `rpc:call/4` wraps remote crashes and nodedown failures in this
    /// shape (`rpc.erl::execute_call/3` lines 306-323 and
    /// `rpcify_exception/1` lines 540-563). The `reason` field preserves the
    /// full reason term so callers can distinguish `nodedown` from
    /// `{'EXIT', system_limit}` and other crash shapes.
    #[error("remote RPC error in {call}: {{badrpc, {reason:?}}}")]
    BadRpc {
        /// The remote call that returned the badrpc envelope.
        call: &'static str,
        /// The reason term from `{badrpc, Reason}`. Boxed so this variant
        /// stays the same size as the others.
        reason: Box<Term>,
    },

    /// OTP returned `{error, badarg}` -- API misuse on the remote side.
    ///
    /// `badarg` is a documented non-posix error reason for the `file` BIF
    /// family (`file.erl:1073`). Routing it through `FileError::Posix`
    /// would be semantically wrong; it gets its own variant.
    #[error("badarg from {call}")]
    BadArg {
        /// The remote call that returned `badarg`.
        call: &'static str,
    },

    /// OTP returned `{error, terminated}` -- the file process or port was
    /// terminated mid-call.
    ///
    /// `terminated` is a documented non-posix error reason for the `file`
    /// BIF family (`file.erl:1073`). Routing it through `FileError::Posix`
    /// would be semantically wrong; it gets its own variant.
    #[error("file process terminated during {call}")]
    Terminated {
        /// The remote call during which the file process was terminated.
        call: &'static str,
    },

    /// OTP returned `{error, system_limit}` -- e.g. too many open file
    /// descriptors or another OS-level resource limit.
    ///
    /// `system_limit` is a documented non-posix error reason for the `file`
    /// BIF family (`file.erl:1073`). Routing it through `FileError::Posix`
    /// would be semantically wrong; it gets its own variant.
    #[error("system limit hit during {call}")]
    SystemLimit {
        /// The remote call that hit the system limit.
        call: &'static str,
    },

    /// OTP returned `{error, Reason}` where `Reason` is a posix atom.
    ///
    /// The most common variants are `Enoent` (no such file), `Eacces`
    /// (permission denied), and `Eisdir` (is a directory).
    #[error("posix error from {call}: {reason}")]
    Posix {
        /// The remote call that returned the error.
        call: &'static str,
        /// The typed posix error atom.
        reason: PosixError,
    },

    /// The file's binary content exceeds the caller's `max_bytes` cap.
    ///
    /// The cap exists for callers who know the file size should be
    /// bounded (a config file, a metadata blob) and want to fail loudly
    /// when that assumption breaks. It is not a defence against untrusted
    /// input. `size` is the actual byte count; `cap` is the limit that
    /// was exceeded.
    #[error("file too large: {size} bytes exceeds cap of {cap} for {call}")]
    FileTooLarge {
        /// The remote call in context.
        call: &'static str,
        /// The actual size of the file binary in bytes.
        size: usize,
        /// The cap that was exceeded.
        cap: usize,
    },

    /// The reply tuple had an unexpected top-level shape.
    ///
    /// Expected `{ok, ...}` or `{error, atom}` but received something else.
    #[error("unexpected reply to {call}: {got}")]
    UnexpectedReply {
        /// The remote call whose reply was malformed.
        call: &'static str,
        /// Description of the unexpected term shape.
        got: TermDescription,
    },

    /// The binary in an `{ok, Binary}` reply was not actually a binary term.
    #[error("expected binary in {call} reply, got: {got}")]
    ExpectedBinary {
        /// The remote call in context.
        call: &'static str,
        /// Description of the unexpected term.
        got: TermDescription,
    },

    /// A filename in the `list_dir` reply list was not a valid charlist.
    #[error("invalid filename in {call} reply: {got}")]
    InvalidFilename {
        /// The remote call in context.
        call: &'static str,
        /// Description of the problematic term.
        got: TermDescription,
    },

    /// The `file_info` tuple had the wrong number of fields or wrong tag.
    #[error("malformed file_info tuple in {call} reply: {got}")]
    MalformedFileInfo {
        /// The remote call in context.
        call: &'static str,
        /// Description of the unexpected term.
        got: TermDescription,
    },

    /// A field in the `file_info` tuple had an unexpected type.
    #[error("wrong type for field `{field}` in {call} reply: {got}")]
    WrongFieldType {
        /// The field name.
        field: &'static str,
        /// The remote call in context.
        call: &'static str,
        /// Description of the actual value.
        got: TermDescription,
    },

    /// OTP returned `{error, T}` where `T` is a term shape this decoder
    /// does not classify (neither a documented atom nor a documented tuple
    /// shape like `{no_translation, Binary}`).
    ///
    /// Atom reasons route as follows: `badarg` -> [`FileError::BadArg`];
    /// `terminated` -> [`FileError::Terminated`]; `system_limit` ->
    /// [`FileError::SystemLimit`]; posix atoms (the full `posix()` set from
    /// `file.erl:315-333`) -> [`FileError::Posix`] (typed variants for the
    /// documented set, `PosixError::Other` for unknown atoms). Documented
    /// tuple reasons route through their own variants
    /// ([`FileError::NoTranslation`] for `{no_translation, Filename}`).
    /// This variant is the catch-all for anything genuinely outside the
    /// documented surface.
    #[error("unexpected error reason in {call} reply: {got}")]
    UnexpectedErrorReason {
        /// The remote call in context.
        call: &'static str,
        /// Description of the unexpected reason term.
        got: TermDescription,
    },

    /// OTP's `file:list_dir/1` returned `{error, {no_translation,
    /// Filename}}` -- a documented failure mode when a directory entry's
    /// bytes cannot be translated into the VM's filename encoding (see
    /// `kernel/src/file.erl:1041`). The original latin-1 filename bytes
    /// are preserved verbatim for diagnostic.
    #[error("{call}: {{no_translation, ...}} for filename ({n} bytes)",
            n = filename.len())]
    NoTranslation {
        /// The remote call in context.
        call: &'static str,
        /// The original `unicode:latin1_binary()` filename payload from
        /// OTP, preserved for diagnostic. Not lossy-decoded into a Rust
        /// `String` because the bytes cannot be cleanly translated, which
        /// is the condition the error signals.
        filename: Vec<u8>,
    },
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn posix_enoent_displays_correctly() {
        assert_eq!(PosixError::Enoent.to_string(), "enoent");
    }

    #[test]
    fn posix_other_displays_atom_text() {
        let p = PosixError::Other("efuture".to_owned());
        assert_eq!(p.to_string(), "efuture");
    }

    #[test]
    fn from_atom_str_known_atoms() {
        assert_eq!(PosixError::from_atom_str("enoent"), PosixError::Enoent);
        assert_eq!(PosixError::from_atom_str("eacces"), PosixError::Eacces);
        assert_eq!(PosixError::from_atom_str("eisdir"), PosixError::Eisdir);
        assert_eq!(PosixError::from_atom_str("enotdir"), PosixError::Enotdir);
        assert_eq!(PosixError::from_atom_str("enxio"), PosixError::Enxio);
        assert_eq!(PosixError::from_atom_str("enospc"), PosixError::Enospc);
    }

    #[test]
    fn from_atom_str_unknown_becomes_other() {
        let p = PosixError::from_atom_str("efuture_otp_atom");
        assert_eq!(p, PosixError::Other("efuture_otp_atom".to_owned()));
    }

    #[test]
    fn posix_to_atom_str_round_trips() {
        // Representative set of known variants: each must round-trip through
        // from_atom_str so the encoding and decoding layers stay consistent.
        let known = [
            PosixError::Enoent,
            PosixError::Eacces,
            PosixError::Eexist,
            PosixError::Eisdir,
            PosixError::Enotdir,
            PosixError::Enospc,
            PosixError::Eio,
            PosixError::Eloop,
            PosixError::Enametoolong,
            PosixError::Enodev,
            PosixError::Eperm,
            PosixError::Erofs,
            PosixError::Emfile,
            PosixError::Enfile,
        ];
        for p in &known {
            let s = p.to_atom_str();
            let round = PosixError::from_atom_str(s);
            assert_eq!(&round, p, "round-trip failed for {s}");
        }
        // Other(s) round-trips as Other(s).
        let other = PosixError::Other("efuture".to_owned());
        assert_eq!(
            PosixError::from_atom_str(other.to_atom_str()),
            other,
            "Other round-trip"
        );
    }

    #[test]
    fn file_error_posix_displays_call_and_reason() {
        let err = FileError::Posix {
            call: "file:read_file/1",
            reason: PosixError::Enoent,
        };
        let msg = err.to_string();
        assert!(msg.contains("file:read_file/1"), "{msg}");
        assert!(msg.contains("enoent"), "{msg}");
    }

    #[test]
    fn file_error_too_large_displays_size_and_cap() {
        let err = FileError::FileTooLarge {
            call: "file:read_file/1",
            size: 20_000_000,
            cap: 16_777_216,
        };
        let msg = err.to_string();
        assert!(msg.contains("20000000"), "{msg}");
        assert!(msg.contains("16777216"), "{msg}");
    }

    #[test]
    fn file_error_unexpected_reply_displays_shape() {
        let err = FileError::UnexpectedReply {
            call: "file:list_dir/1",
            got: TermDescription::Atom("badrpc".to_owned()),
        };
        let msg = err.to_string();
        assert!(msg.contains("file:list_dir/1"), "{msg}");
        assert!(msg.contains("atom `badrpc`"), "{msg}");
    }
}
