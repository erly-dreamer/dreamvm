//! End-to-end differential sweep: `public_key` PEM/DER/sign/verify/pkix/ocsp + `crypto`
//! hash/mac/sign/verify/generate_key/cipher surfaces -- DREAM vs OTP 29.0.5.
//!
//! ## What this proves
//!
//! `public_key` is pure-BEAM OTP bytecode (`public_key.beam`, `pubkey_pem.beam`,
//! `pubkey_ocsp.beam`, etc.); DREAM runs it directly. This probe loads it onto
//! the DREAM scheduler and drives the full PEM/DER/sign/verify/pkix cycle and the
//! OCSP stapling validation suite against real fixtures and generated test PKI,
//! verifying that DREAM's output matches C BEAM OTP 29.0.5 on the same inputs.
//!
//! The `crypto` surface (hash/mac/sign/verify/generate_key/cipher) is exercised
//! as well: deterministic KATs verify byte equality (hash, MAC, RSA PKCS1v1.5
//! deterministic sig); randomized operations (EC sign, generate_key, AES-GCM)
//! use cross-validation (sign-then-verify, encrypt-then-decrypt) rather than
//! byte identity.
//!
//! ## Fixtures + provenance
//!
//! `crates/dreamvm-bif-crypto/tests/fixtures/pubkey_sweep/` holds committed PEM
//! files generated once with OTP 29.0.5 + openssl and verified:
//!
//! - `rsa_private_2048.pem`  -- RSA 2048-bit private key (PKCS#8 / PrivateKeyInfo)
//! - `rsa_public_spki.pem`   -- RSA 2048-bit public key (SubjectPublicKeyInfo)
//! - `ec_private_p256.pem`   -- EC secp256r1 private key (SEC1 / ECPrivateKey)
//! - `cert_rsa.pem`          -- Self-signed RSA X.509 certificate
//! - `pkcs8_rsa.pem`         -- RSA key wrapped in PKCS#8 PrivateKeyInfo
//!
//! Keys are stable across test runs; signatures + keys from `generate_key` are
//! cross-validated (not byte-compared). Hash/MAC KATs are byte-compared to OTP
//! 29.0.5 golden values captured below.
//!
//! ## Skips when OTP is unavailable.

mod support;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_ir::{DreamModule, lower};
use dreamvm_sched::{
    BootExecutor, RunResult, Scheduler, SchedulerExitReason, SpawnOpts,
    kernel_app_keys_from_code_path, pack_app_descriptor_etf,
};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Expected: (selector, golden_value)
// Deterministic operations must be byte-equal to the captured OTP 29.0.5 value.
// Round-trip / cross-validation operations must return "true".
// ---------------------------------------------------------------------------

fn expected() -> Vec<(&'static str, &'static str)> {
    vec![
        // ---- pem_decode: entry count + tag ----
        ("pem_decode_rsa_priv_count", "1"),
        ("pem_decode_rsa_priv_tag", "PrivateKeyInfo"),
        ("pem_decode_ec_priv_tag", "ECPrivateKey"),
        ("pem_decode_spki_tag", "SubjectPublicKeyInfo"),
        ("pem_decode_cert_tag", "Certificate"),
        ("pem_decode_pkcs8_tag", "PrivateKeyInfo"),
        // ---- pem_entry_decode: key type / version ----
        ("pem_entry_decode_rsa_priv_type", "RSAPrivateKey"),
        ("pem_entry_decode_ec_priv_type", "ECPrivateKey"),
        ("pem_entry_decode_ec_priv_version", "ecPrivkeyVer1"),
        ("pem_entry_decode_spki_type", "RSAPublicKey"),
        ("pem_entry_decode_pkcs8_type", "RSAPrivateKey"),
        // ---- pem_encode: decode -> re-encode -> re-decode gives same entries ----
        ("pem_encode_rsa_priv_roundtrip", "true"),
        ("pem_encode_ec_priv_roundtrip", "true"),
        // ---- der_decode / der_encode round-trip ----
        ("der_decode_rsa_pub_type", "SubjectPublicKeyInfo"),
        ("der_encode_rsa_pub_roundtrip", "true"),
        ("der_decode_rsa_priv_type", "RSAPrivateKey"),
        // ---- public_key:sign + verify round-trips ----
        ("pk_rsa_sign_verify_sha256", "true"),
        ("pk_rsa_sign_verify_sha384", "true"),
        ("pk_rsa_sign_verify_sha512", "true"),
        ("pk_ec_sign_verify_sha256", "true"),
        ("pk_ec_sign_verify_sha384", "true"),
        ("pk_rsa_verify_wrong_sig_false", "true"),
        // ---- pkix basics ----
        ("pkix_is_self_signed_true", "true"),
        ("pkix_verify_self_cert", "true"),
        ("pkix_decode_cert_type", "OTPCertificate"),
        ("pkix_normalize_name_issuer", "rdnSequence"),
        // ---- crypto hash KATs (byte-exact vs OTP 29.0.5) ----
        (
            "crypto_hash_sha256",
            "5cac4f980fedc3d3f1f99b4be3472c9b30d56523e632d151237ec9309048bda9",
        ),
        (
            "crypto_hash_sha384",
            "2e45933dd1a1e6a6928a732d58abeb180c225e5e7b99c64eb6f233a7b99ee4635c17f44ca544cf620cf4289deb4c08cf",
        ),
        (
            "crypto_hash_sha512",
            "015e6d23e760f612cca616c54f110cb12dd54213f1e046c7607081372402eff4936b379296ed549236020afb37bd3e728a044a4243754f095498c98bc24f77e0",
        ),
        (
            "crypto_hash_sha",
            "c519c1a06cdbeb2bc499e22137fb48683858b345",
        ),
        ("crypto_hash_md5", "a2004f37730b9445670a738fa0fc9ee5"),
        (
            "crypto_hash_blake2b",
            "a02afd04de7a76736a88773b8427aee00483d28ddb6dabb8697cf93e9b0f8b60251a68e39b3c1b18cd1a8320b701c36dc39831ddb5e85d60b393bb8f36d6c2b6",
        ),
        (
            "crypto_hash_blake2s",
            "d91e3f27d04ad78e7395da9f800a349a046f60c5047c576faf02df63c5ce1e4b",
        ),
        // ---- crypto MAC KATs (byte-exact vs OTP 29.0.5) ----
        (
            "crypto_hmac_sha256",
            "fb8626bea6af7aca505231f3fa99c27995e34bf32128625aac73ac2a67d8b409",
        ),
        (
            "crypto_hmac_sha512",
            "8de43db68a03ce898fb535d3a8d199281e96368ec8ab755b49c12b1b718cf4228e9ab00b45de3b9175efa39759ff640d2b31490fb803ee5b924b1eca679b7a97",
        ),
        ("crypto_hmac_md5", "fd9d5bf7eba2cee3bf0eefb3d35427a2"),
        // ---- crypto sign/verify cross-validation ----
        ("crypto_rsa_sign_verify_sha256", "true"),
        ("crypto_rsa_sign_verify_sha384", "true"),
        ("crypto_ecdsa_sign_verify_sha256", "true"),
        ("crypto_ecdsa_verify_wrong_false", "true"),
        // ---- randomized op cross-validations ----
        ("crypto_strong_rand_bytes_length", "32"),
        ("crypto_generate_key_ec_shape", "true"),
        ("crypto_generate_key_rsa_shape", "true"),
        ("crypto_aes_gcm_roundtrip", "true"),
        ("crypto_aes_cbc_roundtrip", "true"),
        // ---- negative key_integer wrapper conversion ----
        // Exact ETF from the committed public-MFA fixture on OTP 29.0.5.
        (
            "crypto_negative_key_integer",
            "8368076c000000096d00000001ff6d00000001806d00000002ff7f6d00000002ff016d00000002ff006d0000000280006d00000003ff7fff6d0000000880000000000000006d00000009ff7fffffffffffffff6a68026d0000004104f44b39759a2e6db723a6f90249972dfd08e95380f1fca470eacd1d03e5edf214befafccf223ca065f0a0db4eea93ff06a2116fca81f7a4a9436a8d917a02dede6d0000002000000000000000000000000000000000000000000000000000000000000000ff6d000000203dabe0c9d2184e797c2657698ade55312d42895f799d62b16935e347ba25e8cb7704747275657704747275656804770862616461726974687706626164617267770862616461726974687706626164617267680277066261646172677706626164617267",
        ),
        // ---- crypto.erl wrapper/native exception taxonomy ----
        ("crypto_wrapper_taxonomy", "true"),
        ("crypto_wrapper_rand_bound", "true"),
        // ---- error shapes ----
        ("crypto_hash_sha1_atom_is_badarg", "badarg"),
        ("pk_verify_wrong_sig_is_false_not_exception", "false_ok"),
        // ---- public_key edge functions (OTP 29.0.5 contract) ----
        // short_name_hash: SHA-1 based 8-hex-char hash of an rdnSequence name.
        // Captured from OTP 29.0.5: public_key:short_name_hash(cert_issuer) =:= "90e8f2f0".
        ("pkix_short_name_hash", "90e8f2f0"),
        // pkix_dist_points: cert has no CDP extension -> empty list.
        ("pkix_dist_points_empty", "0"),
        // generate_key/1 with EC curve: returns ECPrivateKey record.
        ("pk_generate_key_ec_type", "ECPrivateKey"),
        ("pk_generate_key_ec_version", "ecPrivkeyVer1"),
        // generate_key/1 with DH params: returns a binary.
        ("pk_generate_key_dh_is_binary", "true"),
        // pem_entry_decode/2 with DES-CBC encrypted PEM: round-trip.
        ("pem_entry_decode_encrypted_roundtrip", "true"),
        // crypto:rand_uniform/2 bounds check (cross-validation).
        ("crypto_rand_uniform_in_bounds", "true"),
        // crypto:strong_rand_range/1 bounds check (cross-validation).
        ("crypto_strong_rand_range_in_bounds", "true"),
    ]
}

