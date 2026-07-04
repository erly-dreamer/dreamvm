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
//! 3. **Distinct MGF1 digest (`{rsa_mgf1_md, X}` with `X != signing digest`).**
//!    The `rsa` crate ties MGF1 to the signing digest, so DREAM computes
//!    EMSA-PSS by hand for this case. Cross-verified: DREAM `verify/6` accepts an
//!    OTP-29.0.1 signature made with sha256 digest + sha512 MGF1, and rejects it
//!    under the default MGF1 -- proving the MGF1 digest actually varies. A
//!    `{rsa_pss_saltlen, N}` with `N < -2` still raises `badarg` (OTP's range
//!    check); an unknown MGF1 digest atom raises `badarg` ("Bad digest type").
//!
//! 4. **MAX-salt auto-detect (`{rsa_pss_saltlen, -2}` on verify).** OTP maps
//!    `-2` on verify to OpenSSL `RSA_PSS_SALTLEN_AUTO`, which accepts any valid
//!    salt length embedded in the signature (probe confirmed: OTP's `-2` verify
//!    accepts salt=0, 32, 48, 64, 100, 200, 222). KAT vectors produced with OTP
//!    29.0.1 against a fresh RSA-2048 key.
//!
//! OTP source: `lib/crypto/src/crypto.erl:sign/5`, `verify/6`;
//!             `lib/crypto/c_src/pkey.c:get_pkey_sign_options`.

use dreamvm_bif_crypto::BifTable;
use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_term::{ReprOwned, ReprView, Term};
use erly_symbols::Atom;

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

fn list(items: Vec<Term>) -> Term {
    let mut acc = nil();
    for item in items.into_iter().rev() {
        acc = cons(item, acc);
    }
    acc
}

