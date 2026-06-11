//! `crypto:sign/5` + `crypto:verify/6` with `{rsa_padding, rsa_pkcs1_pss_padding}`.
//!
//! ## What these tests pin
//!
//! 1. **OTP-cross-verify (the load-bearing KAT).** PSS is randomised, so the
//!    signature bytes cannot be a fixed vector. Instead we embed a fixed RSA
//!    public key `(N, E)` and a signature *produced by OTP 29.0.1* over a known
//!    message, then assert DREAM's `verify/6` returns `true`. This proves
//!    DREAM's PSS encoding (MGF1 = signing digest, salt-length resolution, EMSA
//!    layout) matches OTP byte-for-byte: an OTP signature only verifies if every
//!    parameter agrees.
//!
//!    Generated with OTP 29.0.1 (`mise.toml`-pinned):
//!    ```erlang
//!    {[E,N],[E,N,D|_]} = crypto:generate_key(rsa, {2048, 65537}),
//!    Msg = <<"DREAM PSS cross-verify vector">>,
//!    crypto:sign(rsa, sha256, Msg, [E,N,D], [{rsa_padding, rsa_pkcs1_pss_padding}]).
//!    ```
//!
//! 2. **Self round-trip.** DREAM `sign/5` then DREAM `verify/6` for the default
//!    salt length and an explicit salt length.
//!
//! 3. **Documented divergence is honest.** A distinct `{rsa_mgf1_md, X}` raises
//!    `notsup` (the `rsa` crate ties MGF1 to the signing digest); `{rsa_pss_saltlen, N}`
//!    with `N < -2` raises `badarg` (OTP's range check).
//!
//! OTP source: `lib/crypto/src/crypto.erl:sign/5`, `verify/6`;
//!             `lib/crypto/c_src/pkey.c:get_pkey_sign_options`.

use dreamvm_bif_crypto::BifTable;
use dreamvm_error::{BifReturn, Exception};
use dreamvm_term::{Repr, Term};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom_term(s: &str) -> Term {
    let a: Atom = s.parse().expect("valid atom");
    Term::atom(a)
}

fn bin_term(b: Vec<u8>) -> Term {
    Term(Repr::Binary(b))
}

fn int_term(n: i64) -> Term {
    Term(Repr::Int(n))
}

fn nil() -> Term {
    Term(Repr::Nil)
}

fn cons(head: Term, tail: Term) -> Term {
    Term(Repr::Cons(Box::new((head, tail))))
}

fn list(items: Vec<Term>) -> Term {
    let mut acc = nil();
    for item in items.into_iter().rev() {
        acc = cons(item, acc);
    }
    acc
}

fn tuple2(a: Term, b: Term) -> Term {
    Term(Repr::Tuple(vec![a, b]))
}

fn unhex(s: &str) -> Vec<u8> {
    assert!(
        s.len().is_multiple_of(2),
        "hex string must have even length"
    );
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("valid hex"))
        .collect()
}

fn unwrap_term(r: Result<BifReturn, Exception>, ctx: &str) -> Term {
    match r {
        Ok(BifReturn::Term(t)) => t,
        Ok(_) => unreachable!("no Trap/HO-call from pubkey BIFs"),
        Err(e) => panic!("{ctx}: exception {:?}", e.value),
    }
}

fn is_true(t: &Term) -> bool {
    matches!(&t.0, Repr::Atom(a) if a.atom().as_str() == "true")
}

fn err_reason(r: Result<BifReturn, Exception>) -> String {
    match r {
        Err(e) => match e.value.into_repr() {
            Repr::Atom(a) => a.atom().as_str().to_string(),
            other => panic!("expected atom reason, got {other:?}"),
        },
        Ok(t) => panic!("expected an exception, got Ok({t:?})"),
    }
}