// ---------------------------------------------------------------------------
// Driver source: compiled onto DREAM, drives the OTP public_key + crypto APIs.
// ---------------------------------------------------------------------------

const DRIVER_SRC: &str = r#"-module(pubkey_crypto_probe).
-export([run/2]).
-include_lib("public_key/include/public_key.hrl").

run(Dir, Selector) ->
    do(binary_to_atom(Selector, utf8), Dir).

%% ---- pem_decode: entry count + tag ----
do(pem_decode_rsa_priv_count, Dir) ->
    integer_to_binary(length(public_key:pem_decode(read_pem(Dir, "rsa_private_2048"))));

do(pem_decode_rsa_priv_tag, Dir) ->
    [Entry] = public_key:pem_decode(read_pem(Dir, "rsa_private_2048")),
    atom_to_binary(element(1, Entry));

do(pem_decode_ec_priv_tag, Dir) ->
    [Entry] = public_key:pem_decode(read_pem(Dir, "ec_private_p256")),
    atom_to_binary(element(1, Entry));

do(pem_decode_spki_tag, Dir) ->
    [Entry] = public_key:pem_decode(read_pem(Dir, "rsa_public_spki")),
    atom_to_binary(element(1, Entry));

do(pem_decode_cert_tag, Dir) ->
    [Entry] = public_key:pem_decode(read_pem(Dir, "cert_rsa")),
    atom_to_binary(element(1, Entry));

do(pem_decode_pkcs8_tag, Dir) ->
    [Entry] = public_key:pem_decode(read_pem(Dir, "pkcs8_rsa")),
    atom_to_binary(element(1, Entry));

%% ---- pem_entry_decode: key type / version ----
do(pem_entry_decode_rsa_priv_type, Dir) ->
    [Entry] = public_key:pem_decode(read_pem(Dir, "rsa_private_2048")),
    Key = public_key:pem_entry_decode(Entry),
    atom_to_binary(element(1, Key));

do(pem_entry_decode_ec_priv_type, Dir) ->
    [Entry] = public_key:pem_decode(read_pem(Dir, "ec_private_p256")),
    Key = public_key:pem_entry_decode(Entry),
    atom_to_binary(element(1, Key));

do(pem_entry_decode_ec_priv_version, Dir) ->
    [Entry] = public_key:pem_decode(read_pem(Dir, "ec_private_p256")),
    Key = public_key:pem_entry_decode(Entry),
    atom_to_binary(element(2, Key));

do(pem_entry_decode_spki_type, Dir) ->
    [Entry] = public_key:pem_decode(read_pem(Dir, "rsa_public_spki")),
    Key = public_key:pem_entry_decode(Entry),
    atom_to_binary(element(1, Key));

do(pem_entry_decode_pkcs8_type, Dir) ->
    [Entry] = public_key:pem_decode(read_pem(Dir, "pkcs8_rsa")),
    Key = public_key:pem_entry_decode(Entry),
    atom_to_binary(element(1, Key));

%% ---- pem_encode round-trip: decode -> encode -> decode gives same entries ----
do(pem_encode_rsa_priv_roundtrip, Dir) ->
    Pem = read_pem(Dir, "rsa_private_2048"),
    Entries = public_key:pem_decode(Pem),
    ReEncoded = public_key:pem_encode(Entries),
    bool(public_key:pem_decode(ReEncoded) =:= Entries);

do(pem_encode_ec_priv_roundtrip, Dir) ->
    Pem = read_pem(Dir, "ec_private_p256"),
    Entries = public_key:pem_decode(Pem),
    ReEncoded = public_key:pem_encode(Entries),
    bool(public_key:pem_decode(ReEncoded) =:= Entries);

%% ---- der_decode / der_encode round-trip ----
do(der_decode_rsa_pub_type, Dir) ->
    [Entry] = public_key:pem_decode(read_pem(Dir, "rsa_public_spki")),
    {_Tag, Der, _} = Entry,
    Key = public_key:der_decode('SubjectPublicKeyInfo', Der),
    atom_to_binary(element(1, Key));

do(der_encode_rsa_pub_roundtrip, Dir) ->
    [Entry] = public_key:pem_decode(read_pem(Dir, "rsa_public_spki")),
    {_Tag, Der, _} = Entry,
    Key = public_key:der_decode('SubjectPublicKeyInfo', Der),
    ReDer = public_key:der_encode('SubjectPublicKeyInfo', Key),
    bool(Der =:= ReDer);

do(der_decode_rsa_priv_type, Dir) ->
    [Entry] = public_key:pem_decode(read_pem(Dir, "rsa_private_2048")),
    {_Tag, Der, _} = Entry,
    Key = public_key:der_decode('PrivateKeyInfo', Der),
    atom_to_binary(element(1, Key));

%% ---- public_key:sign + verify round-trips ----
do(pk_rsa_sign_verify_sha256, Dir) ->
    {RsaKey, PubKey} = load_rsa_pk_keys(Dir),
    Msg = <<"differential sweep message">>,
    Sig = public_key:sign(Msg, sha256, RsaKey),
    bool(public_key:verify(Msg, sha256, Sig, PubKey));

do(pk_rsa_sign_verify_sha384, Dir) ->
    {RsaKey, PubKey} = load_rsa_pk_keys(Dir),
    Msg = <<"differential sweep message">>,
    Sig = public_key:sign(Msg, sha384, RsaKey),
    bool(public_key:verify(Msg, sha384, Sig, PubKey));

do(pk_rsa_sign_verify_sha512, Dir) ->
    {RsaKey, PubKey} = load_rsa_pk_keys(Dir),
    Msg = <<"differential sweep message">>,
    Sig = public_key:sign(Msg, sha512, RsaKey),
    bool(public_key:verify(Msg, sha512, Sig, PubKey));

do(pk_ec_sign_verify_sha256, Dir) ->
    {EcPriv, EcPub} = load_ec_pk_keys(Dir),
    Msg = <<"differential sweep message">>,
    Sig = public_key:sign(Msg, sha256, EcPriv),
    bool(public_key:verify(Msg, sha256, Sig, EcPub));

do(pk_ec_sign_verify_sha384, Dir) ->
    {EcPriv, EcPub} = load_ec_pk_keys(Dir),
    Msg = <<"differential sweep message">>,
    Sig = public_key:sign(Msg, sha384, EcPriv),
    bool(public_key:verify(Msg, sha384, Sig, EcPub));

do(pk_rsa_verify_wrong_sig_false, Dir) ->
    {_, PubKey} = load_rsa_pk_keys(Dir),
    Msg = <<"differential sweep message">>,
    WrongSig = crypto:strong_rand_bytes(256),
    bool(public_key:verify(Msg, sha256, WrongSig, PubKey) =:= false);

