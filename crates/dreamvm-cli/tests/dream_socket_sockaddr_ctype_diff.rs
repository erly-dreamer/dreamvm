//! Differential coverage for `sockaddr()` validation and `socket:info/1`'s
//! `ctype`.
//!
//! ## Address validation
//!
//! `prim_socket.erl` encodes an address in Erlang before the NIF sees it, and
//! rejects it in two distinct places that report differently:
//!
//! * `enc_sockaddr/1` **throws** for a map with no `family` key, and
//!   `merge_sockaddr/2` throws for a map carrying a key the family's defaults
//!   (`?ESOCK_SOCKADDR_*_DEFAULTS`) do not define. Each `prim_socket` entry
//!   point catches that throw and answers with the reason unchanged, so
//!   `bind`, `connect`, `sendto`, and `sendmsg` all report the same term.
//!   `sendmmsg/4` is the exception: its `catch` guards only the flag encoding
//!   in its `try` expression, not the `of` body that encodes the messages, so
//!   the throw reaches the caller. A *non-map* address is `erlang:error`, not
//!   a throw, so it propagates everywhere.
//! * The NIF's own `{invalid, sockaddr}`, for an address that encoded but the
//!   host cannot use, is rendered by each entry point in its own shape:
//!   `{sockaddr, Map}` for `bind` and `sendto`, `{msg, addr, #{addr => Map}}`
//!   for `sendmsg`.
//!
//! DREAM intercepts the public entry points ahead of `enc_sockaddr`, so it
//! reproduces both halves and the split between them. It had neither: a map
//! with no `family` was read as IPv4, and IPv4 and IPv6 took any key at all,
//! so `socket:bind(S, {1,2,3})` returned `ok` after binding `0.0.0.0:0`.
//!
//! Two rows are deliberately absent from the oracle. A well-formed *native*
//! (`#{family => 2, ...}`) or `unspec` address reaches the host as a raw
//! `struct sockaddr` on OTP and this host models neither, so it stays a
//! structured `invalid` where OTP reports the host's `einval`; and
//! `connect`'s malformed-*address* row is an upstream defect (`nif_connect`
//! connects with the address a failed decode left behind), recorded in the
//! upstream registers rather than matched. Their key-validation rows *are*
//! here, because those fail before either difference is reached.
//!
//! ## `ctype`
//!
//! `esock_socket_info_ctype` reads `descP->origFD` and `descP->closeOnClose`:
//! `normal` for a socket the emulator created, `{fromfd, OrigFD}` for an
//! adoption that duplicated the caller's descriptor (`socket:open/1,2`
//! duplicates unless told otherwise), and a bare `fromfd` for one that did
//! not. DREAM answered `normal` for all three. `close` clears neither field,
//! so a closed adopted socket still reports its origin.
//! Nodup also preserves descriptor lifetime: closing the adopted handle leaves
//! the original usable, while closing the original makes endpoint and receive
//! syscalls on the adopted handle report `ebadf`.
//!
//! Maps are canonicalised before printing: DREAM orders map keys by term and
//! OTP by atom-table index, which is an ordering difference in the *printer*,
//! not in the values under test.
//!
//! Both engines execute the same committed BEAM probe compiled by pinned OTP.

mod support;

use support::{
    assert_result_lines_match, otp_root, result_lines, run_dream_escript, run_otp_escript, tempdir,
};

#[test]
fn dream_socket_sockaddr_validation_and_ctype_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("socket-sockaddr-ctype");
    let script = dir.join("driver.escript");
    // OTP escript's beam body format: header followed by the committed module.
    // Both engines load these exact bytes without invoking a source compiler.
    let mut bytes = b"#!/usr/bin/env escript\n%%\n%%! -noshell +S 2\n".to_vec();
    bytes.extend_from_slice(dreamvm_test_fixtures::fixture_bytes(
        "dream_socket_sockaddr_ctype_probe",
    ));
    std::fs::write(&script, bytes).expect("write compiled sockaddr and ctype driver");

    let otp = run_otp_escript(&otp_root, &script, &[]);
    let dream = run_dream_escript(&otp_root, &script, &[]);
    let otp_lines = result_lines(&otp);
    let dream_lines = result_lines(&dream);
    assert_eq!(otp_lines.len(), 39, "OTP probe did not complete:\n{otp}");
    assert!(otp_lines.iter().any(|line| line == "sendto_udp_delivery|{ok,true}"),
        "OTP UDP delivery probe changed:\n{otp}");
    let native = if cfg!(target_os = "linux") {
        "sendto_native_delivery|{ok,true}"
    } else {
        "sendto_native_delivery|{skip,non_linux}"
    };
    assert!(otp_lines.iter().any(|line| line == native),
        "OTP native sockaddr delivery probe changed:\n{otp}");
    assert!(
        otp_lines.iter().any(|line| line ==
            "ctype_fromfd_nodup|{fromfd,original_survives_close,{error,ebadf},{error,ebadf}}"),
        "OTP nodup descriptor lifetime probe changed:\n{otp}"
    );
    assert_result_lines_match(
        &dream_lines,
        &otp_lines,
        &dream,
        "modern socket sockaddr validation and info/1 ctype",
    );
}
