//! Differential coverage for the modern socket's kernel option table.
//!
//! OTP keeps its plain socket options in one declarative table
//! (`optLevelSocket`, `optLevelIP`, `optLevelIPV6`, `optLevelTCP`,
//! `optLevelUDP` in `erts/emulator/nifs/common/prim_socket_nif.c`), each row
//! naming a `setsockopt(2)` level and number plus one of four value codecs:
//! `bool_opt`, `int_opt`, `uint_opt`, and `str_opt`. DREAM now does the same,
//! which is what this locks: not just that each option works, but that the
//! *shapes* agree, since the codec decides what a rejection looks like.
//!
//! The four codecs are exercised on their rejections as well as their
//! round-trips, because that is where they differ from each other. A boolean
//! takes only the atoms `true` and `false`, so `1` is `{invalid, value}` and
//! not truthiness; `{socket, debug}` is an *integer* option despite its name;
//! `{tcp, user_timeout}` is the one unsigned option, so `-1` is refused where
//! a signed option would take it; and a string reads back NUL-padded to the
//! length the kernel reported, with `{tcp, congestion}` dropping one trailing
//! NUL and `{socket, bindtodevice}` dropping none.
//!
//! Options the host refuses are included on purpose. `{ip, hdrincl}` on a
//! datagram socket, `{socket, sndlowat}` on Linux, and `{ip, transparent}`
//! without `CAP_NET_ADMIN` all fail, and both engines must fail the same way,
//! with the kernel's errno rather than a structured error. `{ip, mtu}` is the
//! opposite case: it has a getter and no setter in OTP's table, so a write is
//! `{invalid, {socket_option, _}}` before any syscall.
//!
//! `{socket, bindtodevice}` is written twice deliberately. Linux tests
//! `CAP_NET_RAW` only when the socket is *already* bound to a device
//! (`sock_bindtoindex_locked`), so an unprivileged process gets `ok` then
//! `eperm`, and that pair is stable rather than flaky.
//!
//! Two shapes are deliberately absent. A *binary* value for a string option
//! has no stable oracle: OTP measures it with `esock_strnlen(bin.data, max-1)`
//! and never reads `bin.size`, so the length depends on the bytes after the
//! binary (recorded in the upstream registers). And `{socket, peek_off}` is
//! served but reported unsupported by `prim_socket.erl` on every host, so it
//! appears here through `setopt`/`getopt` and not through the capability
//! query, which `dream_socket_module_diff` owns.
//!
//! Both engines execute the same committed BEAM probe compiled by pinned OTP.

#[allow(unused_imports)]
use crate::support;

use support::{
    assert_result_lines_match, otp_root, result_lines, run_dream_escript, run_otp_escript, tempdir,
};

#[test]
fn dream_socket_option_table_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("socket-option-table");
    let script = dir.join("driver.escript");
    // Both engines load this exact pinned BEAM body without compiling source.
    let mut bytes = b"#!/usr/bin/env escript\n%%\n%%! -noshell +S 2\n".to_vec();
    bytes.extend_from_slice(dreamvm_test_support::fixtures::fixture_bytes(
        "dream_socket_option_table_probe",
    ));
    std::fs::write(&script, bytes).expect("write compiled option table driver");

    let otp = run_otp_escript(&otp_root, &script, &[]);
    let dream = run_dream_escript(&otp_root, &script, &[]);
    let otp_lines = result_lines(&otp);
    let dream_lines = result_lines(&dream);
    assert_eq!(otp_lines.len(), 21, "OTP probe did not complete:\n{otp}");
    assert!(
        otp_lines.iter().any(|line| line
            == "native_roundtrips|{ok,{ok,1},ok,{ok,false},ok,{ok,true},{ok,true},ok,{ok,1}}"),
        "OTP native value codecs did not roundtrip:\n{otp}"
    );
    let numeric_result = if cfg!(target_os = "linux") {
        "native_numeric_route|{ok,{ok,1}}"
    } else {
        "native_numeric_route|{skip,unsupported_platform}"
    };
    assert!(
        otp_lines.iter().any(|line| line == numeric_result),
        "OTP native numeric route did not match the platform contract:\n{otp}"
    );
    assert!(
        otp_lines.iter().any(|line| line
            == "native_rejects|{{error,{invalid,value}},{error,{invalid,{value_spec,bogus}}},{error,{invalid,{value_spec,[]}}}}"),
        "OTP native rejection shapes changed:\n{otp}"
    );
    assert_result_lines_match(
        &dream_lines,
        &otp_lines,
        &dream,
        "modern socket kernel option table",
    );
}