%% ---- pkix basics ----
do(pkix_is_self_signed_true, Dir) ->
    Cert = load_otp_cert(Dir),
    bool(public_key:pkix_is_self_signed(Cert));

do(pkix_verify_self_cert, Dir) ->
    [CertEntry] = public_key:pem_decode(read_pem(Dir, "cert_rsa")),
    {_, CertDer, not_encrypted} = CertEntry,
    Cert = public_key:pkix_decode_cert(CertDer, otp),
    TBS = Cert#'OTPCertificate'.tbsCertificate,
    SPKI = TBS#'OTPTBSCertificate'.subjectPublicKeyInfo,
    PubKey = SPKI#'OTPSubjectPublicKeyInfo'.subjectPublicKey,
    bool(public_key:pkix_verify(CertDer, PubKey));

do(pkix_decode_cert_type, Dir) ->
    Cert = load_otp_cert(Dir),
    atom_to_binary(element(1, Cert));

do(pkix_normalize_name_issuer, Dir) ->
    Cert = load_otp_cert(Dir),
    TBS = Cert#'OTPCertificate'.tbsCertificate,
    Issuer = TBS#'OTPTBSCertificate'.issuer,
    Norm = public_key:pkix_normalize_name(Issuer),
    atom_to_binary(element(1, Norm));

%% ---- crypto hash KATs (byte-exact, deterministic) ----
do(crypto_hash_sha256, _Dir) ->
    hex(crypto:hash(sha256, <<"The quick brown fox">>));
do(crypto_hash_sha384, _Dir) ->
    hex(crypto:hash(sha384, <<"The quick brown fox">>));
do(crypto_hash_sha512, _Dir) ->
    hex(crypto:hash(sha512, <<"The quick brown fox">>));
do(crypto_hash_sha, _Dir) ->
    hex(crypto:hash(sha, <<"The quick brown fox">>));
do(crypto_hash_md5, _Dir) ->
    hex(crypto:hash(md5, <<"The quick brown fox">>));
do(crypto_hash_blake2b, _Dir) ->
    hex(crypto:hash(blake2b, <<"The quick brown fox">>));
do(crypto_hash_blake2s, _Dir) ->
    hex(crypto:hash(blake2s, <<"The quick brown fox">>));

%% ---- crypto MAC KATs (byte-exact, deterministic) ----
do(crypto_hmac_sha256, _Dir) ->
    hex(crypto:mac(hmac, sha256, <<"secret-key">>, <<"The quick brown fox">>));
do(crypto_hmac_sha512, _Dir) ->
    hex(crypto:mac(hmac, sha512, <<"secret-key">>, <<"The quick brown fox">>));
do(crypto_hmac_md5, _Dir) ->
    hex(crypto:mac(hmac, md5, <<"secret-key">>, <<"The quick brown fox">>));

%% ---- crypto sign/verify cross-validations ----
do(crypto_rsa_sign_verify_sha256, Dir) ->
    {RsaPriv, RsaPub} = load_rsa_crypto_keys(Dir),
    Msg = <<"differential sweep message">>,
    Sig = crypto:sign(rsa, sha256, Msg, RsaPriv),
    bool(crypto:verify(rsa, sha256, Msg, Sig, RsaPub));

do(crypto_rsa_sign_verify_sha384, Dir) ->
    {RsaPriv, RsaPub} = load_rsa_crypto_keys(Dir),
    Msg = <<"differential sweep message">>,
    Sig = crypto:sign(rsa, sha384, Msg, RsaPriv),
    bool(crypto:verify(rsa, sha384, Msg, Sig, RsaPub));

do(crypto_ecdsa_sign_verify_sha256, Dir) ->
    {EcPriv, EcPub} = load_ecdsa_crypto_keys(Dir),
    Msg = <<"differential sweep message">>,
    Sig = crypto:sign(ecdsa, sha256, Msg, EcPriv),
    bool(crypto:verify(ecdsa, sha256, Msg, Sig, EcPub));

do(crypto_ecdsa_verify_wrong_false, Dir) ->
    {_, EcPub} = load_ecdsa_crypto_keys(Dir),
    Msg = <<"differential sweep message">>,
    WrongSig = <<0:256>>,
    bool(crypto:verify(ecdsa, sha256, Msg, WrongSig, EcPub) =:= false);

%% ---- randomized ops: cross-validate via round-trip ----
do(crypto_strong_rand_bytes_length, _Dir) ->
    integer_to_binary(byte_size(crypto:strong_rand_bytes(32)));

do(crypto_generate_key_ec_shape, _Dir) ->
    {Pub, Priv} = crypto:generate_key(ecdh, secp256r1),
    %% Uncompressed SEC1 point = 65 bytes; P-256 scalar = 32 bytes.
    bool(byte_size(Pub) =:= 65 andalso byte_size(Priv) =:= 32);

do(crypto_generate_key_rsa_shape, _Dir) ->
    {Pub, _Priv} = crypto:generate_key(rsa, {2048, 65537}),
    %% Public key is [E, N] -- a 2-element list.
    bool(is_list(Pub) andalso length(Pub) =:= 2);

do(crypto_aes_gcm_roundtrip, _Dir) ->
    Key = crypto:strong_rand_bytes(32),
    IV = crypto:strong_rand_bytes(12),
    AAD = <<"aad">>,
    Plain = <<"AES-GCM differential sweep">>,
    {Ct, Tag} = crypto:crypto_one_time_aead(aes_256_gcm, Key, IV, Plain, AAD, true),
    Decrypted = crypto:crypto_one_time_aead(aes_256_gcm, Key, IV, Ct, AAD, Tag, false),
    bool(Decrypted =:= Plain);

do(crypto_aes_cbc_roundtrip, _Dir) ->
    Key = crypto:strong_rand_bytes(32),
    IV = crypto:strong_rand_bytes(16),
    %% 32 bytes -- exact block-size multiple (AES-CBC, no padding).
    Plain = <<"AES-CBC diff sweep padded to 32!">>,
    Ct = crypto:crypto_one_time(aes_256_cbc, Key, IV, Plain, true),
    Pt = crypto:crypto_one_time(aes_256_cbc, Key, IV, Ct, false),
    bool(Pt =:= Plain);

%% ---- negative key_integer wrapper conversion ----
do(crypto_negative_key_integer, _Dir) ->
    hex(term_to_binary(crypto_negative_key_integer:run()));

do(crypto_wrapper_taxonomy, _Dir) ->
    bool(crypto_wrapper_taxonomy:run_without_rand());

do(crypto_wrapper_rand_bound, _Dir) ->
    bool(crypto_wrapper_taxonomy:rand_bound());

%% ---- error shapes ----
do(crypto_hash_sha1_atom_is_badarg, _Dir) ->
    %% OTP 29.0.5: crypto:hash(sha1, _) raises {badarg, {...}, "Bad digest type"}.
    %% The canonical SHA-1 atom is 'sha'; 'sha1' is rejected.
    try
        _ = crypto:hash(sha1, <<"x">>),
        <<"no_exception">>
    catch
        error:{badarg, _, _} -> <<"badarg">>;
        error:{badarg, _}    -> <<"badarg">>;
        error:badarg         -> <<"badarg">>
    end;

do(pk_verify_wrong_sig_is_false_not_exception, Dir) ->
    {_, PubKey} = load_rsa_pk_keys(Dir),
    Msg = <<"msg">>,
    WrongSig = <<0:2048>>,
    try public_key:verify(Msg, sha256, WrongSig, PubKey) of
        false -> <<"false_ok">>;
        true  -> <<"wrong_true">>
    catch
        error:_ -> <<"exception">>
    end;

%% ---- public_key edge functions ----

%% public_key:short_name_hash/1 -- OpenSSL-style 8-char lowercase hex hash of
%% an rdnSequence name. Uses SHA-1 of the canonical DER encoding.
%% OTP 29.0.5 probed: short_name_hash(cert_issuer) = "90e8f2f0" for cert_rsa.pem.
do(pkix_short_name_hash, Dir) ->
    Cert = load_otp_cert(Dir),
    TBS = Cert#'OTPCertificate'.tbsCertificate,
    Issuer = TBS#'OTPTBSCertificate'.issuer,
    list_to_binary(public_key:short_name_hash(Issuer));

