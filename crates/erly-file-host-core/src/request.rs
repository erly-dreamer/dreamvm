//! Decode `envelope.request` into a typed [`FileRequest`].
//!
//! The request set is dispatched by the leading atom of the tuple
//! (or a bare atom for `get_cwd`), matching `file_server_2`'s
//! `handle_call/3` clauses in `kernel/src/file_server.erl`.
//!
//! Path arguments accept both `Term::Binary` (UTF-8 bytes) and charlists
//! (proper lists of non-negative codepoint integers), the two shapes an OTP
//! peer might send over the distribution wire.

use std::path::PathBuf;

use erly_etf::{Term, term_to_u64};

// ---------------------------------------------------------------------------
// FileRequest
// ---------------------------------------------------------------------------

/// A decoded `file_server_2` / `prim_file` request.
///
/// Discriminated by the leading atom of the request tuple (or a bare atom
/// for `get_cwd`). Reference: `kernel/src/file_server.erl` `handle_call/3`.
#[derive(Debug)]
pub enum FileRequest {
    // --- Read surface ---
    /// `{read_file, Name}` -- read the whole file.
    ReadFile(PathBuf),
    /// `{read_file_info, Name}` / `{read_file_info, Name, Opts}` -- stat
    /// (follows symlinks).
    ReadFileInfo(PathBuf),
    /// `{read_link_info, Name}` / `{read_link_info, Name, Opts}` -- lstat
    /// (does not follow symlinks).
    ReadLinkInfo(PathBuf),
    /// `{read_link, Name}` -- read symlink target; undecodable target -> `{error, einval}`.
    ///
    /// Reference: `erts/preloaded/src/prim_file.erl` `read_link_1/2`
    /// with `AcceptRawNames=false` -> `translate_raw_name/1`.
    ReadLink(PathBuf),
    /// `{read_link_all, Name}` -- read symlink target; undecodable target -> `{ok, Binary}`.
    ///
    /// Reference: `erts/preloaded/src/prim_file.erl` `read_link_1/2`
    /// with `AcceptRawNames=true`.
    ReadLinkAll(PathBuf),
    /// `{list_dir, Name}` -- list directory entries; undecodable names are SKIPPED.
    ///
    /// Reference: `erts/preloaded/src/prim_file.erl` `list_dir_1/2`
    /// with `SkipInvalid=true` -> `list_dir_convert/2`.
    ListDir(PathBuf),
    /// `{list_dir_all, Name}` -- list directory entries; undecodable names returned as binaries.
    ///
    /// Reference: `erts/preloaded/src/prim_file.erl` `list_dir_1/2`
    /// with `SkipInvalid=false`.
    ListDirAll(PathBuf),
    /// `get_cwd` (bare atom) / `{get_cwd}` -- return the effective root.
    GetCwd,
    // --- Write surface (only served when !config.read_only) ---
    /// `{write_file, Name, Bin}` -- create or overwrite a file.
    WriteFile {
        /// Target path.
        path: PathBuf,
        /// File contents.
        data: Vec<u8>,
    },
    /// `{make_dir, Name}` -- create a directory (non-recursive).
    MakeDir(PathBuf),
    /// `{del_dir, Name}` -- remove an empty directory.
    DelDir(PathBuf),
    /// `{delete, Name}` -- remove a file.
    Delete(PathBuf),
    /// `{rename, From, To}` -- rename / move a file.
    Rename {
        /// Source path.
        from: PathBuf,
        /// Destination path.
        to: PathBuf,
    },
    /// `{make_symlink, Existing, New}` -- create a symbolic link.
    MakeSymlink {
        /// The existing target the symlink points to.
        existing: PathBuf,
        /// The path of the new symlink.
        new: PathBuf,
    },
    /// `{make_link, Existing, New}` -- create a hard link.
    MakeLink {
        /// The existing file.
        existing: PathBuf,
        /// The path of the new hard link.
        new: PathBuf,
    },
    /// `{set_cwd, Name}` -- recognised but answered `{error, enotsup}`
    /// (deferred). A faithful `set_cwd` needs a cwd distinct from the
    /// immovable sandbox root; the rebind-the-root shortcut narrows the
    /// sandbox irreversibly. The path arg is not decoded. See `host.rs`.
    SetCwd,
    /// `{write_file_info, Name, Info}` / `{write_file_info, Name, Info, Opts}` --
    /// set file metadata (atime/mtime). Recognised but not implemented at v0.1;
    /// the host replies `{error, enotsup}` so callers fail fast rather than
    /// hanging on an unanswered gen_server:call.
    WriteFileInfo,
    /// `{altname, Name}` -- Windows 8.3 short name. Not implemented on
    /// non-Windows platforms; the host replies `{error, enotsup}`, faithfully
    /// matching OTP's `prim_file:altname/1` behaviour on Linux (see
    /// `unix_prim_file.c` `efile_altname`).
    Altname,
}

