//! Differential: the `jiffy` JSON package (native in DREAM) vs OTP's own
//! `json` stdlib module as the oracle.
//!
//! `jiffy` is a C-NIF package in the wild; DREAM ships a native Rust kernel for
//! the `jiffy` module (`dreamvm-bif-jiffy`), so `jiffy:encode/1,2` /
//! `jiffy:decode/1,2` ARE the package on DREAM -- there is no separate wrapper
//! `.beam` to load. OTP escript has no `jiffy`, but OTP 27+ ships `json`, whose
//! `decode` also yields maps. This battery is engine-parameterised by its one
//! argument (`jiffy` | `json`): the harness runs the `jiffy` engine under DREAM
//! and the `json` engine under OTP, then asserts the canonical (sorted-key)
//! rendering of the decoded document agrees, and that a jiffy encode round-trip
//! re-parses to the same document. Divergence routes into DREAM's jiffy kernel.
//!
//! `jiffy` is also exercised in-VM (jiffy encode -> jiffy decode -> identity)
//! purely on DREAM; the cross-engine leg is what pins it to OTP semantics.

mod support;
use support::{mise_otp_root, result_lines, run_dream_escript, run_otp_escript};

const BATTERY: &str = r##"#!/usr/bin/env escript
%%! -noshell
main([Engine]) ->
    Json = <<"{\"name\":\"dream\",\"nums\":[1,2,3],\"nested\":{\"ok\":true,\"n\":null},"
             "\"unicode\":\"\\u00e9\\u4e2d\",\"f\":1.5,\"neg\":-42}">>,
    Decoded = decode(Engine, Json),
    emit("decode", canon(Decoded)),
    %% Encode a fixed term, then re-decode with the SAME engine so per-engine
    %% formatting (spacing / key order) normalises out and only the SEMANTICS
    %% are compared across engines.
    Term = #{<<"z">> => 1, <<"a">> => [true, false, null],
             <<"m">> => #{<<"k">> => <<"v">>}, <<"s">> => <<"hi">>},
    Encoded = encode(Engine, Term),
    emit("encode_reparse", canon(decode(Engine, iolist_to_binary(Encoded)))),
    ok.

emit(Tag, Val) -> io:format("~s|~s~n", [Tag, Val]).

decode("jiffy", Bin) -> jiffy:decode(Bin, [return_maps]);
decode("json", Bin)  -> {V, ok, <<>>} = json:decode(Bin, ok, #{}), V.

encode("jiffy", Term) -> jiffy:encode(Term);
encode("json", Term)  -> json:encode(Term).

%% Canonical, sorted-key rendering so a jiffy map and a json map with the same
%% contents render to the same string regardless of internal ordering.
canon(M) when is_map(M) ->
    Pairs = [ [binary_to_list(iolist_to_binary(K)), $:, canon(V)]
              || {K, V} <- lists:sort(maps:to_list(M)) ],
    lists:flatten(["{", lists:join(",", Pairs), "}"]);
canon(L) when is_list(L) ->
    lists:flatten(["[", lists:join(",", [canon(X) || X <- L]), "]"]);
canon(B) when is_binary(B) -> lists:flatten(["\"", binary_to_list(B), "\""]);
canon(true) -> "true";
canon(false) -> "false";
canon(null) -> "null";
canon(N) when is_integer(N) -> integer_to_list(N);
canon(F) when is_float(F) -> float_to_list(F, [{decimals, 4}]);
canon(X) -> lists:flatten(io_lib:format("~p", [X])).
"##;

/// DREAM's native `jiffy` decode/encode agrees with OTP 29.0.1's `json` stdlib
/// module on a real JSON document (nested objects, arrays, unicode escapes,
/// negative and floating-point numbers, `true`/`false`/`null`). The comparison
/// is over the canonical sorted-key rendering, so it pins the SEMANTICS
/// (structure + values) rather than incidental byte formatting.
#[test]
fn dream_jiffy_matches_otp_json() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_jiffy_matches_otp_json requires mise OTP 29.0.1");
        return;
    };
    let dir = std::env::temp_dir().join(format!(
        "dream-jiffy-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).expect("mkdir jiffy temp");
    let script = dir.join("jiffy_battery.escript");
    std::fs::write(&script, BATTERY).expect("write jiffy battery");

    // Oracle: OTP's own `json` module (jiffy is not on the OTP escript path).
    let otp = result_lines(&run_otp_escript(&otp_root, &script, &["json"]));
    assert!(
        otp.iter().any(|l| l.starts_with("decode|"))
            && otp.iter().any(|l| l.starts_with("encode_reparse|")),
        "OTP 29.0.1 json oracle did not emit the expected lines:\n{}",
        otp.join("\n")
    );

    // DREAM: the native `jiffy` kernel.
    let dream = result_lines(&run_dream_escript(&otp_root, &script, &["jiffy"]));
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(
        dream, otp,
        "DREAM jiffy decode/encode diverged from OTP 29.0.1's json module -- a \
         divergence routes into DREAM's native jiffy kernel (dreamvm-bif-jiffy)"
    );
}