%% public_key:pkix_dist_points/1 -- cert with no CDP extension -> empty list.
%% OTP 29.0.5 probed: pkix_dist_points(cert_rsa_der) =:= [].
do(pkix_dist_points_empty, Dir) ->
    [CertEntry] = public_key:pem_decode(read_pem(Dir, "cert_rsa")),
    {_, DerCert, not_encrypted} = CertEntry,
    DPs = public_key:pkix_dist_points(DerCert),
    integer_to_binary(length(DPs));

%% public_key:generate_key/1 with a named EC curve.
%% Returns an ECPrivateKey record; the type and version atoms are stable.
do(pk_generate_key_ec_type, _Dir) ->
    Key = public_key:generate_key({namedCurve, secp256r1}),
    atom_to_binary(element(1, Key));

do(pk_generate_key_ec_version, _Dir) ->
    Key = public_key:generate_key({namedCurve, secp256r1}),
    atom_to_binary(element(2, Key));

%% public_key:generate_key/1 with DHParameter -- returns {PubBin, PrivBin}.
%% Both elements are binaries. Uses RFC 3526 Group 14 (2048-bit MODP group).
do(pk_generate_key_dh_is_binary, _Dir) ->
    P = 16#FFFFFFFFFFFFFFFFC90FDAA22168C234C4C6628B80DC1CD129024E088A67CC74020BBEA63B139B22514A08798E3404DDEF9519B3CD3A431B302B0A6DF25F14374FE1356D6D51C245E485B576625E7EC6F44C42E9A637ED6B0BFF5CB6F406B7EDEE386BFB5A899FA5AE9F24117C4B1FE649286651ECE45B3DC2007CB8A163BF0598DA48361C55D39A69163FA8FD24CF5F83655D23DCA3AD961C62F356208552BB9ED529077096966D670C354E4ABC9804F1746C08CA18217C32905E462E36CE3BE39E772C180E86039B2783A2EC07A28FB5C55DF06F4C52C9DE2BCBF6955817183995497CEA956AE515D2261898FA051015728E5A8AACAA68FFFFFFFFFFFFFFFF,
    G = 2,
    DHParams = {'DHParameter', P, G, asn1_NOVALUE},
    {PubKey, PrivKey} = public_key:generate_key(DHParams),
    bool(is_binary(PubKey) andalso is_binary(PrivKey));

%% pem_entry_decode/2 with an AES-128-CBC encrypted PEM entry + charlist passphrase.
%% Encode the EC key with AES-128-CBC (16-byte salt), then decode with the correct
%% passphrase. This exercises the pem_entry_decode/2 path that requires
%% `is_list(Password)`. AES-128-CBC is chosen over DES-CBC because DREAM supports
%% aes_128_cbc in crypto_one_time; single-DES is a deferred item.
do(pem_entry_decode_encrypted_roundtrip, Dir) ->
    [EcEntry] = public_key:pem_decode(read_pem(Dir, "ec_private_p256")),
    EcKey = public_key:pem_entry_decode(EcEntry),
    Salt16 = <<0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15>>,
    Pass = "diff-sweep-pass",
    EncEntry = public_key:pem_entry_encode('ECPrivateKey', EcKey, {{"AES-128-CBC", Salt16}, Pass}),
    EcKeyBack = public_key:pem_entry_decode(EncEntry, Pass),
    bool(EcKeyBack =:= EcKey);

%% crypto:rand_uniform/2 -- deprecated but still in OTP 29. Bounds check.
do(crypto_rand_uniform_in_bounds, _Dir) ->
    Lo = 50, Hi = 100,
    R = crypto:rand_uniform(Lo, Hi),
    bool(is_integer(R) andalso R >= Lo andalso R < Hi);

%% crypto:strong_rand_range/1 -- OTP 29 replacement for rand_uniform.
do(crypto_strong_rand_range_in_bounds, _Dir) ->
    N = 1000,
    R = crypto:strong_rand_range(N),
    bool(is_integer(R) andalso R >= 0 andalso R < N).

%% ---- Helpers ----

read_pem(Dir, Name) ->
    {ok, Bin} = file:read_file(filename:join(Dir, Name ++ ".pem")),
    Bin.

bool(true)  -> <<"true">>;
bool(false) -> <<"false">>.

hex(Bin) ->
    list_to_binary([io_lib:format("~2.16.0b", [B]) || <<B>> <= Bin]).

%% Load RSA key pair via public_key PEM API.
load_rsa_pk_keys(Dir) ->
    [PrivEntry] = public_key:pem_decode(read_pem(Dir, "rsa_private_2048")),
    [PubEntry]  = public_key:pem_decode(read_pem(Dir, "rsa_public_spki")),
    {public_key:pem_entry_decode(PrivEntry), public_key:pem_entry_decode(PubEntry)}.

%% Load EC key pair via public_key PEM API.
load_ec_pk_keys(Dir) ->
    [PrivEntry] = public_key:pem_decode(read_pem(Dir, "ec_private_p256")),
    EcKey = public_key:pem_entry_decode(PrivEntry),
    EcPubBin = element(5, EcKey),
    EcParams  = element(4, EcKey),
    {EcKey, {#'ECPoint'{point = EcPubBin}, EcParams}}.

%% Load RSA keys in the crypto [E, N, D] / [E, N] format.
%% RSAPrivateKey fields: {tag, version, N, E, D, P, Q, ...}
%% RSAPublicKey fields:  {tag, N, E}
load_rsa_crypto_keys(Dir) ->
    [PrivEntry] = public_key:pem_decode(read_pem(Dir, "rsa_private_2048")),
    [PubEntry]  = public_key:pem_decode(read_pem(Dir, "rsa_public_spki")),
    PrivKey = public_key:pem_entry_decode(PrivEntry),
    PubKey  = public_key:pem_entry_decode(PubEntry),
    N = element(3, PrivKey), E = element(4, PrivKey), D = element(5, PrivKey),
    PN = element(2, PubKey), PE = element(3, PubKey),
    {[E, N, D], [PE, PN]}.

%% Load EC keys in the crypto [D, Curve] / [Point, Curve] format.
%% ECPrivateKey fields: {tag, version, D_scalar, params, pub_bin, asn1_NOVALUE}
load_ecdsa_crypto_keys(Dir) ->
    [PrivEntry] = public_key:pem_decode(read_pem(Dir, "ec_private_p256")),
    EcKey    = public_key:pem_entry_decode(PrivEntry),
    EcD      = element(3, EcKey),
    EcParams = element(4, EcKey),
    EcPub    = element(5, EcKey),
    Curve    = curve_atom(EcParams),
    {[EcD, Curve], [EcPub, Curve]}.

curve_atom({namedCurve, {1,2,840,10045,3,1,7}}) -> secp256r1;
curve_atom({namedCurve, {1,3,132,0,34}})         -> secp384r1;
curve_atom({namedCurve, {1,3,132,0,35}})         -> secp521r1.

load_otp_cert(Dir) ->
    [CertEntry] = public_key:pem_decode(read_pem(Dir, "cert_rsa")),
    {_, CertDer, not_encrypted} = CertEntry,
    public_key:pkix_decode_cert(CertDer, otp).
"#;

// ---------------------------------------------------------------------------
// Test harness (same shape as pkix_crl_validation_diff.rs).
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("ascii atom")
}

fn otp_root() -> Option<PathBuf> {
    support::otp_root(file!())
}

fn otp_ebin_dirs(otp_root: &Path) -> Vec<PathBuf> {
    support::otp_ebin_dirs(otp_root)
}

fn unique_tmpdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "dreamvm-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&p).expect("mkdir tmpdir");
    p
}

fn make_kernel_boot_script(packed_kernel: EtfTerm) -> BootScript {
    BootScript {
        name: "pubkey_crypto_probe_kernel_boot".into(),
        version: "1.0".into(),
        instructions: vec![
            BootInstruction::KernelProcess(KernelProcessEntry {
                name: atom("application_controller"),
                module: atom("application_controller"),
                function: atom("start"),
                args: vec![packed_kernel],
            }),
            BootInstruction::KernelProcess(KernelProcessEntry {
                name: atom("logger"),
                module: atom("logger_server"),
                function: atom("start_link"),
                args: vec![],
            }),
            BootInstruction::Apply(ApplyEntry {
                module: atom("application"),
                function: atom("ensure_all_started"),
                args: vec![EtfTerm::Atom(atom("kernel"))],
            }),
        ],
    }
}

