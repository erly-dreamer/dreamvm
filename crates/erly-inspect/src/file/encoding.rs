//! ETF encoding for whole-file, metadata, mutation, and link operations in
//! OTP's `file` module.
//!
//! Three entry points:
//! - [`encode_read_file_call`]: `file:read_file(Path)` -- read a file's bytes.
//! - [`encode_list_dir_call`]: `file:list_dir(Dir)` -- list directory entries.
//! - [`encode_read_file_info_call`]: `file:read_file_info(Path)` -- stat a file.
//!
//! All three return an [`RpcEnvelope`] ready to feed to `Rpc::call`.
//!
//! Path arguments are encoded as Erlang charlists (a proper list of Unicode
//! codepoint integers). This is the form OTP's `file_name/1` coercion accepts
//! on distribution connections; sending a binary would also work for most
//! paths but charlist is the canonical dist-safe form.
//!
//! Reference: `kernel/src/file.erl:read_file/1`, `list_dir/1`,
//! `read_file_info/1`.

use erly_etf::{BigInt, Sign, Term};

pub use crate::deps::erly_rpc::RpcEnvelope;

use crate::file::types::{FileDateTime, FileInfoOptions, FileTimeFormat, WriteFileOption};

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// Encode a `file:read_file(Path)` envelope.
///
/// Returns `{ok, Binary}` on success or `{error, Reason}` on failure.
/// `Path` is encoded as a charlist (list of Unicode codepoints).
///
/// Reference: `kernel/src/file.erl:1075-1076`.
pub fn encode_read_file_call(path: &str) -> RpcEnvelope {
    RpcEnvelope {
        module: erly_symbols::Atom::known("file"),
        function: erly_symbols::Atom::known("read_file"),
        args: list1(str_to_charlist(path)),
        label: "file:read_file/1",
    }
}

/// Encode a `file:list_dir(Dir)` envelope.
///
/// Returns `{ok, Filenames}` or `{error, Reason}`. Filenames are charlists
/// (OTP's default for `list_dir/1` in non-`+fnu` mode).
/// `Dir` is encoded as a charlist.
///
/// Reference: `kernel/src/file.erl:1044-1045`.
pub fn encode_list_dir_call(path: &str) -> RpcEnvelope {
    RpcEnvelope {
        module: erly_symbols::Atom::known("file"),
        function: erly_symbols::Atom::known("list_dir"),
        args: list1(str_to_charlist(path)),
        label: "file:list_dir/1",
    }
}

/// Encode a `file:read_file_info(Path)` envelope.
///
/// Returns `{ok, #file_info{...}}` or `{error, Reason}`.
/// `Path` is encoded as a charlist.
///
/// Note: this is the one-argument form, which uses the `local` time option
/// by default. Defined time fields in `FileInfo` will be
/// `Some(FileTime::Calendar { .. })`.
///
/// Reference: `kernel/src/file.erl:665-666`.
pub fn encode_read_file_info_call(path: &str) -> RpcEnvelope {
    RpcEnvelope {
        module: erly_symbols::Atom::known("file"),
        function: erly_symbols::Atom::known("read_file_info"),
        args: list1(str_to_charlist(path)),
        label: "file:read_file_info/1",
    }
}

/// Encode a `file:read_file_info(Path, [Opts])` envelope with explicit options.
///
/// Returns `{ok, #file_info{...}}` or `{error, Reason}`.
/// `Path` is encoded as a charlist; `time_format` encodes as a `{time, Atom}`
/// option term in the options list.
///
/// Use `FileTimeFormat::Posix` to receive POSIX epoch seconds in the time
/// fields (`Some(FileTime::Posix { seconds })`) rather than local-calendar
/// tuples.
/// This is more useful for cross-machine / cross-timezone comparisons.
///
/// Reference: `kernel/src/file.erl:655-666`, `file.erl:342-343`.
pub fn encode_read_file_info_with_opts_call(
    path: &str,
    time_format: FileTimeFormat,
) -> RpcEnvelope {
    encode_file_info_call(
        "read_file_info",
        "file:read_file_info/2",
        path,
        FileInfoOptions {
            time_format,
            raw: false,
        },
    )
}

/// Encode `file:read_file_info(Path, Options)`.
pub fn encode_read_file_info_with_options_call(
    path: &str,
    options: FileInfoOptions,
) -> RpcEnvelope {
    encode_file_info_call("read_file_info", "file:read_file_info/2", path, options)
}

/// Encode `file:write_file(Path, Bytes)`.
pub fn encode_write_file_call(path: &str, bytes: &[u8]) -> RpcEnvelope {
    envelope(
        "write_file",
        list(vec![str_to_charlist(path), Term::Binary(bytes.to_vec())]),
        "file:write_file/2",
    )
}

/// Encode `file:write_file(Path, Bytes, Modes)`.
pub fn encode_write_file_with_options_call(
    path: &str,
    bytes: &[u8],
    options: &[WriteFileOption],
) -> RpcEnvelope {
    envelope(
        "write_file",
        list(vec![
            str_to_charlist(path),
            Term::Binary(bytes.to_vec()),
            list(options.iter().copied().map(write_option_to_term).collect()),
        ]),
        "file:write_file/3",
    )
}

/// Encode `file:delete(Path)`.
pub fn encode_delete_call(path: &str) -> RpcEnvelope {
    path_call("delete", "file:delete/1", path)
}