fn tuple2(a: Term, b: Term) -> Term {
    Term::tuple(vec![a, b])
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

fn unwrap_term(r: Result<NativeOutcome, Exception>, ctx: &str) -> Term {
    match r {
        Ok(NativeOutcome::Return(t)) => t,
        Ok(_) => unreachable!("no Trap/HO-call from pubkey BIFs"),
        Err(e) => panic!("{ctx}: exception {:?}", e.value),
    }
}

fn is_true(t: &Term) -> bool {
    matches!(t.view(), ReprView::Atom(a) if a.atom().as_str() == "true")
}

fn err_reason(r: Result<NativeOutcome, Exception>) -> String {
    match r {
        Err(e) => match e.value.into_repr_owned() {
            ReprOwned::Atom(a) => a.atom().as_str().to_string(),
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
    match res.into_repr_owned() {
        ReprOwned::Tuple(v) if v.len() == 2 => {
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
    let sig_bytes = match sig.into_repr_owned() {
        ReprOwned::Binary(b) => b,
        other => panic!("expected signature binary, got {other:?}"),
    };

    let out = unwrap_term(
        tbl.dispatch(
            verify,
            &[
                atom_term("rsa"),
                atom_term("sha256"),
                bin_term(msg),
                bin_term(sig_bytes.clone()),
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

// Distinct-MGF1 KAT: fixed RSA-2048 key + an OTP-29.0.1 signature produced with
// sha256 digest, sha512 MGF1, salt length = digest length (-1). OTP self-verified
// `true` under matching opts and `false` under default MGF1 (see the generator in
// the lane report). DREAM's hand-rolled EMSA-PSS must reproduce both.
//
//   {[E,N],[E,N,D|_]} = crypto:generate_key(rsa, {2048, 65537}),
//   Msg = <<"distinct MGF1 PSS differential vector">>,
//   Opts = [{rsa_padding, rsa_pkcs1_pss_padding}, {rsa_mgf1_md, sha512},
//           {rsa_pss_saltlen, -1}],
//   crypto:sign(rsa, sha256, Msg, [E,N,D], Opts).
const MGF1_N_HEX: &str = "C233130E74EA8B8591FA0C91953D577DDF2F9ABFC28D590C4C3FD37BBFA7FBE53\
4839C08E1BFFED8577D596395FBEDF7574F762BBC98B03B1D34FA340A38C2BA04E47233761497D6C027BB011FDE20196\
0D209CD1E7FEF329E74DE7FDFED3AC7C29A0C3E633413F22D265F56B5B03B83BA6813C745B8B9D62E46CB4DFCE27F1C0\
43D9CD30528D999E2CEFB8B4ACC2BB9EC936796059F699F76AA73EE5A7A1FAC3B00D6F29FFB2DC2599DAB59C632D02CC\
ACF650DC501180DC2E4DD9D8D95177046387C2B5D5800AE475C59FE4AE9E2B3ED3A381D2F45EADA7AA6814EF00040D96\
C4D4264F7ECB774920BBD8BA57ECD5FDD4A89263B389D5A65F1CC7855D96ACB";
const MGF1_MSG_HEX: &str = "64697374696E6374204D47463120505353206469666665726\
56E7469616C20766563746F72";
const MGF1_SIG_HEX: &str = "90DD3331EDD3F9AA697C2DE013147E995ABA4A1BFC33390DB3B29F65D5E529F0\
EFDB28872282670AED222F648182F546BA71CAC81AD2233DCA3DB1C6E66261D35C6FC2AB1D9482DE89ACB07DF62B5E6D\
995FD08780C47C247F3AF5D500C9AAB761DC03DB4FEAE7D7E7F406FEAC6184636DF5CE4B256A7B4998CF07180E436BC9\
5AF4FD110F495D9F0C9B8906E7F30259B32DC21711B97F42A4E59A78EDFB191FB2CF9AF8D1CEADE02E574FF1D8D300AD\
330CC28D1F124D8AE6B85E2287C93AFA17E92000D7D35C70CCB97B9B6DCC99FC08568FE7383F443ACB51240E1BC3A1CC\
DAA604C66E5645A4EAEDE5509084EDB5348BF081CCFFE4DA02D164B9F6477A50";

fn mgf1_pub_key() -> Term {
    list(vec![bin_term(unhex(E_HEX)), bin_term(unhex(MGF1_N_HEX))])
}

fn verify6_mgf1(tbl: &BifTable, mgf1_atom: Option<&str>, saltlen: i64) -> Term {
    let verify = tbl
        .lookup("crypto", "verify", 6)
        .expect("verify/6 registered");
    let mut opt_items = vec![
        tuple2(atom_term("rsa_padding"), atom_term("rsa_pkcs1_pss_padding")),
        tuple2(atom_term("rsa_pss_saltlen"), int_term(saltlen)),
    ];
    if let Some(md) = mgf1_atom {
        opt_items.push(tuple2(atom_term("rsa_mgf1_md"), atom_term(md)));
    }
    unwrap_term(
        tbl.dispatch(
            verify,
            &[
                atom_term("rsa"),
                atom_term("sha256"),
                bin_term(unhex(MGF1_MSG_HEX)),
                bin_term(unhex(MGF1_SIG_HEX)),
                mgf1_pub_key(),
                list(opt_items),
            ],
        ),
        "verify/6 distinct-MGF1",
    )
}

#[test]
fn verify6_accepts_otp_distinct_mgf1_signature() {
    let tbl = BifTable::new();
    // sha256 digest + sha512 MGF1, saltlen -1: DREAM's hand-rolled EMSA-PSS must
    // accept the OTP-produced signature (proves the MGF1 digest + EMSA layout).
    let out = verify6_mgf1(&tbl, Some("sha512"), -1);
    assert!(
        is_true(&out),
        "DREAM verify/6 must accept an OTP sha256/sha512-MGF1 PSS signature"
    );
}

#[test]
fn verify6_rejects_distinct_mgf1_signature_under_default_mgf1() {
    let tbl = BifTable::new();
    // The same signature MUST fail under the default MGF1 (= sha256): this is
    // exactly OTP's behaviour (probed OTP_VERIFY_WRONG_MGF => false), and proves
    // the MGF1 digest genuinely varies rather than being ignored.
    let out = verify6_mgf1(&tbl, None, -1);
    assert!(
        !is_true(&out),
        "an sha512-MGF1 signature must NOT verify under the default sha256 MGF1"
    );
}

#[test]
fn pss_distinct_mgf1_md_round_trip() {
    // DREAM sign/5 with sha256 digest + sha512 MGF1, then DREAM verify/6 under the
    // same opts must round-trip (exercises the hand-rolled EMSA-PSS sign arm).
    let tbl = BifTable::new();
    let (pub_key, priv_key) = gen_rsa(&tbl);
    let sign = tbl.lookup("crypto", "sign", 5).expect("sign/5 registered");
    let verify = tbl
        .lookup("crypto", "verify", 6)
        .expect("verify/6 registered");
    let opts = list(vec![
        tuple2(atom_term("rsa_padding"), atom_term("rsa_pkcs1_pss_padding")),
        tuple2(atom_term("rsa_mgf1_md"), atom_term("sha512")),
        tuple2(atom_term("rsa_pss_saltlen"), int_term(48)),
    ]);
    let msg = b"distinct mgf1 self round trip".to_vec();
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
        "distinct-MGF1 sign/5",
    );
    let sig_bytes = match sig.into_repr_owned() {
        ReprOwned::Binary(b) => b,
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
        "distinct-MGF1 verify/6",
    );
    assert!(
        is_true(&out),
        "DREAM distinct-MGF1 sign/5 must verify under verify/6"
    );
}

#[test]
fn pss_unknown_mgf1_md_is_badarg() {
    // An MGF1 digest atom that is not a built digest is "Bad digest type" badarg.
    let tbl = BifTable::new();
    let (_pub, priv_key) = gen_rsa(&tbl);
    let sign = tbl.lookup("crypto", "sign", 5).expect("sign/5 registered");
    let opts = list(vec![
        tuple2(atom_term("rsa_padding"), atom_term("rsa_pkcs1_pss_padding")),
        tuple2(atom_term("rsa_mgf1_md"), atom_term("not_a_digest")),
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
    assert_eq!(reason, "badarg", "unknown MGF1 md must raise badarg");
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

// ---------------------------------------------------------------------------
// MAX-salt / auto-detect (`{rsa_pss_saltlen, -2}` on VERIFY)
//
// OTP probe (OTP 29.0.1, RSA-2048, sha256):
//   -2 on verify == RSA_PSS_SALTLEN_AUTO: accepts any valid salt length.
//   Tested: salt 0, 1, 16, 32, 48, 64, 100, 200, 222 -- all true.
//
// KAT vectors generated with OTP 29.0.1 against a fresh RSA-2048 key:
//   {PubKey,PrivKey} = crypto:generate_key(rsa, {2048, 65537}),
//   [E2,N2] = PubKey, [E2,N2,D2|_] = PrivKey,
//   Msg = <<"DREAM PSS saltlen-auto cross-verify">>,
//   SigM2  = crypto:sign(rsa, sha256, Msg, [E2,N2,D2], [{rsa_padding, rsa_pkcs1_pss_padding},{rsa_pss_saltlen,-2}]),
//   Sig222 = crypto:sign(rsa, sha256, Msg, [E2,N2,D2], [{rsa_padding, rsa_pkcs1_pss_padding},{rsa_pss_saltlen,222}]),
//   %% Both must verify true under {rsa_pss_saltlen,-2}:
//   crypto:verify(rsa, sha256, Msg, SigM2,  [E2,N2], [{rsa_padding,rsa_pkcs1_pss_padding},{rsa_pss_saltlen,-2}]). % true
//   crypto:verify(rsa, sha256, Msg, Sig222, [E2,N2], [{rsa_padding,rsa_pkcs1_pss_padding},{rsa_pss_saltlen,-2}]). % true
//   %% Strict 32 must reject the 222-byte-salt sig:
//   crypto:verify(rsa, sha256, Msg, Sig222, [E2,N2], [{rsa_padding,rsa_pkcs1_pss_padding},{rsa_pss_saltlen,32}]). % false
// ---------------------------------------------------------------------------

const E2_HEX: &str = "010001";
const N2_HEX: &str = "8FFFB6177B9A98735078A4F6B05E0DCB710D3324A341BBFB46F23C9209F3FFED\
FC7A1B9EE47DFBF342474B84BEAE93E29819CF27F8F937FE6B9D798BCFF8F438E\
54F2F8A73105491DB9BC2EDD17A1BA96EAF5EED8AB2B8EABF891ECF80FE3C0C4E\
E29A23362FC099FAC7E6B70BB1258E9CC526E14401457C7A29D4D85154323B8F7B\
DD5EEC06C842D934B9B5CDE112C6B4E4A6774E40AEAA06081C6E9182F8921F4E99\
1BBBE8637108CC972086D8023B1F284F701854BB3649D38CECE197DF0D591568E2\
08AF63EAF338C50D3AF90DF0953B6E975E9124ED891DA982DDF62FB9F32FC05104\
E43F4093E6DA36719AAFE62F9EDFEC5DEC6737439E68533B96EE19";
// SigM2: OTP-produced PSS signature over MSG_AUTO with saltlen=-2 (resolves to digest=32)
const SIG_M2_HEX: &str = "6479E06387DB8251486E192B98A28083CACF8B1220B0F6864D20D7681ED4BFC6\
65F2F591E72EE9633FAD203982E308A9D61D7D2D75BE17C52593880802C0F50E3\
3265BAA257EDA0B1E8EFA473CAD67324EC0C5887CF0B4EFAB155B407490C7F1F4\
8A2BB1F40ECF95364426CFD4A4276A01050F7F548062C3A7C8765AA147A7B2530\
BE97659C939DFE2B378D7ED0B5CE47512D1D9FC13D9F94F6A14FE21950081AE79\
4E5D76CA874D494131068E26B583D2EBAA690825AA5BCEC2218325F5EB2C8474B\
C9AB539E74DE2D357A204F321A1B05AB83D4355FE646D811F71E856F4A739474C\
B5B39648FA535F0EEF22FD2115BE3AC9A043288401AFB6CC15E688A8D1";
// Sig222: OTP-produced PSS signature over MSG_AUTO with saltlen=222 (max for RSA-2048+sha256)
const SIG_222_HEX: &str = "29C7DD29F141E726A651374110986045F475F61D131CB84080DB0847B4A66BB5\
94F988EF003DE92AE7EE859105293010B90E7F0DD0AB5A3F3C089E5B8F7C53F84\
12EC180448E9C69DB60A81BF1B6422CEBDCC870A0F3A8DCA97A3B07EEF2B0F75A\
86F081D887516B42DB68971613537DD3AE60BCB080A3E7B683722179B04FE914D\
CCEF11BABCA4141EF6D6CE5C57B21DAEB8BAEBB2FE2E06C4620487E8FC45EA6E8\
0AEF11231DECD220927CAF26DAA6B84C6041A30C0AE9C9EAB28BF22EDD714FD3D\
C2D5D0183440571289E1B44C7CBCB43EF09243A919F2328224FEF6163CB67C87F\
57A28F4E9B05FE80757ACBD16BC899F4E3E2BE283CF74D04D4CC707B45";

fn pub_key2() -> Term {
    list(vec![bin_term(unhex(E2_HEX)), bin_term(unhex(N2_HEX))])
}

#[test]
fn verify6_saltlen_minus2_accepts_digest_salt_sig() {
    // {rsa_pss_saltlen, -2} on verify = RSA_PSS_SALTLEN_AUTO: must accept a
    // signature produced with saltlen=-2 (which resolves to digest length = 32).
    // OTP probe: saltlen=-2 sign + saltlen=-2 verify -> true.
    let tbl = BifTable::new();
    let verify = tbl
        .lookup("crypto", "verify", 6)
        .expect("verify/6 registered");
    let msg = b"DREAM PSS saltlen-auto cross-verify".to_vec();
    let opts = list(vec![
        tuple2(atom_term("rsa_padding"), atom_term("rsa_pkcs1_pss_padding")),
        tuple2(atom_term("rsa_pss_saltlen"), int_term(-2)),
    ]);
    let res = tbl.dispatch(
        verify,
        &[
            atom_term("rsa"),
            atom_term("sha256"),
            bin_term(msg),
            bin_term(unhex(SIG_M2_HEX)),
            pub_key2(),
            opts,
        ],
    );
    let out = unwrap_term(res, "verify/6 saltlen=-2 on digest-salt sig");
    assert!(
        is_true(&out),
        "verify/6 with {{rsa_pss_saltlen, -2}} must accept a digest-salt (32-byte) PSS signature \
         (OTP RSA_PSS_SALTLEN_AUTO)"
    );
}

#[test]
fn verify6_saltlen_minus2_accepts_max_salt_sig() {
    // {rsa_pss_saltlen, -2} on verify = RSA_PSS_SALTLEN_AUTO: must accept a
    // signature produced with saltlen=222 (max for RSA-2048 + sha256: 256-32-2=222).
    // OTP probe: saltlen=222 sign + saltlen=-2 verify -> true.
    // This is the KEY test that was FAILING before the fix: previously DREAM mapped
    // -2 to digest length (32), so a max-salt (222-byte) signature would fail to verify.
    let tbl = BifTable::new();
    let verify = tbl
        .lookup("crypto", "verify", 6)
        .expect("verify/6 registered");
    let msg = b"DREAM PSS saltlen-auto cross-verify".to_vec();
    let opts = list(vec![
        tuple2(atom_term("rsa_padding"), atom_term("rsa_pkcs1_pss_padding")),
        tuple2(atom_term("rsa_pss_saltlen"), int_term(-2)),
    ]);
    let res = tbl.dispatch(
        verify,
        &[
            atom_term("rsa"),
            atom_term("sha256"),
            bin_term(msg),
            bin_term(unhex(SIG_222_HEX)),
            pub_key2(),
            opts,
        ],
    );
    let out = unwrap_term(res, "verify/6 saltlen=-2 on max-salt sig");
    assert!(
        is_true(&out),
        "verify/6 with {{rsa_pss_saltlen, -2}} must accept a max-salt (222-byte) PSS signature; \
         -2 on verify is RSA_PSS_SALTLEN_AUTO, not a fixed digest-length mapping"
    );
}

#[test]
fn verify6_strict_saltlen_rejects_max_salt_sig() {
    // A strict salt length of 32 must REJECT the max-salt (222-byte) signature,
    // confirming auto-detect is distinct from a fixed-salt verifier.
    // OTP probe: saltlen=222 sign + saltlen=32 verify -> false.
    let tbl = BifTable::new();
    let verify = tbl
        .lookup("crypto", "verify", 6)
        .expect("verify/6 registered");
    let msg = b"DREAM PSS saltlen-auto cross-verify".to_vec();
    let opts = list(vec![
        tuple2(atom_term("rsa_padding"), atom_term("rsa_pkcs1_pss_padding")),
        tuple2(atom_term("rsa_pss_saltlen"), int_term(32)),
    ]);
    let res = tbl.dispatch(
        verify,
        &[
            atom_term("rsa"),
            atom_term("sha256"),
            bin_term(msg),
            bin_term(unhex(SIG_222_HEX)),
            pub_key2(),
            opts,
        ],
    );
    let out = unwrap_term(res, "verify/6 strict-32 on max-salt sig");
    assert!(
        !is_true(&out),
        "verify/6 with explicit {{rsa_pss_saltlen, 32}} must REJECT a 222-byte-salt signature"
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
    let sig_bytes = match sig.into_repr_owned() {
        ReprOwned::Binary(b) => b,
        other => panic!("expected signature, got {other:?}"),
    };
    let out = unwrap_term(
        tbl.dispatch(
            verify5,
            &[
                atom_term("rsa"),
                atom_term("sha256"),
                bin_term(msg),
                bin_term(sig_bytes.clone()),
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