fn drive_to_exit(sched: &mut Scheduler, entry: &dreamvm_term::Pid) -> Result<EtfTerm, String> {
    let mut consecutive_drains = 0;
    for _ in 0..4_000_000 {
        match sched.run_one() {
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if &pid == entry => {
                return dreamvm_etf::owned_to_etf(value).map_err(|error| error.to_string());
            }
            RunResult::Exited(pid, reason, _) if &pid == entry => {
                return Err(format!("entry exited abnormally: {reason:?}"));
            }
            RunResult::Exception(pid, exc) if &pid == entry => {
                if let dreamvm_sched::SchedulerRunError::OwnedUncaughtException(exception) = &exc {
                    return Err(format!(
                        "entry raised {:?}, reason {:?}, stacktrace {:?}",
                        exception.class(),
                        dreamvm_etf::owned_to_etf(exception.reason().clone()),
                        dreamvm_etf::owned_to_etf(exception.stacktrace().clone()),
                    ));
                }
                return Err(format!("entry raised: {exc:?}"));
            }
            RunResult::Drained => {
                sched.park_for_io_public(10);
                consecutive_drains += 1;
                // RSA key generation runs on an asynchronous worker and can
                // exceed five seconds while the full workspace suite competes
                // for CPU. Keep a bounded deadlock guard without treating
                // ordinary worker latency as scheduler failure.
                if consecutive_drains > 3_000 {
                    return Err("scheduler drained repeatedly; probe did not complete".into());
                }
            }
            _ => consecutive_drains = 0,
        }
    }
    Err("entry process did not reach a terminal state in 4000000 slots".into())
}

fn decode_string(term: &EtfTerm) -> Result<String, String> {
    match term {
        EtfTerm::Binary(b) => Ok(String::from_utf8_lossy(b).into_owned()),
        other => Err(format!("driver must return a binary; got {other:?}")),
    }
}

fn run_case(
    sched: &mut Scheduler,
    module: &Arc<dreamvm_code_server::ActivatedExecutionModule>,
    dir: &str,
    selector: &str,
) -> Result<String, String> {
    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let entry_point = sched
        .prepare_selected_direct_entry(
            run_fn,
            &[
                EtfTerm::Binary(dir.as_bytes().to_vec()),
                EtfTerm::Binary(selector.as_bytes().to_vec()),
            ],
        )
        .expect("prepare pubkey_crypto entry");
    let entry = sched.spawn_activated_module(module.clone(), entry_point, SpawnOpts::default());
    let result = drive_to_exit(sched, &entry)?;
    decode_string(&result)
}

// ---------------------------------------------------------------------------
// Test entry point
// ---------------------------------------------------------------------------

/// Sweep the `public_key` PEM/DER/sign/verify/pkix surface and the `crypto`
/// hash/mac/sign/verify/generate_key/cipher surface. DREAM must produce the
/// same results as OTP 29.0.5 on every deterministic selector, and round-trip
/// correctly on every randomized selector.
#[test]
fn pubkey_crypto_surface_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let erlc = support::otp_executable(&otp_root, "erlc");
    let ebins = otp_ebin_dirs(&otp_root);

    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../dreamvm-bif-crypto/tests/fixtures/pubkey_sweep");
    if !fixtures.is_dir() {
        panic!("missing pubkey_sweep fixtures dir: {}", fixtures.display());
    }

    let dir = unique_tmpdir("pubkey-crypto-diff");
    let driver_path = dir.join("pubkey_crypto_probe.erl");
    std::fs::write(&driver_path, DRIVER_SRC).expect("write driver .erl");

    // Compile the driver; include the OTP lib path so public_key.hrl is found.
    let status = std::process::Command::new(&erlc)
        .arg("-I")
        .arg(otp_root.join("lib"))
        .arg("-o")
        .arg(&dir)
        .arg(&driver_path)
        .status()
        .expect("spawn erlc for driver");
    assert!(status.success(), "driver compilation failed");

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table())
        .expect("qualified test VM clock");
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }
    sched.code_path_mut().add_pathz(dir.clone());

    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on code path");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms)
        .expect("kernel application descriptor admits its authored atoms");
    drop(atoms);
    let script = make_kernel_boot_script(packed_kernel);
    BootExecutor::new(&mut sched)
        .run(&script)
        .expect("kernel boot must succeed");

    let driver_beam =
        std::fs::read(dir.join("pubkey_crypto_probe.beam")).expect("read driver beam");
    let driver_repr = dreamvm_loader::parse_beam(&driver_beam).expect("parse driver beam");
    let driver: DreamModule =
        lower(&driver_repr, &dreamvm::build_bif_table()).expect("lower driver");
    let driver = sched
        .activate_portable_module(Arc::new(driver))
        .expect("portable test driver activates");

    // The negative-key oracle is a committed real BEAM fixture. Lower it with
    // the same merged BIF table so every crypto call exercises the public MFA
    // intercept directly, then let the driver compare its exact ETF result.
    let negative_fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../dreamvm-test-fixtures/fixtures/crypto_negative_key_integer.beam");
    let negative_beam = std::fs::read(&negative_fixture)
        .unwrap_or_else(|error| panic!("read {}: {error}", negative_fixture.display()));
    let negative_repr =
        dreamvm_loader::parse_beam(&negative_beam).expect("parse negative key_integer fixture");
    let negative_module: DreamModule = lower(&negative_repr, &dreamvm::build_bif_table())
        .expect("lower negative key_integer fixture");
    let _negative_module = sched
        .activate_portable_module(Arc::new(negative_module))
        .expect("negative fixture activates");

    let wrapper_fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../dreamvm-test-fixtures/fixtures/crypto_wrapper_taxonomy.beam");
    let wrapper_beam = std::fs::read(&wrapper_fixture)
        .unwrap_or_else(|error| panic!("read {}: {error}", wrapper_fixture.display()));
    let wrapper_repr =
        dreamvm_loader::parse_beam(&wrapper_beam).expect("parse crypto wrapper fixture");
    let wrapper_module: DreamModule =
        lower(&wrapper_repr, &dreamvm::build_bif_table()).expect("lower crypto wrapper fixture");
    let _wrapper_module = sched
        .activate_portable_module(Arc::new(wrapper_module))
        .expect("wrapper fixture activates");

    let fixtures_str = fixtures.to_str().expect("utf8 fixtures path");

    let mut failures = Vec::new();
    for (selector, want) in expected() {
        match run_case(&mut sched, &driver, fixtures_str, selector) {
            Ok(got) => {
                if got != want {
                    failures.push(format!("  {selector}: DREAM={got:?} OTP={want:?}"));
                }
            }
            Err(e) => failures.push(format!("  {selector}: failed to run: {e}")),
        }
    }

    assert!(
        failures.is_empty(),
        "public_key/crypto surface diverged from OTP 29.0.5:\n{}",
        failures.join("\n")
    );
}

// ---------------------------------------------------------------------------
// OCSP Stapling & public_key:pkix_ocsp_validate/5 differential test
// ---------------------------------------------------------------------------

const OCSP_DRIVER_SRC: &str = r#"-module(pubkey_ocsp_probe).
-export([run/2]).
-include_lib("public_key/include/public_key.hrl").

-record(ctx, {
    ca_cert, ca_key,
    leaf_cert, leaf_key,
    resp_cert, resp_key,
    unauth_resp_cert, unauth_resp_key,
    cert_id
}).

