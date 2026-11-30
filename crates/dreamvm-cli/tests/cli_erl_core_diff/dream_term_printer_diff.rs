//! Differential: the ERTS term printer, DREAM vs the pinned OTP.
//!
//! `erlang:display/1` (`bif.c` `display_1`) writes `erts_printf("%.*T\n", INT_MAX, T)`
//! to standard output, which on Unix puts a CR before the LF. `erts_internal:term_to_string/2`
//! (`bif.c` `erts_internal_term_to_string_2`) returns the same printer's bytes as a list of
//! integers under a limit that must be a small integer strictly between 1 and `INT_MAX`, or
//! `undefined`; `init` builds its "Runtime terminating during boot (...)" slogans with it.
//! The printer handles atom quoting, Latin-1 string detection, binary and bitstring forms,
//! `%.6e` floats, fun, map, and native-record spellings, and the precision budget that ends
//! a truncated term in `"... "`.
//!
//! Identity numbers and map entry order are VM-specific: each VM allocates its own local pid
//! and reference numbers, prints a remote node's channel as its own atom-table slot, and may
//! print map entries in its own internal key order. Display output normalizes those VM-specific
//! numbers and sorts untruncated `#{...}` map entries; `term_to_string` verifies multi-key maps
//! via `erl_scan`/`erl_parse` round-trip and `"..."` truncation.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::{Command, Output};
use std::time::Duration;

use support::{TempDir, dream_bin, otp_root, tempdir};

/// A compiled module for terms the shell cannot make: local funs of real code and
/// native records (OTP 29).
const PROBE_MODULE: &str = r#"
-module(term_printer_probe).
-export([terms/0, multi_records/0]).
-export_record([point, single]).
-record #point{x = 0, y, printer_probe_zeta = z}.
-record #single{x = 0}.
-record #'Quoted rec'{}.
terms() ->
    Self = self(),
    [#single{}, #'Quoted rec'{},
     fun(A) -> A + 1 end, fun(A) -> {Self, A} end, fun terms/0, fun erlang:display/1].
multi_records() ->
    [#point{y = 1}, #point{x = 'X', y = "s", printer_probe_zeta = <<1>>}].
"#;

/// Binds `Ts` (terms whose printed text is order-independent across VMs), `MultiMaps`
/// and `MultiRecords` (multi-key maps and multi-field native records whose entry order
/// follows VM-internal atom/key order), `Ids` (identities), and the external identities
/// `EPid`, `EPort`, `ERef` on node `dream@printer`.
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
      #{}, #{1 => one}, #{k => #{n => [1]}},
      fun lists:map/2, fun erlang:'+'/2, erlang:make_fun('Mod', 'Fun', 0),
      erlang:make_fun(m, list_to_atom([233]), 1), fun(X) -> X end,
      list_to_port("#Port<0.7>")
      | term_printer_probe:terms()],
MultiMaps = [
      #{1 => a, 2.0 => b, {t} => c, <<"k">> => d, "s" => e, [] => f},
      #{Zebra => 1, Alpha => 2},
      #{a => 1, 1 => 2, "x" => 3},
      #{1 => 2, 3 => 4}],
MultiRecords = term_printer_probe:multi_records(),
Ids = [self(), make_ref(), EPid, EPort, ERef, {'EXIT', self(), normal}, [self(), make_ref()]],
"##;

/// Wall bound of one runtime leg. A test runs two serial legs, which must fit under the
/// nextest cap with room for the probe compile.
const LEG_BOUND: Duration = Duration::from_secs(60);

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
        .env("DREAMVM_OTP_ROOT", otp)
        .env("RUST_LOG", "off");
    let out = support::output_bounded(&mut command, LEG_BOUND);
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
/// which `list_to_port/1` chose. Local pids and references keep their component count.
/// Quoted strings and atoms are data and are kept as printed, like every other byte.
fn normalize_identities(text: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        if text[i] == b'"' || text[i] == b'\'' {
            let end = skip_quoted(text, i, text[i]);
            out.extend_from_slice(&text[i..end]);
            i = end;
            continue;
        }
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
                ("0", _) => out.extend_from_slice(format!("0.LOCAL{}", groups.len()).as_bytes()),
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

/// Skip a quoted string (`"..."`) or quoted atom (`'...'`) starting at `bytes[idx]`,
/// returning the index after the closing quote.
fn skip_quoted(bytes: &[u8], start: usize, quote: u8) -> usize {
    let mut i = start + 1;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i = (i + 2).min(bytes.len());
        } else if bytes[i] == quote {
            return i + 1;
        } else {
            i += 1;
        }
    }
    bytes.len()
}

