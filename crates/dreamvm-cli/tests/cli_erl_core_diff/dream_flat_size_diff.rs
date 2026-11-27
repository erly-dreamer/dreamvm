//! Behavioral invariants for `erts_debug:flat_size/1`:
//! - immediates have `flat_size == 0`;
//! - compound terms have `flat_size > 0`;
//! - larger containers have strictly larger `flat_size` than smaller ones;
//! - lists, tuples, and maps scale linearly (`Theta(N)`) in element count,
//!   without pinning exact ERTS word or HAMT node counts.

#[allow(unused_imports)]
use crate::support;

use std::collections::BTreeMap;
use std::process::Command;
use std::time::Duration;

fn parse_flat_sizes(stdout: &str) -> BTreeMap<String, u64> {
    let trimmed = stdout
        .trim()
        .strip_prefix("flat_sizes=[{")
        .and_then(|s| s.strip_suffix("}]"))
        .unwrap_or_else(|| panic!("unexpected flat_sizes output: {stdout}"));
    let mut map = BTreeMap::new();
    for pair in trimmed.split("},{") {
        let (k, v) = pair
            .split_once(',')
            .unwrap_or_else(|| panic!("malformed pair {pair:?}"));
        let n: u64 = v
            .parse()
            .unwrap_or_else(|_| panic!("malformed integer {v:?}"));
        map.insert(k.to_owned(), n);
    }
    map
}

fn assert_flat_size_invariants(label: &str, sizes: &BTreeMap<String, u64>) {
    for imm in ["small", "atom", "nil", "empty_tuple", "local_pid"] {
        assert_eq!(
            sizes.get(imm).copied(),
            Some(0),
            "{label}: immediate {imm} must have flat_size == 0 (got {sizes:?})"
        );
    }
    // `boxed` in `debugger_inspection_probe:flat_sizes/0` is `1 bsl 59`: boxed
    // on 64-bit OTP (60-bit smalls) and immediate (`0` words) on DREAM's native
    // 61-bit `TAG_SMALL`.
    if label == "OTP" {
        assert!(sizes["boxed"] > 0, "OTP boxes 1 bsl 59");
    } else {
        assert_eq!(
            sizes["boxed"], 0,
            "DREAM 61-bit TAG_SMALL keeps 1 bsl 59 immediate"
        );
    }
    for compound in [
        "large_integer",
        "float",
        "list_literal",
        "list_runtime",
        "shared_twice",
        "external_fun",
        "captured_fun",
        "inline_binary",
        "leased_binary",
        "binary_window",
        "partial_bits",
        "empty_map",
        "flat_map",
        "hamt_map",
        "updated_hamt",
        "literal_hamt",
        "nested_literal_map",
        "hybrid_hamt",
        "local_ref",
        "external_pid",
        "external_port",
        "external_ref",
    ] {
        let val = sizes.get(compound).copied().unwrap_or_else(|| {
            panic!("{label}: missing compound entry {compound}");
        });
        assert!(
            val > 0,
            "{label}: compound {compound} must have flat_size > 0"
        );
    }
    assert!(sizes["large_integer"] > sizes["boxed"]);
    assert!(sizes["hamt_map"] > sizes["flat_map"]);
    assert!(sizes["flat_map"] > sizes["empty_map"]);
    assert!(sizes["nested_literal_map"] > sizes["literal_hamt"]);
}

#[test]
fn flat_copied_sizes_obey_immediate_compound_and_monotonic_invariants() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let directory = support::tempdir("flat-copied-sizes");
    std::fs::write(
        directory.join("debugger_inspection_probe.beam"),
        dreamvm_test_support::fixtures::fixture_bytes("debugger_inspection_probe"),
    )
    .expect("stage only the committed copied-size probe");
    let run = |dream: bool| {
        let mut command = if dream {
            let mut command = Command::new(support::dream_bin());
            command.arg("erl");
            command
        } else {
            Command::new(otp.root().join("bin/erl"))
        };
        command
            .args(["+S", "1", "-noshell", "-pa"])
            .arg(&directory)
            .args(["-s", "debugger_inspection_probe", "flat_sizes"])
            .env("DREAMVM_OTP_ROOT", otp.root())
            .env("DREAMVM_LOG", "off")
            .env("RUST_LOG", "off");
        support::run_bounded(command, Duration::from_secs(30))
    };
    let stock = run(false);
    assert!(
        !stock.timed_out && stock.code() == 0,
        "{}",
        stock.combined()
    );
    let stock_sizes = parse_flat_sizes(&stock.stdout);
    assert_flat_size_invariants("OTP", &stock_sizes);

    let actual = run(true);
    assert!(
        !actual.timed_out && actual.code() == 0,
        "DREAM copied sizes: {}",
        actual.combined()
    );
    assert!(
        !actual.stdout.contains("{error,"),
        "DREAM copied sizes: {}",
        actual.combined()
    );
    let dream_sizes = parse_flat_sizes(&actual.stdout);
    assert_flat_size_invariants("DREAM", &dream_sizes);
    assert_eq!(
        dream_sizes.keys().collect::<Vec<_>>(),
        stock_sizes.keys().collect::<Vec<_>>()
    );
}

