//! Differential: `erlang:memory/0,1`, DREAM vs the pinned OTP 29.0.5.
//!
//! The byte counts differ between the two VMs, so the probe compares what
//! `erts_memory` (`erl_alloc.c`) and `erlang.erl` fix: the item names and
//! their order (no `maximum` without allocator instrumentation), how the
//! items sum (`total = processes + system`, with `atom`, `binary`, `code`,
//! and `ets` inside `system`), the used values never exceeding their
//! allocated ones, the `memory/1` forms, and `badarg` with `error_info` for
//! an unknown item or a non-list.

#[allow(unused_imports)]
use crate::support;

use std::process::Command;
use std::time::Duration;

const PROBE: &str = "M = erlang:memory(), V = fun(K) -> proplists:get_value(K, M) end, \
    E = fun(F) -> try F() catch error:R:St -> {R, case St of \
        [{erlang, memory, _, I} | _] -> proplists:get_value(error_info, I); \
        _ -> no_frame end} end end, \
    io:format(\"memory=~0p~n\", [{[K || {K, _} <- M], \
        lists:all(fun({_, B}) -> is_integer(B) andalso B >= 0 end, M), \
        V(total) =:= V(processes) + V(system), \
        V(processes_used) =< V(processes), \
        V(atom_used) =< V(atom), \
        V(atom) + V(binary) + V(code) + V(ets) =< V(system), \
        is_integer(erlang:memory(atom)), \
        [K || {K, _} <- erlang:memory([ets, total, ets])], \
        E(fun() -> erlang:memory(maximum) end), \
        E(fun() -> erlang:memory([total, nope]) end), \
        E(fun() -> erlang:memory(<<\"total\">>) end)}]), halt().";

fn memory_line(mut command: Command) -> String {
    let run = support::run_bounded(
        {
            command.args(["-noshell", "-eval", PROBE]);
            command
        },
        Duration::from_secs(60),
    );
    assert!(
        !run.timed_out && run.status.success(),
        "probe failed: {:?}\n{}\n{}",
        run.status,
        run.stdout,
        run.stderr
    );
    run.stdout
        .lines()
        .find_map(|line| line.strip_prefix("memory="))
        .unwrap_or_else(|| panic!("no memory line in:\n{}", run.stdout))
        .to_owned()
}

#[test]
fn erlang_memory_items_forms_and_errors_match_otp() {
    let Some(otp_root) = support::otp_root() else {
        return;
    };
    let otp = Command::new(support::tool_bin(&otp_root, "erl"));
    let mut dream = Command::new(support::dream_bin());
    dream
        .arg("erl")
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off");
    assert_eq!(memory_line(dream), memory_line(otp));
}
