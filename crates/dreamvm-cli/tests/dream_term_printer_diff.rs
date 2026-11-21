//! Differential: the ERTS term printer, DREAM vs the pinned OTP.
//!
//! `erlang:display/1` (`bif.c` `display_1`) writes `erts_printf("%.*T\n", INT_MAX, T)`
//! to standard output, which on Unix puts a CR before the LF. `erts_internal:term_to_string/2`
//! (`bif.c` `erts_internal_term_to_string_2`) returns the same printer's bytes as a list of
//! integers under a limit that must be a small integer strictly between 1 and `INT_MAX`, or
//! `undefined`; `init` builds its "Runtime terminating during boot (...)" slogans with it.
//! The printer is `erl_printf_term.c`: its atom quoting, Latin-1 string detection, binary
//! and bitstring forms, `%.6e` floats, fun, map, and native-record spellings, and the one
//! precision budget that ends a truncated term in `"... "`.
//!
//! Identity numbers are VM-specific: each VM allocates its own local pid and reference
//! numbers, and ERTS prints a remote node's channel as the index of its node-name atom in
//! that VM's atom table. The display comparison replaces exactly those numbers with
//! placeholders; `term_to_string` checks identities against `pid_to_list/1` and friends and
//! compares the numbers an external identity carries. A map with more than 32 keys prints
//! in each VM's own hash order, so it is compared by parsing the printed text back.

mod support;

use std::path::Path;
use std::process::{Command, Output};

use support::{TempDir, dream_bin, otp_root, tempdir};

/// A compiled module for terms the shell cannot make: local funs of real code and
/// native records (OTP 29).
const PROBE_MODULE: &str = r#"
-module(term_printer_probe).
-export([terms/0]).
-export_record([point]).
-record #point{x = 0, y, printer_probe_zeta = z}.
-record #'Quoted rec'{}.
terms() ->
    Self = self(),
    [#point{y = 1}, #point{x = 'X', y = "s", printer_probe_zeta = <<1>>}, #'Quoted rec'{},
     fun(A) -> A + 1 end, fun(A) -> {Self, A} end, fun terms/0, fun erlang:display/1].
"#;

/// Binds `Ts` (terms whose text is the same on every VM), `Ids` (identities), and the
/// external identities `EPid`, `EPort`, `ERef` on node `dream@printer`.
const TERMS: &str = r##"
Ext = fun(Tag, Rest) -> binary_to_term(<<131, Tag, 119, 13, "dream@printer", Rest/binary>>) end,
EPid = Ext(88, <<123:32, 45:32, 7:32>>),
EPort = Ext(120, <<900:64, 7:32>>),
ERef = binary_to_term(<<131, 90, 3:16, 119, 13, "dream@printer", 7:32, 1:32, 2:32, 3:32>>),
<<_:3, Unaligned:24/bitstring, _:5>> = <<5:3, 1, 2, 3, 0:5>>,
<<_:1, UnalignedBits:11/bitstring, _:4>> = <<1:1, 255, 7:3, 0:4>>,
Zebra = list_to_atom("term_printer_zebra"), Alpha = list_to_atom("term_printer_alpha"),
Ts = [atom, 'Atom', 'with space', '', 'it\'s', 'back\\slash', 'a@b', 'a.b', '_x', x_1, aB9_,
      list_to_atom([233]), list_to_atom([196]), list_to_atom([223]), list_to_atom([955]),
      list_to_atom([97, 247]), list_to_atom([97, 215]),
      list_to_atom([97, 7, 10, 9, 13, 8, 11, 12, 0, 127, 128, 159, 160, 27]),
      0, 42, -42, (1 bsl 59) - 1, 1 bsl 59, -(1 bsl 59), 1 bsl 64, -(1 bsl 64), 1 bsl 200,
      -(1 bsl 200) + 7,
      0.0, -0.0, 1.0, 0.1, 1.5e300, 1.0e-300, 123456789.0, -2.5, 5.0e-324,
      [], "abc", "a\"b\\c", "tab\there", "nl\n", "cr\r", [233, 228], [7], "x" ++ [128], [32],
      [160], [255], [256], [1 | 2], [a | b], [1, 2, 3], [[]], [$a | $b], ["ab"], [$a, -1],
      [$a, 1.0], lists:seq(1, 5) ++ improper,
      {}, {a}, {a, {b, {c}}}, {[1, 2], {3, 4}}, {'EXIT', foo, [bar]},
      <<>>, <<"hello">>, <<"q\"uote">>, <<"back\\slash">>, <<1, 2, 3>>, <<"abc", 0>>, <<127>>,
      <<"~">>, <<5:3>>, <<1, 5:3>>, <<"ab", 1:1>>, Unaligned, UnalignedBits,
      #{}, #{1 => one}, #{1 => a, 2.0 => b, {t} => c, <<"k">> => d, "s" => e, [] => f},
      #{k => #{n => [1]}}, #{Zebra => 1, Alpha => 2}, #{a => 1, 1 => 2, "x" => 3},
      fun lists:map/2, fun erlang:'+'/2, erlang:make_fun('Mod', 'Fun', 0),
      erlang:make_fun(m, list_to_atom([233]), 1), fun(X) -> X end,
      list_to_port("#Port<0.7>")
      | term_printer_probe:terms()],
