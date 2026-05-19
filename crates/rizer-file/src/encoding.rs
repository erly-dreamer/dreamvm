//! ETF encoding for `file:read_file/1`, `file:list_dir/1`, and
//! `file:read_file_info/1` RPC envelopes.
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

use rizer_etf::Term;

pub use rizer_rpc::RpcEnvelope;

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
        module: known_atom("file"),
        function: known_atom("read_file"),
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
        module: known_atom("file"),
        function: known_atom("list_dir"),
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
/// by default. Time fields in `FileInfo` will be local-calendar tuples.
///
/// Reference: `kernel/src/file.erl:665-666`.
pub fn encode_read_file_info_call(path: &str) -> RpcEnvelope {
    RpcEnvelope {
        module: known_atom("file"),
        function: known_atom("read_file_info"),
        args: list1(str_to_charlist(path)),
        label: "file:read_file_info/1",
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn list1(elem: Term) -> Term {
    Term::List {
        elements: vec![elem],
        tail: Box::new(Term::Nil),
    }
}

/// Encode a Rust `&str` as an Erlang charlist.
///
/// Each Unicode scalar is encoded as `Term::Integer(codepoint as i32)`.
/// Empty strings produce `Term::Nil`.
pub(crate) fn str_to_charlist(s: &str) -> Term {
    let elements: Vec<Term> = s.chars().map(|c| Term::Integer(c as i32)).collect();
    if elements.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements,
            tail: Box::new(Term::Nil),
        }
    }
}

pub(crate) fn known_atom(s: &str) -> rizer_symbols::Atom {
    rizer_symbols::Atom::from_utf8(s.as_bytes()).expect("statically-known atom fits the OTP cap")
}
