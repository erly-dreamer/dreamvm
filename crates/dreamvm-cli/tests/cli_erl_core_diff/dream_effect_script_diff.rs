//! Scripted message and relationship effects against pinned OTP 29.0.5.
//!
//! ADR 0061 moves same-owner sends, alias sends, monitors and demonitors from
//! scheduler settlement into the dispatcher. That must not change what a
//! process can observe: which messages arrive, in what order, which monitors
//! and aliases are alive, and what `process_info` reports.
//!
//! A seeded generator writes scripts over one driving process: sends to self
//! and to aliases, monitors of a live and a dead process with and without the
//! `tag`, `alias`, and `priority` options, `demonitor/2` with `flush` and
//! `info`, and `unalias`. Each script runs in a fresh process on OTP and on
//! DREAM; the driver's received messages (references renamed by creation
//! order), its monitors, and the survival of each alias must match exactly.
//! Each step settles before the next one, so the comparison is of delivered
//! effects, not of signals still in transit.
//!
//! A failing seed reproduces from the printed seed and script index.

#[allow(unused_imports)]
use crate::support;

use std::process::Command;

use support::{dream_bin, otp_root, tempdir};

/// The interpreter every script runs through, compiled by the pinned `erlc`.
const INTERPRETER: &str = r#"
-module(effect_script).
-export([run_file/1]).

run_file(Path) ->
    {ok, Scripts} = file:consult(Path),
    lists:foreach(fun run_one/1, lists:flatten(Scripts)).

run_one({Name, Script}) ->
    Dead = spawn(fun() -> ok end),
    DeadRef = erlang:monitor(process, Dead),
    receive {'DOWN', DeadRef, process, Dead, _} -> ok end,
    Live = spawn(fun() -> receive stop -> ok end end),
    {Pid, Ref} = spawn_monitor(fun() -> exit({result, drive(Script, Live, Dead)}) end),
    Result = receive {'DOWN', Ref, process, Pid, {result, R}} -> R end,
    Live ! stop,
    io:format("~s ~w~n", [Name, Result]).

drive(Script, Live, Dead) ->
    St0 = #{refs => [], aliases => #{}, monitors => #{}, live => Live, dead => Dead},
    St = lists:foldl(fun(Op, Acc) -> settle(step(Op, Acc)) end, St0, Script),
    Received = drain(St),
    Info = erlang:process_info(self(), [monitors, monitored_by]),
    {Received, norm_info(Info, St), alias_state(St)}.

%% Lets every signal the step sent reach its target before the next step.
%% Unsettled, OTP orders a self-sent alias message or a noproc DOWN behind
%% later steps, and an unalias can overtake an alias send that is still in
%% transit; this test compares settled effects.
settle(St) ->
    receive after 1 -> ok end,
    St.

step({self_send, T}, St) ->
    self() ! {t, T},
    St;
step({alias_new, I, Opts}, St) ->
    A = erlang:alias(Opts),
    remember(I, A, put_alias(I, A, St));
step({alias_send, I, T}, St) ->
    case maps:find(I, maps:get(aliases, St)) of
        {ok, A} -> A ! {a, I, T};
        error -> ok
    end,
    St;
step({unalias, I}, St) ->
    case maps:find(I, maps:get(aliases, St)) of
        {ok, A} -> erlang:unalias(A);
        error -> ok
    end,
    St;
step({mon, I, Which, Opts}, St) ->
    Target = maps:get(Which, St),
    M = erlang:monitor(process, Target, Opts),
    remember(I, M, put_monitor(I, M, Opts, St));
step({mon_send, I, T}, St) ->
    case maps:find(I, maps:get(monitors, St)) of
        {ok, {M, Opts}} ->
            case proplists:is_defined(alias, Opts) of
                true -> M ! {m, I, T};
                false -> ok
            end;
        error -> ok
    end,
    St;
step({demon, I, Opts}, St) ->
    case maps:find(I, maps:get(monitors, St)) of
        {ok, {M, _}} -> erlang:demonitor(M, Opts);
        error -> ok
    end,
    St.

remember(_I, Ref, St) ->
    maps:update_with(refs, fun(Refs) -> Refs ++ [Ref] end, St).