// ---------------------------------------------------------------------------
// Decoder
// ---------------------------------------------------------------------------

/// Decode `envelope.request` into a typed `FileRequest`.
///
/// Returns `None` for any unrecognised shape. The host treats `None` as
/// "unrecognised request" and sends NO reply, matching OTP's
/// `file_server_2` catch-all (`{noreply, State}`).
pub fn decode_request(request: &Term) -> Option<FileRequest> {
    match request {
        // Bare atom: `get_cwd`.
        Term::Atom(a) if a.as_str() == "get_cwd" => return Some(FileRequest::GetCwd),

        Term::Tuple(fields) if !fields.is_empty() => {
            // Dispatch on the leading atom.
            let op = match &fields[0] {
                Term::Atom(a) => a.as_str(),
                _ => return None,
            };
            match op {
                // --- Read surface ---
                "read_file" if fields.len() == 2 => {
                    let path = decode_path(&fields[1])?;
                    return Some(FileRequest::ReadFile(path));
                }
                "read_file_info" if fields.len() == 2 || fields.len() == 3 => {
                    let path = decode_path(&fields[1])?;
                    return Some(FileRequest::ReadFileInfo(path));
                }
                "read_link_info" if fields.len() == 2 || fields.len() == 3 => {
                    let path = decode_path(&fields[1])?;
                    return Some(FileRequest::ReadLinkInfo(path));
                }
                "read_link" if fields.len() == 2 => {
                    let path = decode_path(&fields[1])?;
                    return Some(FileRequest::ReadLink(path));
                }
                "read_link_all" if fields.len() == 2 => {
                    let path = decode_path(&fields[1])?;
                    return Some(FileRequest::ReadLinkAll(path));
                }
                "list_dir" if fields.len() == 2 => {
                    let path = decode_path(&fields[1])?;
                    return Some(FileRequest::ListDir(path));
                }
                "list_dir_all" if fields.len() == 2 => {
                    let path = decode_path(&fields[1])?;
                    return Some(FileRequest::ListDirAll(path));
                }
                "get_cwd" if fields.len() == 1 => {
                    return Some(FileRequest::GetCwd);
                }
                // --- Write surface ---
                "write_file" if fields.len() == 3 => {
                    let path = decode_path(&fields[1])?;
                    // The data argument is always Term::Binary: file:write_file/2
                    // binarises the iodata before dispatch (unlike path args,
                    // which also accept charlists).
                    let data = match &fields[2] {
                        Term::Binary(b) => b.clone(),
                        _ => return None,
                    };
                    return Some(FileRequest::WriteFile { path, data });
                }
                "make_dir" if fields.len() == 2 => {
                    let path = decode_path(&fields[1])?;
                    return Some(FileRequest::MakeDir(path));
                }
                "del_dir" if fields.len() == 2 => {
                    let path = decode_path(&fields[1])?;
                    return Some(FileRequest::DelDir(path));
                }
                "delete" if fields.len() == 2 => {
                    let path = decode_path(&fields[1])?;
                    return Some(FileRequest::Delete(path));
                }
                "rename" if fields.len() == 3 => {
                    let from = decode_path(&fields[1])?;
                    let to = decode_path(&fields[2])?;
                    return Some(FileRequest::Rename { from, to });
                }
                "make_symlink" if fields.len() == 3 => {
                    let existing = decode_path(&fields[1])?;
                    let new = decode_path(&fields[2])?;
                    return Some(FileRequest::MakeSymlink { existing, new });
                }
                "make_link" if fields.len() == 3 => {
                    let existing = decode_path(&fields[1])?;
                    let new = decode_path(&fields[2])?;
                    return Some(FileRequest::MakeLink { existing, new });
                }
                "set_cwd" if fields.len() == 2 => {
                    // Path not decoded -- set_cwd is answered `enotsup` (deferred).
                    return Some(FileRequest::SetCwd);
                }
                // write_file_info: arity 3 ({write_file_info, Name, Info}) or
                // arity 4 ({write_file_info, Name, Info, Opts}).
                // Payload is intentionally not decoded: the host replies
                // {error, enotsup} unconditionally (deferred, no std API for
                // setting file times without the `filetime` crate or libc
                // `utimensat`).
                "write_file_info" if fields.len() == 3 || fields.len() == 4 => {
                    return Some(FileRequest::WriteFileInfo);
                }
                // altname: arity 2 ({altname, Name}).
                // Faithfully returns {error, enotsup} on non-Windows, matching
                // OTP's unix_prim_file.c `efile_altname` (unconditional enotsup
                // on Linux). The payload is not decoded.
                "altname" if fields.len() == 2 => {
                    return Some(FileRequest::Altname);
                }
                _ => {}
            }
        }
        _ => {}
    }
    None
}

