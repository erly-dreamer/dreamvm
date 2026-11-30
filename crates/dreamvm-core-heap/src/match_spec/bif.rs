//! The functions a match spec may call (`guard_tab` in `erl_db_util.c`).

use super::lint::Dialect;

const TABLE_GUARD: u8 = 1;
const TABLE_BODY: u8 = 2;
const TRACE_GUARD: u8 = 4;
const TRACE_BODY: u8 = 8;
const ALL: u8 = TABLE_GUARD | TABLE_BODY | TRACE_GUARD | TRACE_BODY;

/// The contexts that may call one match-spec function, as [`lookup`] finds it by name
/// and arity.
pub struct Bif {
    flags: u8,
}

impl Bif {
    /// Whether a call from a guard (or a body) of `dialect` is allowed.
    #[must_use]
    pub fn allowed(&self, dialect: Dialect, is_guard: bool) -> bool {
        let bit = match (dialect, is_guard) {
            (Dialect::Table, true) => TABLE_GUARD,
            (Dialect::Table, false) => TABLE_BODY,
            (Dialect::Trace, true) => TRACE_GUARD,
            (Dialect::Trace, false) => TRACE_BODY,
        };
        self.flags & bit != 0
    }
}

const TABLE: &[(&str, u8, u8)] = &[
    ("is_atom", 1, ALL),
    ("is_float", 1, ALL),
    ("is_integer", 1, ALL),
    ("is_integer", 3, ALL),
    ("is_list", 1, ALL),
    ("is_number", 1, ALL),
    ("is_pid", 1, ALL),
    ("is_port", 1, ALL),
    ("is_reference", 1, ALL),
    ("is_tuple", 1, ALL),
    ("is_map", 1, ALL),
    ("is_binary", 1, ALL),
    ("is_bitstring", 1, ALL),
    ("is_boolean", 1, ALL),
    ("is_function", 1, ALL),
    ("is_function", 2, ALL),
    ("is_record", 3, ALL),
    ("abs", 1, ALL),
    ("element", 2, ALL),
    ("hd", 1, ALL),
    ("length", 1, ALL),
    ("max", 2, ALL),
    ("min", 2, ALL),
    ("node", 1, ALL),
    ("node", 0, ALL),
    ("round", 1, ALL),
    ("size", 1, ALL),
    ("map_size", 1, ALL),
    ("map_get", 2, ALL),
    ("is_map_key", 2, ALL),
    ("bit_size", 1, ALL),
    ("byte_size", 1, ALL),
    ("tuple_size", 1, ALL),
    ("binary_part", 2, ALL),
    ("binary_part", 3, ALL),
    ("tl", 1, ALL),
    ("trunc", 1, ALL),
    ("float", 1, ALL),
    ("ceil", 1, ALL),
    ("floor", 1, ALL),
    ("+", 1, ALL),
    ("-", 1, ALL),
    ("+", 2, ALL),
    ("-", 2, ALL),
    ("*", 2, ALL),
    ("/", 2, ALL),
    ("div", 2, ALL),
    ("rem", 2, ALL),
    ("band", 2, ALL),
    ("bor", 2, ALL),
    ("bxor", 2, ALL),
    ("bnot", 1, ALL),
    ("bsl", 2, ALL),
    ("bsr", 2, ALL),
    (">", 2, ALL),
    (">=", 2, ALL),
    ("<", 2, ALL),
    ("=<", 2, ALL),
    ("=:=", 2, ALL),
    ("==", 2, ALL),
    ("=/=", 2, ALL),
    ("/=", 2, ALL),
    ("not", 1, ALL),
    ("xor", 2, ALL),
    ("get_tcw", 0, TRACE_GUARD | TRACE_BODY),
    ("set_tcw", 1, TRACE_BODY),
    ("set_tcw_fake", 1, TRACE_BODY),
];

/// `dmc_lookup_bif`.
#[must_use]
pub fn lookup(name: &str, arity: usize) -> Option<Bif> {
    TABLE
        .iter()
        .find(|(n, a, _)| *n == name && usize::from(*a) == arity)
        .map(|&(_, _, flags)| Bif { flags })
}
