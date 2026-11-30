//! Large `term_to_binary/1,2`, `term_to_iovec/1`, and `binary_to_term/1` calls
//! yield cooperatively under `+S 1`, preserve balanced `out`/`in` trace pairs,
//! and produce exact OTP-equivalent bytes and round-tripped terms.

#[allow(unused_imports)]
use crate::support;

use std::process::Command;
use support::tempdir;

const MODULE: &str = "large_etf_yield_corpus";
const CORPUS: &str = r#"-module(large_etf_yield_corpus).
-export([main/0]).

main() ->
    Big = lists:seq(1, 1000000),
    Encoded = term_to_binary(Big),
    %% Each case is {Name, Codec, Summarize}: only `Codec` runs inside the
    %% observed window; `Summarize` (digest, roundtrip) runs after it.
    Cases = [
        {term_to_binary,
         fun() -> term_to_binary(Big) end,
         fun(Out) -> encoded_digest(Out, Big) end},
        {term_to_binary_opts,
         fun() -> term_to_binary(Big, [{minor_version, 1}]) end,
         fun(Out) -> encoded_digest(Out, Big) end},
        {term_to_iovec,
         fun() -> term_to_iovec(Big) end,
         fun(Out) -> encoded_digest(Out, Big) end},
        {binary_to_term,
         fun() -> binary_to_term(Encoded) end,
         fun(Term) -> {length(Term), erlang:phash2(Term), Term =:= Big} end}
    ],
    lists:foreach(
      fun({Name, Codec, Summarize}) ->
              {Digest, Balanced, SiblingRan} = run_case(Codec, Summarize),
              io:format("LARGEETF ~w ~w ~w ~w~n", [Name, Digest, Balanced, SiblingRan])
      end, Cases).

encoded_digest(Out, Big) ->
    Bytes = iolist_to_binary(Out),
    {byte_size(Bytes), erlang:md5(Bytes), binary_to_term(Bytes) =:= Big}.

run_case(Codec, Summarize) ->
    Parent = self(),
    Phase = ets:new(phase, [public]),
    ets:insert(Phase, {phase, before}),
    Worker = spawn(fun() ->
        receive go -> ok end,
        erlang:trace(self(), true, [running, {tracer, Parent}]),
        ets:insert(Phase, {phase, inside}),
        Out = Codec(),
        erlang:trace(self(), false, [running]),
        ets:insert(Phase, {phase, finished}),
        Parent ! {done, self(), Summarize(Out)}
    end),
    Sibling = spawn_link(fun() -> watch(Phase, 0, Parent) end),
    Worker ! go,
    {Digest, Events} = collect(Worker, []),
    Sibling ! stop,
    Ticks = receive {ticks, T} -> T after 5000 -> -1 end,
    ets:delete(Phase),
    Kinds = [Kind || {Kind, _} <- Events],
    %% Tracing starts and stops while the worker runs, so preemption inside the
    %% codec is exactly an ordered run of [out, in] pairs, at least two of them.
    Balanced = length(Kinds) >= 4 andalso out_in_pairs(Kinds),
    {Digest, Balanced, Ticks > 0}.

out_in_pairs([out, in | Rest]) -> out_in_pairs(Rest);
out_in_pairs([]) -> true;
out_in_pairs(_) -> false.

watch(Phase, Ticks, Parent) ->
    receive
        stop -> Parent ! {ticks, Ticks}
    after 0 ->
        Next = case ets:lookup(Phase, phase) of
            [{phase, inside}] -> Ticks + 1;
            _ -> Ticks
        end,
        erlang:yield(),
        watch(Phase, Next, Parent)
    end.

collect(Pid, Acc) ->
    receive
        {trace, Pid, Event, MFA} when Event =:= out; Event =:= in ->
            collect(Pid, [{Event, MFA} | Acc]);
        {done, Pid, Digest} ->
            Ref = erlang:trace_delivered(Pid),
            {Digest, finish(Pid, Ref, Acc)}
    end.

finish(Pid, Ref, Acc) ->
    receive
        {trace, Pid, Event, MFA} when Event =:= out; Event =:= in ->
            finish(Pid, Ref, [{Event, MFA} | Acc]);
        {trace, Pid, _, _} ->
            finish(Pid, Ref, Acc);
        {trace_delivered, Pid, Ref} ->
            lists:reverse(Acc)
    end.
"#;

fn rows(output: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(output)
        .lines()
        .filter(|line| line.starts_with("LARGEETF "))
        .map(str::to_owned)
        .collect()
}

#[test]
fn large_etf_codecs_yield_fairly_and_match_otp_output() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let otp_root = otp.root();
    let dir = tempdir("large-etf-yield");
    support::erlc(
        &otp_root.join("bin").join("erlc"),
        &dir,
        &[(MODULE, CORPUS)],
    );
    let eval = format!("{MODULE}:main(), halt().");
    let wall = std::time::Duration::from_secs(60);
    let expected = support::output_bounded(
        Command::new(support::tool_bin(otp_root, "erl"))
            .args(["+S", "1:1", "-noshell", "-pa"])
            .arg(&*dir)
            .args(["-eval", &eval]),
        wall,
    );
    assert!(
        expected.status.success(),
        "OTP probe failed: {:?}",
        expected
    );
    let actual = support::output_bounded(
        Command::new(support::dream_bin())
            .arg("erl")
            .args(["-noshell", "-pa"])
            .arg(&*dir)
            .args(["-eval", &eval])
            .env("DREAMVM_SCHEDULERS", "1")
            .env("RUST_LOG", "off"),
        wall,
    );
    assert!(actual.status.success(), "DREAM probe failed: {:?}", actual);

    let expected_rows = rows(&expected.stdout);
    assert_eq!(
        expected_rows.len(),
        4,
        "OTP printed all 4 cases:\n{expected_rows:?}"
    );
    for row in &expected_rows {
        assert!(
            row.ends_with(" true true"),
            "OTP sanity failed (expected balanced trace + sibling progress): {row}"
        );
    }
    assert_eq!(
        rows(&actual.stdout),
        expected_rows,
        "DREAM's stderr:\n{}",
        String::from_utf8_lossy(&actual.stderr)
    );
}
