//! Cached `erly_symbols::Atom` values for `dreamvm-bif-inet`.
//!
//! All atoms used as term values are constructed once via `OnceLock` and
//! reused for the lifetime of the process. This avoids repeated heap
//! allocations on hot BIF paths and matches the pattern used throughout
//! the sibling BIF crates.

use std::sync::OnceLock;

use erly_symbols::Atom;

macro_rules! cached_atom {
    ($name:ident, $s:expr) => {
        pub(crate) fn $name() -> Atom {
            static ATOM: OnceLock<Atom> = OnceLock::new();
            ATOM.get_or_init(|| Atom::from_utf8($s.as_bytes()).expect("valid ASCII atom"))
                .clone()
        }
    };
}

cached_atom!(atom_ok, "ok");
cached_atom!(atom_error, "error");
cached_atom!(atom_badarg, "badarg");
cached_atom!(atom_closed, "closed");
cached_atom!(atom_eaddrinuse, "eaddrinuse");
cached_atom!(atom_econnrefused, "econnrefused");
cached_atom!(atom_timeout, "timeout");
cached_atom!(atom_no_runtime, "no_runtime");
cached_atom!(atom_true, "true");
cached_atom!(atom_false, "false");
cached_atom!(atom_einval, "einval");
cached_atom!(atom_nxdomain, "nxdomain");
cached_atom!(atom_once, "once");
cached_atom!(atom_binary, "binary");
cached_atom!(atom_list, "list");
cached_atom!(atom_eafnosupport, "eafnosupport");
cached_atom!(atom_emfile, "emfile");
cached_atom!(atom_emsgsize, "emsgsize");
cached_atom!(atom_etimedout, "etimedout");
cached_atom!(atom_enotconn, "enotconn");
cached_atom!(atom_eacces, "eacces");
cached_atom!(atom_infinity, "infinity");
cached_atom!(atom_inet_async, "inet_async");
cached_atom!(atom_not_owner, "not_owner");
cached_atom!(atom_inet, "inet");
cached_atom!(atom_inet6, "inet6");
cached_atom!(atom_local, "local");
cached_atom!(atom_unspec, "unspec");
cached_atom!(atom_term, "term");
cached_atom!(atom_port, "port");
cached_atom!(atom_raw, "raw");
cached_atom!(atom_ttl, "ttl");
cached_atom!(atom_tos, "tos");
cached_atom!(atom_tclass, "tclass");