// Fixed RSA-2048 public key + OTP-produced PSS signatures (OTP 29.0.1).
const E_HEX: &str = "010001";
const N_HEX: &str = "B7456C352FA4778FB078020BFC2AC6A000B170483647060949FD61854504DE47\
DC7F444922617D09E2B198F1A93171C6EA97E7A4D3B805390B9EEB80549BBDF4C\
DBB4EEA677C36602487C6C51EC8CBE00598964CE6B8A11A7C14A15BAF0B123C7B\
6A2D1CE3893A1FB00EFF0D9FD3DBB95AEFAE61418BB51C74F94AE9FCBD7522F6B\
300EA2FF1572B52C8EAAC419FFE15272B5004E14015FAA4BD2CA08F5004930BC7\
DF2946E6A69ABE147049C440F451AD3F18E59CD0F15553D1EF9E207C61BA2C2B9\
5074DCAB40C83861A8DC83B8B9B010A5C30CC45BCCD513054F37E64A72DA3744D\
309FE0E361E66AF5CDA37BE5273A0D8ADA9646436C2933428B40704A97";
const MSG_HEX: &str = "445245414D205053532063726F73732D76657269667920766563746F72";
const SIG_DEFAULT_HEX: &str = "8499D810BED183AF06D4A70D0E0EEBD7D7CD6535799DC932D6A22325B84BEBF5\
92406B0B807966F696DBFDC3C7C99AB583FA2B338031E737140C4490E2976301F\
438531B933A0F503BE2E33D116B7C53117A51708E4D9FE2FACE60C59C260B3FF2\
5E8A3B255FC7685D06199B35DB4862274B22CD3B52FD742C7584B86B2DCCD3F7B\
1821040C33EB3539D72707FA234A1CB99FD634763B2D757412C85D55FBF0DCB79\
7560F44C0B5D9D75BDE8DC4AFD8682337D69FCA6BABDF69D47CB72C300EF3A603\
B1E5744FFA945F997AD732266CC20BAA717B6F3C0A061270698AE834AD12DD061\
BC50BC755FEE9BF16586A7AF1BDF2A355C00C846AC729D42D8962D1311";
const SIG_SALT0_HEX: &str = "843985869410ADA2D96211705E6C5776CC047FD60FC7E4A563B95B0A685C299D\
D81070670DB778F89F9B78E10A1EAEA13C29968136F986767BAA0423CF4553FA\
E026A874FE61E3F4AAD90A2B8DC4724124AD8FCBB2A56AE6690DA9707D2E2CA63\
6E9E68263BEDE304F0E8CEFAE103D4954F97BECF56393C5318B750857529EECF8\
FCA745C032F3E1C4034A7865D572AE00B31B3C3CBB9BFFA2947F5D65B981549AB\
1EE440B3C9DFAAA29C5300F7BD13C483CD625ACF50C5D4726020BD91F3961E32E\
B0CB8C6E5F9AF3A127D56C6501C2CEDFC1C6BD8BD7725BD8028A70A347FCD4905\
DAEE8FA737759CC76796E51E1C460EACB222DF3B8A1B1C858265AB2607D";

fn pub_key() -> Term {
    list(vec![bin_term(unhex(E_HEX)), bin_term(unhex(N_HEX))])
}

// ---------------------------------------------------------------------------
// OTP cross-verify (the load-bearing KAT)
// ---------------------------------------------------------------------------

#[test]
fn verify6_accepts_otp_default_pss_signature() {
    let tbl = BifTable::new();
    let verify = tbl
        .lookup("crypto", "verify", 6)
        .expect("verify/6 registered");

    // Default PSS (salt length = digest length = 32 for sha256). OTP-produced.
    let opts = list(vec![tuple2(
        atom_term("rsa_padding"),
        atom_term("rsa_pkcs1_pss_padding"),
    )]);
    let res = tbl.dispatch(
        verify,
        &[
            atom_term("rsa"),
            atom_term("sha256"),
            bin_term(unhex(MSG_HEX)),
            bin_term(unhex(SIG_DEFAULT_HEX)),
            pub_key(),
            opts,
        ],
    );
    let out = unwrap_term(res, "verify/6 default-PSS OTP signature");
    assert!(
        is_true(&out),
        "DREAM verify/6 must accept an OTP default-PSS signature; \
         a mismatch in MGF1 / salt-length / EMSA layout would reject it"
    );
}

