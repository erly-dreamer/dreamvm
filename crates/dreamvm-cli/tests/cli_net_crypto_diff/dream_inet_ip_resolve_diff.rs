//! `inet:ip/1` and the native resolver it reaches through
//! `inet_gethost_native` answer like the pinned OTP: an unknown host is
//! `{error, nxdomain}` instead of a caller waiting forever, and numeric and
//! `localhost` lookups resolve. The resolver needs `init:get_argument(bindir)`
//! to find its `inet_gethost` port program, as OTP's `erl` script provides.

#[allow(unused_imports)]
use crate::support;

#[test]
fn inet_ip_resolves_like_otp() {
    let Some(otp_root) = support::otp_root() else {
        return;
    };
    let code_dir = support::tempdir("inet-ip-resolve");
    support::assert_erl_eval_matches_otp(
        "inet:ip/1 and the native resolver",
        &otp_root,
        &code_dir,
        &[],
        "{ok, [BinDir]} = init:get_argument(bindir), \
         io:format(\"bindir_is_dir -> ~p~n\", [filelib:is_dir(BinDir)]), \
         io:format(\"missing -> ~p~n\", [inet:ip(\"no.such.host.invalid\")]), \
         io:format(\"numeric -> ~p~n\", [inet:ip(\"127.0.0.1\")]), \
         io:format(\"tuple -> ~p~n\", [inet:ip({127, 0, 0, 1})]), \
         io:format(\"localhost -> ~p~n\", [inet:ip(\"localhost\")]), \
         io:format(\"by_addr -> ~p~n\", [element(1, inet:gethostbyaddr(\"127.0.0.1\"))]), \
         halt().",
        &[],
        6,
    );
}
