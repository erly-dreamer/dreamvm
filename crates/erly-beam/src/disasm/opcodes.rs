//! The embedded BEAM opcode table.
//!
//! Source: OTP `lib/compiler/src/genop.tab`, opcodes 1-191, generated
//! from the OTP source tree pinned by the workspace toolchain
//! (`mise.toml`, currently OTP 29.1.2). To regenerate, read the
//! `N: [-]name/arity` rows from that tree's genop.tab for N in
//! 1..=191; the `-` prefix marks a deprecated opcode (still
//! decodable, no longer emitted).

/// Typed opcode name + arity, from `genop.tab`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Opcode {
    /// Opcode number (1-191 in the supported range).
    pub num: u8,
    /// Symbolic instruction name.
    pub name: &'static str,
    /// Number of operands in the wire stream.
    pub arity: u8,
    /// True for opcodes carrying a `-` prefix in `genop.tab`: the
    /// source table marks them deprecated (still decodable, no longer
    /// emitted by current compilers).
    pub deprecated: bool,
}

/// The highest opcode number the table supports (1-191).
pub(crate) const MAX_OPCODE: u8 = 191;

/// Look up an opcode by its wire number. Returns `None` for 0 or any
/// number above the supported table range.
pub(crate) fn lookup(num: u8) -> Option<&'static Opcode> {
    // The table is dense and 1-based; index `num - 1`.
    if num == 0 {
        return None;
    }
    OPCODES.get((num - 1) as usize)
}

