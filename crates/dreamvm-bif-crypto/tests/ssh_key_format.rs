#![cfg(not(feature = "term-heap-kernel-migration"))]

//! SSH-key-format parity: the `crypto:generate_key/3` primitives that back
//! `ssh_file:decode`'s public-key reconstruction.
//!
//! The OpenSSH key formats (`authorized_keys`, `known_hosts`, the
//! `-----BEGIN OPENSSH PRIVATE KEY-----` container) are decoded by pure-Erlang
//! OTP modules (`ssh_file.erl`, `ssh_message.erl`) running on DREAM's
//! interpreter. The byte-munging (the `string algname || mpint/string` SSH wire
//! format) is pure; the one cryptographic primitive those modules lean on is
//! deriving a public key from a private key:
//!
//! - `ssh_file:extract_public_key/1` calls `crypto:generate_key(eddsa,
//!   ed25519, Priv)` (ssh_file.erl:703) when an OpenSSH ed25519 key lacks the
//!   stored public half.
//! - The ecdsa host-key reconstruction re-derives the SEC1 point from the
//!   stored private scalar via `crypto:generate_key(ecdh, <curve>, Priv)`.
//!
//! These two derivations are the load-bearing crypto BIF on the SSH host-key
//! and user-key path: a byte-wrong public key here silently breaks ssh auth
//! and `ssh-keygen` interop (the wire blob the kex/auth signs would not match
//! the advertised key).
//!
//! ## Golden provenance
//!
//! The vectors below are extracted from REAL `ssh-keygen`-generated keys
//! (`ssh-keygen -t ed25519` / `-t ecdsa -b 256`), decoded by OTP 29.0.5's
//! `ssh_file:decode(Bin, openssh_key_v1)`, and the public key re-derived from
//! the stored private half by OTP's own `crypto:generate_key/3`. OTP confirmed
//! the derived public key equals the public half OpenSSH stored in the key
//! file (`DERIVED_EQ_STORED=true`). DREAM must reproduce the SAME bytes -- a
//! self-consistency round-trip (derive-then-rederive) would pass even if both
//! halves were wrong, so these tests pin the OTP-exact output instead.
//!
//! OTP source: `lib/ssh/src/ssh_file.erl:extract_public_key/1`,
//!             `lib/crypto/src/crypto.erl:generate_key/3`.

use dreamvm_bif_crypto::BifTable;
use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_term::{ReprOwned, Term};
use erly_symbols::Atom;

fn atom_term(s: &str) -> Term {
    let a: Atom = s.parse().expect("valid atom");
    Term::atom(a)
}

fn bin_term(b: Vec<u8>) -> Term {
    Term::binary(b)
}

fn unwrap_term(r: Result<NativeOutcome, Exception>, context: &str) -> Term {
    match r {
        Ok(NativeOutcome::Return(t)) => t,
        Ok(other) => panic!("{context}: expected Term, got {other:?}"),
        Err(e) => panic!("{context}: exception {:?}", e.value),
    }
}

/// Extract the two elements of a 2-tuple Term.
fn unpack_tuple2(t: Term, context: &str) -> (Term, Term) {
    match t.into_repr_owned() {
        ReprOwned::Tuple(v) if v.len() == 2 => {
            let mut it = v.into_iter();
            (it.next().unwrap(), it.next().unwrap())
        }
        other => panic!("{context}: expected 2-tuple, got {other:?}"),
    }
}

fn binary_bytes(t: Term, context: &str) -> Vec<u8> {
    match t.into_repr_owned() {
        ReprOwned::Binary(b) => b,
        other => panic!("{context}: expected Binary, got {other:?}"),
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn from_hex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("valid hex"))
        .collect()
}

