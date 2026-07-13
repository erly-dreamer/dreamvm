//! Differential: the JWT signature primitives real hex packages (`jose`,
//! `joken`) stand on -- HS256 / RS256 / ES256 sign+verify over `:crypto` and
//! `:public_key` -- vs OTP 29.0.1.
//!
//! `jose` and `joken` are pure Erlang/Elixir: a JWS is base64url(header) `.`
//! base64url(payload) `.` base64url(signature), where the signature is
//! `crypto:mac(hmac, sha256, ...)` (HS256), `crypto:sign(rsa, sha256, ...)`
//! (RS256, RSASSA-PKCS1-v1_5), or `crypto:sign(ecdsa, sha256, ...)` (ES256,
//! ECDSA-P256). No custom NIF -- every byte routes into DREAM's crypto /
//! public_key BIF surface. A wrong signature, a wrong base64url alphabet, or a
//! verify that accepts a tampered token is a real, load-bearing auth bug.
//!
//! The battery runs identically under OTP escript and `dreamvm escript`; the
//! `tag|value` projection must match line-for-line. HS256 is fully
//! deterministic, so the WHOLE signed token is asserted byte-for-byte. RS256 /
//! ES256 key generation and the ECDSA per-signature nonce are randomized, so
//! those legs assert the deterministic observables -- verify-accepts-genuine,
//! verify-rejects-tampered, signature length -- which must agree across the two
//! VMs. jose itself is driven end-to-end (with its real HS256 token asserted
//! byte-identical to the OTP oracle) in `dream_hex_nif_packages_e2e`.

mod support;
use support::{mise_otp_root, result_lines, run_dream_escript, run_otp_escript};

const BATTERY: &str = r##"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    emit("b64url", b64u(<<"the quick brown fox\x00\xff\x{1F600}"/utf8>>)),
    hs256(),
    rs256(),
    es256(),
    ok.

emit(Tag, Val) -> io:format("~s|~s~n", [Tag, Val]).

%% RFC 4648 base64url, unpadded -- the JWT wire encoding.
b64u(Bin) ->
    S = base64:encode(Bin),
    NoPad = binary:replace(S, <<"=">>, <<>>, [global]),
    T1 = binary:replace(NoPad, <<"+">>, <<"-">>, [global]),
    binary:replace(T1, <<"/">>, <<"_">>, [global]).

%% HS256 -- HMAC-SHA256; fully deterministic, so assert the whole token.
hs256() ->
    Key = <<"my-256-bit-secret-key-for-hs256!">>,
    Header = b64u(<<"{\"alg\":\"HS256\",\"typ\":\"JWT\"}">>),
    Payload = b64u(<<"{\"sub\":\"1234567890\",\"admin\":true}">>),
    SigningInput = <<Header/binary, ".", Payload/binary>>,
    Sig = b64u(crypto:mac(hmac, sha256, Key, SigningInput)),
    Token = <<SigningInput/binary, ".", Sig/binary>>,
    emit("hs256_token", Token),
    Recomputed = b64u(crypto:mac(hmac, sha256, Key, SigningInput)),
    emit("hs256_verify", atom_to_list(Sig =:= Recomputed)),
    emit("hs256_reject_wrongkey",
         atom_to_list(Sig =/= b64u(crypto:mac(hmac, sha256, <<"other-key-32-bytes-long-padding!">>, SigningInput)))).

%% RS256 -- RSASSA-PKCS1-v1_5 + SHA256.
rs256() ->
    {Pub, Priv} = crypto:generate_key(rsa, {2048, 65537}),
    Msg = <<"header.payload.rs256">>,
    Sig = crypto:sign(rsa, sha256, Msg, Priv),
    emit("rs256_sig_2048bit", atom_to_list(byte_size(Sig) =:= 256)),
    emit("rs256_verify_ok", atom_to_list(crypto:verify(rsa, sha256, Msg, Sig, Pub))),
    emit("rs256_verify_tampered_msg",
         atom_to_list(crypto:verify(rsa, sha256, <<"tampered">>, Sig, Pub))),
    Bad = crypto:exor(Sig, <<1, 0:2040>>),
    emit("rs256_verify_tampered_sig",
         atom_to_list(crypto:verify(rsa, sha256, Msg, Bad, Pub))).

%% ES256 -- ECDSA on P-256 (secp256r1) + SHA256.
es256() ->
    {Pub, Priv} = crypto:generate_key(ecdh, secp256r1),
    Msg = <<"header.payload.es256">>,
    Sig = crypto:sign(ecdsa, sha256, Msg, [Priv, secp256r1]),
    emit("es256_verify_ok",
         atom_to_list(crypto:verify(ecdsa, sha256, Msg, Sig, [Pub, secp256r1]))),
    emit("es256_verify_tampered_msg",
         atom_to_list(crypto:verify(ecdsa, sha256, <<"tampered">>, Sig, [Pub, secp256r1]))),
    %% A P-256 ECDSA signature is DER-encoded (SEQUENCE of two INTEGERs); assert
    %% the shape crypto returns rather than a fixed length (leading-zero r/s
    %% trims a byte), so the check is stable across key draws.
    emit("es256_sig_is_der_seq",
         atom_to_list(byte_size(Sig) >= 68 andalso byte_size(Sig) =< 72
                      andalso binary:first(Sig) =:= 16#30)).
"##;

/// HS256 / RS256 / ES256 sign+verify produce a byte-identical projection on
/// DREAM (native `crypto` / `public_key` BIFs) and OTP 29.0.1. This is the JWT
/// signature surface every `jose` / `joken` token round-trip depends on; a
/// divergence would route straight into DREAM's crypto BIF layer.
#[test]
fn dream_jwt_crypto_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_jwt_crypto_matches_otp requires mise OTP 29.0.1");
        return;
    };
    let dir = std::env::temp_dir().join(format!(
        "dream-jwt-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).expect("mkdir jwt temp");
    let script = dir.join("jwt_battery.escript");
    std::fs::write(&script, BATTERY).expect("write jwt battery");

    let otp = result_lines(&run_otp_escript(&otp_root, &script, &[]));
    // Sanity gate: the oracle must complete the whole battery.
    assert!(
        otp.len() >= 11,
        "OTP 29.0.1 JWT battery emitted too few lines ({}); driver likely broke:\n{}",
        otp.len(),
        otp.join("\n")
    );
    // Every genuine verify must accept and every tampered/wrong-key verify must
    // reject on the oracle -- guards against a battery that trivially matches
    // because both engines error out the same way.
    assert!(
        otp.iter().any(|l| l == "hs256_verify|true")
            && otp.iter().any(|l| l == "rs256_verify_ok|true")
            && otp.iter().any(|l| l == "es256_verify_ok|true")
            && otp.iter().any(|l| l == "rs256_verify_tampered_msg|false")
            && otp.iter().any(|l| l == "es256_verify_tampered_msg|false"),
        "OTP oracle did not show the expected accept/reject pattern:\n{}",
        otp.join("\n")
    );

    let dream = result_lines(&run_dream_escript(&otp_root, &script, &[]));
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(
        dream, otp,
        "DREAM JWT (HS256/RS256/ES256) diverged from OTP 29.0.1 -- a divergence \
         routes into DREAM's crypto / public_key BIF layer"
    );
}
