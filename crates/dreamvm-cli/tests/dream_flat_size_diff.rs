//! Count copied logical words in the original value graph.

mod support;

use std::process::Command;
use std::time::Duration;

const FLAT_SIZES: &str = concat!(
    "flat_sizes=[{small,0},{boxed,2},{large_integer,3},{float,2},{atom,0},",
    "{nil,0},{empty_tuple,0},{list_literal,6},{list_runtime,6},{shared_twice,15},",
    "{external_fun,2},{captured_fun,9},{inline_binary,9},{leased_binary,8},",
    "{binary_window,7},{partial_bits,3},{empty_map,3},{flat_map,10},",
    "{hamt_map,234},{updated_hamt,240},{literal_hamt,234},",
    "{nested_literal_map,470},{hybrid_hamt,240},{local_pid,0},{local_ref,3},",
    "{external_pid,4},{external_port,4},{external_ref,5}]",
);

// OTP's internal HAMT hash includes representation-local identity and can
// produce different geometry for equal values in different VM histories.
// Keep the pinned portable counts exact, and require the unchanged-route
// update to add precisely its six copied child words in each engine.
fn normalize_hamt_geometry(output: &str) -> String {
    let read = |name: &str| {
        output
            .split_once(&format!("{{{name},"))
            .expect("map size row")
            .1
            .split_once('}')
            .expect("map size terminator")
            .0
            .parse::<u64>()
            .expect("numeric map copied size")
    };
    let base = read("hamt_map");
    let updated = read("updated_hamt");
    assert!(
        base >= 2 + 3 * 64,
        "a full map retains its head and leaf cells"
    );
    assert_eq!(
        updated,
        base + 6,
        "same routes retain their container geometry"
    );
    let literal = read("literal_hamt");
    let nested = read("nested_literal_map");
    let hybrid = read("hybrid_hamt");
    assert_eq!(
        literal, base,
        "literal and runtime keys keep the same routes"
    );
    assert_eq!(
        nested,
        2 * base + 2,
        "nested literal keeps both original maps"
    );
    assert_eq!(hybrid, base + 6, "hybrid replacement keeps the same routes");
    let mut normalized = output.to_owned();
    for (name, words) in [
        ("hamt_map", base),
        ("updated_hamt", updated),
        ("literal_hamt", literal),
        ("nested_literal_map", nested),
        ("hybrid_hamt", hybrid),
    ] {
        normalized = normalized.replace(
            &format!("{{{name},{words}}}"),
            &format!("{{{name},geometry}}"),
        );
    }
    normalized
}

#[test]
fn flat_copied_sizes_match_pinned_otp() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let directory = support::tempdir("flat-copied-sizes");
    std::fs::write(
        directory.join("debugger_inspection_probe.beam"),
        dreamvm_test_fixtures::fixture_bytes("debugger_inspection_probe"),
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
            .env("DREAM_OTP_ROOT", otp.root())
            .env("DREAM_LOG", "off")
            .env("RUST_LOG", "off");
        support::run_bounded(command, Duration::from_secs(30))
    };
    let stock = run(false);
    assert!(
        !stock.timed_out,
        "pinned copied sizes: {}",
        stock.combined()
    );
    assert_eq!(stock.code(), 0, "pinned copied sizes: {}", stock.combined());
    assert_eq!(stock.stdout.trim(), FLAT_SIZES, "{}", stock.combined());
    let actual = run(true);
    assert!(
        !actual.timed_out,
        "DREAM copied sizes: {}",
        actual.combined()
    );
    assert_eq!(
        actual.code(),
        0,
        "DREAM copied sizes: {}",
        actual.combined()
    );
    assert!(
        !actual.stdout.contains("{error,"),
        "DREAM copied sizes: {}",
        actual.combined()
    );
    assert_eq!(
        normalize_hamt_geometry(&actual.stdout),
        normalize_hamt_geometry(&stock.stdout),
        "DREAM copied sizes: {}",
        actual.combined()
    );
}

#[test]
fn flat_size_hamt_small_integers_matches_pinned_otp() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let eval = concat!(
        "M40 = maps:from_list([{I, I} || I <- lists:seq(1, 40)]),\n",
        "M64 = maps:from_list([{I, I} || I <- lists:seq(1, 64)]),\n",
        "io:format(\"m40=~p~nm64=~p~n\", [erts_debug:flat_size(M40), erts_debug:flat_size(M64)]),\n",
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
            .env("DREAM_OTP_ROOT", otp.root())
            .env("DREAM_LOG", "off")
            .env("RUST_LOG", "off");
        support::run_bounded(command, Duration::from_secs(30))
    };
    let stock = run(false);
    assert!(!stock.timed_out, "stock OTP: {}", stock.combined());
    assert_eq!(stock.code(), 0, "stock OTP: {}", stock.combined());
    let actual = run(true);
    assert!(!actual.timed_out, "DREAM: {}", actual.combined());
    assert_eq!(actual.code(), 0, "DREAM: {}", actual.combined());
    assert_eq!(
        actual.stdout.trim(),
        stock.stdout.trim(),
        "DREAM flat sizes must match pinned OTP: {}",
        actual.combined()
    );
    assert_eq!(stock.stdout.trim(), "m40=148\nm64=234");
}