/// `crypto:generate_key(eddsa, ed25519, Seed)` -- the OpenSSH ed25519 host-key
/// public-key reconstruction (`ssh_file.erl:703`).
///
/// Golden vector: a real `ssh-keygen -t ed25519` key. OTP's `ssh_file:decode`
/// gives the 32-byte seed; OTP's `crypto:generate_key(eddsa, ed25519, Seed)`
/// derives the public key, which equals the public half OpenSSH stored.
#[test]
fn generate_key_ed25519_from_ssh_keygen_seed_matches_otp() {
    // ssh-keygen -t ed25519 (the `-----BEGIN OPENSSH PRIVATE KEY-----` form).
    const SEED_HEX: &str = "ff5cb188fe43d49ddf2edae2509f82e305a89bd6548a265542c32e7e8dcf66f0";
    // OTP `crypto:generate_key(eddsa, ed25519, Seed)` -> this public key,
    // byte-identical to the `ssh-ed25519 AAAA...` blob's 32-byte key field.
    const OTP_PUB_HEX: &str = "bb70073047c321db627a922433176f6c0633d772ca203eeed851a910c9e2ea64";

    let bif_table = BifTable::new();
    let bif_ref = bif_table
        .lookup("crypto", "generate_key", 3)
        .expect("crypto:generate_key/3 must be registered");

    let result = unwrap_term(
        bif_table.dispatch(
            bif_ref,
            &[
                atom_term("eddsa"),
                atom_term("ed25519"),
                bin_term(from_hex(SEED_HEX)),
            ],
        ),
        "generate_key(eddsa, ed25519, Seed)",
    );

    let (pub_term, priv_term) = unpack_tuple2(result, "eddsa ed25519 keypair");
    let pub_bytes = binary_bytes(pub_term, "ed25519 public key");
    let priv_bytes = binary_bytes(priv_term, "ed25519 private key");

    assert_eq!(
        hex(&pub_bytes),
        OTP_PUB_HEX,
        "ed25519 public key derived from the ssh-keygen seed must equal OTP's \
         (and OpenSSH's stored public half) byte-for-byte"
    );
    // OTP returns the seed unchanged as the private half.
    assert_eq!(
        hex(&priv_bytes),
        SEED_HEX,
        "ed25519 private key must be the supplied seed unchanged (OTP parity)"
    );
}

/// `crypto:generate_key(ecdh, secp256r1, Priv)` -- the OpenSSH ecdsa-nistp256
/// host-key public-point reconstruction.
///
/// Golden vector: a real `ssh-keygen -t ecdsa -b 256` key. OTP's
/// `ssh_file:decode` gives the 32-byte private scalar; OTP's
/// `crypto:generate_key(ecdh, secp256r1, Priv)` derives the 65-byte
/// uncompressed SEC1 point, equal to the `ecdsa-sha2-nistp256 AAAA...` blob's
/// stored point.
#[test]
fn generate_key_ecdsa_nistp256_from_ssh_keygen_priv_matches_otp() {
    const PRIV_HEX: &str = "39a148e4991b814775159f93b6f6ea404c1a07bcc7ce97eed7f976537da16ee7";
    const OTP_PUB_HEX: &str = "04d308c9cf0ee6bc6d76d527a2074635afcd63f8b11dc736e758cfbcea33b209a\
ce56183894e5d283aeb70c88136bf9c87353642f22896bac7a3b108673eba0a20";

    let bif_table = BifTable::new();
    let bif_ref = bif_table
        .lookup("crypto", "generate_key", 3)
        .expect("crypto:generate_key/3 must be registered");

    let result = unwrap_term(
        bif_table.dispatch(
            bif_ref,
            &[
                atom_term("ecdh"),
                atom_term("secp256r1"),
                bin_term(from_hex(PRIV_HEX)),
            ],
        ),
        "generate_key(ecdh, secp256r1, Priv)",
    );

    let (pub_term, priv_term) = unpack_tuple2(result, "ecdh secp256r1 keypair");
    let pub_bytes = binary_bytes(pub_term, "ecdsa nistp256 public point");
    let priv_bytes = binary_bytes(priv_term, "ecdsa nistp256 private scalar");

    assert_eq!(
        hex(&pub_bytes),
        OTP_PUB_HEX,
        "ecdsa-nistp256 public point derived from the ssh-keygen private \
         scalar must equal OTP's (and OpenSSH's stored point) byte-for-byte"
    );
    assert_eq!(
        hex(&priv_bytes),
        PRIV_HEX,
        "ecdsa-nistp256 private scalar must be the supplied scalar unchanged"
    );
}