Ids = [self(), make_ref(), EPid, EPort, ERef, {'EXIT', self(), normal}, [self(), make_ref()]],
"##;

/// Runs `expr` after [`TERMS`] with the probe module on the code path. Each runtime gets
/// its own working directory, so a crash dump from one cannot be mistaken for the other's.
fn run(dream: bool, otp: &Path, ebin: &Path, expr: &str) -> Output {
    let mut command = if dream {
        let mut c = Command::new(dream_bin());
        c.arg("erl");
        c
    } else {
        Command::new(otp.join("bin/erl"))
    };
    let cwd = tempdir(if dream {
        "printer-dream"
    } else {
        "printer-otp"
    });
    command
        .args(["-noshell", "-boot", "no_dot_erlang", "-pa"])
        .arg(ebin)
        .arg("-eval")
        .arg(format!("{TERMS}{expr}"))
        .current_dir(&cwd)
        .env("DREAM_OTP_ROOT", otp)
        .env("RUST_LOG", "off");
    let out = command.output().expect("run term printer probe");
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}: {}",
        if dream { "DREAM" } else { "OTP" },
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

fn compile_probe(otp: &Path) -> TempDir {
    let ebin = tempdir("printer-ebin");
    support::erlc(
        &otp.join("bin/erlc"),
        &ebin,
        &[("term_printer_probe", PROBE_MODULE)],
    );
    ebin
}

/// Replaces the VM-specific identity numbers in printed text: all numbers of a local pid or
/// reference (channel `0`), and the channel of a remote one. A local port keeps its number,
/// which `list_to_port/1` chose. Every other byte is kept.
fn normalize_identities(text: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        let rest = &text[i..];
        let prefix = [&b"#Ref<"[..], b"#Port<", b"<"]
            .into_iter()
            .find(|p| rest.starts_with(p));
        if let Some(prefix) = prefix
            && let Some((groups, len)) = dotted_numbers(&rest[prefix.len()..])
            && (prefix != b"<" || groups.len() == 3)
        {
            out.extend_from_slice(prefix);
            match (groups[0], prefix) {
                ("0", b"#Port<") => out.extend_from_slice(groups.join(".").as_bytes()),
                ("0", _) => out.extend_from_slice(b"0.LOCAL"),
                (_, _) => {
                    out.extend_from_slice(b"CHANNEL");
                    for group in &groups[1..] {
                        out.push(b'.');
                        out.extend_from_slice(group.as_bytes());
                    }
                }
            }
            out.push(b'>');
            i += prefix.len() + len;
        } else {
            out.push(text[i]);
            i += 1;
        }
    }
    out
}

/// `N.N...N>` at the start of `bytes`: the numbers and the length including the `>`.
fn dotted_numbers(bytes: &[u8]) -> Option<(Vec<&str>, usize)> {
    let end = bytes.iter().position(|&b| b == b'>')?;
    let body = std::str::from_utf8(&bytes[..end]).ok()?;
    let groups: Vec<&str> = body.split('.').collect();
    let numeric = |g: &&str| !g.is_empty() && g.bytes().all(|b| b.is_ascii_digit());
    (groups.len() >= 2 && groups.iter().all(numeric)).then_some((groups, end + 1))
}

#[test]
fn normalize_identities_keeps_shapes_and_carried_numbers() {
    assert_eq!(
        normalize_identities(b"{<0.65538.1>,#Ref<0.0.0.12351>,<<1,2>>,#Port<0.7>}\r\n"),
        b"{<0.LOCAL>,#Ref<0.LOCAL>,<<1,2>>,#Port<0.7>}\r\n"
    );
    assert_eq!(
        normalize_identities(b"[<10555.123.45>,#Port<10555.900>,#Ref<10555.3.2.1>]"),
        b"[<CHANNEL.123.45>,#Port<CHANNEL.900>,#Ref<CHANNEL.3.2.1>]"
    );
}

