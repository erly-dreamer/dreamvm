//! Cached `erly_symbols::Atom` values for `dreamvm-bif-ssl`.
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
cached_atom!(atom_enoent, "enoent");
cached_atom!(atom_einval, "einval");
cached_atom!(atom_emfile, "emfile");
cached_atom!(atom_enfile, "enfile");
cached_atom!(atom_true, "true");
cached_atom!(atom_false, "false");
cached_atom!(atom_timeout, "timeout");
cached_atom!(atom_no_runtime, "no_runtime");
cached_atom!(atom_nooptions, "nooptions");
cached_atom!(atom_options, "options");
cached_atom!(atom_not_a_proplist, "not_a_proplist");
cached_atom!(atom_socket_options, "socket_options");
cached_atom!(atom_sni_fun, "sni_fun");
cached_atom!(atom_sni_hosts, "sni_hosts");
cached_atom!(atom_incompatible, "incompatible");
cached_atom!(atom_verify, "verify");
cached_atom!(atom_verify_peer, "verify_peer");
cached_atom!(atom_verify_none, "verify_none");
cached_atom!(atom_cacerts, "cacerts");
cached_atom!(atom_fail_if_no_peer_cert, "fail_if_no_peer_cert");
cached_atom!(atom_undefined, "undefined");
cached_atom!(atom_notsup, "notsup");
cached_atom!(atom_not_owner, "not_owner");
cached_atom!(atom_no_cert, "no_cert");
cached_atom!(atom_no_cert_or_key_specified, "no_cert_or_key_specified");
cached_atom!(atom_list, "list");
cached_atom!(atom_binary, "binary");
