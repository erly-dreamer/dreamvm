//! Differential coverage for the modern socket's structured `{ip, _}` options.
//!
//! Ten IPv4 options carry a value with more shape than a boolean, an integer,
//! or a string, so OTP gives each its own handler rather than a row in
//! `optLevelIP`: `add_membership`, `add_source_membership`, `block_source`,
//! `drop_membership`, `drop_source_membership`, `msfilter`, `mtu_discover`,
//! `multicast_if`, `pktoptions`, and `unblock_source`
//! (`erts/emulator/nifs/common/prim_socket_nif.c`). This locks the decoders
//! DREAM answers them with.
//!
//! The decoders are where the shapes differ, so the rejections matter as much
//! as the round-trips. A membership map that is missing a key, carries an
//! address that does not decode, or is not a map at all is
//! `{invalid, {socket_option, _, _}}` *before* any syscall, while a
//! well-formed request the kernel refuses reports its errno -- and the two are
//! easy to confuse from the outside. `esock_decode_in_addr` takes the atoms
//! `any`, `loopback`, and `broadcast` as well as a 4-tuple, which is why
//! `#{interface => any}` is a valid membership and `broadcast` reaches
//! `setsockopt(2)` and fails there rather than failing to decode.
//!
//! Four of the ten are set-only in OTP's table and one is read-only, and a
//! missing accessor is `{invalid, {socket_option, Opt}}` -- carrying no value,
//! unlike a rejected one -- so both directions are probed for every option.
//!
//! `mtu_discover` takes a known atom *or* any integer at both `ip` and `ipv6`
//! (`decode_ip_pmtudisc`, `decode_ipv6_pmtudisc`), and reads back as an atom
//! only for the modes the runtime names, which is why
//! `IP_PMTUDISC_INTERFACE` written as `4` reads back as `4`. The IPv6 level is
//! probed alongside the IPv4 one because both go through the same decoder
//! here.
//!
//! `msfilter` needs a socket that has already joined the group, otherwise the
//! kernel refuses every filter with `EINVAL`; both the joined and the unjoined
//! shapes are probed, because the unjoined one is what a caller hits first.
//!
//! `pktoptions` is `SOCK_STREAM`-only -- a datagram socket answers
//! `ENOPROTOOPT` -- and reports the ancillary data the socket's `ip` receive
//! options asked for. Its control messages render their level as the raw
//! number rather than the atom `ip`, because `esock_getopt_pktoptions` encodes
//! through `esock_encode_level`, which names only `SOL_SOCKET`, and the result
//! is not passed through `prim_socket:decode_control_messages/1` the way a
//! `recvmsg` result is.
//!
//! Maps are canonicalised before printing: DREAM orders map keys by term and
//! OTP by atom index, so the raw `~p` text differs on key order alone. `canon`
//! sorts every map into a tagged key/value list so the comparison measures the
//! values.
//!
//! Both engines execute the same committed BEAM probe compiled by pinned OTP.

#[allow(unused_imports)]
use crate::support;

use support::{
    assert_result_lines_match, otp_root, result_lines, run_dream_escript, run_otp_escript, tempdir,
};

#[test]
fn dream_socket_structured_ip_options_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("socket-ip-structured-opts");
    let script = dir.join("driver.escript");
    // Both engines load this exact pinned BEAM body without compiling source.
    let mut bytes = b"#!/usr/bin/env escript\n%%\n%%! -noshell +S 2\n".to_vec();
    bytes.extend_from_slice(dreamvm_test_support::fixtures::fixture_bytes(
        "dream_socket_ip_structured_opts_probe",
    ));
    std::fs::write(&script, bytes).expect("write compiled structured IP option driver");

    let otp = run_otp_escript(&otp_root, &script, &[]);
    let dream = run_dream_escript(&otp_root, &script, &[]);
    let otp_lines = result_lines(&otp);
    let dream_lines = result_lines(&dream);
    assert_eq!(otp_lines.len(), 17, "OTP probe did not complete:\n{otp}");
    assert_result_lines_match(
        &dream_lines,
        &otp_lines,
        &dream,
        "modern socket structured IPv4 options",
    );
}