#[test]
fn flat_size_hamt_non_small_integer_keys_matches_pinned_otp() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    // Note: OTP's `erts_internal_hash` hashes immediate atoms as
    // `ihash_mix64((atom_index << 6) | 0x0b)` using the VM instance's runtime
    // `atom_tab` slot index (`erl_term_hashing.c:1611` Limitation #1: not
    // portable between VM instances with different boot atom-interning orders).
    // All non-atom-index-dependent key types (binaries, tuples, floats,
    // bignums, lists, strings, and nested maps) produce bit-identical hashes
    // and identical HAMT `erts_debug:flat_size/1` geometry across both VMs.
    let eval = concat!(
        "B40 = maps:from_list([{<<I:32>>, I} || I <- lists:seq(1, 40)]),\n",
        "B64 = maps:from_list([{<<I:32>>, I} || I <- lists:seq(1, 64)]),\n",
        "T40 = maps:from_list([{{I, I + 100}, I} || I <- lists:seq(1, 40)]),\n",
        "T64 = maps:from_list([{{I, I + 100}, I} || I <- lists:seq(1, 64)]),\n",
        "F40 = maps:from_list([{I * 1.5, I} || I <- lists:seq(1, 40)]),\n",
        "F64 = maps:from_list([{I * 1.5, I} || I <- lists:seq(1, 64)]),\n",
        "Big40 = maps:from_list([{1 bsl (64 + I), I} || I <- lists:seq(1, 40)]),\n",
        "Big64 = maps:from_list([{1 bsl (64 + I), I} || I <- lists:seq(1, 64)]),\n",
        "L40 = maps:from_list([{[I], I} || I <- lists:seq(1, 40)]),\n",
        "L64 = maps:from_list([{[I], I} || I <- lists:seq(1, 64)]),\n",
        "S40 = maps:from_list([{\"k_\" ++ integer_to_list(I), I} || I <- lists:seq(1, 40)]),\n",
        "S64 = maps:from_list([{\"k_\" ++ integer_to_list(I), I} || I <- lists:seq(1, 64)]),\n",
        "M40 = maps:from_list([{#{I => I + 1}, I} || I <- lists:seq(1, 40)]),\n",
        "M64 = maps:from_list([{#{I => I + 1}, I} || I <- lists:seq(1, 64)]),\n",
        "io:format(\"bins40=~p~nbins64=~p~ntup40=~p~ntup64=~p~nf40=~p~nf64=~p~nbig40=~p~nbig64=~p~nl40=~p~nl64=~p~nstr40=~p~nstr64=~p~nmap40=~p~nmap64=~p~n\", [\n",
        "    erts_debug:flat_size(B40), erts_debug:flat_size(B64),\n",
        "    erts_debug:flat_size(T40), erts_debug:flat_size(T64),\n",
        "    erts_debug:flat_size(F40), erts_debug:flat_size(F64),\n",
        "    erts_debug:flat_size(Big40), erts_debug:flat_size(Big64),\n",
        "    erts_debug:flat_size(L40), erts_debug:flat_size(L64),\n",
        "    erts_debug:flat_size(S40), erts_debug:flat_size(S64),\n",
        "    erts_debug:flat_size(M40), erts_debug:flat_size(M64)\n",
        "]),\n",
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
            .env("DREAM_OTP_ROOT", otp.root())
            .env("DREAM_LOG", "off")
            .env("RUST_LOG", "off");
        support::run_bounded(command, Duration::from_secs(30))
    };
    let stock = run(false);
    assert!(!stock.timed_out, "stock OTP: {}", stock.combined());
    assert_eq!(stock.code(), 0, "stock OTP: {}", stock.combined());
    let actual = run(true);
    assert!(!actual.timed_out, "DREAM: {}", actual.combined());
    assert_eq!(actual.code(), 0, "DREAM: {}", actual.combined());
    assert_eq!(
        actual.stdout.trim(),
        stock.stdout.trim(),
        "DREAM flat sizes must match pinned OTP: {}",
        actual.combined()
    );
}

#[test]
fn flat_size_hamt_high_local_port_keys_ignore_port_table_limit() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    // V4_PORT_EXT carries the full 64-bit local ID. These ports need not be
    // open: binary_to_term accepts their local node and creation identity.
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
            .env("DREAM_OTP_ROOT", otp.root())
            .env("DREAM_LOG", "off")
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
