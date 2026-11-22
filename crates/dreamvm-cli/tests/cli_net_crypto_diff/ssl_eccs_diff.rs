//! Cross-implementation differential: `ssl:eccs/1` rejection semantics.
//!
//! `ssl:eccs/1` is a pure capability-introspection function, but its *failure*
//! mode is what callers branch on. OTP raises -- it never returns an error
//! tuple:
//!
//! ```erlang
//! eccs('tlsv1.3') -> erlang:error({badarg, not_sup_in, 'tlsv1.3'});
//! eccs(Other)     -> erlang:error({badarg, Other}).
//! ```
//!
//! (`lib/ssl/src/ssl.erl`, OTP 29.0.5.)
//!
//! So `try ssl:eccs(V) catch error:{badarg, _} -> fallback end` is the idiom a
//! caller writes. A DREAM that *returns* `{error, {badarg, not_sup_in,
//! 'tlsv1.3'}}` as a value, or that raises `function_clause` for an unknown
//! version, sends that caller down a completely different branch.
//!
//! This battery catches `{Class, Reason}` for the three interesting arguments
//! and compares them verbatim against the pinned OTP. The accepted versions are
//! deliberately NOT compared: DREAM's curve list is an honest subset of OTP's
//! (rustls's ring provider has no brainpool / sect* curves), and that divergence
//! is documented separately. Only the rejection contract must match exactly.

#[allow(unused_imports)]
use crate::support;

use support::{
    assert_result_lines_match, executable_tempfile, otp_root, result_lines, run_dream_escript,
    run_otp_escript,
};

/// Catch and print `{Class, Reason}` for each argument OTP rejects.
///
/// `catch_of/1` prints `ok|<Value>` on a return and `<Class>|<Reason>` on a
/// raise, so a "returned a tuple" bug and a "raised the wrong class" bug are
/// both visible as a row divergence rather than collapsing into each other.
const ECCS_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    probe(tls13, 'tlsv1.3'),
    probe(sslv3, sslv3),
    probe(int, 42),
    halt(0).

probe(Tag, Arg) ->
    R = try ssl:eccs(Arg) of
            V -> {returned, V}
        catch
            Class:Reason -> {Class, Reason}
        end,
    io:format("~s|~p~n", [Tag, R]).
"#;

/// `ssl:eccs('tlsv1.3')`, `ssl:eccs(sslv3)` and `ssl:eccs(42)` must all raise
/// with the exact `{Class, Reason}` OTP raises: `error:{badarg, not_sup_in,
/// 'tlsv1.3'}` for the TLS-1.3 atom, and `error:{badarg, Arg}` carrying the
/// caller's own argument for everything else.
#[test]
#[ignore = "runs the pinned OTP escript as an oracle; run via `cargo test -- --ignored`"]
fn eccs_rejections_raise_the_same_class_and_reason_as_otp() {
    let Some(otp_root) = otp_root() else {
        eprintln!("skip: eccs_rejections_raise_the_same_class_and_reason_as_otp requires mise OTP");
        return;
    };
    let script = executable_tempfile("ssl-eccs-probe", ".escript", ECCS_PROBE);

    let otp_out = run_otp_escript(&otp_root, &script, &[]);
    let dream_out = run_dream_escript(&otp_root, &script, &[]);

    let otp_rows = result_lines(&otp_out);
    let dream_rows = result_lines(&dream_out);

    assert_eq!(
        otp_rows.len(),
        3,
        "the OTP oracle must produce one row per probed argument; got:\n{otp_out}"
    );
    assert_result_lines_match(&dream_rows, &otp_rows, &dream_out, "ssl:eccs/1 rejections");
}