#[test]
fn verify6_accepts_otp_saltlen0_pss_signature() {
    let tbl = BifTable::new();
    let verify = tbl
        .lookup("crypto", "verify", 6)
        .expect("verify/6 registered");

    // Explicit salt length 0. Both sign and verify must use saltlen 0.
    let opts = list(vec![
        tuple2(atom_term("rsa_padding"), atom_term("rsa_pkcs1_pss_padding")),
        tuple2(atom_term("rsa_pss_saltlen"), int_term(0)),
    ]);
    let res = tbl.dispatch(
        verify,
        &[
            atom_term("rsa"),
            atom_term("sha256"),
            bin_term(unhex(MSG_HEX)),
            bin_term(unhex(SIG_SALT0_HEX)),
            pub_key(),
            opts,
        ],
    );
    let out = unwrap_term(res, "verify/6 salt0-PSS OTP signature");
    assert!(
        is_true(&out),
        "DREAM verify/6 must accept an OTP salt-length-0 PSS signature"
    );
}

#[test]
fn verify6_rejects_pss_signature_under_wrong_saltlen() {
    // The OTP default signature uses salt length 32; verifying it under an
    // explicit salt length of 0 must fail (strict salt-length match), proving
    // DREAM's verifier honours the salt-length option rather than auto-detecting.
    let tbl = BifTable::new();
    let verify = tbl
        .lookup("crypto", "verify", 6)
        .expect("verify/6 registered");
    let opts = list(vec![
        tuple2(atom_term("rsa_padding"), atom_term("rsa_pkcs1_pss_padding")),
        tuple2(atom_term("rsa_pss_saltlen"), int_term(0)),
    ]);
    let res = tbl.dispatch(
        verify,
        &[
            atom_term("rsa"),
            atom_term("sha256"),
            bin_term(unhex(MSG_HEX)),
            bin_term(unhex(SIG_DEFAULT_HEX)),
            pub_key(),
            opts,
        ],
    );
    let out = unwrap_term(res, "verify/6 default sig under salt0");
    assert!(
        !is_true(&out),
        "a digest-length-salt PSS signature must not verify under salt length 0"
    );
}

// ---------------------------------------------------------------------------
// DREAM self round-trip
// ---------------------------------------------------------------------------

/// Generate a fresh RSA-2048 key pair via `crypto:generate_key`.
fn gen_rsa(tbl: &BifTable) -> (Term, Term) {
    let gen_bif = tbl
        .lookup("crypto", "generate_key", 2)
        .expect("generate_key/2 registered");
    let res = unwrap_term(
        tbl.dispatch(
            gen_bif,
            &[atom_term("rsa"), tuple2(int_term(2048), int_term(65537))],
        ),
        "generate_key(rsa, {2048, 65537})",
    );
    match res.into_repr() {
        Repr::Tuple(v) if v.len() == 2 => {
            let mut it = v.into_iter();
            (it.next().unwrap(), it.next().unwrap())
        }
        other => panic!("expected {{Pub, Priv}}, got {other:?}"),
    }
}

fn pss_round_trip(saltlen: Option<i64>) {
    let tbl = BifTable::new();
    let (pub_key, priv_key) = gen_rsa(&tbl);

    let sign = tbl.lookup("crypto", "sign", 5).expect("sign/5 registered");
    let verify = tbl
        .lookup("crypto", "verify", 6)
        .expect("verify/6 registered");

    let mut opt_items = vec![tuple2(
        atom_term("rsa_padding"),
        atom_term("rsa_pkcs1_pss_padding"),
    )];
    if let Some(n) = saltlen {
        opt_items.push(tuple2(atom_term("rsa_pss_saltlen"), int_term(n)));
    }
    let opts = list(opt_items);

    let msg = b"the quick brown fox jumps over the lazy dog".to_vec();

    let sig = unwrap_term(
        tbl.dispatch(
            sign,
            &[
                atom_term("rsa"),
                atom_term("sha256"),
                bin_term(msg.clone()),
                priv_key,
                opts.clone(),
            ],
        ),
        "PSS sign/5",
    );
    let sig_bytes = match sig.into_repr() {
        Repr::Binary(b) => b,
        other => panic!("expected signature binary, got {other:?}"),
    };

    let out = unwrap_term(
        tbl.dispatch(
            verify,
            &[
                atom_term("rsa"),
                atom_term("sha256"),
                bin_term(msg),
                bin_term(sig_bytes),
                pub_key,
                opts,
            ],
        ),
        "PSS verify/6",
    );
    assert!(is_true(&out), "DREAM PSS sign/5 must verify under verify/6");
}

