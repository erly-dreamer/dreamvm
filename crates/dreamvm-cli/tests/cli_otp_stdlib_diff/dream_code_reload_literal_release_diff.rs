//! Differential: a process keeps a purged module's literals, DREAM vs the pinned OTP.
//!
//! Purging old code releases its literal area: the literal-area collector has every
//! process copy what it holds out of the area before the area is freed
//! (`erts_queue_release_literals`, `erts_garbage_collect_literals`). A holder that
//! took large literals from the old instance must still see equal values afterwards,
//! with references that shared one literal still sharing one copy, while new calls
//! return the reloaded instance's literals.

#[allow(unused_imports)]
use crate::support;

use std::process::Command;

use support::{dream_bin, otp_root, tempdir};

const PROBE_SRC: &str = r#"-module(dream_literal_release_probe).
-export([main/1]).

line(Label, Value) -> io:format("~s -> ~0p~n", [Label, Value]).

old_heap(Pid) ->
    {garbage_collection_info, Info} = process_info(Pid, garbage_collection_info),
    proplists:get_value(old_heap_size, Info).

%% A positive old-heap size is a proxy for the purge's literal copy, not a
%% receipt for it: the holder's old heap is empty before the purge and the
%% holder is blocked in `receive`, so the copy is the expected cause of growth.
%% The holder's own `heap_copied` check below observes what was copied.
await_copy(Pid, Deadline) ->
    case old_heap(Pid) > 0 of
        true -> true;
        false ->
            true = erlang:monotonic_time(millisecond) < Deadline,
            receive after 1 -> ok end,
            await_copy(Pid, Deadline)
    end.

holder(Parent, M) ->
    Tuple = M:tuple(), Again = M:tuple(), Bin = M:binary(), Map = M:map(),
    true = erlang:garbage_collect(),
    Parent ! {held, self(), erts_debug:same(Tuple, Again)},
    receive
        check ->
            Parent ! {checked, self(),
                      [{same_tuple, erts_debug:same(Tuple, Again)},
                       {tuple, Tuple =:= M:tuple()},
                       {binary, Bin =:= M:binary(), byte_size(Bin)},
                       {map, Map =:= M:map(), map_size(Map), maps:get(k40, Map)},
                       {shares_new, erts_debug:same(Tuple, M:tuple())},
                       {heap_copied, erts_debug:size_shared(Tuple) > 0 andalso erts_debug:size_shared(M:tuple()) =:= 0}]}
    end,
    receive stop -> {Tuple, Again, Bin, Map} end.

main([Dir]) ->
    M = dream_literal_release_target,
    {ok, Beam} = file:read_file(filename:join(Dir, "dream_literal_release_target.beam")),
    {module, M} = code:load_binary(M, "v1", Beam),
    Parent = self(),
    Holder = spawn(fun() -> holder(Parent, M) end),
    receive {held, Holder, SameBefore} -> line("same_before", SameBefore) end,
    line("old_heap_before", old_heap(Holder)),
    {module, M} = code:load_binary(M, "v2", Beam),
    line("purge", code:purge(M)),
    line("holder_alive", is_process_alive(Holder)),
    line("copied", await_copy(Holder, erlang:monotonic_time(millisecond) + 5000)),
    Holder ! check,
    receive
        {checked, Holder, Checks} -> [line(atom_to_list(element(1, C)), C) || C <- Checks]
    end,
    Holder ! stop,
    halt(0).
"#;

fn target_src() -> String {
    let ints = (1..=128)
        .map(|i| i.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let blob: String = (0..4096u32)
        .map(|i| char::from(b'a' + (i % 26) as u8))
        .collect();
    let entries = (1..=40)
        .map(|i| format!("k{i} => {{{i}, <<\"value {i}\">>}}"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "-module(dream_literal_release_target).\n\
         -export([tuple/0, binary/0, map/0]).\n\
         tuple() -> {{big, [{ints}], <<\"{blob}\">>}}.\n\
         binary() -> <<\"{blob}\">>.\n\
         map() -> #{{{entries}}}.\n"
    )
}

fn run(dream: bool, otp: &std::path::Path, dir: &std::path::Path) -> String {
    let mut command = if dream {
        let mut c = Command::new(dream_bin());
        c.arg("erl");
        c
    } else {
        Command::new(otp.join("bin/erl"))
    };
    let output = command
        .args(["-noshell", "-pa"])
        .arg(dir)
        .args(["-run", "dream_literal_release_probe", "main"])
        .arg(dir)
        .env("DREAMVM_OTP_ROOT", otp)
        .env("RUST_LOG", "off")
        .output()
        .expect("run literal release probe");
    assert!(
        output.status.success(),
        "{} probe failed: {}{}",
        if dream { "DREAM" } else { "OTP" },
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn purged_module_literals_held_by_a_process_match_pinned_otp() {
    let Some(otp) = otp_root() else { return };
    let dir = tempdir("literal-release");
    let target = target_src();
    support::erlc(
        &otp.join("bin/erlc"),
        &dir,
        &[
            ("dream_literal_release_probe", PROBE_SRC),
            ("dream_literal_release_target", target.as_str()),
        ],
    );
    let oracle = run(false, &otp, &dir);
    for expected in [
        "same_before -> true",
        "old_heap_before -> 0",
        "purge -> false",
        "copied -> true",
        "same_tuple -> {same_tuple,true}",
        "shares_new -> {shares_new,false}",
        "heap_copied -> {heap_copied,true}",
    ] {
        assert!(
            oracle.contains(expected),
            "OTP oracle drifted: {expected}\n{oracle}"
        );
    }
    assert_eq!(run(true, &otp, &dir), oracle);
}