/// The opcode table, indexed by `num - 1`. Generated from genop.tab
/// 1-191; see the module doc for the regeneration recipe.
static OPCODES: [Opcode; MAX_OPCODE as usize] = [
    Opcode {
        num: 1,
        name: "label",
        arity: 1,
        deprecated: false,
    },
    Opcode {
        num: 2,
        name: "func_info",
        arity: 3,
        deprecated: false,
    },
    Opcode {
        num: 3,
        name: "int_code_end",
        arity: 0,
        deprecated: false,
    },
    Opcode {
        num: 4,
        name: "call",
        arity: 2,
        deprecated: false,
    },
    Opcode {
        num: 5,
        name: "call_last",
        arity: 3,
        deprecated: false,
    },
    Opcode {
        num: 6,
        name: "call_only",
        arity: 2,
        deprecated: false,
    },
    Opcode {
        num: 7,
        name: "call_ext",
        arity: 2,
        deprecated: false,
    },
    Opcode {
        num: 8,
        name: "call_ext_last",
        arity: 3,
        deprecated: false,
    },
    Opcode {
        num: 9,
        name: "bif0",
        arity: 2,
        deprecated: false,
    },
    Opcode {
        num: 10,
        name: "bif1",
        arity: 4,
        deprecated: false,
    },
    Opcode {
        num: 11,
        name: "bif2",
        arity: 5,
        deprecated: false,
    },
    Opcode {
        num: 12,
        name: "allocate",
        arity: 2,
        deprecated: false,
    },
    Opcode {
        num: 13,
        name: "allocate_heap",
        arity: 3,
        deprecated: false,
    },
    Opcode {
        num: 14,
        name: "allocate_zero",
        arity: 2,
        deprecated: true,
    },
    Opcode {
        num: 15,
        name: "allocate_heap_zero",
        arity: 3,
        deprecated: true,
    },
    Opcode {
        num: 16,
        name: "test_heap",
        arity: 2,
        deprecated: false,
    },
    Opcode {
        num: 17,
        name: "init",
        arity: 1,
        deprecated: true,
    },
    Opcode {
        num: 18,
        name: "deallocate",
        arity: 1,
        deprecated: false,
    },
    Opcode {
        num: 19,
        name: "return",
        arity: 0,
        deprecated: false,
    },
    Opcode {
        num: 20,
        name: "send",
        arity: 0,
        deprecated: false,
    },
    Opcode {
        num: 21,
        name: "remove_message",
        arity: 0,
        deprecated: false,
    },
    Opcode {
        num: 22,
        name: "timeout",
        arity: 0,
        deprecated: false,
    },
    Opcode {
        num: 23,
        name: "loop_rec",
        arity: 2,
        deprecated: false,
    },
    Opcode {
        num: 24,
        name: "loop_rec_end",
        arity: 1,
        deprecated: false,
    },
    Opcode {
        num: 25,
        name: "wait",
        arity: 1,
        deprecated: false,
    },
    Opcode {
        num: 26,
        name: "wait_timeout",
        arity: 2,
        deprecated: false,
    },
    Opcode {
        num: 27,
        name: "m_plus",
        arity: 4,
        deprecated: true,
    },
    Opcode {
        num: 28,
        name: "m_minus",
        arity: 4,
        deprecated: true,
    },
    Opcode {
        num: 29,
        name: "m_times",
        arity: 4,
        deprecated: true,
    },
    Opcode {
        num: 30,
        name: "m_div",
        arity: 4,
        deprecated: true,
    },
    Opcode {
        num: 31,
        name: "int_div",
        arity: 4,
        deprecated: true,
    },
    Opcode {
        num: 32,
        name: "int_rem",
        arity: 4,
        deprecated: true,
    },
    Opcode {
        num: 33,
        name: "int_band",
        arity: 4,
        deprecated: true,
    },
    Opcode {
        num: 34,
        name: "int_bor",
        arity: 4,
        deprecated: true,
    },
    Opcode {
        num: 35,
        name: "int_bxor",
        arity: 4,
        deprecated: true,
    },
    Opcode {
        num: 36,
        name: "int_bsl",
        arity: 4,
        deprecated: true,
    },
    Opcode {
        num: 37,
        name: "int_bsr",
        arity: 4,
        deprecated: true,
    },
    Opcode {
        num: 38,
        name: "int_bnot",
        arity: 3,
        deprecated: true,
    },
    Opcode {
        num: 39,
        name: "is_lt",
        arity: 3,
        deprecated: false,
    },
    Opcode {
        num: 40,
        name: "is_ge",
        arity: 3,
        deprecated: false,
    },
    Opcode {
        num: 41,
        name: "is_eq",
        arity: 3,
        deprecated: false,
    },
    Opcode {
        num: 42,
        name: "is_ne",
        arity: 3,
        deprecated: false,
    },
    Opcode {
        num: 43,
        name: "is_eq_exact",
        arity: 3,
        deprecated: false,
    },
    Opcode {
        num: 44,
        name: "is_ne_exact",
        arity: 3,
        deprecated: false,
    },
    Opcode {
        num: 45,
        name: "is_integer",
        arity: 2,
        deprecated: false,
    },
    Opcode {
        num: 46,
        name: "is_float",
        arity: 2,
        deprecated: false,
    },
    Opcode {
        num: 47,
        name: "is_number",
        arity: 2,
        deprecated: false,
    },
    Opcode {
        num: 48,
        name: "is_atom",
        arity: 2,
        deprecated: false,
    },
    Opcode {
        num: 49,
        name: "is_pid",
        arity: 2,
        deprecated: false,
    },
    Opcode {
        num: 50,
        name: "is_reference",
        arity: 2,
        deprecated: false,
    },
    Opcode {
        num: 51,
        name: "is_port",
        arity: 2,
        deprecated: false,
    },
    Opcode {
        num: 52,
        name: "is_nil",
        arity: 2,
        deprecated: false,
    },
    Opcode {
        num: 53,
        name: "is_binary",
        arity: 2,
        deprecated: false,
    },
    Opcode {
        num: 54,
        name: "is_constant",
        arity: 2,
        deprecated: true,
    },
    Opcode {
        num: 55,
        name: "is_list",
        arity: 2,
        deprecated: false,
    },
    Opcode {
        num: 56,
        name: "is_nonempty_list",
        arity: 2,
        deprecated: false,
    },
    Opcode {
        num: 57,
        name: "is_tuple",
        arity: 2,
        deprecated: false,
    },
    Opcode {
        num: 58,
        name: "test_arity",
        arity: 3,
        deprecated: false,
    },
    Opcode {
        num: 59,
        name: "select_val",
        arity: 3,
        deprecated: false,
    },
    Opcode {
        num: 60,
        name: "select_tuple_arity",
        arity: 3,
        deprecated: false,
    },
    Opcode {
        num: 61,
        name: "jump",
        arity: 1,
        deprecated: false,
    },
    Opcode {
        num: 62,
        name: "catch",
        arity: 2,
        deprecated: false,
    },
    Opcode {
        num: 63,
        name: "catch_end",
        arity: 1,
        deprecated: false,
    },
    Opcode {
        num: 64,
        name: "move",
        arity: 2,
        deprecated: false,
    },
    Opcode {
        num: 65,
        name: "get_list",
        arity: 3,
        deprecated: false,
    },
    Opcode {
        num: 66,
        name: "get_tuple_element",
        arity: 3,
        deprecated: false,
    },
    Opcode {
        num: 67,
        name: "set_tuple_element",
        arity: 3,
        deprecated: false,
    },
    Opcode {
        num: 68,
        name: "put_string",
        arity: 3,
        deprecated: true,
    },
    Opcode {
        num: 69,
        name: "put_list",
        arity: 3,
        deprecated: false,
    },
    Opcode {
        num: 70,
        name: "put_tuple",
        arity: 2,
        deprecated: true,
    },
    Opcode {
        num: 71,
        name: "put",
        arity: 1,
        deprecated: true,
    },
    Opcode {
        num: 72,
        name: "badmatch",
        arity: 1,
        deprecated: false,
    },
    Opcode {
        num: 73,
        name: "if_end",
        arity: 0,
        deprecated: false,
    },
    Opcode {
        num: 74,
        name: "case_end",
        arity: 1,
        deprecated: false,
    },
    Opcode {
        num: 75,
        name: "call_fun",
        arity: 1,
        deprecated: false,
    },
    Opcode {
        num: 76,
        name: "make_fun",
        arity: 3,
        deprecated: true,
    },
    Opcode {
        num: 77,
        name: "is_function",
        arity: 2,
        deprecated: false,
    },
    Opcode {
        num: 78,
        name: "call_ext_only",
        arity: 2,
        deprecated: false,
    },
    Opcode {
        num: 79,
        name: "bs_start_match",
        arity: 2,
        deprecated: true,
    },
    Opcode {
        num: 80,
        name: "bs_get_integer",
        arity: 5,
        deprecated: true,
    },
    Opcode {
        num: 81,
        name: "bs_get_float",
        arity: 5,
        deprecated: true,
    },
    Opcode {
        num: 82,
        name: "bs_get_binary",
        arity: 5,
        deprecated: true,
    },
    Opcode {
        num: 83,
        name: "bs_skip_bits",
        arity: 4,
        deprecated: true,
    },
    Opcode {
        num: 84,
        name: "bs_test_tail",
        arity: 2,
        deprecated: true,
    },
    Opcode {
        num: 85,
        name: "bs_save",
        arity: 1,
        deprecated: true,
    },
    Opcode {
        num: 86,
        name: "bs_restore",
        arity: 1,
        deprecated: true,
    },
    Opcode {
        num: 87,
        name: "bs_init",
        arity: 2,
        deprecated: true,
    },
    Opcode {
        num: 88,
        name: "bs_final",
        arity: 2,
        deprecated: true,
    },
    Opcode {
        num: 89,
        name: "bs_put_integer",
        arity: 5,
        deprecated: true,
    },
    Opcode {
        num: 90,
        name: "bs_put_binary",
        arity: 5,
        deprecated: true,
    },
    Opcode {
        num: 91,
        name: "bs_put_float",
        arity: 5,
        deprecated: true,
    },
    Opcode {
        num: 92,
        name: "bs_put_string",
        arity: 2,
        deprecated: true,
    },
    Opcode {
        num: 93,
        name: "bs_need_buf",
        arity: 1,
        deprecated: true,
    },
    Opcode {
        num: 94,
        name: "fclearerror",
        arity: 0,
        deprecated: true,
    },
    Opcode {
        num: 95,
        name: "fcheckerror",
        arity: 1,
        deprecated: true,
    },
    Opcode {
        num: 96,
        name: "fmove",
        arity: 2,
        deprecated: false,
    },
    Opcode {
        num: 97,
        name: "fconv",
        arity: 2,
        deprecated: false,
    },
    Opcode {
        num: 98,
        name: "fadd",
        arity: 4,
        deprecated: false,
    },
    Opcode {
        num: 99,
        name: "fsub",
        arity: 4,
        deprecated: false,
    },
    Opcode {
        num: 100,
        name: "fmul",
        arity: 4,
        deprecated: false,
    },
    Opcode {
        num: 101,
        name: "fdiv",
        arity: 4,
        deprecated: false,
    },
    Opcode {
        num: 102,
        name: "fnegate",
        arity: 3,
        deprecated: false,
    },
    Opcode {
        num: 103,
        name: "make_fun2",
        arity: 1,
        deprecated: true,
    },
    Opcode {
        num: 104,
        name: "try",
        arity: 2,
        deprecated: false,
    },
    Opcode {
        num: 105,
        name: "try_end",
        arity: 1,
        deprecated: false,
    },
    Opcode {
        num: 106,
        name: "try_case",
        arity: 1,
        deprecated: false,
    },
    Opcode {
        num: 107,
        name: "try_case_end",
        arity: 1,
        deprecated: false,
    },
    Opcode {
        num: 108,
        name: "raise",
        arity: 2,
        deprecated: false,
    },
    Opcode {
        num: 109,
        name: "bs_init2",
        arity: 6,
        deprecated: true,
    },
    Opcode {
        num: 110,
        name: "bs_bits_to_bytes",
        arity: 3,
        deprecated: true,
    },
    Opcode {
        num: 111,
        name: "bs_add",
        arity: 5,
        deprecated: true,
    },
    Opcode {
        num: 112,
        name: "apply",
        arity: 1,
        deprecated: false,
    },
    Opcode {
        num: 113,
        name: "apply_last",
        arity: 2,
        deprecated: false,
    },
    Opcode {
        num: 114,
        name: "is_boolean",
        arity: 2,
        deprecated: false,
    },
    Opcode {
        num: 115,
        name: "is_function2",
        arity: 3,
        deprecated: false,
    },
    Opcode {
        num: 116,
        name: "bs_start_match2",
        arity: 5,
        deprecated: true,
    },
    Opcode {
        num: 117,
        name: "bs_get_integer2",
        arity: 7,
        deprecated: false,
    },
    Opcode {
        num: 118,
        name: "bs_get_float2",
        arity: 7,
        deprecated: false,
    },
    Opcode {
        num: 119,
        name: "bs_get_binary2",
        arity: 7,
        deprecated: false,
    },
    Opcode {
        num: 120,
        name: "bs_skip_bits2",
        arity: 5,
        deprecated: false,
    },
    Opcode {
        num: 121,
        name: "bs_test_tail2",
        arity: 3,
        deprecated: false,
    },
    Opcode {
        num: 122,
        name: "bs_save2",
        arity: 2,
        deprecated: true,
    },
    Opcode {
        num: 123,
        name: "bs_restore2",
        arity: 2,
        deprecated: true,
    },
    Opcode {
        num: 124,
        name: "gc_bif1",
        arity: 5,
        deprecated: false,
    },
    Opcode {
        num: 125,
        name: "gc_bif2",
        arity: 6,
        deprecated: false,
    },
    Opcode {
        num: 126,
        name: "bs_final2",
        arity: 2,
        deprecated: true,
    },
    Opcode {
        num: 127,
        name: "bs_bits_to_bytes2",
        arity: 2,
        deprecated: true,
    },
    Opcode {
        num: 128,
        name: "put_literal",
        arity: 2,
        deprecated: true,
    },
    Opcode {
        num: 129,
        name: "is_bitstr",
        arity: 2,
        deprecated: false,
    },
    Opcode {
        num: 130,
        name: "bs_context_to_binary",
        arity: 1,
        deprecated: true,
    },
    Opcode {
        num: 131,
        name: "bs_test_unit",
        arity: 3,
        deprecated: true,
    },
    Opcode {
        num: 132,
        name: "bs_match_string",
        arity: 4,
        deprecated: false,
    },
    Opcode {
        num: 133,
        name: "bs_init_writable",
        arity: 0,
        deprecated: false,
    },
    Opcode {
        num: 134,
        name: "bs_append",
        arity: 8,
        deprecated: true,
    },
    Opcode {
        num: 135,
        name: "bs_private_append",
        arity: 6,
        deprecated: true,
    },
    Opcode {
        num: 136,
        name: "trim",
        arity: 2,
        deprecated: false,
    },
    Opcode {
        num: 137,
        name: "bs_init_bits",
        arity: 6,
        deprecated: true,
    },
    Opcode {
        num: 138,
        name: "bs_get_utf8",
        arity: 5,
        deprecated: false,
    },
    Opcode {
        num: 139,
        name: "bs_skip_utf8",
        arity: 4,
        deprecated: false,
    },
    Opcode {
        num: 140,
        name: "bs_get_utf16",
        arity: 5,
        deprecated: false,
    },
    Opcode {
        num: 141,
        name: "bs_skip_utf16",
        arity: 4,
        deprecated: false,
    },
    Opcode {
        num: 142,
        name: "bs_get_utf32",
        arity: 5,
        deprecated: false,
    },
    Opcode {
        num: 143,
        name: "bs_skip_utf32",
        arity: 4,
        deprecated: false,
    },
    Opcode {
        num: 144,
        name: "bs_utf8_size",
        arity: 3,
        deprecated: true,
    },
    Opcode {
        num: 145,
        name: "bs_put_utf8",
        arity: 3,
        deprecated: true,
    },
    Opcode {
        num: 146,
        name: "bs_utf16_size",
        arity: 3,
        deprecated: true,
    },
    Opcode {
        num: 147,
        name: "bs_put_utf16",
        arity: 3,
        deprecated: true,
    },
    Opcode {
        num: 148,
        name: "bs_put_utf32",
        arity: 3,
        deprecated: true,
    },
    Opcode {
        num: 149,
        name: "on_load",
        arity: 0,
        deprecated: false,
    },
    Opcode {
        num: 150,
        name: "recv_mark",
        arity: 1,
        deprecated: true,
    },
    Opcode {
        num: 151,
        name: "recv_set",
        arity: 1,
        deprecated: true,
    },
    Opcode {
        num: 152,
        name: "gc_bif3",
        arity: 7,
        deprecated: false,
    },
    Opcode {
        num: 153,
        name: "line",
        arity: 1,
        deprecated: false,
    },
    Opcode {
        num: 154,
        name: "put_map_assoc",
        arity: 5,
        deprecated: false,
    },
    Opcode {
        num: 155,
        name: "put_map_exact",
        arity: 5,
        deprecated: false,
    },
    Opcode {
        num: 156,
        name: "is_map",
        arity: 2,
        deprecated: false,
    },
    Opcode {
        num: 157,
        name: "has_map_fields",
        arity: 3,
        deprecated: false,
    },
    Opcode {
        num: 158,
        name: "get_map_elements",
        arity: 3,
        deprecated: false,
    },
    Opcode {
        num: 159,
        name: "is_tagged_tuple",
        arity: 4,
        deprecated: false,
    },
    Opcode {
        num: 160,
        name: "build_stacktrace",
        arity: 0,
        deprecated: false,
    },
    Opcode {
        num: 161,
        name: "raw_raise",
        arity: 0,
        deprecated: false,
    },
    Opcode {
        num: 162,
        name: "get_hd",
        arity: 2,
        deprecated: false,
    },
    Opcode {
        num: 163,
        name: "get_tl",
        arity: 2,
        deprecated: false,
    },
    Opcode {
        num: 164,
        name: "put_tuple2",
        arity: 2,
        deprecated: false,
    },
    Opcode {
        num: 165,
        name: "bs_get_tail",
        arity: 3,
        deprecated: false,
    },
    Opcode {
        num: 166,
        name: "bs_start_match3",
        arity: 4,
        deprecated: false,
    },
    Opcode {
        num: 167,
        name: "bs_get_position",
        arity: 3,
        deprecated: false,
    },
    Opcode {
        num: 168,
        name: "bs_set_position",
        arity: 2,
        deprecated: false,
    },
    Opcode {
        num: 169,
        name: "swap",
        arity: 2,
        deprecated: false,
    },
    Opcode {
        num: 170,
        name: "bs_start_match4",
        arity: 4,
        deprecated: false,
    },
    Opcode {
        num: 171,
        name: "make_fun3",
        arity: 3,
        deprecated: false,
    },
    Opcode {
        num: 172,
        name: "init_yregs",
        arity: 1,
        deprecated: false,
    },
    Opcode {
        num: 173,
        name: "recv_marker_bind",
        arity: 2,
        deprecated: false,
    },
    Opcode {
        num: 174,
        name: "recv_marker_clear",
        arity: 1,
        deprecated: false,
    },
    Opcode {
        num: 175,
        name: "recv_marker_reserve",
        arity: 1,
        deprecated: false,
    },
    Opcode {
        num: 176,
        name: "recv_marker_use",
        arity: 1,
        deprecated: false,
    },
    Opcode {
        num: 177,
        name: "bs_create_bin",
        arity: 6,
        deprecated: false,
    },
    Opcode {
        num: 178,
        name: "call_fun2",
        arity: 3,
        deprecated: false,
    },
    Opcode {
        num: 179,
        name: "nif_start",
        arity: 0,
        deprecated: false,
    },
    Opcode {
        num: 180,
        name: "badrecord",
        arity: 1,
        deprecated: false,
    },
    Opcode {
        num: 181,
        name: "update_record",
        arity: 5,
        deprecated: false,
    },
    Opcode {
        num: 182,
        name: "bs_match",
        arity: 3,
        deprecated: false,
    },
    Opcode {
        num: 183,
        name: "executable_line",
        arity: 2,
        deprecated: false,
    },
    Opcode {
        num: 184,
        name: "debug_line",
        arity: 4,
        deprecated: false,
    },
    Opcode {
        num: 185,
        name: "bif3",
        arity: 6,
        deprecated: false,
    },
    Opcode {
        num: 186,
        name: "is_any_native_record",
        arity: 2,
        deprecated: false,
    },
    Opcode {
        num: 187,
        name: "is_native_record",
        arity: 4,
        deprecated: false,
    },
    Opcode {
        num: 188,
        name: "get_record_elements",
        arity: 3,
        deprecated: false,
    },
    Opcode {
        num: 189,
        name: "put_record",
        arity: 6,
        deprecated: false,
    },
    Opcode {
        num: 190,
        name: "is_record_accessible",
        arity: 3,
        deprecated: false,
    },
    Opcode {
        num: 191,
        name: "get_record_field",
        arity: 5,
        deprecated: false,
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_is_dense_and_self_consistent() {
        for (i, op) in OPCODES.iter().enumerate() {
            assert_eq!(op.num as usize, i + 1, "opcode table must be 1-based dense");
        }
    }

    #[test]
    fn lookup_rejects_zero_and_out_of_range() {
        assert!(lookup(0).is_none());
        assert!(lookup(192).is_none());
    }

    #[test]
    fn lookup_returns_known_opcodes() {
        // Names and arities cross-checked against the pinned OTP's
        // `beam_opcodes:opname/1` (generated from the same genop.tab).
        assert_eq!(lookup(1).unwrap().name, "label");
        assert_eq!(lookup(2).unwrap().name, "func_info");
        assert_eq!(lookup(184).unwrap().name, "debug_line");
        assert_eq!(lookup(185).unwrap().name, "bif3");
        assert_eq!(lookup(191).unwrap().name, "get_record_field");
        assert!(
            lookup(14).unwrap().deprecated,
            "allocate_zero is deprecated"
        );
    }

    #[test]
    fn lookup_returns_reference_arities() {
        let expected = [
            (1, "label", 1),
            (2, "func_info", 3),
            (3, "int_code_end", 0),
            (4, "call", 2),
            (12, "allocate", 2),
            (18, "deallocate", 1),
            (64, "move", 2),
            (191, "get_record_field", 5),
        ];
        for (num, name, arity) in expected {
            let op = lookup(num).expect("reference opcode");
            assert_eq!((op.name, op.arity), (name, arity));
        }
    }
}