#[test]
fn pss_default_saltlen_round_trip() {
    pss_round_trip(None);
}

#[test]
fn pss_explicit_saltlen_round_trip() {
    pss_round_trip(Some(48));
}

#[test]
fn pss_saltlen_digest_alias_round_trip() {
    // {rsa_pss_saltlen, -1} == digest length.
    pss_round_trip(Some(-1));
}

// ---------------------------------------------------------------------------
// Documented divergence / error cases
// ---------------------------------------------------------------------------

#[test]
fn pss_distinct_mgf1_md_is_notsup() {
    let tbl = BifTable::new();
    let (_pub, priv_key) = gen_rsa(&tbl);
    let sign = tbl.lookup("crypto", "sign", 5).expect("sign/5 registered");

    // sha512 MGF1 differs from the sha256 signing digest: the `rsa` crate cannot
    // vary MGF1, so DREAM returns notsup (a documented divergence, not a wrong
    // answer).
    let opts = list(vec![
        tuple2(atom_term("rsa_padding"), atom_term("rsa_pkcs1_pss_padding")),
        tuple2(atom_term("rsa_mgf1_md"), atom_term("sha512")),
    ]);
    let reason = err_reason(tbl.dispatch(
        sign,
        &[
            atom_term("rsa"),
            atom_term("sha256"),
            bin_term(b"x".to_vec()),
            priv_key,
            opts,
        ],
    ));
    assert_eq!(reason, "notsup", "distinct MGF1 md must raise notsup");
}

#[test]
fn pss_saltlen_below_minus_two_is_badarg() {
    let tbl = BifTable::new();
    let (_pub, priv_key) = gen_rsa(&tbl);
    let sign = tbl.lookup("crypto", "sign", 5).expect("sign/5 registered");

    let opts = list(vec![
        tuple2(atom_term("rsa_padding"), atom_term("rsa_pkcs1_pss_padding")),
        tuple2(atom_term("rsa_pss_saltlen"), int_term(-3)),
    ]);
    let reason = err_reason(tbl.dispatch(
        sign,
        &[
            atom_term("rsa"),
            atom_term("sha256"),
            bin_term(b"x".to_vec()),
            priv_key,
            opts,
        ],
    ));
    assert_eq!(
        reason, "badarg",
        "rsa_pss_saltlen < -2 must raise badarg (OTP range check)"
    );
}

#[test]
fn sign5_pkcs1_matches_sign4() {
    // sign/5 with an empty option list (or explicit pkcs1) is PKCS#1 v1.5,
    // identical to sign/4. Cross-verify the signature with verify/5.
    let tbl = BifTable::new();
    let (pub_key, priv_key) = gen_rsa(&tbl);
    let sign5 = tbl.lookup("crypto", "sign", 5).expect("sign/5 registered");
    let verify5 = tbl
        .lookup("crypto", "verify", 5)
        .expect("verify/5 registered");

    let msg = b"pkcs1 via sign/5".to_vec();
    let sig = unwrap_term(
        tbl.dispatch(
            sign5,
            &[
                atom_term("rsa"),
                atom_term("sha256"),
                bin_term(msg.clone()),
                priv_key,
                nil(), // empty options -> PKCS#1 v1.5
            ],
        ),
        "sign/5 pkcs1",
    );
    let sig_bytes = match sig.into_repr() {
        Repr::Binary(b) => b,
        other => panic!("expected signature, got {other:?}"),
    };
    let out = unwrap_term(
        tbl.dispatch(
            verify5,
            &[
                atom_term("rsa"),
                atom_term("sha256"),
                bin_term(msg),
                bin_term(sig_bytes),
                pub_key,
            ],
        ),
        "verify/5 pkcs1",
    );
    assert!(
        is_true(&out),
        "sign/5 with empty options is PKCS#1 v1.5 and must verify under verify/5"
    );
}