/// Shared body for the ecdsa public-point reconstruction across NIST curves.
fn assert_ecdh_rederive(curve: &str, priv_hex: &str, otp_pub_hex: &str) {
    let bif_table = BifTable::new();
    let bif_ref = bif_table
        .lookup("crypto", "generate_key", 3)
        .expect("crypto:generate_key/3 must be registered");

    let result = unwrap_term(
        bif_table.dispatch(
            bif_ref,
            &[
                atom_term("ecdh"),
                atom_term(curve),
                bin_term(from_hex(priv_hex)),
            ],
        ),
        "generate_key(ecdh, <curve>, Priv)",
    );
    let (pub_term, _priv) = unpack_tuple2(result, "ecdh keypair");
    let pub_bytes = binary_bytes(pub_term, "ecdsa public point");
    assert_eq!(
        hex(&pub_bytes),
        otp_pub_hex,
        "{curve} public point derived from the ssh-keygen private scalar must \
         equal OTP's (and OpenSSH's stored point) byte-for-byte"
    );
}

/// ssh-keygen `ecdsa-sha2-nistp384` host-key point reconstruction. The private
/// scalar is zero-padded to the 48-byte field size (leading `00` here), an
/// edge case for the `generate_key/3` scalar parse.
#[test]
fn generate_key_ecdsa_nistp384_from_ssh_keygen_priv_matches_otp() {
    assert_ecdh_rederive(
        "secp384r1",
        "00b97da3d0127c55267e24db90069a50baf88a72ee5363e7c5ca33e477b8c6cf56fd5cbe7e\
e1538bcff8e78b28d527d597",
        "04c0bfa827c9a962774b76d148c4b9f35e17a054e9e96c62a511f245c46036f0c5f9e3859f\
bd81dfa23cc6cf432b83c1c189cd126e38ee466ce4c7ddfbe80709c3a55870e4241e3227311bf8a247\
c147263b7ed0fccfb8052038a0b523be1645f4",
    );
}

/// ssh-keygen `ecdsa-sha2-nistp521` host-key point reconstruction. The 521-bit
/// scalar is carried in 66 bytes; OpenSSH/OTP do not strip the leading zero, so
/// the SEC1 point must round-trip with the full-width scalar.
#[test]
fn generate_key_ecdsa_nistp521_from_ssh_keygen_priv_matches_otp() {
    assert_ecdh_rederive(
        "secp521r1",
        "01f0386b63b470c528de692af575f98fbf6952afe665a849530de10339cc3958ed54a7a64c\
90ce1942dc91b93d7377fefcd4b6132bbb378c63ee93adb4555cc314cf",
        "0401f2661b132727eb0c8546dddea1588ea85f8755e9fc0a1768338751c34441b5dc0c0c88\
3955d69d2e06bdd300c1c3a045005ca50b4b717d0bbb89052ef98f3818e2013f253164c344799a7d66\
06ea6fa4d24d756f3f74403d95490c9f31a83f2bfc5d5e584cf538a811ae7427960fe70ae542063b1a\
22c13367a66621de1b8bf920a735",
    );
}

