//! `dreamvm escript` differential sweep: `ssh_file` SSH key parse/encode +
//! `CertificationRequest` DER round-trip + certificate decoding + remaining
//! `pkix_*` surface edges -- DREAM vs the mise-pinned OTP.
//!
//! ## What this proves
//!
//! These surfaces were not covered by the earlier `pubkey_crypto_diff.rs`
//! (scheduler-level) probe or the `dream_ssh_pubkey_auth_diff.rs` gate (which
//! tests the full SSH handshake, not parse/encode parity):
//!
//! - `ssh_file:decode/2` + `ssh_file:encode/2` -- auth_keys for all three key
//!   families (ed25519, ecdsa-nistp256, rsa-2048) and known_hosts for the
//!   ed25519 family. These are the parse/encode primitives used by
//!   `authorized_keys`, `known_hosts`, deploy tooling, and `git` SSH
//!   credential flows. Real `ssh-keygen`-generated fixtures committed at
//!   `crates/dreamvm-bif-crypto/tests/fixtures/ssh_keys/`.
//!
//! - `CertificationRequest` (PKCS#10 CSR) der encode/decode round-trip.
//!   CSR generation is used by cert tooling (e.g. generating certs for
//!   Phoenix TLS). The TBS part must round-trip exactly; the signature
//!   (RSA PKCS#1 v1.5, deterministic) must verify.
//!
//! - `pkix_test_root_cert/2` + `pkix_verify/2` -- structural assertion that
//!   a generated root cert verifies with its own public key.
//!
//! - `pkix_subject_id/1` + `pkix_issuer_id/2` -- serial + name extraction
//!   from a cert DER; a self-signed cert must report equal issuer and subject
//!   serial numbers, and both normalized names must match OTP's.
//!
//! - `pkix_hash_type/1` -- OID -> digest_type atom mapping for the four
//!   standard hash OIDs (sha256, sha384, sha512, sha/sha1).
//!
//! - `pem_entry_encode/3` with `"AES-256-CBC"` + 16-byte salt passphrase
//!   encryption. The existing `pubkey_crypto_diff.rs` only covers
//!   `"AES-128-CBC"`; this extends coverage to the 256-bit key variant.
//!
//! - `pkix_test_data/1` structural sanity: chain structure, `cacerts` count,
//!   and `pkix_path_validation/3` of the generated three-cert chain. That
//!   chain is generated fresh per run.
//!
//! - `pkix_decode_cert/2` in both `plain` and `otp` modes on committed
//!   certificates: the RSA `pubkey_sweep/cert_rsa.pem` and every ECDSA v3
//!   certificate in `pkix_constraints/` (key usage, basic constraints with
//!   path length, name constraints, DNS and IP subject alternative names, key
//!   identifiers, and an unknown critical extension). The complete decoded
//!   terms must be equal, so this covers the BER decoding BIFs under OTP's
//!   own `public_key` and ASN.1 runtime code.
//!
//! ## API fact-check (pinned OTP 29)
//!
//! In OTP 29, the SSH key parse/encode API is `ssh_file:decode/2` and
//! `ssh_file:encode/2` (NOT the deprecated `public_key:ssh_decode/2` names
//! which were removed). The atom types are `auth_keys` and `known_hosts`.
//! Verified against `lib/ssh/src/ssh_file.erl` lines 478 and 555.
//!
//! `pkix_hash_type/1` takes an OID tuple (e.g. `{2,16,840,1,101,3,4,2,1}`
//! for SHA-256), not a cert DER. Its md5 OID (`{1,2,840,113549,2,5}`) is NOT
//! listed in OTP 29's clause set -- that function raises `function_clause`.
//!
//! OTP source authority: `lib/ssh/src/ssh_file.erl` (decode/encode clauses),
//! `lib/public_key/src/public_key.erl` (pkix_*, pem_entry_encode, der_*),
//! `lib/public_key/asn1/PKCS-10.asn1` (CertificationRequest schema).

#[allow(unused_imports)]
use crate::support;

use support::TempDir;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// Wall bound for each escript leg (OTP and DREAM); both legs together stay
/// below the nextest cap so a wedged leg reports its own output.
const WALL: Duration = Duration::from_secs(60);