/// Decode a path argument from either a `Term::Binary` (UTF-8) or a charlist
/// (proper list of non-negative codepoint integers).
///
/// Returns `None` if the term is neither shape or contains invalid Unicode.
fn decode_path(t: &Term) -> Option<PathBuf> {
    match t {
        Term::Binary(bytes) => {
            let s = std::str::from_utf8(bytes).ok()?;
            Some(PathBuf::from(s))
        }
        Term::Nil => Some(PathBuf::new()),
        Term::List { elements, tail } => {
            // Proper list only (tail must be Nil).
            if !matches!(tail.as_ref(), Term::Nil) {
                return None;
            }
            let mut s = String::with_capacity(elements.len());
            for elem in elements {
                // Accept any non-negative integer shape (SmallInteger,
                // Integer, BigInt) -- BEAM's ETF spec permits BIG_INTEGER_EXT
                // for charlist codepoints even though practical encoders
                // emit SMALL_INTEGER_EXT / INTEGER_EXT for values that fit.
                // Reject anything that does not fit in u32 (covers all
                // codepoints, as Unicode tops out at U+10FFFF).
                let n = u32::try_from(term_to_u64(elem)?).ok()?;
                let ch = char::from_u32(n)?;
                s.push(ch);
            }
            Some(PathBuf::from(s))
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use erly_etf::{BigInt, Sign};
    use erly_symbols::Atom;

    fn atom(s: &'static [u8]) -> Term {
        Term::Atom(Atom::from_utf8(s).unwrap())
    }

    fn path_binary(s: &str) -> Term {
        Term::Binary(s.as_bytes().to_vec())
    }

    fn path_charlist(s: &str) -> Term {
        let elements: Vec<Term> = s.chars().map(|c| Term::SmallInteger(c as u8)).collect();
        if elements.is_empty() {
            Term::Nil
        } else {
            Term::List {
                elements,
                tail: Box::new(Term::Nil),
            }
        }
    }

    #[test]
    fn decode_read_file_binary_path() {
        let req = Term::Tuple(vec![atom(b"read_file"), path_binary("/foo/bar")]);
        let decoded = decode_request(&req).unwrap();
        assert!(
            matches!(decoded, FileRequest::ReadFile(p) if p == std::path::Path::new("/foo/bar"))
        );
    }

    #[test]
    fn decode_read_file_charlist_path() {
        let req = Term::Tuple(vec![atom(b"read_file"), path_charlist("/a/b")]);
        let decoded = decode_request(&req).unwrap();
        assert!(matches!(decoded, FileRequest::ReadFile(p) if p == std::path::Path::new("/a/b")));
    }

    #[test]
    fn decode_read_file_info_two_arg() {
        let req = Term::Tuple(vec![atom(b"read_file_info"), path_binary("foo")]);
        assert!(matches!(
            decode_request(&req).unwrap(),
            FileRequest::ReadFileInfo(_)
        ));
    }

    #[test]
    fn decode_read_file_info_three_arg() {
        let req = Term::Tuple(vec![atom(b"read_file_info"), path_binary("foo"), Term::Nil]);
        assert!(matches!(
            decode_request(&req).unwrap(),
            FileRequest::ReadFileInfo(_)
        ));
    }

    #[test]
    fn decode_list_dir() {
        let req = Term::Tuple(vec![atom(b"list_dir"), path_binary("dir")]);
        assert!(matches!(
            decode_request(&req).unwrap(),
            FileRequest::ListDir(_)
        ));
    }

    #[test]
    fn decode_list_dir_all() {
        let req = Term::Tuple(vec![atom(b"list_dir_all"), path_binary("dir")]);
        assert!(matches!(
            decode_request(&req).unwrap(),
            FileRequest::ListDirAll(_)
        ));
    }

    #[test]
    fn decode_read_link() {
        let req = Term::Tuple(vec![atom(b"read_link"), path_binary("sym")]);
        assert!(matches!(
            decode_request(&req).unwrap(),
            FileRequest::ReadLink(_)
        ));
    }

    #[test]
    fn decode_read_link_all() {
        let req = Term::Tuple(vec![atom(b"read_link_all"), path_binary("sym")]);
        assert!(matches!(
            decode_request(&req).unwrap(),
            FileRequest::ReadLinkAll(_)
        ));
    }

    #[test]
    fn decode_get_cwd_bare_atom() {
        let req = atom(b"get_cwd");
        assert!(matches!(decode_request(&req).unwrap(), FileRequest::GetCwd));
    }

    #[test]
    fn decode_get_cwd_unit_tuple() {
        let req = Term::Tuple(vec![atom(b"get_cwd")]);
        assert!(matches!(decode_request(&req).unwrap(), FileRequest::GetCwd));
    }

    #[test]
    fn decode_write_file() {
        let req = Term::Tuple(vec![
            atom(b"write_file"),
            path_binary("out.txt"),
            Term::Binary(b"hello".to_vec()),
        ]);
        assert!(matches!(
            decode_request(&req).unwrap(),
            FileRequest::WriteFile { .. }
        ));
    }

    #[test]
    fn decode_unrecognised_returns_none() {
        let req = Term::Tuple(vec![atom(b"unknown_op"), path_binary("x")]);
        assert!(decode_request(&req).is_none());
    }

    #[test]
    fn decode_empty_tuple_returns_none() {
        let req = Term::Tuple(vec![]);
        assert!(decode_request(&req).is_none());
    }

    #[test]
    fn decode_path_from_nil() {
        // Empty charlist (Nil) decodes as empty PathBuf.
        let t = Term::Nil;
        let p = decode_path(&t).unwrap();
        assert_eq!(p, PathBuf::new());
    }

    #[test]
    fn decode_path_charlist_accepts_bigint_codepoint() {
        // Codepoint U+1F600 (GRINNING FACE, 128512) constructed as a BigInt
        // even though it fits in i32 -- BEAM's ETF spec lets encoders emit
        // BIG_INTEGER_EXT for any integer, and a peer reaching for a non-
        // standard encoder must still produce a usable path.
        // 128512 = 0x0001_F600 -> little-endian bytes [0x00, 0xF6, 0x01].
        let cp = Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits: vec![0x00, 0xF6, 0x01],
        });
        let path = Term::List {
            elements: vec![
                Term::SmallInteger(b'/'),
                cp,
                Term::SmallInteger(b'.'),
                Term::SmallInteger(b't'),
                Term::SmallInteger(b'x'),
                Term::SmallInteger(b't'),
            ],
            tail: Box::new(Term::Nil),
        };
        let req = Term::Tuple(vec![atom(b"read_file"), path]);
        let decoded = decode_request(&req).unwrap();
        assert!(
            matches!(decoded, FileRequest::ReadFile(p) if p == std::path::Path::new("/\u{1F600}.txt"))
        );
    }

    #[test]
    fn decode_path_charlist_rejects_too_large_bigint() {
        // A BigInt magnitude exceeding u32::MAX cannot be a codepoint.
        // 9 little-endian base-256 digits all 0xFF blow past 64 bits.
        let cp = Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits: vec![0xFF; 9],
        });
        let path = Term::List {
            elements: vec![cp],
            tail: Box::new(Term::Nil),
        };
        let req = Term::Tuple(vec![atom(b"read_file"), path]);
        assert!(decode_request(&req).is_none());
    }

    #[test]
    fn decode_path_charlist_rejects_negative_bigint() {
        let cp = Term::BigInt(BigInt {
            sign: Sign::Negative,
            digits: vec![0x01],
        });
        let path = Term::List {
            elements: vec![cp],
            tail: Box::new(Term::Nil),
        };
        let req = Term::Tuple(vec![atom(b"read_file"), path]);
        assert!(decode_request(&req).is_none());
    }
}
