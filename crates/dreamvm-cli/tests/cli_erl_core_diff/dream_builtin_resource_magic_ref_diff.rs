//! Verification of built-in NIF resource references against pinned OTP.
//!
//! The class check (`is_reference/1 == true`) is shared across the built-in
//! NIF resource emulations `zlib`, `crypto`, and `prim_buffer`. The textual
//! `#Ref<...>` formatting, the same-VM ETF round-trip, and reuse through the
//! decoded reference are exercised on the zlib reference only, one row each.

#[allow(unused_imports)]
use crate::support;

use support::{
    assert_result_lines_match, otp_root, result_lines, run_dream_escript, run_otp_escript,
};

const DRIVER: &str = r##"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    %% 1. is_reference(zlib:open()) == true
    ZlibRef = zlib:open(),
    io:format("zlib_is_ref|~p~n", [is_reference(ZlibRef)]),

    %% 2. is_reference(crypto:hash_init(sha256)) == true
    CryptoRef = crypto:hash_init(sha256),
    io:format("crypto_is_ref|~p~n", [is_reference(CryptoRef)]),

    %% 3. is_reference(prim_buffer:new()) == true
    BufferRef = prim_buffer:new(),
    io:format("prim_buffer_is_ref|~p~n", [is_reference(BufferRef)]),

    %% 4. lists:prefix("#Ref<", erlang:ref_to_list(zlib:open())) == true
    ZlibRefList = erlang:ref_to_list(zlib:open()),
    io:format("zlib_ref_prefix|~p~n", [lists:prefix("#Ref<", ZlibRefList)]),

    %% 5. Z = zlib:open(), Z2 = binary_to_term(term_to_binary(Z)), Z2 =:= Z and zlib:deflateInit(Z2)
    Z = zlib:open(),
    ZBin = term_to_binary(Z),
    Z2 = binary_to_term(ZBin),
    io:format("zlib_etf_equal|~p~n", [Z2 =:= Z]),
    DeflateInitResult = zlib:deflateInit(Z2),
    io:format("zlib_deflate_init|~p~n", [DeflateInitResult]),
    ok = zlib:close(Z2),
    ok = zlib:close(ZlibRef).
"##;

#[test]
fn builtin_resource_magic_references_match_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = support::executable_tempfile("builtin-resource-magic-ref", ".escript", DRIVER);
    let otp = run_otp_escript(&otp_root, &script, &[]);
    let dream = run_dream_escript(&otp_root, &script, &[]);
    let expected = result_lines(&otp);
    assert_eq!(
        expected,
        [
            "zlib_is_ref|true",
            "crypto_is_ref|true",
            "prim_buffer_is_ref|true",
            "zlib_ref_prefix|true",
            "zlib_etf_equal|true",
            "zlib_deflate_init|ok",
        ],
        "OTP builtin resource magic ref oracle changed: {otp}"
    );
    let actual = result_lines(&dream);
    assert_result_lines_match(
        &actual,
        &expected,
        &dream,
        "builtin resource magic ref parity",
    );
}