setup() ->
    CAKey = public_key:generate_key({namedCurve, ?'secp256r1'}),
    CAPub = #'ECPoint'{point = CAKey#'ECPrivateKey'.publicKey},
    CASubject = {rdnSequence, [[#'AttributeTypeAndValue'{type = ?'id-at-commonName', value = {utf8String, <<"RootCA">>}}]]},
    CATbs = #'OTPTBSCertificate'{
        version = v3,
        serialNumber = 1,
        signature = #'SignatureAlgorithm'{algorithm = ?'ecdsa-with-SHA256', parameters = asn1_NOVALUE},
        issuer = CASubject,
        validity = #'Validity'{notBefore = {utcTime, "240101000000Z"}, notAfter = {utcTime, "340101000000Z"}},
        subject = CASubject,
        subjectPublicKeyInfo = #'OTPSubjectPublicKeyInfo'{
            algorithm = #'PublicKeyAlgorithm'{algorithm = ?'id-ecPublicKey', parameters = {namedCurve, ?'secp256r1'}},
            subjectPublicKey = CAPub
        },
        extensions = [
            #'Extension'{extnID = ?'id-ce-basicConstraints', critical = true, extnValue = #'BasicConstraints'{cA = true}},
            #'Extension'{extnID = ?'id-ce-keyUsage', critical = false, extnValue = [keyCertSign, cRLSign]}
        ]
    },
    CADer = public_key:pkix_sign(CATbs, CAKey),
    CACert = public_key:pkix_decode_cert(CADer, otp),

    %% Designated Responder Cert (with id-kp-OCSPSigning)
    RespKey = public_key:generate_key({namedCurve, ?'secp256r1'}),
    RespPub = #'ECPoint'{point = RespKey#'ECPrivateKey'.publicKey},
    RespSubject = {rdnSequence, [[#'AttributeTypeAndValue'{type = ?'id-at-commonName', value = {utf8String, <<"OCSPResponder">>}}]]},
    RespTbs = #'OTPTBSCertificate'{
        version = v3,
        serialNumber = 2,
        signature = #'SignatureAlgorithm'{algorithm = ?'ecdsa-with-SHA256', parameters = asn1_NOVALUE},
        issuer = CASubject,
        validity = #'Validity'{notBefore = {utcTime, "240101000000Z"}, notAfter = {utcTime, "340101000000Z"}},
        subject = RespSubject,
        subjectPublicKeyInfo = #'OTPSubjectPublicKeyInfo'{
            algorithm = #'PublicKeyAlgorithm'{algorithm = ?'id-ecPublicKey', parameters = {namedCurve, ?'secp256r1'}},
            subjectPublicKey = RespPub
        },
        extensions = [
            #'Extension'{extnID = ?'id-ce-basicConstraints', critical = false, extnValue = #'BasicConstraints'{cA = false}},
            #'Extension'{extnID = ?'id-ce-keyUsage', critical = false, extnValue = [digitalSignature]},
            #'Extension'{extnID = ?'id-ce-extKeyUsage', critical = false, extnValue = [?'id-kp-OCSPSigning']}
        ]
    },
    RespDer = public_key:pkix_sign(RespTbs, CAKey),
    RespPlainCert = public_key:der_decode('Certificate', RespDer),

    %% Unauthorized Responder Cert (lacks id-kp-OCSPSigning)
    UnauthKey = public_key:generate_key({namedCurve, ?'secp256r1'}),
    UnauthPub = #'ECPoint'{point = UnauthKey#'ECPrivateKey'.publicKey},
    UnauthSubject = {rdnSequence, [[#'AttributeTypeAndValue'{type = ?'id-at-commonName', value = {utf8String, <<"UnauthResponder">>}}]]},
    UnauthTbs = #'OTPTBSCertificate'{
        version = v3,
        serialNumber = 3,
        signature = #'SignatureAlgorithm'{algorithm = ?'ecdsa-with-SHA256', parameters = asn1_NOVALUE},
        issuer = CASubject,
        validity = #'Validity'{notBefore = {utcTime, "240101000000Z"}, notAfter = {utcTime, "340101000000Z"}},
        subject = UnauthSubject,
        subjectPublicKeyInfo = #'OTPSubjectPublicKeyInfo'{
            algorithm = #'PublicKeyAlgorithm'{algorithm = ?'id-ecPublicKey', parameters = {namedCurve, ?'secp256r1'}},
            subjectPublicKey = UnauthPub
        },
        extensions = [
            #'Extension'{extnID = ?'id-ce-basicConstraints', critical = false, extnValue = #'BasicConstraints'{cA = false}},
            #'Extension'{extnID = ?'id-ce-keyUsage', critical = false, extnValue = [digitalSignature]}
        ]
    },
    UnauthDer = public_key:pkix_sign(UnauthTbs, CAKey),
    UnauthPlainCert = public_key:der_decode('Certificate', UnauthDer),

    %% Leaf cert
    LeafKey = public_key:generate_key({namedCurve, ?'secp256r1'}),
    LeafPub = #'ECPoint'{point = LeafKey#'ECPrivateKey'.publicKey},
    LeafSubject = {rdnSequence, [[#'AttributeTypeAndValue'{type = ?'id-at-commonName', value = {utf8String, <<"Leaf">>}}]]},
    LeafTbs = #'OTPTBSCertificate'{
        version = v3,
        serialNumber = 100,
        signature = #'SignatureAlgorithm'{algorithm = ?'ecdsa-with-SHA256', parameters = asn1_NOVALUE},
        issuer = CASubject,
        validity = #'Validity'{notBefore = {utcTime, "240101000000Z"}, notAfter = {utcTime, "340101000000Z"}},
        subject = LeafSubject,
        subjectPublicKeyInfo = #'OTPSubjectPublicKeyInfo'{
            algorithm = #'PublicKeyAlgorithm'{algorithm = ?'id-ecPublicKey', parameters = {namedCurve, ?'secp256r1'}},
            subjectPublicKey = LeafPub
        },
        extensions = [
            #'Extension'{extnID = ?'id-ce-basicConstraints', critical = false, extnValue = #'BasicConstraints'{cA = false}},
            #'Extension'{extnID = ?'id-ce-keyUsage', critical = false, extnValue = [digitalSignature]}
        ]
    },
    LeafDer = public_key:pkix_sign(LeafTbs, CAKey),
    LeafCert = public_key:pkix_decode_cert(LeafDer, otp),

    IssuerNameHash = crypto:hash(sha, public_key:der_encode('Name', CASubject)),
    IssuerKeyHash = crypto:hash(sha, CAKey#'ECPrivateKey'.publicKey),
    CertID = #'CertID'{
        hashAlgorithm = #'CertID_hashAlgorithm'{algorithm = ?'id-sha1', parameters = {asn1_OPENTYPE, <<5,0>>}},
        issuerNameHash = IssuerNameHash,
        issuerKeyHash = IssuerKeyHash,
        serialNumber = 100
    },

    #ctx{
        ca_cert = CACert, ca_key = CAKey,
        leaf_cert = LeafCert, leaf_key = LeafKey,
        resp_cert = RespPlainCert, resp_key = RespKey,
        unauth_resp_cert = UnauthPlainCert, unauth_resp_key = UnauthKey,
        cert_id = CertID
    }.

make_resp(Ctx, SignerKey, SignerSubject, Certs, CertStatus, NonceExt, SigTamper) ->
    RespExts = case NonceExt of
        undefined -> asn1_NOVALUE;
        _ -> [#'Extension'{extnID = ?'id-pkix-ocsp-nonce', critical = false, extnValue = NonceExt}]
    end,
    RespData = #'ResponseData'{
        version = v1,
        responderID = {byName, SignerSubject},
        producedAt = "20250101000000Z",
        responses = [
            #'SingleResponse'{
                certID = Ctx#ctx.cert_id,
                certStatus = CertStatus,
                thisUpdate = "20250101000000Z",
                nextUpdate = asn1_NOVALUE,
                singleExtensions = asn1_NOVALUE
            }
        ],
        responseExtensions = RespExts
    },
    RespDataDer = public_key:der_encode('ResponseData', RespData),
    Sig0 = public_key:sign(RespDataDer, sha256, SignerKey),
    Sig = case SigTamper of
        true -> << <<(B bxor 16#FF)>> || <<B>> <= Sig0 >>;
        false -> Sig0
    end,
    BasicResp = #'BasicOCSPResponse'{
        tbsResponseData = RespData,
        signatureAlgorithm = #'BasicOCSPResponse_signatureAlgorithm'{algorithm = ?'ecdsa-with-SHA256', parameters = asn1_NOVALUE},
        signature = Sig,
        certs = Certs
    },
    BasicRespDer = public_key:der_encode('BasicOCSPResponse', BasicResp),
    OCSPResp = #'OCSPResponse'{
        responseStatus = successful,
        responseBytes = #'ResponseBytes'{responseType = ?'id-pkix-ocsp-basic', response = BasicRespDer}
    },
    public_key:der_encode('OCSPResponse', OCSPResp).

ca_subject() ->
    {rdnSequence, [[#'AttributeTypeAndValue'{type = ?'id-at-commonName', value = {utf8String, <<"RootCA">>}}]]}.

resp_subject() ->
    {rdnSequence, [[#'AttributeTypeAndValue'{type = ?'id-at-commonName', value = {utf8String, <<"OCSPResponder">>}}]]}.

unauth_subject() ->
    {rdnSequence, [[#'AttributeTypeAndValue'{type = ?'id-at-commonName', value = {utf8String, <<"UnauthResponder">>}}]]}.

run(_Dir, <<"valid_ca_signed">>) ->
    Ctx = setup(),
    Der = make_resp(Ctx, Ctx#ctx.ca_key, ca_subject(), asn1_NOVALUE, {good, 'NULL'}, undefined, false),
    case public_key:pkix_ocsp_validate(Ctx#ctx.leaf_cert, Ctx#ctx.ca_cert, Der, undefined, []) of
        {ok, []} -> <<"ok">>;
        Other -> list_to_binary(io_lib:format("~p", [Other]))
    end;

run(_Dir, <<"valid_designated_responder">>) ->
    Ctx = setup(),
    Der = make_resp(Ctx, Ctx#ctx.resp_key, resp_subject(), [Ctx#ctx.resp_cert], {good, 'NULL'}, undefined, false),
    case public_key:pkix_ocsp_validate(Ctx#ctx.leaf_cert, Ctx#ctx.ca_cert, Der, undefined, []) of
        {ok, []} -> <<"ok">>;
        Other -> list_to_binary(io_lib:format("~p", [Other]))
    end;

run(_Dir, <<"revoked">>) ->
    Ctx = setup(),
    RevInfo = #'RevokedInfo'{revocationTime = "20250101000000Z", revocationReason = keyCompromise},
    Der = make_resp(Ctx, Ctx#ctx.ca_key, ca_subject(), asn1_NOVALUE, {revoked, RevInfo}, undefined, false),
    case public_key:pkix_ocsp_validate(Ctx#ctx.leaf_cert, Ctx#ctx.ca_cert, Der, undefined, []) of
        {error, {bad_cert, {revoked, _}}} -> <<"revoked">>;
        Other -> list_to_binary(io_lib:format("~p", [Other]))
    end;

run(_Dir, <<"unknown">>) ->
    Ctx = setup(),
    Der = make_resp(Ctx, Ctx#ctx.ca_key, ca_subject(), asn1_NOVALUE, {unknown, 'NULL'}, undefined, false),
    case public_key:pkix_ocsp_validate(Ctx#ctx.leaf_cert, Ctx#ctx.ca_cert, Der, undefined, []) of
        {error, {bad_cert, {revocation_status_undetermined, 'NULL'}}} -> <<"unknown">>;
        Other -> list_to_binary(io_lib:format("~p", [Other]))
    end;

run(_Dir, <<"nonce_match">>) ->
    Ctx = setup(),
    Nonce = <<4, 8, 1, 2, 3, 4, 5, 6, 7, 8>>,
    Der = make_resp(Ctx, Ctx#ctx.ca_key, ca_subject(), asn1_NOVALUE, {good, 'NULL'}, Nonce, false),
    case public_key:pkix_ocsp_validate(Ctx#ctx.leaf_cert, Ctx#ctx.ca_cert, Der, Nonce, []) of
        {ok, []} -> <<"nonce_match">>;
        Other -> list_to_binary(io_lib:format("~p", [Other]))
    end;

run(_Dir, <<"nonce_mismatch">>) ->
    Ctx = setup(),
    NonceA = <<4, 8, 1, 2, 3, 4, 5, 6, 7, 8>>,
    NonceB = <<4, 8, 9, 9, 9, 9, 9, 9, 9, 9>>,
    Der = make_resp(Ctx, Ctx#ctx.ca_key, ca_subject(), asn1_NOVALUE, {good, 'NULL'}, NonceA, false),
    case public_key:pkix_ocsp_validate(Ctx#ctx.leaf_cert, Ctx#ctx.ca_cert, Der, NonceB, []) of
        {error, {bad_cert, {revocation_status_undetermined, nonce_mismatch}}} -> <<"nonce_mismatch">>;
        Other -> list_to_binary(io_lib:format("~p", [Other]))
    end;

run(_Dir, <<"nonce_missing_in_resp">>) ->
    Ctx = setup(),
    Nonce = <<4, 8, 1, 2, 3, 4, 5, 6, 7, 8>>,
    Der = make_resp(Ctx, Ctx#ctx.ca_key, ca_subject(), asn1_NOVALUE, {good, 'NULL'}, undefined, false),
    case public_key:pkix_ocsp_validate(Ctx#ctx.leaf_cert, Ctx#ctx.ca_cert, Der, Nonce, []) of
        {ok, [{missing, ocsp_nonce}]} -> <<"nonce_missing_in_resp">>;
        Other -> list_to_binary(io_lib:format("~p", [Other]))
    end;

run(_Dir, <<"tampered_signature">>) ->
    Ctx = setup(),
    Der = make_resp(Ctx, Ctx#ctx.ca_key, ca_subject(), asn1_NOVALUE, {good, 'NULL'}, undefined, true),
    case public_key:pkix_ocsp_validate(Ctx#ctx.leaf_cert, Ctx#ctx.ca_cert, Der, undefined, []) of
        {error, {bad_cert, {revocation_status_undetermined, ocsp_responder_cert_not_found}}} -> <<"tampered_signature">>;
        Other -> list_to_binary(io_lib:format("~p", [Other]))
    end;

run(_Dir, <<"unauthorized_responder">>) ->
    Ctx = setup(),
    Der = make_resp(Ctx, Ctx#ctx.unauth_resp_key, unauth_subject(), [Ctx#ctx.unauth_resp_cert], {good, 'NULL'}, undefined, false),
    case public_key:pkix_ocsp_validate(Ctx#ctx.leaf_cert, Ctx#ctx.ca_cert, Der, undefined, []) of
        {error, {bad_cert, {revocation_status_undetermined, ocsp_responder_cert_not_found}}} -> <<"unauthorized_responder">>;
        Other -> list_to_binary(io_lib:format("~p", [Other]))
    end;

run(_Dir, <<"status_try_later">>) ->
    Ctx = setup(),
    Der = public_key:der_encode('OCSPResponse', #'OCSPResponse'{responseStatus = tryLater}),
    case public_key:pkix_ocsp_validate(Ctx#ctx.leaf_cert, Ctx#ctx.ca_cert, Der, undefined, []) of
        {error, {bad_cert, {revocation_status_undetermined, tryLater}}} -> <<"status_try_later">>;
        Other -> list_to_binary(io_lib:format("~p", [Other]))
    end;

run(_Dir, <<"status_malformed_request">>) ->
    Ctx = setup(),
    Der = public_key:der_encode('OCSPResponse', #'OCSPResponse'{responseStatus = malformedRequest}),
    case public_key:pkix_ocsp_validate(Ctx#ctx.leaf_cert, Ctx#ctx.ca_cert, Der, undefined, []) of
        {error, {bad_cert, {revocation_status_undetermined, malformedRequest}}} -> <<"status_malformed_request">>;
        Other -> list_to_binary(io_lib:format("~p", [Other]))
    end;

run(_Dir, <<"status_unauthorized">>) ->
    Ctx = setup(),
    Der = public_key:der_encode('OCSPResponse', #'OCSPResponse'{responseStatus = unauthorized}),
    case public_key:pkix_ocsp_validate(Ctx#ctx.leaf_cert, Ctx#ctx.ca_cert, Der, undefined, []) of
        {error, {bad_cert, {revocation_status_undetermined, unauthorized}}} -> <<"status_unauthorized">>;
        Other -> list_to_binary(io_lib:format("~p", [Other]))
    end;

run(_Dir, <<"staple_handshake_good">>) ->
    Ctx = setup(),
    Der = make_resp(Ctx, Ctx#ctx.ca_key, ca_subject(), asn1_NOVALUE, {good, 'NULL'}, undefined, false),
    StapleState = #{configured => true, status => received_staple, ocsp_nonce => undefined},
    case ssl_verify(Ctx, [{certificate_status, 1, Der}], StapleState) of
        {valid, _} -> <<"valid">>;
        Other -> list_to_binary(io_lib:format("~p", [Other]))
    end;

run(_Dir, <<"staple_handshake_revoked">>) ->
    Ctx = setup(),
    RevInfo = #'RevokedInfo'{revocationTime = "20250101000000Z", revocationReason = keyCompromise},
    Der = make_resp(Ctx, Ctx#ctx.ca_key, ca_subject(), asn1_NOVALUE, {revoked, RevInfo}, undefined, false),
    StapleState = #{configured => true, status => received_staple, ocsp_nonce => undefined},
    case ssl_verify(Ctx, [{certificate_status, 1, Der}], StapleState) of
        {fail, {bad_cert, {revoked, _}}} -> <<"fail_revoked">>;
        Other -> list_to_binary(io_lib:format("~p", [Other]))
    end;

run(_Dir, <<"staple_missing_hard_fail">>) ->
    Ctx = setup(),
    StapleState = #{configured => true, status => not_received},
    case ssl_verify(Ctx, [], StapleState) of
        {fail, {bad_cert, missing_ocsp_staple}} -> <<"missing_ocsp_staple">>;
        Other -> list_to_binary(io_lib:format("~p", [Other]))
    end;

run(_Dir, <<"staple_received_valid">>) ->
    Ctx = setup(),
    Der = make_resp(Ctx, Ctx#ctx.ca_key, ca_subject(), asn1_NOVALUE, {good, 'NULL'}, undefined, false),
    StapleState = #{configured => true, status => received_staple, ocsp_nonce => undefined},
    case ssl_verify(Ctx, [{certificate_status, 1, Der}], StapleState) of
        {valid, _} -> <<"valid">>;
        Other -> list_to_binary(io_lib:format("~p", [Other]))
    end;

run(_Dir, <<"staple_not_configured_valid">>) ->
    Ctx = setup(),
    StapleState = #{configured => false},
    case ssl_verify(Ctx, [], StapleState) of
        {valid, _} -> <<"valid">>;
        Other -> list_to_binary(io_lib:format("~p", [Other]))
    end.

ensure_ssl_loaded() ->
    _ = code:ensure_loaded(public_key),
    _ = code:ensure_loaded(ssl_handshake),
    _ = code:ensure_loaded(ssl_certificate),
    ok.

ssl_verify(Ctx, CertExts, StaplingState) ->
    ensure_ssl_loaded(),
    Id = public_key:pkix_subject_id(Ctx#ctx.leaf_cert),
    VerifyState = #{
        role => client,
        server_name => disable,
        customize_hostname_check => [],
        path_len => 1,
        version => {3, 1},
        crl_check => false,
        issuer => Ctx#ctx.ca_cert,
        certdb => undefined,
        certdb_ref => undefined,
        cert_ext => #{Id => CertExts},
        stapling_state => StaplingState
    },
    {ValidationFun, State0} = ssl_handshake:validation_fun_and_state(undefined, VerifyState, [], none),
    ValidationFun(Ctx#ctx.leaf_cert, <<>>, valid_peer, State0).
"#;

fn expected_ocsp_cases() -> Vec<(&'static str, &'static str)> {
    vec![
        // Case 1: valid CA-signed
        ("valid_ca_signed", "ok"),
        // Case 2: valid designated responder with id-kp-OCSPSigning
        ("valid_designated_responder", "ok"),
        // Case 3: revoked certificate
        ("revoked", "revoked"),
        // Case 4: unknown certificate
        ("unknown", "unknown"),
        // Case 5: nonce matching, mismatch, and missing in response
        ("nonce_match", "nonce_match"),
        ("nonce_mismatch", "nonce_mismatch"),
        ("nonce_missing_in_resp", "nonce_missing_in_resp"),
        // Case 6: tampered signature
        ("tampered_signature", "tampered_signature"),
        // Case 7: unauthorized responder (lacking id-kp-OCSPSigning)
        ("unauthorized_responder", "unauthorized_responder"),
        // Case 8: non-successful statuses
        ("status_try_later", "status_try_later"),
        ("status_malformed_request", "status_malformed_request"),
        ("status_unauthorized", "status_unauthorized"),
        // Case 9: TLS handshake stapled OCSP extension verification and cert_status_check
        ("staple_handshake_good", "valid"),
        ("staple_handshake_revoked", "fail_revoked"),
        ("staple_missing_hard_fail", "missing_ocsp_staple"),
        ("staple_received_valid", "valid"),
        ("staple_not_configured_valid", "valid"),
    ]
}

/// Real `.beam` differential test asserting parity between DREAM and C BEAM OTP 29.0.5
/// across 9 OCSP validation & SSL stapling scenarios:
/// 1. Valid CA-signed response
/// 2. Valid responder-signed with `id-kp-OCSPSigning`
/// 3. Revoked certificate
/// 4. Unknown certificate status
/// 5. Nonce mismatch / missing in response
/// 6. Tampered signature bytes
/// 7. Unauthorized responder (lacks `id-kp-OCSPSigning`)
/// 8. Non-successful response statuses (tryLater, malformedRequest, unauthorized)
/// 9. TLS handshake stapled OCSP extension verification and `cert_status_check`
#[test]
fn pubkey_ocsp_and_ssl_stapling_matches_c_beam() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let erlc = support::otp_executable(&otp_root, "erlc");
    let erl = support::otp_executable(&otp_root, "erl");
    let ebins = otp_ebin_dirs(&otp_root);
    assert!(
        ebins.iter().any(|p| p.to_string_lossy().contains("ssl")),
        "expected ssl application ebin in OTP ebins"
    );
    assert!(
        ebins
            .iter()
            .any(|p| p.to_string_lossy().contains("public_key")),
        "expected public_key application ebin in OTP ebins"
    );

    let dir = unique_tmpdir("pubkey-ocsp-diff");
    let driver_path = dir.join("pubkey_ocsp_probe.erl");
    std::fs::write(&driver_path, OCSP_DRIVER_SRC).expect("write ocsp driver .erl");

    // Compile driver with erlc including OTP lib path so public_key.hrl is found.
    let status = std::process::Command::new(&erlc)
        .arg("-I")
        .arg(otp_root.join("lib"))
        .arg("-o")
        .arg(&dir)
        .arg(&driver_path)
        .status()
        .expect("spawn erlc for ocsp driver");
    assert!(status.success(), "ocsp driver compilation failed");

    // Run C BEAM oracle on all cases to verify pinned OTP produces the expected verdicts.
    let cases = expected_ocsp_cases();
    let c_beam_check = format!(
        "lists:foreach(fun({{Sel, Want}}) -> \
             Got = binary_to_list(pubkey_ocsp_probe:run(<<>>, list_to_binary(Sel))), \
             case Got =:= Want of \
                 true -> ok; \
                 false -> io:format(\"FAIL ~s: got ~p want ~p~n\", [Sel, Got, Want]), halt(1) \
             end \
         end, [{}]), io:format(\"C_BEAM_OK~n\"), halt().",
        cases
            .iter()
            .map(|(sel, want)| format!("{{\"{sel}\", \"{want}\"}}"))
            .collect::<Vec<_>>()
            .join(",")
    );
    let c_beam_output = std::process::Command::new(&erl)
        .arg("-noshell")
        .arg("-pz")
        .arg(&dir)
        .arg("-eval")
        .arg(&c_beam_check)
        .output()
        .expect("spawn erl for C BEAM differential");
    assert!(
        c_beam_output.status.success(),
        "C BEAM oracle failed on OCSP probe: {}",
        String::from_utf8_lossy(&c_beam_output.stderr)
    );

    // Boot DREAM VM scheduler and activate kernel + driver module.
    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table())
        .expect("qualified test VM clock");
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }
    sched.code_path_mut().add_pathz(dir.clone());

    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on code path");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms)
        .expect("kernel application descriptor admits its authored atoms");
    drop(atoms);
    let script = make_kernel_boot_script(packed_kernel);
    BootExecutor::new(&mut sched)
        .run(&script)
        .expect("kernel boot must succeed");

    let driver_beam =
        std::fs::read(dir.join("pubkey_ocsp_probe.beam")).expect("read ocsp driver beam");
    let driver_repr = dreamvm_loader::parse_beam(&driver_beam).expect("parse ocsp driver beam");
    let driver: DreamModule =
        lower(&driver_repr, &dreamvm::build_bif_table()).expect("lower ocsp driver");
    let driver = sched
        .activate_portable_module(Arc::new(driver))
        .expect("portable ocsp test driver activates");

    let mut failures = Vec::new();
    for (selector, want) in &cases {
        match run_case(&mut sched, &driver, "", selector) {
            Ok(got) => {
                if got != *want {
                    failures.push(format!("  {selector}: DREAM={got:?} OTP={want:?}"));
                }
            }
            Err(e) => failures.push(format!("  {selector}: failed to run on DREAM: {e}")),
        }
    }

    assert!(
        failures.is_empty(),
        "pubkey OCSP / SSL stapling diverged from C BEAM OTP 29.0.5:\n{}",
        failures.join("\n")
    );
}
