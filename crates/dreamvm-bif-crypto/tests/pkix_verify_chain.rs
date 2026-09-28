#![cfg(not(feature = "term-heap-kernel-migration"))]

//! `crypto:verify/5` ECDSA digest/curve independence -- the leaf signature
//! check that `public_key:pkix_path_validation/3` drives per certificate.
//!
//! ## What `pkix_path_validation/3` passes to `crypto:verify`
//!
//! `public_key:pkix_path_validation/3` is pure-BEAM OTP code; the only native
//! leaf it bottoms out on is `crypto:verify/{5,6}`. Tracing the OTP source
//! (`pubkey_cert:verify_signature/4` -> `public_key:verify/5` ->
//! `crypto:verify/6`) the per-certificate call is:
//!
//! ```erlang
//! crypto:verify(ecdsa, DigestType, PlainTextTbsDer, Signature, [Point, Curve], [])
//! ```
//!
//! where `DigestType` is the certificate signature digest (`sha`/`sha256`/
//! `sha384`/`sha512`) and is **independent of the curve**. A P-256 leaf signed
//! under `ecdsa-with-SHA384` is routine in web PKI.
//!
//! ## The bug this pins (red-before-green)
//!
//! DREAM previously hard-coupled curve+digest in `ecdsa_verify`:
//! `(secp256r1, sha256)` and `(secp384r1, sha384)` only -- every other pairing
//! fell through to `notsup`. `pkix_path_validation` over a P-256/SHA-384 (or
//! any non-default pairing) chain therefore raised `notsup` at the leaf,
//! silently breaking chain validation. OTP pairs ANY supported digest with ANY
//! curve (probed: sha/sha224/sha256/sha384/sha512 x secp256r1/secp384r1 all true).
//!
//! ## Provenance
//!
//! Every vector below is a real OTP 29.0.5 (mise-pinned) output:
//! `crypto:sign(ecdsa, Digest, Msg, [D, Curve])` over the fixed `MSG`, with
//! `crypto:verify(...)` confirming `true` on the producing node before capture.
//! DER-encoded signatures, uncompressed SEC1 points -- the exact shapes
//! `public_key:format_verify_key/1` hands to `crypto:verify`.

use dreamvm_bif_crypto::BifTable;
use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

fn hex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("hex"))
        .collect()
}
fn atom(s: &str) -> Term {
    Term::atom(s.parse::<Atom>().expect("atom"))
}
fn bin(b: Vec<u8>) -> Term {
    Term::binary(b)
}
fn list2(a: Term, b: Term) -> Term {
    Term::cons(a, Term::cons(b, Term::nil()))
}

/// Drive the registered `crypto:verify/5` BIF; return the boolean result, or
/// the raised exception value as `Err`.
fn verify5(tbl: &BifTable, args: &[Term]) -> Result<bool, Term> {
    let bif = tbl
        .lookup("crypto", "verify", 5)
        .expect("crypto:verify/5 registered");
    match tbl.dispatch(bif, args) {
        Ok(NativeOutcome::Return(t)) => match t.view() {
            ReprView::Atom(a) if a.atom().as_str() == "true" => Ok(true),
            ReprView::Atom(a) if a.atom().as_str() == "false" => Ok(false),
            other => panic!("crypto:verify/5 returned non-boolean: {other:?}"),
        },
        Ok(_) => panic!("crypto:verify/5 must not trap"),
        Err(Exception { value, .. }) => Err(value),
    }
}

const MSG: &str =
    "445245414d2063727970746f3a7665726966792f3520706b69782d636861696e2066697874757265207631";

