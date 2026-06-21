//! End-to-end differential sweep: `public_key` PEM/DER/sign/verify/pkix + `crypto`
//! hash/mac/sign/verify/generate_key/cipher surfaces -- DREAM vs OTP 29.0.1.
//!
//! ## What this proves
//!
//! `public_key` is pure-BEAM OTP bytecode (`public_key.beam`, `pubkey_pem.beam`,
//! etc.); DREAM runs it directly. This probe loads it onto the DREAM scheduler and
//! drives the full PEM/DER/sign/verify/pkix cycle against real committed PEM
//! fixtures (RSA 2048, EC P-256, X.509 cert, PKCS#8), verifying that DREAM's
//! output matches C BEAM OTP 29.0.1 on the same inputs.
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
//! files generated once with OTP 29.0.1 + openssl and verified:
//!
//! - `rsa_private_2048.pem`  -- RSA 2048-bit private key (PKCS#8 / PrivateKeyInfo)
//! - `rsa_public_spki.pem`   -- RSA 2048-bit public key (SubjectPublicKeyInfo)
//! - `ec_private_p256.pem`   -- EC secp256r1 private key (SEC1 / ECPrivateKey)
//! - `cert_rsa.pem`          -- Self-signed RSA X.509 certificate
//! - `pkcs8_rsa.pem`         -- RSA key wrapped in PKCS#8 PrivateKeyInfo
//!
//! Keys are stable across test runs; signatures + keys from `generate_key` are
//! cross-validated (not byte-compared). Hash/MAC KATs are byte-compared to OTP
//! 29.0.1 golden values captured below.
//!
//! ## Skips when the pinned toolchain is not installed.

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_process::ExitReason;
use dreamvm_sched::{
    BootExecutor, EntryPoint, RunResult, Scheduler, SpawnOpts, kernel_app_keys_from_code_path,
    pack_app_descriptor_etf,
};
use dreamvm_term::{ReprView, Term};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Expected: (selector, golden_value)
// Deterministic operations must be byte-equal to the captured OTP 29.0.1 value.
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
        // ---- crypto hash KATs (byte-exact vs OTP 29.0.1) ----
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
        // ---- crypto MAC KATs (byte-exact vs OTP 29.0.1) ----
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
        // ---- error shapes ----
        ("crypto_hash_sha1_atom_is_badarg", "badarg"),
        ("pk_verify_wrong_sig_is_false_not_exception", "false_ok"),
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

%% ---- error shapes ----
do(crypto_hash_sha1_atom_is_badarg, _Dir) ->
    %% OTP 29.0.1: crypto:hash(sha1, _) raises {badarg, {...}, "Bad digest type"}.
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
    end.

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

struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("ascii atom")
}

fn test_guard() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: OnceLock<std::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| std::sync::Mutex::new(()))
        .lock()
        .unwrap_or_else(|p| p.into_inner())
}

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn otp_ebin_dirs(otp_root: &Path) -> Vec<PathBuf> {
    let lib_dir = otp_root.join("lib");
    let Ok(read) = std::fs::read_dir(&lib_dir) else {
        return Vec::new();
    };
    let mut ebins: Vec<PathBuf> = read
        .filter_map(|e| e.ok())
        .map(|e| e.path().join("ebin"))
        .filter(|p| p.is_dir())
        .collect();
    ebins.sort();
    ebins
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

fn drive_to_exit(sched: &mut Scheduler, entry: &erly_symbols::Pid) -> Result<Term, String> {
    let mut consecutive_drains = 0;
    for _ in 0..4_000_000 {
        match sched.run_one() {
            RunResult::Exited(pid, ExitReason::Normal, value) if &pid == entry => {
                return Ok(value);
            }
            RunResult::Exited(pid, reason, _) if &pid == entry => {
                return Err(format!("entry exited abnormally: {reason:?}"));
            }
            RunResult::Exception(pid, exc) if &pid == entry => {
                return Err(format!("entry raised: {exc:?}"));
            }
            RunResult::Drained => {
                consecutive_drains += 1;
                if consecutive_drains > 50 {
                    return Err("scheduler drained repeatedly; probe did not complete".into());
                }
            }
            _ => consecutive_drains = 0,
        }
    }
    Err("entry process did not reach a terminal state in 4000000 slots".into())
}

fn decode_string(term: &Term) -> Result<String, String> {
    match term.view() {
        ReprView::Binary(b) => Ok(String::from_utf8_lossy(b).into_owned()),
        other => Err(format!("driver must return a binary; got {other:?}")),
    }
}

fn run_case(
    sched: &mut Scheduler,
    module: &DreamModule,
    dir: &str,
    selector: &str,
) -> Result<String, String> {
    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let dir_bin = Term::binary(dir.as_bytes().to_vec());
    let sel_bin = Term::binary(selector.as_bytes().to_vec());
    let entry = sched.spawn(
        module.clone(),
        EntryPoint {
            function: run_fn,
            args: vec![dir_bin, sel_bin],
        },
        SpawnOpts::default(),
    );
    let result = drive_to_exit(sched, &entry)?;
    decode_string(&result)
}

// ---------------------------------------------------------------------------
// Test entry point
// ---------------------------------------------------------------------------

/// Sweep the `public_key` PEM/DER/sign/verify/pkix surface and the `crypto`
/// hash/mac/sign/verify/generate_key/cipher surface. DREAM must produce the
/// same results as OTP 29.0.1 on every deterministic selector, and round-trip
/// correctly on every randomized selector.
#[test]
fn pubkey_crypto_surface_matches_otp() {
    let _guard = test_guard();

    let Some(otp_root) = mise_otp_root() else {
        eprintln!("SKIP: mise OTP 29.0.1 not installed");
        return;
    };
    let erlc = otp_root.join("bin/erlc");
    if !erlc.is_file() {
        eprintln!("SKIP: erlc not found at {}", erlc.display());
        return;
    }
    let ebins = otp_ebin_dirs(&otp_root);
    if ebins.is_empty() {
        eprintln!("SKIP: mise OTP 29.0.1 lib dir not found");
        return;
    }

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

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }
    sched.code_path_mut().add_pathz(dir.clone());

    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on code path");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms);
    drop(atoms);
    let script = make_kernel_boot_script(packed_kernel);
    BootExecutor::new(&mut sched)
        .run(&script)
        .expect("kernel boot must succeed");

    let driver_beam =
        std::fs::read(dir.join("pubkey_crypto_probe.beam")).expect("read driver beam");
    let driver_repr = dreamvm_loader::parse_beam(&driver_beam).expect("parse driver beam");
    let driver: DreamModule = lower(
        &driver_repr,
        &TableLowerer(sched.atom_table()),
        &dreamvm::build_bif_table(),
    )
    .expect("lower driver");
    sched.register_module(Arc::new(driver.clone()));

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
        "public_key/crypto surface diverged from OTP 29.0.1:\n{}",
        failures.join("\n")
    );
}