/// Boundary guard: an over-width scalar whose *significant* bytes exceed the
/// field order is still a bad key. OTP raises `{badarg, "Couldn't get peer priv
/// key bytes"}` (ec.c:489); DREAM must raise `badarg`, not silently reduce it.
/// Verified against OTP 29.0.5: a 49-byte secp384r1 scalar with a nonzero high
/// byte (`<<16#FF, ...48 bytes...>>`) is rejected, while leading-zero padding is
/// accepted.
#[test]
fn generate_key_ecdsa_overwidth_nonzero_scalar_is_badarg() {
    // 48 valid bytes + a nonzero leading byte = numerically > field order.
    let nonzero_high = format!(
        "ff{}",
        "b97da3d0127c55267e24db90069a50baf88a72ee5363e7c5ca33e477b8c6cf56fd5cbe7e\
e1538bcff8e78b28d527d597"
    );

    let bif_table = BifTable::new();
    let bif_ref = bif_table
        .lookup("crypto", "generate_key", 3)
        .expect("crypto:generate_key/3 must be registered");

    let r = bif_table.dispatch(
        bif_ref,
        &[
            atom_term("ecdh"),
            atom_term("secp384r1"),
            bin_term(from_hex(&nonzero_high)),
        ],
    );
    match r {
        Err(e) => match e.value.view() {
            dreamvm_term::ReprView::Atom(a) => assert_eq!(
                a.atom().as_str(),
                "badarg",
                "over-width nonzero scalar must be badarg"
            ),
            other => panic!("expected atom reason, got {other:?}"),
        },
        Ok(t) => panic!("over-width nonzero scalar must raise, got {t:?}"),
    }
}

// ---------------------------------------------------------------------------
// SSH host-key fingerprints (`ssh:hostkey_fingerprint`).
//
// `ssh:hostkey_fingerprint/1,2` reduces to `crypto:hash(md5|sha256, Blob)`
// over the SSH wire-format public-key blob (the `string algname || ...` bytes
// `ssh2_pubkey_encode` produces). The default fingerprint is MD5 rendered as
// colon-separated lowercase hex; the modern form is SHA256 base64 (no
// padding). The wire blobs below were captured from OTP's
// `ssh_message:ssh2_pubkey_encode(Key)` for the three real ssh-keygen keys;
// the expected digests were cross-checked against `ssh-keygen -l` (OpenSSH).
//
// This pins the one cryptographic primitive on the fingerprint path:
// `crypto:hash` over the exact SSH wire blob. A byte-wrong hash here would
// make DREAM advertise the wrong host-key fingerprint, breaking
// known_hosts / TOFU verification.
// ---------------------------------------------------------------------------

/// Hash a real SSH wire-format public-key blob via DREAM's `crypto:hash/2` and
/// assert the digest matches OTP + `ssh-keygen -l`.
fn assert_fingerprint(algo: &str, wire_hex: &str, expect_digest_hex: &str) {
    let bif_table = BifTable::new();
    let bif_ref = bif_table
        .lookup("crypto", "hash", 2)
        .expect("crypto:hash/2 must be registered");

    let result = unwrap_term(
        bif_table.dispatch(bif_ref, &[atom_term(algo), bin_term(from_hex(wire_hex))]),
        "crypto:hash over SSH wire blob",
    );
    let digest = binary_bytes(result, "fingerprint digest");
    assert_eq!(
        hex(&digest),
        expect_digest_hex,
        "{algo} fingerprint of the SSH wire blob must match OTP / ssh-keygen"
    );
}

