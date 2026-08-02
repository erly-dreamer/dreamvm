//! Key-agreement differential tests vs OTP 29.0.1 (mise-pinned).
//!
//! Covers the `crypto:compute_key/4` / `crypto:generate_key/{2,3}` surface that
//! the earlier lanes left only partially exercised:
//!
//! - **ECDH byte-exact KATs** for `secp256r1` and `secp384r1`: a fixed private
//!   scalar derives a fixed public key and a fixed shared secret. The earlier
//!   tests only asserted self-consistency (A.compute(B) == B.compute(A)); these
//!   pin the bytes against the C-BEAM oracle so a backend swap or encoding bug
//!   is caught.
//! - **ECDH on `secp521r1`**: `secp521r1` is advertised in `supports(curves)`,
//!   and OTP supports ECDH on it (`generate_key(ecdh, secp521r1)` -> 133-byte
//!   uncompressed SEC1 public + 66-byte scalar; `compute_key` -> 66-byte
//!   X-coordinate). DREAM previously wired secp521r1 for ECDSA only, so the
//!   advertisement was ahead of reality. These tests close that.
//! - **DH `compute_key(dh, ...)`**: OTP derives the shared secret `B^a mod P`.
//!   `generate_key(dh, ...)` already shipped; this adds the matching agreement
//!   primitive.
//!
//! The OTP oracle values were captured live against OTP 29.0.1 via `escript`
//! (`crypto:generate_key`/`crypto:compute_key`). See the per-vector comments.
//!
//! OTP source: `lib/crypto/src/crypto.erl:generate_key/{2,3}`, `compute_key/4`,
//!             `lib/crypto/c_src/ec.c` (ECDH X-coordinate), `dh.c` (DH).

use dreamvm_bif_crypto::BifTable;
use dreamvm_error::NativeOutcome;
use dreamvm_term::{ReprOwned, Term};
use erly_symbols::Atom;
use num_bigint::{BigInt, Sign};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom_term(s: &str) -> Term {
    let a: Atom = s.parse().expect("valid atom");
    Term::atom(a)
}

fn bin_term(b: Vec<u8>) -> Term {
    Term::binary(b)
}

fn int_term(n: i64) -> Term {
    Term::int(n)
}

fn nil() -> Term {
    Term::nil()
}

fn cons(head: Term, tail: Term) -> Term {
    Term::cons(head, tail)
}

fn list2(a: Term, b: Term) -> Term {
    cons(a, cons(b, nil()))
}

fn unwrap_result(
    r: Result<NativeOutcome, dreamvm_error::Exception>,
) -> Result<Term, dreamvm_error::Exception> {
    r.map(|br| match br {
        NativeOutcome::Return(t) => t,
        NativeOutcome::Except(_) => {
            unreachable!("Except is surfaced via the outer Err, not this arm")
        }
        NativeOutcome::Trap(_) => unreachable!("no Trap from compute_key/generate_key"),
        NativeOutcome::Yielding(_) => unreachable!("crypto BIFs do not yield CPU continuations"),
        NativeOutcome::AwaitMailbox(_) => {
            unreachable!("AwaitMailbox unexpected in this test helper")
        }
        NativeOutcome::ApplyFunCall { .. } => unreachable!("no HO call here"),
    })
}

fn unwrap_or_panic(r: Result<NativeOutcome, dreamvm_error::Exception>, context: &str) -> Term {
    unwrap_result(r).unwrap_or_else(|e| panic!("{context}: exception {:?}", e.value))
}