fn tempdir(tag: &str) -> TempDir {
    support::tempdir(&format!("pubkey-ssh-csr-{tag}"))
}

fn ssh_keys_fixture_dir() -> PathBuf {
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    manifest
        .join("../dreamvm-bif-crypto/tests/fixtures/ssh_keys")
        .canonicalize()
        .expect("ssh_keys fixture dir must exist")
}

/// The probe exercises all the target surfaces in a single escript run.
/// It prints `tag=value` lines; tags must be ASCII-alphanumeric-or-underscore.
/// Non-tag lines (OTP noise, error_logger INFO) are filtered out by
/// `run_probe`.
///
/// Design notes:
///   - `pkix_test_data/1` and `pkix_test_root_cert/2` generate random keys on
///     every call, so we assert structural properties (`is_binary`, `ok`,
///     count) rather than byte-exact values.
///   - The CSR test uses the committed RSA 2048-bit key (same key on both VMs)
///     and RSA PKCS#1 v1.5 signatures ARE deterministic, so `csr_sig_back=true`
///     is byte-exact, and `csr_der_len` is a fixed value.
///   - `ssh_file:decode/encode` round-trips the committed fixtures verbatim.
const PROBE: &str = r#"#!/usr/bin/env escript
%%!
main([SshKeyDir]) ->
  FixturesDir = filename:dirname(SshKeyDir),
  pubkey_sweep(filename:join(FixturesDir, "pubkey_sweep")),
  ssh_file_sweep(SshKeyDir),
  cert_decode_sweep(FixturesDir),
  halt(0).

%% ======================================================
%% pkix_decode_cert/2 on committed certificates, plain and otp
%% ======================================================
cert_decode_sweep(FixturesDir) ->
  {ok, Pem} = file:read_file(filename:join([FixturesDir, "pubkey_sweep", "cert_rsa.pem"])),
  [{'Certificate', RsaDer, not_encrypted}] = public_key:pem_decode(Pem),
  PkixDir = filename:join(FixturesDir, "pkix_constraints"),
  %% Every DER in pkix_constraints is a certificate except these two CRLs.
  Files = lists:sort(filelib:wildcard("*.der", PkixDir)) -- ["crl_empty.der", "crl_revoked.der"],
  Certs = [{"cert_rsa", RsaDer}
           | [{filename:rootname(F), read_file(filename:join(PkixDir, F))} || F <- Files]],
  io:format("cert_decode_count=~p~n", [length(Certs)]),
  lists:foreach(fun({Name, Der}) ->
    io:format("cert_plain_~s=~w~n", [Name, public_key:pkix_decode_cert(Der, plain)]),
    io:format("cert_otp_~s=~w~n",   [Name, public_key:pkix_decode_cert(Der, otp)])
  end, Certs).

read_file(Path) ->
  {ok, Bin} = file:read_file(Path),
  Bin.

