//! Differential: the SCRAM-SHA-256 authentication computation `postgrex`
//! (and any `pgscram` / SASL client) runs during a Postgres `AuthenticationSASL`
//! handshake -- PBKDF2-HMAC-SHA256, HMAC-SHA256, SHA-256, and XOR -- vs OTP
//! 29.0.1 AND the published RFC 7677 test vector.
//!
//! postgrex's SCRAM auth is pure Elixir/Erlang over `:crypto`: it derives
//! `SaltedPassword = PBKDF2(password, salt, i)`, then `ClientKey =
//! HMAC(SaltedPassword, "Client Key")`, `StoredKey = SHA256(ClientKey)`,
//! `ClientSignature = HMAC(StoredKey, AuthMessage)`, `ClientProof = ClientKey
//! XOR ClientSignature`, and `ServerSignature = HMAC(HMAC(SaltedPassword,
//! "Server Key"), AuthMessage)`. Every step routes into DREAM's crypto BIF
//! surface (`crypto:pbkdf2` via the HMAC loop, `crypto:mac/4`, `crypto:hash/2`,
//! `crypto:exor/2`). A wrong ClientProof fails the login; a wrong
//! ServerSignature means the client cannot authenticate the server.
//!
//! The inputs are RFC 7677 Section 3's worked example (user "user", password
//! "pencil", salt `W22ZaJ0SNY7soEsUEjb6gQ==`, i=4096, and the c/r nonce chain
//! from the RFC's message flow), so the ClientProof / ServerSignature are
//! PUBLISHED constants -- the oracle is checked against them (not
//! self-referential), then DREAM is checked against the oracle.

mod support;
use support::{mise_otp_root, result_lines, run_dream_escript, run_otp_escript};

const BATTERY: &str = r##"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Password = <<"pencil">>,
    Salt = base64:decode(<<"W22ZaJ0SNY7soEsUEjb6gQ==">>),
    Iterations = 4096,
    SaltedPassword = pbkdf2(Password, Salt, Iterations),
    ClientKey = crypto:mac(hmac, sha256, SaltedPassword, <<"Client Key">>),
    StoredKey = crypto:hash(sha256, ClientKey),
    %% AuthMessage = client-first-bare "," server-first "," client-final-no-proof
    %% for the RFC 7677 message flow.
    AuthMessage = <<"n=user,r=rOprNGfwEbeRWgbNEkqO,"
                    "r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,"
                    "s=W22ZaJ0SNY7soEsUEjb6gQ==,i=4096,"
                    "c=biws,r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0">>,
    ClientSignature = crypto:mac(hmac, sha256, StoredKey, AuthMessage),
    ClientProof = crypto:exor(ClientKey, ClientSignature),
    ServerKey = crypto:mac(hmac, sha256, SaltedPassword, <<"Server Key">>),
    ServerSignature = crypto:mac(hmac, sha256, ServerKey, AuthMessage),
    emit("scram_salted", hex(SaltedPassword)),
    emit("scram_storedkey", hex(StoredKey)),
    emit("scram_clientproof", hex(ClientProof)),
    emit("scram_serversig", hex(ServerSignature)).

emit(Tag, Val) -> io:format("~s|~s~n", [Tag, Val]).
hex(Bin) -> lists:flatten([io_lib:format("~2.16.0b", [B]) || <<B>> <= Bin]).

%% PBKDF2-HMAC-SHA256, dkLen = one 32-byte block (the SCRAM StoredKey width).
pbkdf2(Password, Salt, Iterations) ->
    U1 = crypto:mac(hmac, sha256, Password, <<Salt/binary, 1:32>>),
    pbkdf2_loop(Password, U1, U1, Iterations - 1).
pbkdf2_loop(_P, _U, Acc, 0) -> Acc;
pbkdf2_loop(P, U, Acc, N) ->
    U2 = crypto:mac(hmac, sha256, P, U),
    pbkdf2_loop(P, U2, crypto:exor(Acc, U2), N - 1).
"##;

/// The RFC 7677 Section 3 ClientProof (`dHzbZapWIk4jUhN+Ute9ytag9zjfMHgsqmmiz7AndVQ=`).
const RFC7677_CLIENT_PROOF: &str =
    "scram_clientproof|747cdb65aa56224e2352137e52d7bdcad6a0f738df30782caa69a2cfb0277554";
/// The RFC 7677 Section 3 ServerSignature (`6rri3RBi23WpRR/wtup+mMhUZUn/dB5nLTJRsjl95G4=`).
const RFC7677_SERVER_SIG: &str =
    "scram_serversig|eabae24d1062db75a9451ff0b6ea7e98c8546549ff741e672d3251b2397de46e";

/// The SCRAM-SHA-256 client-proof / server-signature chain byte-matches OTP
/// 29.0.1 AND the published RFC 7677 vector. This is the `postgrex` SASL
/// handshake crypto; a divergence would route into DREAM's crypto BIF surface.
/// The live-DB path (a real `AuthenticationSASL` exchange against a running
/// Postgres) is exercised in `dream_hex_nif_packages_e2e`'s ignored leg.
#[test]
fn dream_scram_crypto_matches_otp_and_rfc7677() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_scram_crypto_matches_otp_and_rfc7677 requires mise OTP 29.0.1");
        return;
    };
    let dir = std::env::temp_dir().join(format!(
        "dream-scram-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).expect("mkdir scram temp");
    let script = dir.join("scram_battery.escript");
    std::fs::write(&script, BATTERY).expect("write scram battery");

    let otp = result_lines(&run_otp_escript(&otp_root, &script, &[]));
    // KAT: the oracle itself must reproduce the RFC 7677 published constants --
    // this is what makes the comparison a real differential, not two engines
    // agreeing on a self-invented value.
    assert!(
        otp.iter().any(|l| l == RFC7677_CLIENT_PROOF),
        "OTP 29.0.1 SCRAM ClientProof did not match the RFC 7677 vector:\n{}",
        otp.join("\n")
    );
    assert!(
        otp.iter().any(|l| l == RFC7677_SERVER_SIG),
        "OTP 29.0.1 SCRAM ServerSignature did not match the RFC 7677 vector:\n{}",
        otp.join("\n")
    );

    let dream = result_lines(&run_dream_escript(&otp_root, &script, &[]));
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(
        dream, otp,
        "DREAM SCRAM-SHA-256 computation diverged from OTP 29.0.1 -- a divergence \
         routes into DREAM's crypto (pbkdf2/mac/hash/exor) BIF surface"
    );
}
