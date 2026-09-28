#![cfg(not(feature = "term-heap-kernel-migration"))]

//! `crypto:public_encrypt/4` + `private_decrypt/4` (and the legacy
//! `private_encrypt/4` + `public_decrypt/4`) RSA padding-mode differential
//! battery, pinned against OTP 29.0.5 (`mise.toml`-pinned).
//!
//! ## What these tests pin
//!
//! 1. **OTP-cross-verify OAEP (the load-bearing KAT).** OAEP encryption is
//!    randomised, so the ciphertext bytes cannot be a fixed vector for the
//!    *encrypt* direction. Decryption is deterministic, so we embed a fixed RSA
//!    key and OAEP ciphertexts *produced by OTP 29.0.5* and assert DREAM's
//!    `private_decrypt/4` recovers the plaintext byte-for-byte. This proves
//!    DREAM's OAEP encoding (OAEP digest, MGF1 digest, label hashing, EME-OAEP
//!    layout) matches OTP: an OTP ciphertext only decrypts if every parameter
//!    agrees.
//!
//!    Pinned for the OAEP-digest sweep (`sha`, `sha256`, `sha384`, `sha512` --
//!    OTP 29.0.5 accepts any built digest; DREAM previously accepted only
//!    `sha`), an OAEP **label**, and an OAEP run with a distinct MGF1 digest
//!    (`rsa_oaep_md = sha256`, `rsa_mgf1_md = sha`).
//!
//! 2. **`rsa_no_padding` cross-verify.** The raw RSA primitive is deterministic.
//!    We embed OTP-produced `rsa_no_padding` ciphertexts (both the public-encrypt
//!    and the legacy private-encrypt direction) and assert DREAM's decrypt
//!    inverts them; DREAM previously returned `notsup` for `rsa_no_padding`.
//!
//! 3. **DREAM self round-trip.** DREAM `public_encrypt` -> DREAM
//!    `private_decrypt` for every OAEP digest and the no-padding block, proving
//!    the encrypt direction is internally consistent (and, combined with (1),
//!    bidirectionally OTP-compatible).
//!
//! Vectors generated with OTP 29.0.5:
//! ```erlang
//! {[E,N],[E,N,D,P1,P2|_]} = crypto:generate_key(rsa, {2048, 65537}),
//! Msg = <<"DREAM OAEP cross-verify vector">>,
//! crypto:public_encrypt(rsa, Msg, [E,N],
//!     [{rsa_padding, rsa_pkcs1_oaep_padding}, {rsa_oaep_md, Md}]).
//! ```
//!
//! OTP source: `lib/crypto/src/crypto.erl:public_encrypt/4`, `private_decrypt/4`,
//!             `private_encrypt/4`, `public_decrypt/4`;
//!             `lib/crypto/c_src/pkey.c:get_pkey_crypt_options`, `pkey_crypt_nif`.

use dreamvm_bif_crypto::BifTable;
use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_term::{ReprOwned, ReprView, Term};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers (mirroring tests/pss.rs)
// ---------------------------------------------------------------------------

fn atom_term(s: &str) -> Term {
    let a: Atom = s.parse().expect("valid atom");
    Term::atom(a)
}