/// Every (curve, digest) pairing the chain may present must verify the matching
/// OTP signature as `true` -- the digest is independent of the curve. Before the
/// fix only `(secp256r1,sha256)` and `(secp384r1,sha384)` passed; the rest raised
/// `notsup`, silently breaking `pkix_path_validation/3`.
#[test]
fn ecdsa_verify_is_digest_curve_independent() {
    let tbl = BifTable::new();
    let msg = hex(MSG);
    // (curve, digest, point_hex, sig_hex) -- all real OTP 29.0.5 vectors.
    let cases: &[(&str, &str, &str, &str)] = &[
        (
            "secp256r1",
            "sha",
            "0498505f82ef766b3cd4453c7f0de16c7e2144fff74d14bd5e90d5c80c0d7f546aa26eee166c10ca8331cf0c9352505ce0ea1d4aaa1949aa7dc8c39f9978b80c8d",
            "30460221009c239a0dd9307579e30f436775e4d552e10202a8e199fc03215858ad6073f1e3022100d225781b5f223c95fbac7a4c12377f73f188def5cb3f4812465355f04ff65dfd",
        ),
        (
            "secp256r1",
            "sha256",
            "04565b144cd50a3294f1c9b297ece6f7d3efd417db4414a736ec2f825c78b94d4392e05ed70f0529d58d28901188ed273202593afa1f0c931fb8d30c9d680d1e15",
            "3044022015ddf41b4e41a604e5f636fdfc764def7c5a01b153acb936ef03520b86dd3d9b02203281160414af98ec3c748d21251f9995eddb2c466cf5182f02a41c4ff6829d17",
        ),
        (
            "secp256r1",
            "sha384",
            "04a30b6e7624940718fb6f6df8a6fe0564d16bb780238b4b03cb29c768059f3d93047be78d1b980294cf1db8c6aa0ffb769d24062b8a9afb7ec13b71e83b4cc8fa",
            "30450220667de35a10f17487eb6b4e04bcd80de05e20eec3208a53969c292081ec836045022100d2eb108d37cbbe0d360a3140b8dce44748ecd433ab0de464459802bcc7d426b6",
        ),
        (
            "secp256r1",
            "sha512",
            "04617a7b1ac0a9827d6d1cc442ee061dce6c75defc68dfbcbac341230eda76e3338621b635d72652be2dcbd9e71e3c9a8d95915bdd4aa18e26b0cd9cfec0d0b2f8",
            "3044022065d22c33908435a0f30d052e3aa5f1287bd1ab1bce5b6e8b4e55a2eac7092002022058d6f414bff66a5c5806c0f33863984fd7414fe9396ac8375123ab9f363e0d3c",
        ),
        (
            "secp384r1",
            "sha256",
            "043d0c28464e0d4dcfd0e5074d26b2c2c607b2742a73bf3168e95993e337f15e564c7de3ca379e346f88213130a22e0539b5d7b8551bfaba3bec1d9f79170c2679252df400ea30e438bbf23baa5ac8d1634e6a4b534687b8b1d4cd8fa7955ebbc2",
            "30650231008bb0f5b6e47b58d7d787d3ecc3895c8a4f151d75bcbc84e21acbc7d89889791585694ad4273ebb1d41835fac60c048f90230177ff95b6187e325b7f61d2c694b9a940ded05390f2cc77d33a3e438308299bee6b4fd3b2cf86e862e4c218e3d0cbddd",
        ),
        (
            "secp384r1",
            "sha384",
            "04e7ebb5dd7929c45c555c8f831f98d759f9686242ae4edcaf13889ce3721a5a3bf5c8ea429f304a89759668c5413e30904f7d431798c4fb479b744265d34723b1b2a4c6ec5e2cc52009e55d23692bbeebcdc20f6bb16552657821f1bb90ce74aa",
            "30650230285d922ff8ec179809b637aaf64f8f3fcfdd17c6940d15f3dc5771b49abf7a439020dffc9f99d17733f3189d89446f91023100e13cff22dd5af9448c4541b715cf2e2c0b957bb4dada7078ff388bf12f67c6e8a03f46abf5d78f225c7543ad8dbad8b0",
        ),
        (
            "secp384r1",
            "sha512",
            "046d69246eded9d8dac8947c9f6c56ced0a37cbabe9b6bf967dcccf91af5690a49522f6c03bc36fd794db924fe1b1eab3fa585d5a88a4163ed8cbbe4d4694a097e28a0251c380be5b28012122348884bc862d8eb93d544641a05637f5e55cf618a",
            "3065023100cbb7f7973f89c87ba77da1449b3d2e8ef16f197cb7328abf629594943943ab14e11fbe9ac3b242576e412e5e6a80a7f30230500aef3f3246e2bb4ad2895b2ee2de326ac433517b19bcbaa4e2cb4010f52c7cf4e21a149d9b2b423dadd47a1c178468",
        ),
    ];
    for (curve, digest, point_hex, sig_hex) in cases {
        let key = list2(bin(hex(point_hex)), atom(curve));
        let r = verify5(
            &tbl,
            &[
                atom("ecdsa"),
                atom(digest),
                bin(msg.clone()),
                bin(hex(sig_hex)),
                key,
            ],
        );
        assert_eq!(
            r,
            Ok(true),
            "OTP-valid ecdsa signature ({curve} + {digest}) must verify true, got {r:?}"
        );
    }
}

/// A tampered signature for a non-default (curve, digest) pairing must verify as
/// `false` -- never a spurious `true`. Flipping the last DER byte yields an
/// unparseable-or-wrong signature; OTP reports `false` (probed).
#[test]
fn ecdsa_tampered_signature_is_false_not_spurious_true() {
    let tbl = BifTable::new();
    let msg = hex(MSG);
    // P-256 + SHA-384: the exact non-default pairing the old code rejected.
    let point = hex(
        "04a30b6e7624940718fb6f6df8a6fe0564d16bb780238b4b03cb29c768059f3d93047be78d1b980294cf1db8c6aa0ffb769d24062b8a9afb7ec13b71e83b4cc8fa",
    );
    let mut sig = hex(
        "30450220667de35a10f17487eb6b4e04bcd80de05e20eec3208a53969c292081ec836045022100d2eb108d37cbbe0d360a3140b8dce44748ecd433ab0de464459802bcc7d426b6",
    );
    *sig.last_mut().unwrap() ^= 0x01;
    let key = list2(bin(point), atom("secp256r1"));
    let r = verify5(
        &tbl,
        &[atom("ecdsa"), atom("sha384"), bin(msg), bin(sig), key],
    );
    assert_eq!(
        r,
        Ok(false),
        "tampered ecdsa signature must be false (fail closed), got {r:?}"
    );
}

/// A malformed EC public-key point raises `badarg`, matching OTP 29.0.5: a point
/// that is not a curve element raises badarg ("Could not get ECDSA public key").
/// A bad point must NOT silently become `false` -- that would mask a bad key.
#[test]
fn ecdsa_malformed_point_raises_badarg() {
    let tbl = BifTable::new();
    let key = list2(bin(vec![0x04, 0x01, 0x02, 0x03]), atom("secp256r1"));
    let r = verify5(
        &tbl,
        &[
            atom("ecdsa"),
            atom("sha256"),
            bin(b"msg".to_vec()),
            bin(vec![0x30, 0x06, 0x02, 0x01, 0x01, 0x02, 0x01, 0x01]),
            key,
        ],
    );
    match r {
        Err(v) => assert!(
            matches!(v.view(), ReprView::Atom(a) if a.atom().as_str() == "badarg"),
            "malformed EC point must raise badarg, got {v:?}"
        ),
        Ok(b) => panic!("malformed EC point must raise badarg, returned {b}"),
    }
}