%% ======================================================
%% ssh_file:decode/encode -- auth_keys and known_hosts
%% ======================================================
ssh_file_sweep(Dir) ->
  %% --- ed25519 authorized_keys ---
  {ok, Ed25519Pub} = file:read_file(filename:join(Dir, "id_ed25519.pub")),
  [{{EdPt, EdParams}, EdOpts}] = ssh_file:decode(Ed25519Pub, auth_keys),
  io:format("ed25519_auth_key_type=~p~n",    [element(1, EdPt)]),
  io:format("ed25519_auth_params=~p~n",       [element(2, EdParams)]),
  io:format("ed25519_auth_comment=~p~n",      [proplists:get_value(comment, EdOpts)]),
  Ed25519Enc = ssh_file:encode([{{EdPt, EdParams}, EdOpts}], auth_keys),
  io:format("ed25519_auth_roundtrip=~p~n",    [Ed25519Enc =:= Ed25519Pub]),

  %% --- ecdsa-nistp256 authorized_keys ---
  {ok, EcdsaPub} = file:read_file(filename:join(Dir, "id_ecdsa.pub")),
  [{{EcPt, EcParams}, EcOpts}] = ssh_file:decode(EcdsaPub, auth_keys),
  io:format("ecdsa_auth_key_type=~p~n",       [element(1, EcPt)]),
  io:format("ecdsa_auth_comment=~p~n",        [proplists:get_value(comment, EcOpts)]),
  EcdsaEnc = ssh_file:encode([{{EcPt, EcParams}, EcOpts}], auth_keys),
  io:format("ecdsa_auth_roundtrip=~p~n",      [EcdsaEnc =:= EcdsaPub]),

  %% --- rsa-2048 authorized_keys ---
  {ok, RsaPub} = file:read_file(filename:join(Dir, "id_rsa.pub")),
  [{RsaKey, RsaOpts}] = ssh_file:decode(RsaPub, auth_keys),
  io:format("rsa_auth_key_type=~p~n",         [element(1, RsaKey)]),
  io:format("rsa_auth_comment=~p~n",          [proplists:get_value(comment, RsaOpts)]),
  RsaEnc = ssh_file:encode([{RsaKey, RsaOpts}], auth_keys),
  io:format("rsa_auth_roundtrip=~p~n",        [RsaEnc =:= RsaPub]),

  %% --- known_hosts decode + encode round-trip (ed25519 key) ---
  KHLine = <<"example.com,192.0.2.1 ", (string:trim(Ed25519Pub))/binary, "\n">>,
  [{KHKey, KHOpts}] = ssh_file:decode(KHLine, known_hosts),
  io:format("kh_key_type=~p~n",               [element(1, element(1, KHKey))]),
  io:format("kh_hosts=~p~n",                  [proplists:get_value(hostnames, KHOpts)]),
  KHEnc = ssh_file:encode([{KHKey, KHOpts}], known_hosts),
  io:format("kh_roundtrip=~p~n",              [KHEnc =:= KHLine]).