put_alias(I, A, St) -> maps:update_with(aliases, fun(M) -> M#{I => A} end, St).
put_monitor(I, M, Opts, St) -> maps:update_with(monitors, fun(X) -> X#{I => {M, Opts}} end, St).

drain(St) -> drain(St, []).
drain(St, Acc) ->
    receive M -> drain(St, [norm(M, St) | Acc])
    after 0 -> lists:reverse(Acc)
    end.

norm(R, St) when is_reference(R) ->
    case index(R, maps:get(refs, St), 1) of
        0 -> unknown_ref;
        N -> {ref, N}
    end;
norm(T, St) when is_tuple(T) -> list_to_tuple([norm(E, St) || E <- tuple_to_list(T)]);
norm(P, St) when is_pid(P) ->
    case P of
        _ when P =:= map_get(live, St) -> live;
        _ when P =:= map_get(dead, St) -> dead;
        _ -> self_or_other
    end;
norm(L, St) when is_list(L) -> [norm(E, St) || E <- L];
norm(X, _) -> X.

index(_R, [], _N) -> 0;
index(R, [R | _], N) -> N;
index(R, [_ | T], N) -> index(R, T, N + 1).

norm_info(Info, St) ->
    [{Key, lists:sort([norm_entry(E, St) || E <- Vals])} || {Key, Vals} <- Info].

norm_entry({process, P}, St) -> {process, norm(P, St)};
norm_entry({process, P, N}, St) -> {process, norm(P, St), N};
norm_entry(P, St) when is_pid(P) -> norm(P, St);
norm_entry(X, St) -> norm(X, St).

%% Whether a send to each alias is still delivered.
alias_state(St) ->
    Probe = [begin A ! {probe, I}, I end || {I, A} <- maps:to_list(maps:get(aliases, St))],
    Alive = lists:sort([I || {probe, I} <- receive_all()]),
    {lists:sort(Probe), Alive}.

receive_all() ->
    receive M -> [M | receive_all()] after 0 -> [] end.
"#;

/// A deterministic generator (xorshift64*), so a failing script reproduces.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn pick<'a>(&mut self, items: &'a [&'a str]) -> &'a str {
        items[self.below(items.len() as u64) as usize]
    }
}

fn op(rng: &mut Rng, ops: &mut Vec<String>) {
    let index = rng.below(4);
    let value = rng.below(100);
    ops.push(match rng.below(9) {
        0 => format!("{{self_send, {value}}}"),
        1 => format!(
            "{{alias_new, {index}, {}}}",
            rng.pick(&["[]", "[reply]", "[explicit_unalias]", "[priority]"])
        ),
        2 => format!("{{alias_send, {index}, {value}}}"),
        3 => format!("{{unalias, {index}}}"),
        4 | 5 => format!(
            "{{mon, {}, {}, {}}}",
            4 + index,
            rng.pick(&["live", "dead"]),
            rng.pick(&[
                "[]",
                "[{tag, tagged}]",
                "[{alias, demonitor}]",
                "[{alias, reply_demonitor}]",
                "[{alias, explicit_unalias}]",
                "[priority]",
                "[{tag, t2}, {alias, demonitor}]",
            ])
        ),
        6 => format!("{{mon_send, {}, {value}}}", 4 + index),
        _ => format!(
            "{{demon, {}, {}}}",
            4 + index,
            rng.pick(&["[]", "[flush]", "[info]", "[flush, info]"])
        ),
    });
}

fn scripts(seed: u64, count: usize) -> String {
    let mut rng = Rng(seed | 1);
    let mut out = String::new();
    for number in 0..count {
        let length = 3 + rng.below(10);
        let mut ops = Vec::new();
        for _ in 0..length {
            op(&mut rng, &mut ops);
        }
        out.push_str(&format!(
            "{{\"s{seed}_{number}\", [{}]}}.\n",
            ops.join(", ")
        ));
    }
    out
}

#[test]
fn scripted_effects_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let work = tempdir("effect-script");
    support::erlc(
        &otp_root.join("bin/erlc"),
        &work,
        &[("effect_script", INTERPRETER)],
    );
    // Seeds that once failed stay here as regression scripts.
    let seeds = [1_u64, 2, 3, 0x9e37_79b9_7f4a_7c15];
    let mut text = String::new();
    for seed in seeds {
        text.push_str(&scripts(seed, 60));
    }
    let path = work.join("scripts.term");
    std::fs::write(&path, &text).expect("write the scripts");
    let eval = format!("effect_script:run_file(\"{}\"), halt().", path.display());
    let otp = Command::new(otp_root.join("bin/erl"))
        .args(["-noshell", "-pa"])
        .arg(&*work)
        .args(["-eval", &eval])
        .output()
        .expect("run OTP");
    let dream = Command::new(dream_bin())
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off")
        .arg("erl")
        .args(["-noshell", "+S", "1", "-pa"])
        .arg(&*work)
        .args(["-eval", &eval])
        .output()
        .expect("run DREAM");
    let otp_out = String::from_utf8_lossy(&otp.stdout);
    let dream_out = String::from_utf8_lossy(&dream.stdout);
    assert!(
        otp.status.success(),
        "OTP failed: {}",
        String::from_utf8_lossy(&otp.stderr)
    );
    assert!(
        dream.status.success(),
        "DREAM failed: {}",
        String::from_utf8_lossy(&dream.stderr)
    );
    assert_eq!(
        otp_out.lines().count(),
        seeds.len() * 60,
        "every script ran"
    );
    for (line_otp, line_dream) in otp_out.lines().zip(dream_out.lines()) {
        let name = line_otp.split(' ').next().unwrap_or_default();
        let script = text
            .lines()
            .find(|line| line.starts_with(&format!("{{\"{name}\"")))
            .unwrap_or_default();
        assert_eq!(line_dream, line_otp, "script diverges from OTP: {script}");
    }
    assert_eq!(otp_out.lines().count(), dream_out.lines().count());
}