/// Normalizes untruncated `#{...}` map literals and `#Mod:Rec{...}` native-record
/// literals in printed Erlang bytes by sorting each container's top-level comma-separated
/// entries lexicographically while preserving the exact byte representation of every key,
/// field name, and value.
fn normalize_maps(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'"' || bytes[i] == b'\'' {
            let end = skip_quoted(bytes, i, bytes[i]);
            out.extend_from_slice(&bytes[i..end]);
            i = end;
        } else if bytes[i] == b'#'
            && let Some(brace_idx) = braced_hash_header_end(bytes, i)
            && let Some((normalized, end)) = normalize_braced_at(bytes, i, brace_idx)
        {
            out.extend_from_slice(&normalized);
            i = end;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out
}

/// Returns the index of `{` if `bytes[start..]` begins a `#{...}` map or `#Mod:Rec{...}`
/// native record.
fn braced_hash_header_end(bytes: &[u8], start: usize) -> Option<usize> {
    debug_assert_eq!(bytes[start], b'#');
    let after_hash = start + 1;
    if bytes.get(after_hash) == Some(&b'{') {
        return Some(after_hash);
    }
    let after_mod = skip_atom_token(bytes, after_hash)?;
    if bytes.get(after_mod) != Some(&b':') {
        return None;
    }
    let after_rec = skip_atom_token(bytes, after_mod + 1)?;
    (bytes.get(after_rec) == Some(&b'{')).then_some(after_rec)
}

fn skip_atom_token(bytes: &[u8], start: usize) -> Option<usize> {
    let first = *bytes.get(start)?;
    if first == b'\'' {
        let end = skip_quoted(bytes, start, b'\'');
        return (end > start + 1 && bytes.get(end - 1) == Some(&b'\'')).then_some(end);
    }
    if !first.is_ascii_lowercase() {
        return None;
    }
    let mut i = start + 1;
    while let Some(&b) = bytes.get(i) {
        if b.is_ascii_alphanumeric() || b == b'_' || b == b'@' {
            i += 1;
        } else {
            break;
        }
    }
    Some(i)
}

fn normalize_braced_at(bytes: &[u8], start: usize, brace_idx: usize) -> Option<(Vec<u8>, usize)> {
    debug_assert_eq!(bytes[brace_idx], b'{');
    let prefix = &bytes[start..=brace_idx];
    let mut i = brace_idx + 1;
    let mut depth_brace = 1usize;
    let mut depth_bracket = 0usize;
    let mut depth_bin = 0usize;
    let mut entries: Vec<Vec<u8>> = Vec::new();
    let mut entry_start = i;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' || b == b'\'' {
            i = skip_quoted(bytes, i, b);
            continue;
        }
        if i + 1 < bytes.len() && bytes[i] == b'<' && bytes[i + 1] == b'<' {
            depth_bin += 1;
            i += 2;
            continue;
        }
        if depth_bin > 0 && i + 1 < bytes.len() && bytes[i] == b'>' && bytes[i + 1] == b'>' {
            depth_bin -= 1;
            i += 2;
            continue;
        }
        match b {
            b'{' => depth_brace += 1,
            b'}' => {
                depth_brace -= 1;
                if depth_brace == 0 {
                    if i > entry_start {
                        entries.push(normalize_maps(&bytes[entry_start..i]));
                    } else if !entries.is_empty() {
                        // A trailing separator: leave the container as printed.
                        return None;
                    }
                    if entries.iter().any(|e| e.ends_with(b"...")) {
                        return None;
                    }
                    entries.sort();
                    let mut out = Vec::new();
                    out.extend_from_slice(prefix);
                    for (idx, entry) in entries.iter().enumerate() {
                        if idx > 0 {
                            out.push(b',');
                        }
                        out.extend_from_slice(entry);
                    }
                    out.push(b'}');
                    return Some((out, i + 1));
                }
            }
            b'[' => depth_bracket += 1,
            b']' => depth_bracket = depth_bracket.saturating_sub(1),
            b',' if depth_brace == 1 && depth_bracket == 0 && depth_bin == 0 => {
                entries.push(normalize_maps(&bytes[entry_start..i]));
                entry_start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    None
}

#[test]
fn normalize_identities_keeps_shapes_and_carried_numbers() {
    assert_eq!(
        normalize_identities(b"{<0.65538.1>,#Ref<0.0.0.12351>,<<1,2>>,#Port<0.7>}\r\n"),
        b"{<0.LOCAL3>,#Ref<0.LOCAL4>,<<1,2>>,#Port<0.7>}\r\n"
    );
    // Quoted data that looks like an identity is not an identity.
    assert_eq!(
        normalize_identities(b"{\"<0.1.2>\",'#Ref<0.1.2.3>',<0.1.2>}"),
        b"{\"<0.1.2>\",'#Ref<0.1.2.3>',<0.LOCAL3>}"
    );
    assert_eq!(
        normalize_identities(b"[<10555.123.45>,#Port<10555.900>,#Ref<10555.3.2.1>]"),
        b"[<CHANNEL.123.45>,#Port<CHANNEL.900>,#Ref<CHANNEL.3.2.1>]"
    );
}

#[test]
fn normalize_maps_sorts_entries_preserving_formatting() {
    assert_eq!(
        normalize_maps(b"#{b => 1,a => #{y => 2,x => 1},\"c,d\" => 3}"),
        b"#{\"c,d\" => 3,a => #{x => 1,y => 2},b => 1}"
    );
    // A trailing separator is not erased.
    assert_eq!(normalize_maps(b"#{b => 1,a => 2,}"), b"#{b => 1,a => 2,}");
    assert_eq!(
        normalize_maps(b"#term_printer_probe:point{y=1,x=0,printer_probe_zeta=z}"),
        b"#term_printer_probe:point{printer_probe_zeta=z,x=0,y=1}"
    );
}

#[test]
fn display_prints_every_term_like_otp() {
    let Some(otp) = otp_root() else { return };
    let ebin = compile_probe(&otp);
    let expr = "[erlang:display(T) || T <- Ts ++ MultiMaps ++ MultiRecords ++ Ids], halt().";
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
    let [stock_text, dream_text] =
        [&stock, &dream].map(|o| normalize_maps(&normalize_identities(&o.stdout)));
    // Latin-1 string characters are raw bytes, not UTF-8: compare bytes.
    assert!(
        dream_text == stock_text,
        "DREAM:\n{}\nOTP:\n{}",
        String::from_utf8_lossy(&dream_text),
        String::from_utf8_lossy(&stock_text)
    );
}

#[test]
fn term_to_string_matches_otp() {
    let Some(otp) = otp_root() else { return };
    let ebin = compile_probe(&otp);
    let expr = r##"
Big = [lists:duplicate(100, $a), lists:seq(1, 50), {a, {b, {c, {d, {e}}}}}, <<1, 2, 3, 4, 5, 6>>,
       <<"abcdefgh">>, [aaaa, bbbb, cccc], 'a long atom name', {'EXIT', foo},
       fun lists:map/2, [1 | tail], #{1 => 2}, "ab\ncd", 1 bsl 100, 1.5],
Out = fun(V) -> io:format("~w~n", [V]) end,
Verdict = fun(Name, V) -> io:format("VERDICT ~s ~w~n", [Name, V]) end,
[Out(erts_internal:term_to_string(T)) || T <- Ts],
[Out(erts_internal:term_to_string(T, L)) || T <- Ts, L <- [2, 3, 4, 7]],
[Out(erts_internal:term_to_string(T, L))
 || T <- Big, L <- [2, 3, 4, 5, 6, 7, 10, 20, 32768, 2147483646, undefined]],
Out([try erts_internal:term_to_string(x, L) catch C:R:S -> {C, R, hd(S)} end
     || L <- [0, 1, -1, 2147483647, 2147483648, 1 bsl 100, 2.0, [], bad, "10", {10}]]),
Channelless = fun(Text) -> lists:dropwhile(fun(C) -> C =/= $. end, Text) end,
Verdict("identities", [erts_internal:term_to_string(I) =:= ToList(I)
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
Trunc = fun(M, L) ->
            %% A truncated print is a prefix of the full print plus "... ".
            S = erts_internal:term_to_string(M, L),
            Full = erts_internal:term_to_string(M),
            lists:suffix("... ", S) andalso S =/= Full
                andalso lists:prefix(lists:sublist(S, length(S) - 4), Full)
        end,
Verdict("map-roundtrip", [Parse(M) || M <- MultiMaps]),
Verdict("map-truncation", [[Trunc(M, L) || L <- [2, 3, 4]] || M <- MultiMaps]),
[Out(erts_internal:term_to_string(R, L)) || R <- MultiRecords, L <- [2, 3, 4, 7]],
Verdict("record-truncation", [[Trunc(R, L) || L <- [26, 27]] || R <- MultiRecords]),
[io:format("REC:~ts~n", [erts_internal:term_to_string(R)]) || R <- MultiRecords],
Verdict("large-map-roundtrip", [Parse(maps:from_list([{I, {I}} || I <- lists:seq(1, N)])) || N <- [33, 100, 1000]]),
halt().
"##;
    let [stock, dream] = [false, true].map(|dream| run(dream, &otp, &ebin, expr));
    let [stock_norm, dream_norm] = [&stock, &dream].map(|o| normalize_maps(&o.stdout));
    let stock_text = String::from_utf8_lossy(&stock_norm);
    // The oracle itself must report every independent check as true, so equal
    // `false` verdicts from both VMs cannot pass.
    for (name, expected) in [
        (
            "identities",
            "[true,true,true,true,true,true,true,true,true,true,true,true,true,true,true]",
        ),
        ("map-roundtrip", "[true,true,true,true]"),
        (
            "map-truncation",
            "[[true,true,true],[true,true,true],[true,true,true],[true,true,true]]",
        ),
        ("record-truncation", "[[true,true],[true,true]]"),
        ("large-map-roundtrip", "[true,true,true]"),
    ] {
        let line = format!("VERDICT {name} {expected}\n");
        assert!(
            stock_text.contains(&line),
            "OTP oracle lacks `{line}`: {stock_text}"
        );
    }
    assert!(
        dream_norm == stock_norm,
        "DREAM:\n{}\nOTP:\n{stock_text}",
        String::from_utf8_lossy(&dream_norm)
    );
}