%% ======================================================
%% CertificationRequest DER round-trip + remaining pkix edges
%% ======================================================
pubkey_sweep(FixDir) ->
  %% Load the committed RSA 2048 private key (same bytes on both VMs).
  {ok, PemBin} = file:read_file(filename:join(FixDir, "rsa_private_2048.pem")),
  RsaPrivKey = public_key:pem_entry_decode(hd(public_key:pem_decode(PemBin))),
  RsaMod = element(3, RsaPrivKey),
  RsaE   = element(4, RsaPrivKey),
  RSAPub  = {'RSAPublicKey', RsaMod, RsaE},
  PubKeyDer = public_key:der_encode('RSAPublicKey', RSAPub),
  SPKI = {'SubjectPublicKeyInfo',
    {'AlgorithmIdentifier', {1,2,840,113549,1,1,1}, {asn1_OPENTYPE, <<5,0>>}},
    PubKeyDer},

  %% Build + encode CertificationRequestInfo
  Subject = {rdnSequence, [[{'AttributeTypeAndValue',
    {2,5,4,3}, {utf8String, "dream.test.example.com"}}]]},
  TBSReq = {'CertificationRequestInfo', 0, Subject, SPKI, []},
  TBSDer = public_key:der_encode('CertificationRequestInfo', TBSReq),
  io:format("csr_tbs_der_len=~p~n",  [byte_size(TBSDer)]),

  %% Sign (RSA PKCS#1 v1.5, sha256: deterministic for same key+message)
  Sig = public_key:sign(TBSDer, sha256, RsaPrivKey),
  io:format("csr_sig_len=~p~n",      [byte_size(Sig)]),

  CSR = {'CertificationRequest', TBSReq,
    {'AlgorithmIdentifier', {1,2,840,113549,1,1,11}, {asn1_OPENTYPE, <<5,0>>}},
    Sig},
  CsrDer = public_key:der_encode('CertificationRequest', CSR),
  io:format("csr_der_len=~p~n",      [byte_size(CsrDer)]),

  %% Round-trip decode
  CsrBack = public_key:der_decode('CertificationRequest', CsrDer),
  io:format("csr_decode_type=~p~n",  [element(1, CsrBack)]),
  TBSBack = element(2, CsrBack),
  io:format("csr_subject_back=~p~n", [element(3, TBSBack) =:= Subject]),
  io:format("csr_sig_back=~p~n",     [element(4, CsrBack) =:= Sig]),

  %% The signature must verify over the originally encoded TBS bytes; the
  %% decoded subject and signature are compared separately above.
  SigOk = public_key:verify(TBSDer, sha256, Sig, RSAPub),
  io:format("csr_sig_verified=~p~n", [SigOk]),

  %% ======================================================
  %% pkix_test_data/1 -- structural assertions only
  %% (keys are random; cert lengths and exact DER differ per call)
  %% ======================================================
  Chain = public_key:pkix_test_data(#{
    server_chain => #{root => [], intermediates => [[]], peer => []},
    client_chain => #{root => [], intermediates => [[]], peer => []}}),
  %% Only the server chain is inspected and path-validated below.
  ServerConf = maps:get(server_config, Chain),
  CertDer = proplists:get_value(cert, ServerConf),
  CACerts = proplists:get_value(cacerts, ServerConf),
  io:format("test_data_cert_is_binary=~p~n",    [is_binary(CertDer)]),
  io:format("test_data_cacerts_count=~p~n",     [length(CACerts)]),
  %% cacerts: [client_root, server_interm, server_root] -- server root is last
  Root3  = lists:nth(3, CACerts),
  Interm3 = lists:nth(2, CACerts),
  PathR = public_key:pkix_path_validation(Root3, [Interm3, CertDer], []),
  io:format("test_data_path_valid=~p~n",        [element(1, PathR)]),

  %% ======================================================
  %% pkix_test_root_cert/2 + pkix_verify/2
  %% ======================================================
  RootMap = public_key:pkix_test_root_cert("Dream Test Root", []),
  RootCert = maps:get(cert, RootMap),
  RootKey  = maps:get(key, RootMap),
  io:format("root_cert_is_binary=~p~n",         [is_binary(RootCert)]),
  io:format("root_key_type=~p~n",               [element(1, RootKey)]),

  OTPRoot = public_key:pkix_decode_cert(RootCert, otp),
  TBSRoot = element(2, OTPRoot),
  SPKIRoot = element(8, TBSRoot),
  PubRoot  = element(3, SPKIRoot),
  ParamsRoot = element(3, element(2, SPKIRoot)),
  VerifyR = public_key:pkix_verify(RootCert, {PubRoot, ParamsRoot}),
  io:format("pkix_verify_self_signed=~p~n",     [VerifyR]),

  %% ======================================================
  %% pkix_subject_id/1 + pkix_issuer_id/2
  %% ======================================================
  {SubjSerial, SubjName} = public_key:pkix_subject_id(RootCert),
  io:format("pkix_subject_id_serial_int=~p~n",  [is_integer(SubjSerial)]),
  {ok, {IssSerial, IssName}} = public_key:pkix_issuer_id(RootCert, self),
  io:format("pkix_issuer_id_tag=ok~n"),
  %% self-signed: issuer serial == subject serial
  io:format("pkix_ids_equal=~p~n",              [IssSerial =:= SubjSerial]),
  %% The root's name is fixed, so the tag comparison checks both values.
  io:format("pkix_subject_id_name=~0p~n",       [SubjName]),
  io:format("pkix_issuer_id_name=~0p~n",        [IssName]),

  %% ======================================================
  %% pkix_hash_type/1  (takes hash OID, not a cert DER)
  %% ======================================================
  io:format("pkix_hash_type_sha256=~p~n", [public_key:pkix_hash_type({2,16,840,1,101,3,4,2,1})]),
  io:format("pkix_hash_type_sha384=~p~n", [public_key:pkix_hash_type({2,16,840,1,101,3,4,2,2})]),
  io:format("pkix_hash_type_sha512=~p~n", [public_key:pkix_hash_type({2,16,840,1,101,3,4,2,3})]),
  io:format("pkix_hash_type_sha1=~p~n",   [public_key:pkix_hash_type({1,3,14,3,2,26})]),

  %% ======================================================
  %% pem_entry_encode/3  with AES-256-CBC + 16-byte salt
  %% (AES-128-CBC already covered in pubkey_crypto_diff; this extends to 256)
  %% ======================================================
  {ok, EcPemBin} = file:read_file(filename:join(FixDir, "ec_private_p256.pem")),
  EcEntry = hd(public_key:pem_decode(EcPemBin)),
  EcKey   = public_key:pem_entry_decode(EcEntry),
  Salt16  = binary:copy(<<7>>, 16),
  AES256Pass = "dream-aes256-test-pass",
  EncEntry = public_key:pem_entry_encode('ECPrivateKey', EcKey,
    {{"AES-256-CBC", Salt16}, AES256Pass}),
  io:format("aes256_pem_tag=~p~n",    [element(1, EncEntry)]),
  io:format("aes256_pem_cipher=~p~n", [element(1, element(3, EncEntry))]),
  EcKeyBack = public_key:pem_entry_decode(EncEntry, AES256Pass),
  io:format("aes256_roundtrip=~p~n",  [EcKeyBack =:= EcKey]).
"#;

fn write_probe(dir: &Path) -> PathBuf {
    let path = dir.join("pubkey_ssh_csr_probe.escript");
    std::fs::write(&path, PROBE).expect("write probe escript");
    path
}

/// Run the probe, bounded by [`WALL`], and return sorted `tag=value` lines.
/// Panics unless the probe exits successfully with at least one tag.
fn run_probe(mut cmd: Command, script: &Path, ssh_dir: &Path, tag: &str) -> Vec<String> {
    let out = support::output_bounded(cmd.arg(script).arg(ssh_dir), WALL);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut lines: Vec<String> = stdout
        .lines()
        .filter(|l| {
            l.split_once('=').is_some_and(|(k, _)| {
                !k.is_empty() && k.bytes().all(|b| b == b'_' || b.is_ascii_alphanumeric())
            })
        })
        .map(str::to_owned)
        .collect();
    lines.sort();
    // A probe that raised part way still printed every earlier tag, so a
    // failed exit must not reach the tag comparison.
    if !out.status.success() || lines.is_empty() {
        panic!(
            "{tag} probe failed or produced no tag=value lines (exit={:?})\n\
             stdout:\n{stdout}\nstderr:\n{}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr),
        );
    }
    lines
}

/// The differential test: DREAM's probe output must equal OTP's on the
/// committed ssh_keys fixtures.
///
/// Surfaces covered:
/// - `ssh_file:decode/encode` for auth_keys: ed25519, ecdsa-nistp256, rsa-2048
/// - `ssh_file:decode/encode` for known_hosts: ed25519 key
/// - `CertificationRequest` DER encode/decode/sign/verify (PKCS#10 CSR)
/// - `pkix_test_data/1` structural: binary, count, server-chain path_validation
/// - `pkix_test_root_cert/2` + `pkix_verify/2` self-signed root
/// - `pkix_subject_id/1` + `pkix_issuer_id/2` on a self-signed cert
/// - `pkix_hash_type/1` for sha256, sha384, sha512, sha1 OIDs
/// - `pem_entry_encode/3` with AES-256-CBC + 16-byte salt
/// - `pkix_decode_cert/2` (`plain` and `otp`) on 29 committed certificates
///
/// The four `*_roundtrip` tags are agreement targets, not free observations:
/// the OTP oracle must report `true` on each, and the tag-equality check
/// carries that expectation to DREAM. The certificate tags are pinned the
/// same way: the OTP oracle must decode every committed certificate and show
/// the fields named below before its complete terms are compared with DREAM's.
#[test]
fn dream_pubkey_ssh_csr_matches_otp() {
    let Some(otp) = support::canonical_otp() else {
        // `canonical_otp` already printed the version-accurate SKIP line.
        return;
    };
    let otp_root = otp.root().to_path_buf();

    let ssh_dir = ssh_keys_fixture_dir();
    if !ssh_dir.is_dir() {
        panic!(
            "ssh_keys fixture dir missing: {ssh_dir:?}; \
             regenerate with: \
             ssh-keygen -t ed25519 -N '' -f <dir>/id_ed25519 -C 'test-ed25519@dream' && \
             ssh-keygen -t ecdsa -b 256 -N '' -f <dir>/id_ecdsa -C 'test-ecdsa@dream' && \
             ssh-keygen -t rsa -b 2048 -N '' -f <dir>/id_rsa -C 'test-rsa@dream'"
        );
    }

    // Keep the directory owner alive until both child processes have opened
    // the probe. Returning only its path would remove the file at function
    // return because `TempDir` cleans up on drop.
    let probe_dir = tempdir("probe");
    let probe = write_probe(&probe_dir);

    // OTP baseline.
    let otp_lines = run_probe(
        Command::new(support::tool_bin(&otp_root, "escript")),
        &probe,
        &ssh_dir,
        "otp",
    );

    // DREAM under test.
    let mut dream_cmd = Command::new(support::dream_bin());
    dream_cmd
        .arg("escript")
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off");
    let dream_lines = run_probe(dream_cmd, &probe, &ssh_dir, "dream");

    let mut diffs: Vec<String> = Vec::new();
    // Align by tag (both are sorted).
    let otp_set: std::collections::BTreeMap<&str, &str> =
        otp_lines.iter().filter_map(|l| l.split_once('=')).collect();
    let dream_set: std::collections::BTreeMap<&str, &str> = dream_lines
        .iter()
        .filter_map(|l| l.split_once('='))
        .collect();

    // A vacuous oracle (reporting failed round-trips) would make every tag
    // comparison meaningless, so require the OTP leg to actually round-trip.
    for tag in [
        "ed25519_auth_roundtrip",
        "ecdsa_auth_roundtrip",
        "rsa_auth_roundtrip",
        "kh_roundtrip",
    ] {
        assert_eq!(
            otp_set.get(tag),
            Some(&"true"),
            "OTP oracle reported a failed round-trip for {tag}"
        );
    }
    assert_eq!(otp_set.get("cert_decode_count"), Some(&"29"));
    // Pinned OTP 29.1.2 output fragments (`~w` form) for the committed
    // certificates: RSA serial and key record, an unknown critical extension,
    // name constraints, and an IP subject alternative name.
    for (tag, fragment) in [
        (
            "cert_otp_cert_rsa",
            "{'OTPCertificate',{'OTPTBSCertificate',v3,\
             659998779632894102553752473141981333735570170997,",
        ),
        ("cert_otp_cert_rsa", "{'RSAPublicKey',2337044751"),
        (
            "cert_plain_cert_rsa",
            "{'Certificate',{'TBSCertificate',v3,\
             659998779632894102553752473141981333735570170997,",
        ),
        (
            "cert_otp_unknown_critical_ext_chain1",
            "{'Extension',{1,3,6,1,4,1,99999,1},true,",
        ),
        (
            "cert_otp_nameconstraint_permitted_chain0",
            "{'NameConstraints',[{'GeneralSubtree',\
             {dNSName,[101,120,97,109,112,108,101,46,99,111,109]},0,asn1_NOVALUE}",
        ),
        ("cert_otp_ip_leaf", "{iPAddress,<<192,168,0,1>>}"),
    ] {
        let value = otp_set.get(tag).copied().unwrap_or_default();
        assert!(
            value.contains(fragment),
            "OTP oracle {tag} lacks pinned fragment {fragment}: {value}"
        );
    }

    for (tag, otp_val) in &otp_set {
        match dream_set.get(tag) {
            Some(dream_val) if dream_val == otp_val => {}
            Some(dream_val) => diffs.push(format!(
                "  {tag}:\n    OTP:   {otp_val}\n    DREAM: {dream_val}"
            )),
            None => diffs.push(format!("  {tag}: DREAM produced no value (OTP={otp_val})")),
        }
    }
    for tag in dream_set.keys() {
        if !otp_set.contains_key(tag) {
            diffs.push(format!(
                "  {tag}: DREAM produced value OTP did not (dream={})",
                dream_set[tag]
            ));
        }
    }

    let otp_version = otp.version().unwrap_or_else(|_| "pinned".to_owned());
    assert!(
        diffs.is_empty(),
        "DREAM pubkey/ssh_file/CSR probe diverged from OTP {otp_version}:\n{}",
        diffs.join("\n")
    );
}