/// Encode `file:rename(Source, Destination)`.
pub fn encode_rename_call(source: &str, destination: &str) -> RpcEnvelope {
    two_path_call("rename", "file:rename/2", source, destination)
}

/// Encode `file:make_dir(Path)`.
pub fn encode_make_dir_call(path: &str) -> RpcEnvelope {
    path_call("make_dir", "file:make_dir/1", path)
}

/// Encode `file:del_dir(Path)`.
pub fn encode_del_dir_call(path: &str) -> RpcEnvelope {
    path_call("del_dir", "file:del_dir/1", path)
}

/// Encode `file:change_owner(Path, Uid)`.
pub fn encode_change_owner_call(path: &str, uid: i32) -> RpcEnvelope {
    envelope(
        "change_owner",
        list(vec![str_to_charlist(path), Term::Integer(uid)]),
        "file:change_owner/2",
    )
}

/// Encode `file:change_mode(Path, Mode)`.
pub fn encode_change_mode_call(path: &str, mode: i32) -> RpcEnvelope {
    envelope(
        "change_mode",
        list(vec![str_to_charlist(path), Term::Integer(mode)]),
        "file:change_mode/2",
    )
}

/// Encode `file:change_time(Path, Mtime)`.
pub fn encode_change_time_call(path: &str, mtime: FileDateTime) -> RpcEnvelope {
    envelope(
        "change_time",
        list(vec![str_to_charlist(path), mtime.to_term()]),
        "file:change_time/2",
    )
}

/// Encode `file:read_link(Path)`.
pub fn encode_read_link_call(path: &str) -> RpcEnvelope {
    path_call("read_link", "file:read_link/1", path)
}

/// Encode `file:read_link_info(Path)`.
pub fn encode_read_link_info_call(path: &str) -> RpcEnvelope {
    path_call("read_link_info", "file:read_link_info/1", path)
}

/// Encode `file:read_link_info(Path, Options)`.
pub fn encode_read_link_info_with_options_call(
    path: &str,
    options: FileInfoOptions,
) -> RpcEnvelope {
    encode_file_info_call("read_link_info", "file:read_link_info/2", path, options)
}

/// Encode `file:make_link(Existing, New)`.
pub fn encode_make_link_call(existing: &str, new: &str) -> RpcEnvelope {
    two_path_call("make_link", "file:make_link/2", existing, new)
}

/// Encode `file:make_symlink(Existing, New)`.
pub fn encode_make_symlink_call(existing: &str, new: &str) -> RpcEnvelope {
    two_path_call("make_symlink", "file:make_symlink/2", existing, new)
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn list1(elem: Term) -> Term {
    list(vec![elem])
}

fn list(elements: Vec<Term>) -> Term {
    if elements.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements,
            tail: Box::new(Term::Nil),
        }
    }
}

fn envelope(function: &'static str, args: Term, label: &'static str) -> RpcEnvelope {
    RpcEnvelope {
        module: erly_symbols::Atom::known("file"),
        function: erly_symbols::Atom::known(function),
        args,
        label,
    }
}

fn path_call(function: &'static str, label: &'static str, path: &str) -> RpcEnvelope {
    envelope(function, list1(str_to_charlist(path)), label)
}

fn two_path_call(
    function: &'static str,
    label: &'static str,
    first: &str,
    second: &str,
) -> RpcEnvelope {
    envelope(
        function,
        list(vec![str_to_charlist(first), str_to_charlist(second)]),
        label,
    )
}

fn encode_file_info_call(
    function: &'static str,
    label: &'static str,
    path: &str,
    options: FileInfoOptions,
) -> RpcEnvelope {
    let mut opts = vec![options.time_format.to_term()];
    if options.raw {
        opts.push(Term::Atom(erly_symbols::Atom::known("raw")));
    }
    envelope(
        function,
        list(vec![str_to_charlist(path), list(opts)]),
        label,
    )
}

fn write_option_to_term(option: WriteFileOption) -> Term {
    let atom = |name| Term::Atom(erly_symbols::Atom::known(name));
    match option {
        WriteFileOption::Append => atom("append"),
        WriteFileOption::Exclusive => atom("exclusive"),
        WriteFileOption::Raw => atom("raw"),
        WriteFileOption::Sync => atom("sync"),
        WriteFileOption::DelayedWrite => atom("delayed_write"),
        WriteFileOption::DelayedWriteWith { size, delay } => Term::Tuple(vec![
            atom("delayed_write"),
            nonnegative_integer(size),
            nonnegative_integer(delay),
        ]),
        WriteFileOption::Compressed => atom("compressed"),
        WriteFileOption::CompressedOne => atom("compressed_one"),
    }
}

fn nonnegative_integer(value: u64) -> Term {
    if let Ok(value) = i32::try_from(value) {
        Term::Integer(value)
    } else {
        let mut digits = value.to_le_bytes().to_vec();
        while digits.last() == Some(&0) {
            digits.pop();
        }
        Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits,
        })
    }
}

/// Encode a Rust `&str` as an Erlang charlist.
///
/// Each Unicode scalar is encoded as `Term::Integer(codepoint as i32)`.
/// Empty strings produce `Term::Nil`.
pub(crate) fn str_to_charlist(s: &str) -> Term {
    let mut elements = Vec::with_capacity(s.len());
    elements.extend(s.chars().map(|c| Term::Integer(c as i32)));
    if elements.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements,
            tail: Box::new(Term::Nil),
        }
    }
}