fn bin_term(b: Vec<u8>) -> Term {
    Term::binary(b)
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
    let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();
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

fn as_bytes(t: &Term) -> Vec<u8> {
    match t.view() {
        ReprView::Binary(b) => b.to_vec(),
        other => panic!("expected a binary, got {other:?}"),
    }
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

// ---------------------------------------------------------------------------
// Fixed RSA-2048 key + OTP-29.0.5-produced ciphertexts.
// ---------------------------------------------------------------------------

const E_HEX: &str = "010001";
const N_HEX: &str = "D82B181D4841AE94116CE138BC4F2DC2F6AB12502AE99BEDD4D95DABB82B05D9\
003AE778FEF177AE8A7B48F56E08C3C5ACA373B10C440DF56E27FDC08103584B1\
DA42AE5321549A236DC83E9432DE8D2DBDAFD10EFB8CAD46350A66D7641CF55E6\
61E49E6CCBB5281183276EE5DDAFC7015D5313D30A0AFC2C543C5400F7CCC8212\
135325770F3640BA996F5E6A69EA0EC013269E315C5ECF64831BB67B817D9722B\
DA7CF0B3118FC0F24EDA08F49144084FA8B6553760750457B8CC53B96BCF7DD86\
B24917E46394919F740A3300135D81DECB39600E4761B8B48F9C4D938A87861F7\
BD768CA2533994033FB005657844FCE2D42BA2C86D1EB16CD4C60783ED";
const D_HEX: &str = "0D52EEAC13619508A460512B8593DDCEB814884EEFAE3181C1CE5A13350955D5\
6FC9B1ADC80D0B22F37F30DA8BDB3771EE37AEF05940B2998F9E206A66A9559E5\
FA7D84B0340C3A69F7A0D196A1E20CD2A66FF9535296F3B131A0C00103B7333A8\
BD1CF1D4E3E379224732BD87A697E88CC17B56EBF9A0FEB51EC60F29761CA5964\
0D10D0DA90DB41167B87750951F92532343BC99CE4A0D2DD51A57CE60482074AF\
2E3B51E6BA555F10CB6712F1491D52E2401EB03382E52F98B76518078FB504DEF\
0AAEC998EBCA2559BFB4EB066DAF4B426E428AD58770627D0C63671FD0560FA0F\
0A5572CCD7180472A54971B97148124D69AE3998CF376A0F92DD134C71";
const P1_HEX: &str = "EDCC80C27098A2CEEB72C8736DB31FFE4EE25589FCBF340561DA50C9BB29D13D\
06054BE3BCAE8581F159312BAAA382290F3CAE4836938BF32C2EE300844B95B8\
93C9D80105ACFDDED6B1C8F71C4823AECE96EE9F7F4C650F157B52C4DCA57F5CF\
13D9ED4FB35E6863496DBCC84394909E544E97AC377D7D2F15C40BF65D6F349";
const P2_HEX: &str = "E8B6C1D13B285553F048F09A4C4ED6BA86348355DE3BB555315B854F8C8BD5F2\
C8212CF0559244C06FFCD654837E96F901264EA06B1EB4DEF926E71BFBBFDBF2\
4F8DA3367A640930548AD39285F11D7B269BF69CC032F3ABAE959F51A2210FEF9\
A91F3ACB87C849BD186C2C3DF55ECE66F76396BEF6401911196C3E6B0F32785";

const MSG_HEX: &str = "445245414D204F4145502063726F73732D76657269667920766563746F72";

const OAEP_SHA_CT: &str = "BFBC6C93018C30C129434CCF5829D8666B079868565767E70DEA08320FB340A6\
77EF58A49F883F8ADEA57F391426F2E8049437A9F4BF5DF2B633CE8F9EB23DAC8\
108D84589D9E9AEC1DF9A9CBD4E273032C93C2B463F6B13BDA14E261AF5F5A16C\
689A0D5A0804581834D4EAE00E19217F400F69DF347FF853B3DF59F136BA1F99E\
83B0D6C557524D710EE9EE864AFB2C95E369995E3C239373D739CE1F122AC81C2\
F367330B2981B91823D39086F538329424275C4E4533A70E10D2309538D8C06DB\
558358A13861B43B5985958136246A7CA392D244A4D3379A4D2D2DA05C960E268\
FDF1F49CB95001DDCF43E855BED57A4105B2DC18432752504D2FF90BDE";
const OAEP_SHA256_CT: &str = "2A4E58491F397568037122AF3497A7087410C90383AD4058C0C225EECFCF5814\
8B0CB587CA0542C6A6B901D70A3F6F621DC2E9DED5F320361F3ACD764A1D63BB9\
D487F147982E3DB991850D5A5E2645631A36BED624110B7A068A2BDD5C61867C2\
4CB0FA9B47641BEB736549389EED3C12D36AC2219FEA9E04A4F20CEA3123D0F3B\
75D9700A22FBD49F0C11EFB7D0C6EB4D98FE45D6437DEC8928AC92C84E5518EC4\
DF19059801426E68BADC466548696A7912AB83A2F6644B542B5418AB54F95D569\
3780515F5EE3D5925D0C973787D41661D815311FDE453EF953343AB91D5DC56BC\
FB8D07F8BF3C16D92AAB71AE56920A956BCC4B154ECE2C26F24102E6D2";
const OAEP_SHA384_CT: &str = "2B51B37CCDF2EB51415C27261F860C87063E8ADAB41A13CBCFE6C37A4D00AA61\
1E04A7934651C75EE69CE7A4F166993A7F004CADA68E7DA430587451A1A0C6896\
48F85BDB48F7C7ACA5B89E54CE590637963C95CD5BDC2D99D7D96BCEB10FD9EBE\
EBBB378B7F752670226FA03D9314A13B04FDEF08837B99426C25F2109D079D82D\
D6B8F41261A51E6D50D3849C309DB898B1C2FFF3064B24304E1CBB780FF896695\
E3ED90BFB648164B60F31E5320B03451DAB9C7B319E53A5B3D963C272F6BA82F4\
383441A6AB9B456B673BB8D1238C241A6146A56159D2891D7020E82E21B3FE151\
2E968B103AE8A9A5785B1D681984853DD15A057A584F7D29C1E1E73FB5";
const OAEP_SHA512_CT: &str = "427C8F5E2D55BCE6D0FFEECBF1F5B64A7658DB20EB3AC51437B847A0DCE134F1\
E1F43D57ED72D6595ECAB61401A53EAF9DA4FA08D7046997655032A927E267AB9\
EE67D570B9F77A5AA2CE9E0D0BA0EE1D163D8F6F0BFA5F58993488BD4DEE84077\
17EDB14A65EFA842E84B491F59EAC5F026A7FABE39A88E4D25D88AC1CB37524C4\
B25C2B8020D8FFE4A0EA31D091D9A9755B5196CE66BF6D883AC05E694CD4C1C8C\
8C91B4A01E8B5724FBD2413BAD19F4225F045E1F493DFC5502D350219701F46F7\
547A6863B8BD23951128DD82F4A51BD13264A1479D207724C4F1297DB7527ACD9\
78BD3ACC83C833377D15F5B83FCF59B65E12109F5D3FB3D89C57283399";
const OAEP_SHA256_LABEL_CT: &str = "A04BEB5376A62C53770CED8ABC038C365464F6243C802FD1F4EA45474506D6BB\
D685A2A7F486E9D0F7AE1E9D24E4F8FDD3D8E44BA119DA69710C841BA1EE59675\
557A30F08B3D4DA09DB3BF0F8702C1B9EC75D81600146900E0C59D39A23B8A422\
74D3484FC9DA7AB28EFBE7E9329DEA8E89BF7DE36F583BD751DDC14DEED079D21\
6CC7BD7C3B4B9E3603642C037188F7A02EF41463457FE113A467A39DA13BE733C\
0C05382D722E84DB2771E753BBFEE6E1D5460D57FF90C2BD953412C64EC06037F\
BE264ABFA832BCDA6C63CBAC71D624C60E5CC2906E48DEC701C3BA45B77C12C32\
910F4E80062C406ECD5CC4C497AF1583B9367C954E5624734D5572C648";
const OAEP_SHA256_MGF1SHA_CT: &str = "0E4882A5BABD97F5CCF9CE6D06E1BE49F34421489E2D26D2B61C9255B8AE0AAC\
C8FE803DCDF64DC5E0C4D99D584004651F81E32E4DDA1874EED5277E927AEB743\
376BFB38163ECD368301E86BE3ED778C3D56B4DC37AA163CF7AC8653A6132A6A1\
584DC93A119D8D9AC3E3DEC2C988B22163116824D059D36899DD5E4BC8B734FC1\
22E556A8BA57F67D0F18AA8F34B371AEF64C2AEF09FC4D1B3062A156D6835B01F\
0201EAC04A2357183444DDD77435C32052A4F9247B57B42D0CFA571E1CB57FF00\
C3C322F9CF70FEF195B53D1DEBFDCC8FBC4ABF9DAF30C5B9E693A1B0FE4B7E124\
B3737EF5BCBC210E62C58BE33A0711ACEF1AE1C284EE97D6C8984A40C6";

const NOPAD_BLOCK: &str = "0100000000000000000000000000000000000000000000000000000000000000\
0000000000000000000000000000000000000000000000000000000000000000\
0000000000000000000000000000000000000000000000000000000000000000\
0000000000000000000000000000000000000000000000000000000000000000\
0000000000000000000000000000000000000000000000000000000000000000\
0000000000000000000000000000000000000000000000000000000000000000\
0000000000000000000000000000000000000000000000000000000000000000\
0000000000000000000000000000000000000000000000000000000000000000";
const NOPAD_CT: &str = "8AB4E6E14AECB0C0F4B805E8E59045DFB1AD92903CAA2032D6E3FA8391A2CFB4\
8756491AC6B37B012198A004504151A564950B462DEA7DDB4003BA0058659098\
6F16EEFAB9E4C3FEC1C5DACB31295960B49F776BCF5EDDA57FCCF1567B6EB3604\
BE22F28904759949CD9EE352B326B6DCC7EC1F23C80957F9CE46B33397149EBFD\
2E67D0D94F40F5A10652179D5C3511B75D05DC230A12E6A448B99D779C7B0BF43\
9722BFE59FA145282F6392052B1789AE5B6E54BC5DD8465E4CF2080943416FF88\
857E53906C00FC71441B1AEC8C5FB22EEA6D96498405EE72BA669B997B5B2FCB6\
F05448271F04751F9CC263698331769F6CA850A35E9ACFE496852D8F4FC";
const PRIV_NOPAD_CT: &str = "6BB887EA5D665D7FCF2944415B2F15D647BE96440B5DD03A8D1FDF1D167809F1\
C187440B097ED448207F7D0DC0A9B317FBD3434CC095925E5029B3FA7F59D4039\
8D5A1787BF340D603C83517B14910F409AF4EAEC90515F7DD420A3C291EE13E69\
91C2955A701FF2C4EBFA69C81331A119AD8FA7BD45CD432501A12EEB2A27B0F5D\
A218F8472C716F953122304DDCEF38B08B2DA4191D47C57737F68DD89A31D8BC4\
52C470E043BD2A56DDD942CD5254CCC1FB2DD63E3341EE688AD9B738BF7AADA9E\
97A7BED456AE1410F357D1C92C52F9894F5607AA100BB1D1FE4C6F47612B585E0\
8F3EDC1D47CBB1F5ADD9CA0E9032F841250CA246834C37125805C4943D";

fn pub_key() -> Term {
    list(vec![bin_term(unhex(E_HEX)), bin_term(unhex(N_HEX))])
}

// Full CRT private key `[E, N, D, P1, P2]` (the 5-element form our parser
// accepts; the trailing CRT exponents are not needed by the `rsa` crate's
// `from_components`).
fn priv_key() -> Term {
    list(vec![
        bin_term(unhex(E_HEX)),
        bin_term(unhex(N_HEX)),
        bin_term(unhex(D_HEX)),
        bin_term(unhex(P1_HEX)),
        bin_term(unhex(P2_HEX)),
    ])
}

fn oaep_opts(md: &str) -> Term {
    list(vec![
        tuple2(
            atom_term("rsa_padding"),
            atom_term("rsa_pkcs1_oaep_padding"),
        ),
        tuple2(atom_term("rsa_oaep_md"), atom_term(md)),
    ])
}

fn nopad_opts() -> Term {
    list(vec![tuple2(
        atom_term("rsa_padding"),
        atom_term("rsa_no_padding"),
    )])
}

fn decrypt(tbl: &BifTable, ct_hex: &str, opts: Term) -> Vec<u8> {
    let private_decrypt = tbl
        .lookup("crypto", "private_decrypt", 4)
        .expect("private_decrypt/4 registered");
    let res = tbl.dispatch(
        private_decrypt,
        &[atom_term("rsa"), bin_term(unhex(ct_hex)), priv_key(), opts],
    );
    as_bytes(&unwrap_term(res, "private_decrypt/4"))
}

// ---------------------------------------------------------------------------
// OTP-cross-verify: DREAM decrypts OTP-produced OAEP ciphertexts.
// ---------------------------------------------------------------------------

#[test]
fn private_decrypt_otp_oaep_digest_sweep() {
    let tbl = BifTable::new();
    let msg = unhex(MSG_HEX);
    for (md, ct) in [
        ("sha", OAEP_SHA_CT),
        ("sha256", OAEP_SHA256_CT),
        ("sha384", OAEP_SHA384_CT),
        ("sha512", OAEP_SHA512_CT),
    ] {
        let pt = decrypt(&tbl, ct, oaep_opts(md));
        assert_eq!(
            pt, msg,
            "DREAM must decrypt an OTP-produced OAEP({md}) ciphertext; \
             a wrong OAEP digest would yield a decode failure or garbage"
        );
    }
}

#[test]
fn private_decrypt_otp_oaep_with_label() {
    let tbl = BifTable::new();
    let opts = list(vec![
        tuple2(
            atom_term("rsa_padding"),
            atom_term("rsa_pkcs1_oaep_padding"),
        ),
        tuple2(atom_term("rsa_oaep_md"), atom_term("sha256")),
        tuple2(atom_term("rsa_oaep_label"), bin_term(b"my-label".to_vec())),
    ]);
    let pt = decrypt(&tbl, OAEP_SHA256_LABEL_CT, opts);
    assert_eq!(
        pt,
        unhex(MSG_HEX),
        "DREAM must honour the OAEP label; ignoring it (the previous behaviour) \
         decodes the wrong pHash and fails"
    );
}

#[test]
fn private_decrypt_otp_oaep_label_mismatch_fails() {
    let tbl = BifTable::new();
    // Right ciphertext, wrong label -> OAEP decode fails (pHash mismatch). OTP
    // raises an error here; DREAM raises badarg (the rsa-crate decode failure).
    let opts = list(vec![
        tuple2(
            atom_term("rsa_padding"),
            atom_term("rsa_pkcs1_oaep_padding"),
        ),
        tuple2(atom_term("rsa_oaep_md"), atom_term("sha256")),
        tuple2(
            atom_term("rsa_oaep_label"),
            bin_term(b"wrong-label".to_vec()),
        ),
    ]);
    let private_decrypt = tbl
        .lookup("crypto", "private_decrypt", 4)
        .expect("private_decrypt/4 registered");
    let res = tbl.dispatch(
        private_decrypt,
        &[
            atom_term("rsa"),
            bin_term(unhex(OAEP_SHA256_LABEL_CT)),
            priv_key(),
            opts,
        ],
    );
    assert_eq!(
        err_reason(res),
        "badarg",
        "a wrong OAEP label must fail closed, not silently decode"
    );
}

#[test]
fn private_decrypt_otp_oaep_distinct_mgf1() {
    let tbl = BifTable::new();
    // oaep_md = sha256, mgf1_md = sha. OTP honours an independent MGF1 digest;
    // DREAM threads it through the rsa crate's `Oaep.mgf_digest`.
    let opts = list(vec![
        tuple2(
            atom_term("rsa_padding"),
            atom_term("rsa_pkcs1_oaep_padding"),
        ),
        tuple2(atom_term("rsa_oaep_md"), atom_term("sha256")),
        tuple2(atom_term("rsa_mgf1_md"), atom_term("sha")),
    ]);
    let pt = decrypt(&tbl, OAEP_SHA256_MGF1SHA_CT, opts);
    assert_eq!(
        pt,
        unhex(MSG_HEX),
        "DREAM must honour a distinct MGF1 digest for OAEP"
    );
}

// ---------------------------------------------------------------------------
// OTP-cross-verify: rsa_no_padding (raw primitive).
// ---------------------------------------------------------------------------

#[test]
fn private_decrypt_otp_no_padding() {
    let tbl = BifTable::new();
    let pt = decrypt(&tbl, NOPAD_CT, nopad_opts());
    assert_eq!(
        pt,
        unhex(NOPAD_BLOCK),
        "DREAM rsa_no_padding decrypt must invert an OTP-produced raw ciphertext \
         to the exact 256-byte block"
    );
}

#[test]
fn public_decrypt_otp_private_encrypt_no_padding() {
    let tbl = BifTable::new();
    // OTP: private_encrypt(rsa, Block, Key, [{rsa_padding, rsa_no_padding}]).
    // DREAM public_decrypt with rsa_no_padding must recover the raw block.
    let public_decrypt = tbl
        .lookup("crypto", "public_decrypt", 4)
        .expect("public_decrypt/4 registered");
    let res = tbl.dispatch(
        public_decrypt,
        &[
            atom_term("rsa"),
            bin_term(unhex(PRIV_NOPAD_CT)),
            pub_key(),
            nopad_opts(),
        ],
    );
    let pt = as_bytes(&unwrap_term(res, "public_decrypt/4 no_padding"));
    assert_eq!(
        pt,
        unhex(NOPAD_BLOCK),
        "DREAM public_decrypt rsa_no_padding must invert OTP private_encrypt"
    );
}

// ---------------------------------------------------------------------------
// DREAM self round-trip (encrypt direction, OTP-compatible by construction).
// ---------------------------------------------------------------------------

#[test]
fn oaep_self_roundtrip_digest_sweep() {
    let tbl = BifTable::new();
    let public_encrypt = tbl
        .lookup("crypto", "public_encrypt", 4)
        .expect("public_encrypt/4 registered");
    let msg = b"round-trip every OAEP digest".to_vec();
    for md in ["sha", "sha224", "sha256", "sha384", "sha512"] {
        let enc = tbl.dispatch(
            public_encrypt,
            &[
                atom_term("rsa"),
                bin_term(msg.clone()),
                pub_key(),
                oaep_opts(md),
            ],
        );
        let ct = as_bytes(&unwrap_term(enc, "public_encrypt/4"));
        let pt = decrypt(&tbl, &hex(&ct), oaep_opts(md));
        assert_eq!(pt, msg, "OAEP({md}) self round-trip");
    }
}

#[test]
fn oaep_self_roundtrip_with_label_and_distinct_mgf1() {
    let tbl = BifTable::new();
    let public_encrypt = tbl
        .lookup("crypto", "public_encrypt", 4)
        .expect("public_encrypt/4 registered");
    let msg = b"label + mgf1".to_vec();
    let opts = list(vec![
        tuple2(
            atom_term("rsa_padding"),
            atom_term("rsa_pkcs1_oaep_padding"),
        ),
        tuple2(atom_term("rsa_oaep_md"), atom_term("sha256")),
        tuple2(atom_term("rsa_mgf1_md"), atom_term("sha")),
        tuple2(atom_term("rsa_oaep_label"), bin_term(b"ctx".to_vec())),
    ]);
    let enc = tbl.dispatch(
        public_encrypt,
        &[
            atom_term("rsa"),
            bin_term(msg.clone()),
            pub_key(),
            opts.clone(),
        ],
    );
    let ct = as_bytes(&unwrap_term(enc, "public_encrypt/4"));
    let pt = decrypt(&tbl, &hex(&ct), opts);
    assert_eq!(pt, msg, "OAEP label + distinct-mgf1 self round-trip");
}

#[test]
fn no_padding_self_roundtrip() {
    let tbl = BifTable::new();
    let public_encrypt = tbl
        .lookup("crypto", "public_encrypt", 4)
        .expect("public_encrypt/4 registered");
    let block = unhex(NOPAD_BLOCK);
    let enc = tbl.dispatch(
        public_encrypt,
        &[
            atom_term("rsa"),
            bin_term(block.clone()),
            pub_key(),
            nopad_opts(),
        ],
    );
    let ct = as_bytes(&unwrap_term(enc, "public_encrypt/4 no_padding"));
    assert_eq!(ct.len(), 256, "no_padding output is exactly modulus length");
    let pt = decrypt(&tbl, &hex(&ct), nopad_opts());
    assert_eq!(pt, block, "no_padding self round-trip");
}

// ---------------------------------------------------------------------------
// Error semantics.
// ---------------------------------------------------------------------------

#[test]
fn unknown_oaep_digest_is_badarg() {
    let tbl = BifTable::new();
    let public_encrypt = tbl
        .lookup("crypto", "public_encrypt", 4)
        .expect("public_encrypt/4 registered");
    let opts = oaep_opts("not_a_digest");
    let res = tbl.dispatch(
        public_encrypt,
        &[atom_term("rsa"), bin_term(b"x".to_vec()), pub_key(), opts],
    );
    assert_eq!(
        err_reason(res),
        "badarg",
        "an unknown rsa_oaep_md atom is 'Bad digest type' badarg in OTP"
    );
}

#[test]
fn no_padding_wrong_size_is_badarg() {
    let tbl = BifTable::new();
    let public_encrypt = tbl
        .lookup("crypto", "public_encrypt", 4)
        .expect("public_encrypt/4 registered");
    // rsa_no_padding requires an exact modulus-octet block; a short input is
    // rejected (OTP: the raw primitive errors).
    let res = tbl.dispatch(
        public_encrypt,
        &[
            atom_term("rsa"),
            bin_term(b"short".to_vec()),
            pub_key(),
            nopad_opts(),
        ],
    );
    assert_eq!(
        err_reason(res),
        "badarg",
        "no_padding short input is badarg"
    );
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|byte| format!("{byte:02X}")).collect()
}