#[test]
fn flat_size_scales_monotonically_and_linearly_on_lists_tuples_and_maps() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let eval = concat!(
        "Check = fun(Name, Mk) ->\n",
        "    [S10, S40, S64, S256, S1000] = [erts_debug:flat_size(Mk(N)) || N <- [10, 40, 64, 256, 1000]],\n",
        "    Mono = (S10 > 0) andalso (S40 > S10) andalso (S64 > S40) andalso (S256 > S64) andalso (S1000 > S256),\n",
        "    Linear = (S1000 >= 8 * S64) andalso (S1000 =< 25 * S64),\n",
        "    io:format(\"~p={~p,~p}~n\", [Name, Mono, Linear])\n",
        "end,\n",
        "Check(list, fun(N) -> lists:seq(1, N) end),\n",
        "Check(tuple, fun(N) -> list_to_tuple(lists:seq(1, N)) end),\n",
        "Check(map_int, fun(N) -> maps:from_list([{I, I} || I <- lists:seq(1, N)]) end),\n",
        "Check(map_bin, fun(N) -> maps:from_list([{<<I:32>>, I} || I <- lists:seq(1, N)]) end),\n",
        "Check(map_tup, fun(N) -> maps:from_list([{{I, I + 100}, I} || I <- lists:seq(1, N)]) end),\n",
        "Check(map_flt, fun(N) -> maps:from_list([{I * 1.5, I} || I <- lists:seq(1, N)]) end),\n",
        "Check(map_big, fun(N) -> maps:from_list([{(1 bsl 80) + I, I} || I <- lists:seq(1, N)]) end),\n",
        "Check(map_lst, fun(N) -> maps:from_list([{[I], I} || I <- lists:seq(1, N)]) end),\n",
        "Check(map_str, fun(N) -> maps:from_list([{\"k_\" ++ integer_to_list(I), I} || I <- lists:seq(1, N)]) end),\n",
        "Check(map_map, fun(N) -> maps:from_list([{#{I => I + 1}, I} || I <- lists:seq(1, N)]) end),\n",
        "halt()."
    );
    let run = |dream: bool| {
        let mut command = if dream {
            let mut command = Command::new(support::dream_bin());
            command.arg("erl");
            command
        } else {
            Command::new(otp.root().join("bin/erl"))
        };
        command
            .args(["+S", "1", "-noshell", "-eval", eval])
            .env("DREAMVM_OTP_ROOT", otp.root())
            .env("DREAMVM_LOG", "off")
            .env("RUST_LOG", "off");
        support::run_bounded(command, Duration::from_secs(30))
    };
    let stock = run(false);
    assert!(
        !stock.timed_out && stock.code() == 0,
        "stock OTP: {}",
        stock.combined()
    );
    let expected = [
        "list={true,true}",
        "tuple={true,true}",
        "map_int={true,true}",
        "map_bin={true,true}",
        "map_tup={true,true}",
        "map_flt={true,true}",
        "map_big={true,true}",
        "map_lst={true,true}",
        "map_str={true,true}",
        "map_map={true,true}",
    ]
    .join("\n");
    assert_eq!(stock.stdout.trim(), expected);

    let actual = run(true);
    assert!(
        !actual.timed_out && actual.code() == 0,
        "DREAM: {}",
        actual.combined()
    );
    assert_eq!(
        actual.stdout.trim(),
        stock.stdout.trim(),
        "DREAM flat_size scaling must match OTP: {}",
        actual.combined()
    );
}

#[test]
fn flat_size_hamt_high_local_port_keys_ignore_port_table_limit() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let eval = concat!(
        "Port = fun(I) -> binary_to_term(<<131,120,119,13,\"nonode@nohost\",I:64,0:32>>) end,",
        "M = maps:from_list([{Port((1 bsl 40)+I),I} || I <- lists:seq(250,289)]),",
        "io:format(\"size=~p first=~p~n\",[erts_debug:flat_size(M),Port((1 bsl 40)+250)]),",
        "halt()."
    );
    let run = |port_limit: &str| {
        let mut command = Command::new(support::dream_bin());
        command
            .args([
                "erl", "+S", "1", "+Q", port_limit, "-noshell", "-eval", eval,
            ])
            .env("DREAMVM_OTP_ROOT", otp.root())
            .env("DREAMVM_LOG", "off")
            .env("RUST_LOG", "off");
        support::run_bounded(command, Duration::from_secs(30))
    };
    let narrow = run("2048");
    assert!(!narrow.timed_out, "DREAM +Q 2048: {}", narrow.combined());
    assert_eq!(narrow.code(), 0, "DREAM +Q 2048: {}", narrow.combined());
    let wide = run("524288");
    assert!(!wide.timed_out, "DREAM +Q 524288: {}", wide.combined());
    assert_eq!(wide.code(), 0, "DREAM +Q 524288: {}", wide.combined());
    assert_eq!(
        narrow.stdout.trim(),
        wide.stdout.trim(),
        "local port routes must not depend on port-table capacity"
    );
    assert!(
        narrow.stdout.contains("first=#Port<0.1099511628026>"),
        "the high port number must survive decoding: {}",
        narrow.combined()
    );
}