#[test]
fn display_prints_every_term_like_otp() {
    let Some(otp) = otp_root() else { return };
    let ebin = compile_probe(&otp);
    let expr = "[erlang:display(T) || T <- Ts ++ Ids], halt().";
    let [stock, dream] = [false, true].map(|dream| run(dream, &otp, &ebin, expr));
    // Pins the CR LF line ending and a few spellings, so a shifted oracle fails here.
    let oracle = String::from_utf8_lossy(&stock.stdout);
    for line in [
        "atom",
        "'Atom'",
        "{'EXIT',foo,[bar]}",
        "1.000000e-01",
        "<<5:3>>",
    ] {
        assert!(
            oracle.contains(&format!("\r\n{line}\r\n"))
                || oracle.starts_with(&format!("{line}\r\n")),
            "OTP oracle lacks {line}: {oracle}"
        );
    }
    let [stock_text, dream_text] = [&stock, &dream].map(|o| normalize_identities(&o.stdout));
    assert_eq!(
        String::from_utf8_lossy(&dream_text),
        String::from_utf8_lossy(&stock_text)
    );
    // Latin-1 string characters are raw bytes, not UTF-8.
    assert_eq!(dream_text, stock_text);
}

#[test]
fn term_to_string_matches_otp() {
    let Some(otp) = otp_root() else { return };
    let ebin = compile_probe(&otp);
    let expr = r##"
Big = [lists:duplicate(100, $a), lists:seq(1, 50), {a, {b, {c, {d, {e}}}}}, <<1, 2, 3, 4, 5, 6>>,
       <<"abcdefgh">>, [aaaa, bbbb, cccc], 'a long atom name', {'EXIT', foo},
       fun lists:map/2, [1 | tail], #{1 => 2, 3 => 4}, "ab\ncd", 1 bsl 100, 1.5],
Out = fun(V) -> io:format("~w~n", [V]) end,
[Out(erts_internal:term_to_string(T)) || T <- Ts],
[Out(erts_internal:term_to_string(T, L)) || T <- Ts, L <- [2, 3, 4, 7]],
[Out(erts_internal:term_to_string(T, L))
 || T <- Big, L <- [2, 3, 4, 5, 6, 7, 10, 20, 32768, 2147483646, undefined]],
Out([try erts_internal:term_to_string(x, L) catch C:R:S -> {C, R, hd(S)} end
     || L <- [0, 1, -1, 2147483647, 2147483648, 1 bsl 100, 2.0, [], bad, "10", {10}]]),
Channelless = fun(Text) -> lists:dropwhile(fun(C) -> C =/= $. end, Text) end,
Out([erts_internal:term_to_string(I) =:= ToList(I)
     || {I, ToList} <- [{self(), fun erlang:pid_to_list/1}, {make_ref(), fun erlang:ref_to_list/1},
                        {EPid, fun erlang:pid_to_list/1}, {EPort, fun erlang:port_to_list/1},
                        {ERef, fun erlang:ref_to_list/1},
                        {list_to_port("#Port<0.7>"), fun erlang:port_to_list/1}]
                       ++ [{F, fun erlang:fun_to_list/1} || F <- Ts, is_function(F)]]),
Out([Channelless(erts_internal:term_to_string(I)) || I <- [EPid, EPort, ERef]]),
Parse = fun(M) ->
            {ok, Toks, _} = erl_scan:string(erts_internal:term_to_string(M) ++ "."),
            {ok, Back} = erl_parse:parse_term(Toks),
            Back =:= M
        end,
Out([Parse(maps:from_list([{I, {I}} || I <- lists:seq(1, N)])) || N <- [33, 100, 1000]]),
halt().
"##;
    let [stock, dream] = [false, true].map(|dream| run(dream, &otp, &ebin, expr));
    let stock_text = String::from_utf8_lossy(&stock.stdout);
    let identities = format!("[{}]\n", ["true"; 15].join(","));
    assert!(
        stock_text.contains(&identities) && stock_text.ends_with("[true,true,true]\n"),
        "OTP oracle: {stock_text}"
    );
    assert_eq!(String::from_utf8_lossy(&dream.stdout), stock_text);
}