fn unpack_tuple2(t: Term, context: &str) -> (Term, Term) {
    match t.into_repr_owned() {
        ReprOwned::Tuple(v) if v.len() == 2 => {
            let mut iter = v.into_iter();
            (iter.next().unwrap(), iter.next().unwrap())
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

fn unhex(s: &str) -> Vec<u8> {
    let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    assert!(s.len().is_multiple_of(2), "hex must be even length");
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("valid hex"))
        .collect()
}

// ---------------------------------------------------------------------------
// ECDH secp256r1: byte-exact KAT (OTP 29.0.1)
// ---------------------------------------------------------------------------

/// Fixed-key P-256 ECDH KAT. Private scalars APriv/BPriv derive the public keys
/// and shared secret captured from OTP 29.0.1:
///   crypto:generate_key(ecdh, secp256r1, APriv) -> {APub, _}
///   crypto:compute_key(ecdh, BPub, APriv, secp256r1) -> Shared
#[test]
fn ecdh_secp256r1_fixed_key_kat() {
    let a_priv = unhex("c9afa9d845ba75166b5c215767b1d6934e50c3db36e89b127b8a622b120f6721");
    let b_priv = unhex("d3c936c6a0068fa49e411175730b0aa413268036797e040e90fd03882710bf41");
    let a_pub_expected = unhex(
        "0460fed4ba255a9d31c961eb74c6356d68c049b8923b61fa6ce669622e60f29fb6\
         7903fe1008b8bc99a41ae9e95628bc64f2f1b20c2d7e9f5177a3c294d4462299",
    );
    let b_pub_expected = unhex(
        "04db26f7589c4d83fbb4916bcc6b9ec4584dc56ded4a1bf8f3dcbffed1e86c59a5\
         4ed238213dbb28121273a28b2546df575b709cdbd4157f8155efcfea86825c62",
    );
    let shared_expected = unhex("1f91af91c57f0dc55fd81fde382ae3b0d4c9fba45ec862d2f969edcd12a1910d");

    let tbl = BifTable::new();
    let gen3 = tbl.lookup("crypto", "generate_key", 3).unwrap();
    let compute = tbl.lookup("crypto", "compute_key", 4).unwrap();

    let (a_pub, a_priv_out) = unpack_tuple2(
        unwrap_or_panic(
            tbl.dispatch(
                gen3,
                &[
                    atom_term("ecdh"),
                    atom_term("secp256r1"),
                    bin_term(a_priv.clone()),
                ],
            ),
            "gen p256 A",
        ),
        "p256 A keypair",
    );
    let (b_pub, _) = unpack_tuple2(
        unwrap_or_panic(
            tbl.dispatch(
                gen3,
                &[
                    atom_term("ecdh"),
                    atom_term("secp256r1"),
                    bin_term(b_priv.clone()),
                ],
            ),
            "gen p256 B",
        ),
        "p256 B keypair",
    );

    assert_eq!(
        binary_bytes(a_pub, "p256 A pub"),
        a_pub_expected,
        "P-256 derived public key must match OTP byte-for-byte"
    );
    assert_eq!(
        binary_bytes(b_pub.clone(), "p256 B pub"),
        b_pub_expected,
        "P-256 derived public key must match OTP byte-for-byte"
    );

    let shared = binary_bytes(
        unwrap_or_panic(
            tbl.dispatch(
                compute,
                &[atom_term("ecdh"), b_pub, a_priv_out, atom_term("secp256r1")],
            ),
            "compute p256",
        ),
        "p256 shared",
    );
    assert_eq!(
        shared, shared_expected,
        "P-256 ECDH shared secret must match OTP byte-for-byte (32-byte X-coord)"
    );
}

// ---------------------------------------------------------------------------
// ECDH secp384r1: byte-exact KAT (OTP 29.0.1)
// ---------------------------------------------------------------------------

/// Fixed-key P-384 ECDH KAT. Private scalars are 1 and 2 (left-padded to 48
/// bytes); the public keys + shared secret were captured from OTP 29.0.1.
#[test]
fn ecdh_secp384r1_fixed_key_kat() {
    // Private scalar = 1 (48-byte BE) and 2.
    let mut a_priv = vec![0u8; 48];
    a_priv[47] = 1;
    let mut b_priv = vec![0u8; 48];
    b_priv[47] = 2;

    let a_pub_expected = unhex(
        "04aa87ca22be8b05378eb1c71ef320ad746e1d3b628ba79b9859f741e082542a38\
         5502f25dbf55296c3a545e3872760ab73617de4a96262c6f5d9e98bf9292dc29f\
         8f41dbd289a147ce9da3113b5f0b8c00a60b1ce1d7e819d7a431d7c90ea0e5f",
    );
    let b_pub_expected = unhex(
        "0408d999057ba3d2d969260045c55b97f089025959a6f434d651d207d19fb96e9e\
         4fe0e86ebe0e64f85b96a9c75295df618e80f1fa5b1b3cedb7bfe8dffd6dba74b\
         275d875bc6cc43e904e505f256ab4255ffd43e94d39e22d61501e700a940e80",
    );
    let shared_expected = unhex(
        "08d999057ba3d2d969260045c55b97f089025959a6f434d651d207d19fb96e9e\
         4fe0e86ebe0e64f85b96a9c75295df61",
    );

    let tbl = BifTable::new();
    let gen3 = tbl.lookup("crypto", "generate_key", 3).unwrap();
    let compute = tbl.lookup("crypto", "compute_key", 4).unwrap();

    let (a_pub, a_priv_out) = unpack_tuple2(
        unwrap_or_panic(
            tbl.dispatch(
                gen3,
                &[
                    atom_term("ecdh"),
                    atom_term("secp384r1"),
                    bin_term(a_priv.clone()),
                ],
            ),
            "gen p384 A",
        ),
        "p384 A keypair",
    );
    let (b_pub, _) = unpack_tuple2(
        unwrap_or_panic(
            tbl.dispatch(
                gen3,
                &[
                    atom_term("ecdh"),
                    atom_term("secp384r1"),
                    bin_term(b_priv.clone()),
                ],
            ),
            "gen p384 B",
        ),
        "p384 B keypair",
    );

    assert_eq!(
        binary_bytes(a_pub, "p384 A pub"),
        a_pub_expected,
        "P-384 derived public key must match OTP byte-for-byte"
    );
    assert_eq!(
        binary_bytes(b_pub.clone(), "p384 B pub"),
        b_pub_expected,
        "P-384 derived public key must match OTP byte-for-byte"
    );

    let shared = binary_bytes(
        unwrap_or_panic(
            tbl.dispatch(
                compute,
                &[atom_term("ecdh"), b_pub, a_priv_out, atom_term("secp384r1")],
            ),
            "compute p384",
        ),
        "p384 shared",
    );
    assert_eq!(
        shared, shared_expected,
        "P-384 ECDH shared secret must match OTP byte-for-byte (48-byte X-coord)"
    );
}

// ---------------------------------------------------------------------------
// ECDH secp521r1: generate + compute (advertised in supports(curves))
// ---------------------------------------------------------------------------

/// `secp521r1` is advertised in `crypto:supports(curves)`; OTP supports ECDH on
/// it. Public key = 133-byte uncompressed SEC1 (`04 || X(66) || Y(66)`), private
/// scalar = 66 bytes, shared secret = 66-byte X-coordinate. Verified against OTP
/// 29.0.1 (shapes; the bytes are randomised, so this is a cross-direction +
/// shape test; byte-exact pinning is covered by the p256/p384 KATs above).
#[test]
fn ecdh_secp521r1_generate_compute_round_trip() {
    let tbl = BifTable::new();
    let gen2 = tbl.lookup("crypto", "generate_key", 2).unwrap();
    let compute = tbl.lookup("crypto", "compute_key", 4).unwrap();

    let (pub_a, priv_a) = unpack_tuple2(
        unwrap_or_panic(
            tbl.dispatch(gen2, &[atom_term("ecdh"), atom_term("secp521r1")]),
            "gen p521 A",
        ),
        "p521 A",
    );
    let (pub_b, priv_b) = unpack_tuple2(
        unwrap_or_panic(
            tbl.dispatch(gen2, &[atom_term("ecdh"), atom_term("secp521r1")]),
            "gen p521 B",
        ),
        "p521 B",
    );

    let pub_a_bytes = binary_bytes(pub_a.clone(), "p521 A pub");
    assert_eq!(
        pub_a_bytes.len(),
        133,
        "P-521 public key must be 133 bytes (04 || X(66) || Y(66))"
    );
    assert_eq!(
        pub_a_bytes[0], 0x04,
        "P-521 public key must be uncompressed (0x04)"
    );
    assert_eq!(
        binary_bytes(priv_a.clone(), "p521 A priv").len(),
        66,
        "P-521 private scalar must be 66 bytes"
    );

    let s1 = binary_bytes(
        unwrap_or_panic(
            tbl.dispatch(
                compute,
                &[atom_term("ecdh"), pub_b, priv_a, atom_term("secp521r1")],
            ),
            "compute p521 A",
        ),
        "s1",
    );
    let s2 = binary_bytes(
        unwrap_or_panic(
            tbl.dispatch(
                compute,
                &[atom_term("ecdh"), pub_a, priv_b, atom_term("secp521r1")],
            ),
            "compute p521 B",
        ),
        "s2",
    );
    assert_eq!(s1, s2, "P-521 ECDH shared secrets must agree");
    assert_eq!(
        s1.len(),
        66,
        "P-521 shared secret is the 66-byte X-coordinate"
    );
}

/// `secp521r1` 3-arity re-derive: supplying a private scalar produces a stable
/// public key (matching the random 2-arity path's encoding).
#[test]
fn ecdh_secp521r1_rederive_3arity() {
    let tbl = BifTable::new();
    let gen2 = tbl.lookup("crypto", "generate_key", 2).unwrap();
    let gen3 = tbl.lookup("crypto", "generate_key", 3).unwrap();

    let (pub1, priv1) = unpack_tuple2(
        unwrap_or_panic(
            tbl.dispatch(gen2, &[atom_term("ecdh"), atom_term("secp521r1")]),
            "gen p521",
        ),
        "p521 fresh",
    );
    let (pub2, _) = unpack_tuple2(
        unwrap_or_panic(
            tbl.dispatch(gen3, &[atom_term("ecdh"), atom_term("secp521r1"), priv1]),
            "rederive p521",
        ),
        "p521 rederived",
    );
    assert_eq!(
        binary_bytes(pub1, "p521 pub1"),
        binary_bytes(pub2, "p521 pub2"),
        "re-deriving from the same P-521 scalar must reproduce the public key"
    );
}

// ---------------------------------------------------------------------------
// DH compute_key (OTP 29.0.1)
// ---------------------------------------------------------------------------

/// RFC 3526 1536-bit MODP group (group 5), prime as a big-endian binary.
fn modp1536_p() -> Vec<u8> {
    unhex(
        "FFFFFFFFFFFFFFFFC90FDAA22168C234C4C6628B80DC1CD129024E088A67CC74\
         020BBEA63B139B22514A08798E3404DDEF9519B3CD3A431B302B0A6DF25F1437\
         4FE1356D6D51C245E485B576625E7EC6F44C42E9A637ED6B0BFF5CB6F406B7ED\
         EE386BFB5A899FA5AE9F24117C4B1FE649286651ECE45B3DC2007CB8A163BF05\
         98DA48361C55D39A69163FA8FD24CF5F83655D23DCA3AD961C62F356208552BB\
         9ED529077096966D670C354E4ABC9804F1746C08CA237327FFFFFFFFFFFFFFFF",
    )
}

/// `crypto:compute_key(dh, OthersPublic, MyPrivate, [P, G])` derives the DH
/// shared secret `OthersPublic^MyPrivate mod P`. `generate_key(dh, ...)` already
/// ships; this adds the matching agreement primitive. Cross-direction: A and B
/// derive the same secret.
#[test]
fn dh_compute_key_round_trip() {
    let tbl = BifTable::new();
    let gen2 = tbl.lookup("crypto", "generate_key", 2).unwrap();
    let compute = tbl.lookup("crypto", "compute_key", 4).unwrap();

    let p = bin_term(modp1536_p());
    // OTP leaves a binary-headed parameter list untouched, so every consumed
    // member must then be binary at the native boundary.
    let g = bin_term(vec![2]);
    let params = || list2(p.clone(), g.clone());

    let (pub_a, priv_a) = unpack_tuple2(
        unwrap_or_panic(tbl.dispatch(gen2, &[atom_term("dh"), params()]), "gen dh A"),
        "dh A",
    );
    let (pub_b, priv_b) = unpack_tuple2(
        unwrap_or_panic(tbl.dispatch(gen2, &[atom_term("dh"), params()]), "gen dh B"),
        "dh B",
    );

    let s1 = binary_bytes(
        unwrap_or_panic(
            tbl.dispatch(compute, &[atom_term("dh"), pub_b, priv_a, params()]),
            "compute dh A",
        ),
        "s1",
    );
    let s2 = binary_bytes(
        unwrap_or_panic(
            tbl.dispatch(compute, &[atom_term("dh"), pub_a, priv_b, params()]),
            "compute dh B",
        ),
        "s2",
    );
    assert_eq!(s1, s2, "DH shared secrets must agree on both sides");
}

/// DH `compute_key` fixed-key KAT vs OTP 29.0.1.
///
/// The OTP DH NIF under OpenSSL 3.0 (OTP 29) *ignores* the private key passed to
/// `generate_key(dh, [P,G], PrivKey)` and generates a fresh random scalar each
/// call (verified live: two calls return different keypairs, and the returned
/// private key is not the supplied value). So there is no stable
/// `generate_key/3`-derived DH vector.
///
/// `compute_key(dh, OthersPublic, MyPrivate, [P,G])`, however, *is*
/// deterministic and honours `MyPrivate` -- it is exactly
/// `OthersPublic^MyPrivate mod P` (verified live: equals
/// `crypto:mod_pow(OthersPublic, MyPrivate, P)`). That is the property the SSH /
/// TLS-1.2 key exchange relies on, so it is the right thing to pin.
///
/// Vector: `OthersPublic = mod_pow(2, 7777, P)` over the RFC 3526 1536-bit
/// group, `MyPrivate = 12345`. The expected shared secret was captured from OTP
/// 29.0.1 (`crypto:compute_key(dh, OthersPublic, 12345, [P,2])`).
#[test]
fn dh_compute_key_fixed_kat() {
    let tbl = BifTable::new();
    let compute = tbl.lookup("crypto", "compute_key", 4).unwrap();

    let p = bin_term(modp1536_p());
    let g = bin_term(vec![2]);
    let params = list2(p, g);

    // OthersPublic = 2^7777 mod P (OTP `crypto:mod_pow(2, 7777, P)`).
    let others_pub = bin_term(unhex(
        "d515afdf966b10599209da213de3d74695112301ddb53b4f37e1d4cdaea94d24\
         de0873fe73ff2c2ade74c9ec2b794fa0148a2730563d538256f342ecd6d52da0\
         e201cad57c6f53d042d3d0c38b2188555e4c414e7e2133384fd0de5db5b03426\
         7dbaf726f9c06f77056e4ff1f16e62597cf4753d3bf7bfbb35882f5572c7e173\
         4d77f8673bc8b19e86d2dd244a45851cd5f0d6dd2300fa92012e0832aa34e8f4\
         82d5527dd474c9b90b368d823c4e41ab5084c12d15489dd0f96627ff326d1020",
    ));
    let my_priv = int_term(12345);

    let shared = binary_bytes(
        unwrap_or_panic(
            tbl.dispatch(compute, &[atom_term("dh"), others_pub, my_priv, params]),
            "compute dh fixed",
        ),
        "dh fixed shared",
    );

    let expected = unhex(
        "8f84b47b644196ba23604fe3a21666a4dc64c83d1f2309ed48869f2bbf20fc4e\
         0460930a45f2a6e89fb068b874981980df08702701f3fc23619c60aed569fbdc\
         1b03ae7de29a8072e939ecc68630f5eb174d45944b7ea6dafcee0adb3de7597c\
         7755204c2123cceec55293ac1f17f5e1d7912badcb515bee5a3bcca49eaca0b4\
         1b1fb11ef0dc95591fd9771baad7d218d713fff71f39753afbab1aab5518c665\
         1b51b92d6ac5c856d9375e619a34b4a0e89c71ea8a9e76422b1a2dbff7870cac",
    );
    assert_eq!(
        shared, expected,
        "DH compute_key shared secret must match OTP 29.0.1 byte-for-byte \
         (OthersPublic^MyPrivate mod P)"
    );
}

// ---------------------------------------------------------------------------
// RSA encryption pair: cross-VM decrypt (OTP encrypts -> DREAM decrypts)
// ---------------------------------------------------------------------------
//
// RSA `public_encrypt` is randomised (PKCS#1 v1.5 random pad / OAEP random
// seed), so there is no stable ciphertext KAT. The deterministic, verifiable
// direction is the *decrypt*: feed DREAM the exact ciphertext OTP 29.0.1
// produced and assert DREAM recovers the plaintext. This is the cross-VM
// interop the encryption pair must hold (a peer running C BEAM encrypts; DREAM
// must decrypt). The legacy sign/verify_recover pair (private_encrypt /
// public_decrypt) is covered separately in `private_encrypt.rs`.

const RSA_E_HEX: &str = "010001";
const RSA_N_HEX: &str = "BDB7E80BBEEC6C71D7FECD6ACACDC51BF3B5F49C5B29A32E7FC7DCDFF81C4862\
13904BAA6DBAF54265785887B64D9981983C27788D5C49FB8262ADE857B3F8A8F\
5284A563C680F02051E9792809FA32ABB26B9CE8877D96314A4C8B4A7C61E90C8\
2E46B5373836DF565B71D21D8DDAFC03B14ABB1855578E60177EA30EFAA8751A3\
ED1B087E954053002EEA0D675D22810CCD696BD1BB9F5EED5CB16131E28C3A827\
56324448BC1CFB8BFDEEEBA0FFCD3965217FE9145CECCB10B38AF546F3AB332EB\
3154C3B3696D57F943D9619C952E266A78B839820A515DAB6C7EEDE796284970\
1328CE65F9A7D632530CA37E59E26A5E5031C63A74B29E4B1F1F2BA9EA5";
const RSA_D_HEX: &str = "09A8F896C884EF4CA8ABDFB7C555CEE88A73445E45C20BFE0D21971C8C5C9C4E\
EA2219C836C8233EDB3DD27C2E8B2AFACF4E98CFE99ABE65A110F73BF2634691\
0BD29E5E5FBB08B098A42321A18CFF58E8A8A323620D80332C54EBA74F37A64CC\
6F49C4313E9B7D98D63209B8B47B2D3CC3855CECB016570E971A8D012AE2EAF99\
4DA63AC394D0410BC8EA3333EC74ABAC85F03552D0FAFF14045A87335E592255B\
35DD4C3B4BF483616D8B264411DFF4575E2EB0879342A982AB76C81F89B7318E7\
3425FCE4CE34FA37DD552367F008F0231F565CAE088B47873422A1560F258E555\
4A591A70974399C8E98B8E230079E6630CD5C609E237A51366A4263F101";

fn rsa_priv_key() -> Term {
    cons(
        bin_term(unhex(RSA_E_HEX)),
        cons(
            bin_term(unhex(RSA_N_HEX)),
            cons(bin_term(unhex(RSA_D_HEX)), nil()),
        ),
    )
}

fn rsa_priv_key_integer() -> Term {
    fn integer(hex: &str) -> Term {
        Term::bigint_or_int(BigInt::from_bytes_be(Sign::Plus, &unhex(hex)))
    }

    cons(
        integer(RSA_E_HEX),
        cons(integer(RSA_N_HEX), cons(integer(RSA_D_HEX), nil())),
    )
}

/// The plaintext the OTP ciphertexts below decrypt to: `<<"dreamvm cross-vm rsa">>`.
fn rsa_plaintext() -> Vec<u8> {
    b"dreamvm cross-vm rsa".to_vec()
}

/// Cross-VM: DREAM's `private_decrypt(rsa, OtpCipher, Priv, pkcs1)` must recover
/// the plaintext OTP 29.0.1's `public_encrypt` produced under the same key.
///
/// This case supplies OTP's integer `key_integer()` representation (rather
/// than the equivalent binary representation used by the OAEP case below), so
/// the oracle also covers direct bignum-to-RSA limb marshaling.
#[test]
fn rsa_private_decrypt_pkcs1_recovers_otp_cipher() {
    // OTP 29.0.1: crypto:public_encrypt(rsa, Msg, Pub, [{rsa_padding,
    // rsa_pkcs1_padding}]).
    let otp_cipher = unhex(
        "2a4020297b0f08c14d0e5e1568d5281c3d0ab43a0edadee4666f74fec4b8e9af\
         f65271f3bf07b424fc6d163b1a163ee78a7c9cbb29ed3b210abfecd41e45196e\
         cb1fe2c1f5609350235170c8496744243d543977d72379013866d06dd4320d8b\
         735650e4db8145cc2e259035a6a44492034c41b62830c8ad898ee30441d4a9e2\
         15c663d2c079f7d302289daa06320ea6d20b75831b15af388a3695f44efa392f\
         9e1ad7d7a47e3973c0ef034c751443527f8a38d2f061eafc9fb7f73ee06f84ff\
         b5a788a5afb44c3987388891d3214c0de968e5d1a8b5789cddbb494a7305382d\
         db716cd3c6df6966bd233ed3c963f03b18212e5efd5cfb26d5d155ddd94461e9",
    );

    let tbl = BifTable::new();
    let dec = tbl.lookup("crypto", "private_decrypt", 4).unwrap();
    let opts = cons(
        Term::tuple(vec![
            atom_term("rsa_padding"),
            atom_term("rsa_pkcs1_padding"),
        ]),
        nil(),
    );
    let pt = binary_bytes(
        unwrap_or_panic(
            tbl.dispatch(
                dec,
                &[
                    atom_term("rsa"),
                    bin_term(otp_cipher),
                    rsa_priv_key_integer(),
                    opts,
                ],
            ),
            "private_decrypt pkcs1 otp cipher",
        ),
        "pkcs1 plaintext",
    );
    assert_eq!(
        pt,
        rsa_plaintext(),
        "DREAM must decrypt OTP's PKCS#1 v1.5 ciphertext back to the plaintext"
    );
}

/// Cross-VM: DREAM's `private_decrypt(rsa, OtpCipher, Priv, oaep)` must recover
/// the plaintext OTP 29.0.1's OAEP `public_encrypt` produced (SHA-1 default MD).
#[test]
fn rsa_private_decrypt_oaep_recovers_otp_cipher() {
    // OTP 29.0.1: crypto:public_encrypt(rsa, Msg, Pub, [{rsa_padding,
    // rsa_pkcs1_oaep_padding}]) -- default OAEP digest is SHA-1.
    let otp_cipher = unhex(
        "361dcb7e8e5255427d09f93d55660af099a507f6210d0fd25b45c9ba10398799\
         323317caa65197811cb3d8e5725a3b4b9c73b00993e34e474bf1f546e384798c\
         8e10a090c076d90182ffc5337be5147279f808f3168648fe13f0a7fcc96c7620\
         1b80ee3d5a6e6945e8d3500635889ff9b7412afcd871b97a70dbfec07fe3e934\
         93b1c1b0894687aeda6b9c41645623260dc71da458c7699760a3b6c341676093\
         ba18dbadc3a4f2a0155f19d5550247674c6636304010ee5b3f6caca7c3939dc1\
         8a742fbbc0d3e165bc7dda3bd52d20e16aab6d3d445d825e9635088cdb38fc63\
         cc7c7786ab9eaae23082a89f51fd848783390aa7b6d6af095f8d0315c1e28a7b",
    );

    let tbl = BifTable::new();
    let dec = tbl.lookup("crypto", "private_decrypt", 4).unwrap();
    let opts = cons(
        Term::tuple(vec![
            atom_term("rsa_padding"),
            atom_term("rsa_pkcs1_oaep_padding"),
        ]),
        nil(),
    );
    let pt = binary_bytes(
        unwrap_or_panic(
            tbl.dispatch(
                dec,
                &[atom_term("rsa"), bin_term(otp_cipher), rsa_priv_key(), opts],
            ),
            "private_decrypt oaep otp cipher",
        ),
        "oaep plaintext",
    );
    assert_eq!(
        pt,
        rsa_plaintext(),
        "DREAM must decrypt OTP's OAEP (SHA-1) ciphertext back to the plaintext"
    );
}

// ---------------------------------------------------------------------------
// eddh (OTP 29): Edwards-curve Diffie-Hellman over x25519 -- byte-exact KAT
// ---------------------------------------------------------------------------
//
// `eddh` is the OTP-29 algorithm name for Edwards-curve DH. Over x25519 the math
// is plain X25519 (RFC 7748) and interoperates byte-for-byte with the `ecdh`
// x25519 path. OTP 29.0.1 advertises `eddh` in `crypto:supports(public_keys)`;
// DREAM previously returned `notsup` for `generate_key(eddh, x25519)` -- a
// standard-OTP-success gap. These vectors are the RFC 7748 6.1 KAT, re-captured
// live from OTP 29.0.1 (`crypto:generate_key(eddh, x25519, PrivK)` +
// `crypto:compute_key(eddh, Pub, Priv, x25519)`).

/// eddh/x25519 fixed-key KAT: derived public keys and the shared secret match
/// OTP 29.0.1 byte-for-byte, and eddh interoperates with ecdh over x25519.
#[test]
fn eddh_x25519_fixed_key_kat() {
    // RFC 7748 6.1: Alice/Bob private scalars.
    let a_priv = unhex("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a");
    let b_priv = unhex("5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb");
    // OTP 29.0.1: crypto:generate_key(eddh, x25519, {A,B}Priv) public halves.
    let a_pub_expected = unhex("8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a");
    let b_pub_expected = unhex("de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f");
    // OTP 29.0.1: crypto:compute_key(eddh, BPub, APriv, x25519).
    let shared_expected = unhex("4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742");

    let tbl = BifTable::new();
    let gen3 = tbl.lookup("crypto", "generate_key", 3).unwrap();
    let compute = tbl.lookup("crypto", "compute_key", 4).unwrap();

    let (a_pub, a_priv_out) = unpack_tuple2(
        unwrap_or_panic(
            tbl.dispatch(
                gen3,
                &[
                    atom_term("eddh"),
                    atom_term("x25519"),
                    bin_term(a_priv.clone()),
                ],
            ),
            "gen eddh A",
        ),
        "eddh A keypair",
    );
    let (b_pub, _) = unpack_tuple2(
        unwrap_or_panic(
            tbl.dispatch(
                gen3,
                &[
                    atom_term("eddh"),
                    atom_term("x25519"),
                    bin_term(b_priv.clone()),
                ],
            ),
            "gen eddh B",
        ),
        "eddh B keypair",
    );

    assert_eq!(
        binary_bytes(a_pub, "eddh A pub"),
        a_pub_expected,
        "eddh/x25519 public key must match OTP byte-for-byte (RFC 7748)"
    );
    assert_eq!(
        binary_bytes(b_pub.clone(), "eddh B pub"),
        b_pub_expected,
        "eddh/x25519 public key must match OTP byte-for-byte (RFC 7748)"
    );

    let shared = binary_bytes(
        unwrap_or_panic(
            tbl.dispatch(
                compute,
                &[atom_term("eddh"), b_pub, a_priv_out, atom_term("x25519")],
            ),
            "compute eddh",
        ),
        "eddh shared",
    );
    assert_eq!(
        shared, shared_expected,
        "eddh/x25519 shared secret must match OTP byte-for-byte (RFC 7748 6.1)"
    );
}

/// eddh and ecdh over x25519 are the same primitive: a key generated under one
/// name agrees with a key generated under the other. This pins that DREAM routes
/// `eddh` to the identical X25519 backend rather than a parallel implementation.
#[test]
fn eddh_and_ecdh_x25519_interoperate() {
    let a_priv = unhex("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a");
    let b_priv = unhex("5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb");

    let tbl = BifTable::new();
    let gen3 = tbl.lookup("crypto", "generate_key", 3).unwrap();
    let compute = tbl.lookup("crypto", "compute_key", 4).unwrap();

    // A under eddh, B under ecdh.
    let (a_pub, a_priv_out) = unpack_tuple2(
        unwrap_or_panic(
            tbl.dispatch(
                gen3,
                &[atom_term("eddh"), atom_term("x25519"), bin_term(a_priv)],
            ),
            "gen eddh A",
        ),
        "eddh A",
    );
    let (b_pub, b_priv_out) = unpack_tuple2(
        unwrap_or_panic(
            tbl.dispatch(
                gen3,
                &[atom_term("ecdh"), atom_term("x25519"), bin_term(b_priv)],
            ),
            "gen ecdh B",
        ),
        "ecdh B",
    );

    // eddh side computes against the ecdh peer; ecdh side against the eddh peer.
    let s1 = binary_bytes(
        unwrap_or_panic(
            tbl.dispatch(
                compute,
                &[atom_term("eddh"), b_pub, a_priv_out, atom_term("x25519")],
            ),
            "compute eddh",
        ),
        "s1",
    );
    let s2 = binary_bytes(
        unwrap_or_panic(
            tbl.dispatch(
                compute,
                &[atom_term("ecdh"), a_pub, b_priv_out, atom_term("x25519")],
            ),
            "compute ecdh",
        ),
        "s2",
    );
    assert_eq!(
        s1, s2,
        "eddh/x25519 and ecdh/x25519 must derive the same shared secret"
    );
}
