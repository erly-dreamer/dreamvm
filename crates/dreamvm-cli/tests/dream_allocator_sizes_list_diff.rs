//! Differential: `erlang:system_info({allocator_sizes, Allocs})` with a LIST
//! of allocator names, DREAM vs the pinned OTP 29.
//!
//! Both tuple forms trap into `erlang:alloc_info/1` / `erlang:alloc_sizes/1`,
//! where `get_alloc_info(Type, AAtom)` is *defined* as the single-element list
//! case (`erts/preloaded/src/erlang.erl`) and the list answer is
//! `[{Alloc, Result}]`, one pair per requested name. DREAM answered only the
//! atom form and raised `badarg` on the list.
//!
//! That is not an obscure corner. `erts_debug:alloc_blocks_size/1`
//! (`lib/kernel/src/erts_debug.erl`) is written as
//!
//! ```erlang
//! Allocs = erlang:system_info(alloc_util_allocators),
//! Sizes  = erlang:system_info({allocator_sizes, Allocs}),
//! ```
//!
//! so it always asks with the ten-name list, and `ets_SUITE:get_etsmem/0`
//! calls it uncaught on the way into every memory-checked case. The `badarg`
//! failed 16 of the first 25 ETS cases before any ETS behaviour was exercised.
//!
//! ## Where DREAM legitimately differs
//!
//! DREAM has no BEAM allocators and no per-block-type accounting, so its
//! synthetic instance carries `mbcs`/`sbcs` carrier totals but no `blocks`
//! list. `alloc_blocks_size/1` therefore answers `undefined`, which is exactly
//! what OTP's `alloc_blocks_size_1/3` returns when nothing reports blocks, and
//! what `ets_SUITE:verify_etsmem/1` reads as "incomplete or no mem leak
//! testing". Declining to report a block size is honest; fabricating one would
//! make the suite's memory-leak assertions pass while measuring nothing.

mod support;

use support::{otp_root, tempdir};

use std::path::{Path, PathBuf};
use std::process::Command;

const PROBE_SRC: &str = r#"-module(dream_alloc_sizes_probe).
-export([main/0]).

main() ->
    Allocs = erlang:system_info(alloc_util_allocators),
    io:format("names        -> ~p~n", [Allocs]),
    List = try erlang:system_info({allocator_sizes, Allocs}) of
               V -> {ok, [A || {A, _} <- V]}
           catch C1:E1 -> {C1, E1} end,
    io:format("list_form    -> ~p~n", [List]),
    One = try erlang:system_info({allocator_sizes, ets_alloc}) of
              V2 -> {ok, is_list(V2)}
          catch C2:E2 -> {C2, E2} end,
    io:format("atom_form    -> ~p~n", [One]),
    Bad = try erlang:system_info({allocator_sizes, [no_such_alloc]}) of
              V3 -> {ok, V3}
          catch C3:E3 -> {C3, E3} end,
    io:format("unknown_name -> ~p~n", [Bad]),
    Blocks = try erts_debug:alloc_blocks_size(ets_alloc) of
                 undefined -> undefined;
                 N when is_integer(N), N >= 0 -> non_neg_integer
             catch C4:E4 -> {C4, E4} end,
    io:format("blocks_size  -> ~p~n", [Blocks]),
    halt(0).
"#;

fn run(mut command: Command) -> String {
    let out = command.output().expect("run probe");
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn verdicts(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|line| line.contains(" -> "))
        .map(str::to_owned)
        .collect()
}

fn erl_command(binary: PathBuf, dream: bool, otp_root: &Path, dir: &Path) -> Command {
    let mut command = Command::new(binary);
    if dream {
        command.arg("erl");
    }
    command
        .args(["-noshell", "-pa"])
        .arg(dir)
        .args(["-eval", "dream_alloc_sizes_probe:main()."])
        .env("DREAM_OTP_ROOT", otp_root)
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

/// The one line that must be identical is the shape: same names in, same
/// names out, in order. `blocks_size` is where the two engines legitimately
/// part, and the test pins both sides of that so neither can drift silently.
#[test]
fn dream_answers_the_allocator_sizes_list_form_like_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("allocator-sizes-list");
    let path = dir.join("dream_alloc_sizes_probe.erl");
    std::fs::write(&path, PROBE_SRC).expect("write probe source");
    let status = Command::new(otp_root.join("bin").join("erlc"))
        .arg("-o")
        .arg(&*dir)
        .arg(&path)
        .status()
        .expect("run erlc");
    assert!(status.success(), "the pinned erlc must compile the probe");

    let oracle = run(erl_command(
        otp_root.join("bin").join("erl"),
        false,
        &otp_root,
        &dir,
    ));
    let oracle_lines = verdicts(&oracle);
    let dream = run(erl_command(support::dream_bin(), true, &otp_root, &dir));
    let dream_lines = verdicts(&dream);

    let pick = |lines: &[String], prefix: &str| -> String {
        lines
            .iter()
            .find(|l| l.starts_with(prefix))
            .unwrap_or_else(|| panic!("no {prefix:?} line in:\n{lines:#?}"))
            .clone()
    };

    // Same allocator names, the same answer shape for each, in the same order,
    // and the same rejection of a name neither VM knows.
    for prefix in ["names", "list_form", "atom_form", "unknown_name"] {
        assert_eq!(
            pick(&dream_lines, prefix),
            pick(&oracle_lines, prefix),
            "`{prefix}` must match OTP\n=== DREAM ===\n{dream}\n=== ORACLE ===\n{oracle}"
        );
    }

    // The oracle's claim, stated so a future OTP that stopped reporting block
    // sizes could not quietly turn this into a vacuous comparison.
    assert_eq!(
        pick(&oracle_lines, "blocks_size"),
        "blocks_size  -> non_neg_integer",
        "the pinned OTP must report a real ets_alloc block size:\n{oracle}"
    );
    // DREAM's documented decline: no per-block-type accounting, so `undefined`
    // -- never a fabricated number, and never the `badarg` that used to take
    // the whole ETS case with it.
    assert_eq!(
        pick(&dream_lines, "blocks_size"),
        "blocks_size  -> undefined",
        "DREAM must decline with `undefined`, the answer ets_SUITE reads as \
         \"incomplete or no mem leak testing\":\n{dream}"
    );
}