/// MD5 fingerprint (the legacy default `ssh:hostkey_fingerprint/1` digest,
/// rendered by OTP/OpenSSH as colon-hex) of the three real ssh-keygen keys.
#[test]
fn ssh_hostkey_fingerprint_md5_matches_otp() {
    // ssh-rsa wire blob.
    assert_fingerprint(
        "md5",
        "000000077373682d727361000000030100010000010100c42fcb1bbb9035b0e408f2041b15\
a77649a040eeabe7b4d87d323f25b16cd1cb3caf7f54912139e2ef3316fcc7746cefda53236b5dea64\
bf9d6f0bc88657ccebb56639c386828774da78b00630f5cbb1979979a14c89807c933b47fbf86447f7\
846f8363c89f5a125f9a0f9632d92c3cac85983f5d61ce663bb902da1f879cc399709668fd334986f2\
42e4506d29263a0669d402092b25ab126e90027c2b3fc62b1673abff79d8d430cb429a5f1f4c3f8263\
dab1436ab92ba78be132b7b0e94ab3ff42444564a6879132f6cce3d6dabe8863698fa9dbdaff9f0ec3\
81450246d6c429241b4819059f5ea20e52ad617fa6f553ba25ffc18d59667c5572033e7b87",
        // ssh-keygen -l -E md5: MD5:39:1b:b1:...:f3:d9
        "391bb1c75e4fbc248ca00bfacca1f3d9",
    );
    // ecdsa-sha2-nistp256 wire blob.
    assert_fingerprint(
        "md5",
        "0000001365636473612d736861322d6e69737470323536000000086e6973747032353600000\
04104d308c9cf0ee6bc6d76d527a2074635afcd63f8b11dc736e758cfbcea33b209ace56183894e5d2\
83aeb70c88136bf9c87353642f22896bac7a3b108673eba0a20",
        "2a631eb7bb3bf26f76a5e418e60f4dd1",
    );
    // ssh-ed25519 wire blob.
    assert_fingerprint(
        "md5",
        "0000000b7373682d6564323535313900000020bb70073047c321db627a922433176f6c0633d\
772ca203eeed851a910c9e2ea64",
        "dc1eb71a937f351bb76d093c06478af9",
    );
}

/// SHA256 fingerprint (the modern `ssh:hostkey_fingerprint(sha256, Key)`
/// digest, rendered by OTP/OpenSSH as unpadded base64) of the three real
/// ssh-keygen keys. Asserted as raw hex here; base64 rendering is a pure
/// stdlib step (`base64:encode`), not a crypto BIF.
#[test]
fn ssh_hostkey_fingerprint_sha256_matches_otp() {
    // ssh-rsa: SHA256:nRoXbZnyg6yIMjkhwBh49SQnsRk6uc3raGC7Se6VGSM
    assert_fingerprint(
        "sha256",
        "000000077373682d727361000000030100010000010100c42fcb1bbb9035b0e408f2041b15\
a77649a040eeabe7b4d87d323f25b16cd1cb3caf7f54912139e2ef3316fcc7746cefda53236b5dea64\
bf9d6f0bc88657ccebb56639c386828774da78b00630f5cbb1979979a14c89807c933b47fbf86447f7\
846f8363c89f5a125f9a0f9632d92c3cac85983f5d61ce663bb902da1f879cc399709668fd334986f2\
42e4506d29263a0669d402092b25ab126e90027c2b3fc62b1673abff79d8d430cb429a5f1f4c3f8263\
dab1436ab92ba78be132b7b0e94ab3ff42444564a6879132f6cce3d6dabe8863698fa9dbdaff9f0ec3\
81450246d6c429241b4819059f5ea20e52ad617fa6f553ba25ffc18d59667c5572033e7b87",
        "9d1a176d99f283ac88323921c01878f52427b1193ab9cdeb6860bb49ee951923",
    );
    // ecdsa-sha2-nistp256: SHA256:W9ctyPMH1DGWq0D4TbYpNQkI//wAWxuj0Zh7F1OJFxE
    assert_fingerprint(
        "sha256",
        "0000001365636473612d736861322d6e69737470323536000000086e6973747032353600000\
04104d308c9cf0ee6bc6d76d527a2074635afcd63f8b11dc736e758cfbcea33b209ace56183894e5d2\
83aeb70c88136bf9c87353642f22896bac7a3b108673eba0a20",
        "5bd72dc8f307d43196ab40f84db629350908fffc005b1ba3d1987b1753891711",
    );
    // ssh-ed25519: SHA256:4VsQK2s8WF6KfaIN5GBqvUAczo0NmDlX87OkNdRyR7I
    assert_fingerprint(
        "sha256",
        "0000000b7373682d6564323535313900000020bb70073047c321db627a922433176f6c0633d\
772ca203eeed851a910c9e2ea64",
        "e15b102b6b3c585e8a7da20de4606abd401cce8d0d983957f3b3a435d47247b2",
    );
}
