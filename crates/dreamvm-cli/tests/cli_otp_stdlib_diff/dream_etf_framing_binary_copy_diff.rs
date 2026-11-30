//! Differential: how `binary_to_term/2` frames its input and how
//! `binary:copy/2` builds long outputs, against the pinned OTP.
//!
//! `binary_to_term` decodes the first term of its input and ignores what
//! follows it, inside a compressed frame as after one: `[used]` counts the
//! whole compressed frame, or a plain term's own bytes however long the rest
//! of the input is. A `LOCAL_EXT` term whose hash does not match is refused
//! before anything in it is decoded, so it creates no atoms. `binary:copy`
//! repeats a binary that may start at a bit offset into outputs filled over
//! several scheduler turns. A process spawned on an ETF BIF runs that BIF.
//!
//! The battery runs identically under OTP escript and `dreamvm escript`; the
//! `tag|value` projection must match line for line.

#[allow(unused_imports)]
use crate::support;
use support::{otp_root, result_lines, run_dream_escript, run_otp_escript, tempdir};

const BATTERY: &str = r##"#!/usr/bin/env escript
%%! -noshell
-mode(compile).
main(_) ->
    framing(),
    spawned(),
    copies(),
    ok.

framing() ->
    Name = <<"etf_framing_compressed_tail_atom">>,
    Inner = <<119, (byte_size(Name)), Name/binary, 0>>,
    Compressed = compressed(Inner),
    emit("atom_exists_before", run(fun() -> binary_to_existing_atom(Name, utf8) end)),
    emit("compressed_inner_tail_used", run(fun() -> binary_to_term(Compressed, [used]) end)),
    emit("compressed_inner_tail", run(fun() -> binary_to_term(Compressed) end)),
    emit("compressed_outer_tail_used", run(fun() -> binary_to_term(<<Compressed/binary, 5, 6>>, [used]) end)),
    emit("compressed_frame_size", byte_size(Compressed)),
    Safe = compressed(<<97, 1, 100, 0, 3, "zqv">>),
    emit("compressed_safe_unread_atom", run(fun() -> binary_to_term(Safe, [safe, used]) end)),
    emit("compressed_short_declared",
         run(fun() -> <<131, 80, _:32, Z/binary>> = Compressed,
                      binary_to_term(<<131, 80, 2:32, Z/binary>>) end)),
    <<131, Local/binary>> = term_to_binary({one, <<"abcdefghij">>}, [local]),
    LocalFrame = compressed(<<Local/binary, 0>>),
    emit("local_compressed_tail_used", run(fun() -> binary_to_term(<<LocalFrame/binary, 9>>, [used]) end)),
    emit("local_compressed_frame_size", byte_size(LocalFrame)),
    emit("local_tail_used", run(fun() -> binary_to_term(<<131, Local/binary, 1, 2>>, [used]) end)),
    Fresh = <<"etf_framing_bad_hash_atom">>,
    <<131, 121, Hash:32, _/binary>> = term_to_binary(ok, [local]),
    BadHash = <<131, 121, (Hash bxor 1):32, 119, (byte_size(Fresh)), Fresh/binary>>,
    emit("local_bad_hash", run(fun() -> binary_to_term(BadHash) end)),
    emit("local_bad_hash_atom", run(fun() -> binary_to_existing_atom(Fresh, utf8) end)),
    emit("plain_long_suffix_used",
         run(fun() -> binary_to_term(<<131, 97, 7, 0:(65 bsl 20)/unit:8>>, [used]) end)).

%% A process spawned on an ETF BIF runs the BIF and exits normally.
spawned() ->
    [emit("spawn_" ++ atom_to_list(F) ++ "_" ++ integer_to_list(length(A)), exit_reason(F, A))
     || {F, A} <- [{term_to_binary, [a]}, {term_to_binary, [a, [compressed]]},
                   {term_to_iovec, [a]}, {binary_to_term, [<<131, 97, 1>>]},
                   {binary_to_term, [<<131, 97, 1>>, [used]]}, {external_size, [a]}]].

exit_reason(F, A) ->
    {Pid, Ref} = spawn_monitor(erlang, F, A),
    receive {'DOWN', Ref, process, Pid, Why} -> Why end.

compressed(Inner) ->
    <<131, 80, (byte_size(Inner)):32, (zlib:compress(Inner))/binary>>.

copies() ->
    Shifted = shifted(<<"abc">>),
    Long = binary:copy(Shifted, 1000000),
    emit("copy_shifted_long", {byte_size(Long), crypto:hash(sha256, Long)}),
    emit("copy_shifted_short", binary:copy(Shifted, 3)),
    emit("copy_byte_huge_size", byte_size(binary:copy(<<0>>, 1 bsl 24))),
    emit("copy_shifted_zero", binary:copy(shifted(binary:copy(<<"x">>, 8 bsl 20)), 0)),
    emit("copy_bitstring", run(fun() -> binary:copy(<<1:3>>, 2) end)),
    emit("copy_negative", run(fun() -> binary:copy(<<1>>, -1) end)).

shifted(Bin) ->
    <<_:3, Rest/binary>> = id(<<0:3, Bin/binary>>),
    Rest.

id(X) -> X.

run(F) ->
    try F() catch Class:Reason -> {Class, Reason} end.

emit(Tag, Term) -> io:format("~s|~0p~n", [Tag, Term]).
"##;

/// `binary_to_term/2` framing and `binary:copy/2` outputs match OTP.
#[test]
fn dream_etf_framing_and_binary_copy_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("etf_framing");
    let script = dir.join("etf_framing_battery.escript");
    std::fs::write(&script, BATTERY).expect("write ETF framing battery");

    let otp = result_lines(&run_otp_escript(&otp_root, &script, &[]));
    assert!(
        otp.iter()
            .any(|l| l.starts_with("compressed_inner_tail_used|{etf_framing"))
            && otp.iter().any(|l| l == "plain_long_suffix_used|{7,3}")
            && otp.iter().any(|l| l == "copy_byte_huge_size|16777216")
            && otp.iter().any(|l| l == "spawn_external_size_1|normal"),
        "pinned OTP battery did not run cleanly:\n{}",
        otp.join("\n")
    );
    let dream = result_lines(&run_dream_escript(&otp_root, &script, &[]));
    assert_eq!(
        dream, otp,
        "DREAM binary_to_term framing or binary:copy diverged from pinned OTP"
    );
}
