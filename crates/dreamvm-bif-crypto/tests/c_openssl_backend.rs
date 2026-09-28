#![cfg(not(feature = "term-heap-kernel-migration"))]

//! Optional OpenSSL C backend (`c-openssl`) -- differential cross-verification
//! against OTP 29.0.5 (ADR 0026, ADR 0008).
//!
//! This whole file compiles to nothing without the `c-openssl` feature; the
//! default (pure-Rust) build is untouched. When the feature is on it proves the
//! newly-closed exotic tail against real OTP vectors: OTP produced every KAT
//! below on the `mise.toml`-pinned OTP 29.0.5 (built on the same OpenSSL 3.x),
//! so deterministic Ed448 matches byte-for-byte and the randomized ECDSA/DSA
//! anchors cross-verify (OTP signs -> DREAM verifies true; DREAM signs -> DREAM
//! verifies true; tamper -> false).
//!
//! Vector provenance -- generated over `Msg` with:
//!
//! ```erlang
//! %% EC curves
//! {Pub,Priv} = crypto:generate_key(ecdh, Curve),
//! Sig = crypto:sign(ecdsa, sha256, Msg, [Priv, Curve]).   %% OTP self-verified
//! %% Ed448 (deterministic)
//! {EPub,EPriv} = crypto:generate_key(eddsa, ed448),
//! ESig = crypto:sign(eddsa, none, Msg, [EPriv, ed448]).
//! %% DSS  (P,Q,G,X,Y from an OpenSSL 2048/256 DSA key)
//! Sig = crypto:sign(dss, sha256, Msg, [P,Q,G,X]).
//! ```

#![cfg(feature = "c-openssl")]

use dreamvm_bif_crypto::BifTable;
use dreamvm_error::NativeOutcome;
use dreamvm_term::{ReprOwned, ReprView, Term};
use erly_symbols::Atom;

const MSG: &[u8] = b"dream c-openssl differential vector";

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("valid hex"))
        .collect()
}

fn atom_term(s: &str) -> Term {
    Term::atom(s.parse::<Atom>().expect("valid atom"))
}

fn bin(bytes: &[u8]) -> Term {
    Term::binary(bytes.to_vec())
}

fn list(items: &[Term]) -> Term {
    let mut acc = Term::nil();
    for it in items.iter().rev() {
        acc = Term::cons(it.clone(), acc);
    }
    acc
}

fn binary_bytes(t: Term) -> Vec<u8> {
    match t.into_repr_owned() {
        ReprOwned::Binary(b) => b,
        other => panic!("expected Binary, got {other:?}"),
    }
}

fn as_bool(t: Term) -> bool {
    match t.view() {
        ReprView::Atom(a) => match a.atom().as_str() {
            "true" => true,
            "false" => false,
            other => panic!("non-boolean atom {other}"),
        },
        other => panic!("expected boolean atom, got {other:?}"),
    }
}

fn call(tbl: &BifTable, name: &str, arity: u32, args: &[Term]) -> Term {
    let bif = tbl
        .lookup("crypto", name, arity)
        .unwrap_or_else(|| panic!("crypto:{name}/{arity} registered"));
    match tbl.dispatch(bif, args) {
        Ok(NativeOutcome::Return(t)) => t,
        other => panic!("crypto:{name}/{arity}: {other:?}"),
    }
}

fn tuple2_bytes(t: Term) -> (Vec<u8>, Vec<u8>) {
    match t.into_repr_owned() {
        ReprOwned::Tuple(parts) if parts.len() == 2 => {
            let mut it = parts.into_iter();
            (
                binary_bytes(it.next().unwrap()),
                binary_bytes(it.next().unwrap()),
            )
        }
        other => panic!("expected 2-tuple, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// ECDSA over brainpool + binary curves.
// ---------------------------------------------------------------------------

struct EcKat {
    curve: &'static str,
    priv_hex: &'static str,
    pub_hex: &'static str,
    sig_hex: &'static str,
}

const EC_KATS: &[EcKat] = &[
    // Brainpool P160/192/224 -- reached via `Nid::from_raw` (the openssl crate
    // ships no typed Nid). Both the `r1` and `t1` (twist) variant of each size.
    EcKat {
        curve: "brainpoolP160r1",
        priv_hex: "DC7E6E15CD7306115305F614B947286B5796FE23",
        pub_hex: "0405BE12119F3A97C9C22CE5225068B8AE57AC25F21800604D45C3DB978C269666FC541C079B0B59F8",
        sig_hex: "302C021469AA7D869455A315CC6B5C7BEB07E77C536075CA02147BD3271B594DED970C636C8EF58C296089C433B0",
    },
    EcKat {
        curve: "brainpoolP160t1",
        priv_hex: "8B48B7E83B59C239E0C9F3E0695E92828931AFAD",
        pub_hex: "046FA519C9CB074950757399251D14DB308902DF8345C564A1C09F04CAEB6919B3484036DBEAC1B3ED",
        sig_hex: "302E021500AA7D0DBD6052714C339124D3482BCB697D731E350215008EB541EF2358169B4BE3D54BABBD6F64DEB9B1D1",
    },
    EcKat {
        curve: "brainpoolP192r1",
        priv_hex: "8B698CF8F2F244B75428FD258843B1EFC523AC3E2661C5F3",
        pub_hex: "04BC04932E9C7AF4A18A7DEDE7BB4E15F6E35FD0B174B822DE2DABF45FFF9A47C929DE8795E2FD7E3EB3005B28BF02C30D",
        sig_hex: "30350219008C967E3443241CD609B32CA96EE315E49E156E7C0952699F021813C7A8EB55B10A5B120450A6B95750CB9585EFE9AE3C8345",
    },
    EcKat {
        curve: "brainpoolP192t1",
        priv_hex: "13AD4C779B58F566A2C18C5BBBB969002FE046AFA100A36A",
        pub_hex: "04745EB3EE278A9533AE8BA8C716D968FBC14D498270AFE69EBB24EA77EEDEAB77E2B9F90AED91C38A4B0A1658A935454E",
        sig_hex: "3034021802C4BB06F37CFCF994CFA0954B84143BE9BD869A883136540218045ECD45A9B1D86906F21BB17A3AF6461FF6C69ED3403D42",
    },
    EcKat {
        curve: "brainpoolP224r1",
        priv_hex: "7E8A64C1E0C5A9129D56F67696D1B37D6D6D6A8FA0966F2F49B3288E",
        pub_hex: "0495EDBB40BEDEFDF5DA605686E7B05E8333C88FD62C964A92B7931691A38D18450486B974AAAE33B297848D8FACA15D62C71FB88F8201E72E",
        sig_hex: "303E021D00B418AC7D6072F04FE5679BC1F76F0093C1E2E496D14A58100ED642AC021D00D0420C73E216D2CFF1C39B625944A0936F57E13BD59848D9BEE41964",
    },
    EcKat {
        curve: "brainpoolP224t1",
        priv_hex: "6C28559B2FB79FFBF6E907E62DFC395237F2AB76C0ECFACE339827FE",
        pub_hex: "04BD5C39A9B994C4FA54C8950AF8F657F51FE593676916F8E7BAFCFA5DC8E9B6467F7535FD000D7B79A4E2F621996EFEE79C1B301BC3755EE3",
        sig_hex: "303D021D0085471D4B70A739CE0C6FE11BAEA32A2DDC0A634FA643EDFCEE17E160021C5354C1BB62994BA4895EF8091EB376B4D7A880924A6CE73F90B40C91",
    },
    EcKat {
        curve: "brainpoolP256r1",
        priv_hex: "001BC63ECF51FFDA704EA4522956D3787AB4C71C74FC68E5A929A079266C9B94",
        pub_hex: "049066B10DDD58C19E1430481C9D7AFE6BC48C3B1923EDCBA5A79423C6C9A2DFDD9CE07B1F261BA9DF11ADC1B47111F1725259EAF3BE9923A22C03786723C7012E",
        sig_hex: "3044022051A9166CC125FD4C299BB67AA2891F94245E3494809D2D2492F6FD62B762D02A02203335119D2E7FBB33E33A5D6FF4BA12F22781DD353778911FA8A385C82B6FF753",
    },
    EcKat {
        curve: "brainpoolP256t1",
        priv_hex: "986DBE42ED3EDB7615F908C50560F0E0A9F3A83A931796F776B55286AAE1C64B",
        pub_hex: "047C4C8CFB89DE28BE3EE9C053858A407B54869D5970D0838AEA9EE30EDC246B77605C599D347645D43962CBF61FE2D6902DBE1695F9B3E4DE882071D17BE7967D",
        sig_hex: "304402205BB4BEF99AE2895995CFED561E4215092044C98A9F4879B47B199C319DB36B7D022011A1D1183766083EE6EAF7CE7DDB5677B5CA852906551FAF1B9C1160B971285D",
    },
    EcKat {
        curve: "brainpoolP512r1",
        priv_hex: "4F75865942ECC3FE20D72BF699323575E24C69BA022345ACE3679CA5CD8F15E2CFDC5A62B51BC3109F7784CDE93E7FA987761A55DE674C6FFC44E3C430292027",
        pub_hex: "0416340D10E01FC6D266FBD3CEB4AEBFB107D40578352313CEA79859269520FB1121D19A2BF609F73896AAAC001BB48F1D56390199B59328AFB11758DA283A6340A13BA931F749DD303DFE9F45732F3DB9D9777407ED8D47D41326D49B0719014FF20835703C6CEA0C92221B0359960596AF03B93B9A28CD856ABF05A645AC2C30",
        sig_hex: "30818402406F4D99FEA4DF6E3831F6553D9B4BE7F2FE05B090CE60A56ADAE97AB9730395552ADDE9B9A43864D5C911DBE7E9E5C915385D8028561B24BD5C60063535C439240240233FB72EA120978C609D99F44478235201F98D72495A5A6481B4FC5270484932DA21EC1E00D321FCDB65680DCD2A23566F595189650DAB94C3E286F0FB171474",
    },
    EcKat {
        curve: "sect163k1",
        priv_hex: "0396556D575EAA4A69E8915EF7278D7671F63EEBA9",
        pub_hex: "0404B3212F5E75D8026F7D0DF797E4965133CC5DAA9E047E8CE6D22DA34148AE8F7972569489BAFA0F9F32",
        sig_hex: "302E0215036B5FDA947F2DC586565E7956CD626C820CC82B72021502ABF9E97B00CF15514E86A26B1BF0C07EEA931A28",
    },
    EcKat {
        curve: "sect571r1",
        priv_hex: "0089C14771E179C11E9E000F96C16FBCEED220F4EB9E843E957D2418E33CFFC44BA22A457684CEDCE73A53B7B531B6AD84ABF01F5613B8E0366438D1FDC205550A9361080DB846E9",
        pub_hex: "0403A96B76392DBADB42A9442C1E5BCA570C775FDC650990B0A3B8964E21F781DBA7BBD980EDE94067A84A3C773B4ADAA15392682AE431A6212BEA5C3E582F5397E752B4D53A3972740727D31DC3C56EDCB40DD3A9A68A1DADBBB0A9AA741CEEED409A405FB3E26722D4DEB395C3FAA850AB29EEC7BD3ADDF541FA84F810C6F584946751288A3BF77CC112A2D1C1E18E6F",
        sig_hex: "308194024803EEAECB0D3D505007D422AA39A111A3D764E01B67CE58E3DDC5A72B6678EC01F4515ACBB3CE1C1AEC76EBCEE5B79D5E22D1A131B2A307D719F5059A14E56F03DCB1F175F20884340248009C722B7176D8C916E90F3DA8BE7835E6C06A9084C35647476D77F093A44449397E59333794579291BDB7F4603AC7A3E8E2D8D6B05578290C0B7F4BD6F487880D690243614975AA",
    },
];

#[test]
fn ecdsa_exotic_curves_cross_verify_otp() {
    let tbl = BifTable::new();
    for kat in EC_KATS {
        let priv_k = unhex(kat.priv_hex);
        let pub_k = unhex(kat.pub_hex);
        let sig = unhex(kat.sig_hex);
        let curve = atom_term(kat.curve);
        let verify_key = list(&[bin(&pub_k), curve.clone()]);
        let sign_key = list(&[bin(&priv_k), curve.clone()]);

        // 1. DREAM verifies the real OTP signature.
        let ok = call(
            &tbl,
            "verify",
            5,
            &[
                atom_term("ecdsa"),
                atom_term("sha256"),
                bin(MSG),
                bin(&sig),
                verify_key.clone(),
            ],
        );
        assert!(as_bool(ok), "{}: OTP signature must verify", kat.curve);

        // 2. Tampered message -> false (fail closed, never a spurious true).
        let mut bad = MSG.to_vec();
        bad[0] ^= 0x01;
        let ko = call(
            &tbl,
            "verify",
            5,
            &[
                atom_term("ecdsa"),
                atom_term("sha256"),
                bin(&bad),
                bin(&sig),
                verify_key.clone(),
            ],
        );
        assert!(
            !as_bool(ko),
            "{}: tampered message must not verify",
            kat.curve
        );

        // 3. DREAM signs -> DREAM verifies (round-trip; ECDSA is randomized).
        let dream_sig = call(
            &tbl,
            "sign",
            4,
            &[atom_term("ecdsa"), atom_term("sha256"), bin(MSG), sign_key],
        );
        let rt = call(
            &tbl,
            "verify",
            5,
            &[
                atom_term("ecdsa"),
                atom_term("sha256"),
                bin(MSG),
                dream_sig,
                verify_key,
            ],
        );
        assert!(as_bool(rt), "{}: DREAM sign/verify round-trip", kat.curve);

        // 4. generate_key re-derives OTP's public point from the private scalar.
        let (pub2, _priv2) = tuple2_bytes(call(
            &tbl,
            "generate_key",
            3,
            &[atom_term("ecdh"), curve, bin(&priv_k)],
        ));
        assert_eq!(
            pub2, pub_k,
            "{}: re-derived public key must match OTP",
            kat.curve
        );
    }
}

#[test]
fn ecdh_exotic_curve_shared_secret_agrees() {
    // Two fresh brainpool keys must agree on the shared secret both ways.
    let tbl = BifTable::new();
    let curve = || atom_term("brainpoolP256r1");
    let (pub_a, priv_a) =
        tuple2_bytes(call(&tbl, "generate_key", 2, &[atom_term("ecdh"), curve()]));
    let (pub_b, priv_b) =
        tuple2_bytes(call(&tbl, "generate_key", 2, &[atom_term("ecdh"), curve()]));

    let ss_ab = binary_bytes(call(
        &tbl,
        "compute_key",
        4,
        &[atom_term("ecdh"), bin(&pub_b), bin(&priv_a), curve()],
    ));
    let ss_ba = binary_bytes(call(
        &tbl,
        "compute_key",
        4,
        &[atom_term("ecdh"), bin(&pub_a), bin(&priv_b), curve()],
    ));
    assert_eq!(ss_ab, ss_ba, "ECDH shared secrets must agree");
    assert!(!ss_ab.is_empty());
}

// ---------------------------------------------------------------------------
// Ed448 -- deterministic, so the signature is byte-exact vs OTP.
// ---------------------------------------------------------------------------

const ED448_PRIV: &str = "63E3EF636BF193B0B5D58F39EFAC7BD80945E85818A150B22A72CBF59D0A95D6970C3FAAAE4087C97C8C92033A01C26A607CCE2CD2E82D7AB3";
const ED448_PUB: &str = "A58F9A2A95FFCF1D9660B407337FADA1E45D7C804146980B03112896034F9B3D565E15BE6AED53164AAD5A8D073BA7B947C29DED5EE4E33A80";
const ED448_SIG: &str = "E5E51B1269BD98110B8908C86A0FCB8F2AD8D1A88D4679CB059ED2B4540D26C56D0804A46A1291E92832F4CFFB03E58BBC43E1889D8E1F5600DF30492C0FFE0267393F22582F4F7EEA569B55D76EC02583B37E712F94EDB9B3A4CC165A238B9D790DB70E5CCE05E89A5351E17CC8D47D2000";

#[test]
fn ed448_matches_otp_byte_exact() {
    let tbl = BifTable::new();
    let priv_k = unhex(ED448_PRIV);
    let pub_k = unhex(ED448_PUB);
    let sig = unhex(ED448_SIG);
    let ed448 = || atom_term("ed448");

    // 1. DREAM verifies the OTP signature.
    let ok = call(
        &tbl,
        "verify",
        5,
        &[
            atom_term("eddsa"),
            atom_term("none"),
            bin(MSG),
            bin(&sig),
            list(&[bin(&pub_k), ed448()]),
        ],
    );
    assert!(as_bool(ok), "Ed448: OTP signature must verify");

    // 2. Ed448 is deterministic -> DREAM's signature is byte-identical to OTP's.
    let dream_sig = binary_bytes(call(
        &tbl,
        "sign",
        4,
        &[
            atom_term("eddsa"),
            atom_term("none"),
            bin(MSG),
            list(&[bin(&priv_k), ed448()]),
        ],
    ));
    assert_eq!(
        dream_sig, sig,
        "Ed448: deterministic signature must byte-match OTP"
    );

    // 3. Tampered signature -> false.
    let mut bad = sig.clone();
    bad[0] ^= 0x01;
    let ko = call(
        &tbl,
        "verify",
        5,
        &[
            atom_term("eddsa"),
            atom_term("none"),
            bin(MSG),
            bin(&bad),
            list(&[bin(&pub_k), ed448()]),
        ],
    );
    assert!(!as_bool(ko), "Ed448: tampered signature must not verify");

    // 4. generate_key re-derives OTP's public key from the seed.
    let (pub2, priv2) = tuple2_bytes(call(
        &tbl,
        "generate_key",
        3,
        &[atom_term("eddsa"), ed448(), bin(&priv_k)],
    ));
    assert_eq!(pub2, pub_k, "Ed448: re-derived public key must match OTP");
    assert_eq!(priv2, priv_k, "Ed448: private key round-trips");
}

// ---------------------------------------------------------------------------
// DSS / DSA.
// ---------------------------------------------------------------------------

const DSS_P: &str = "8EB2C9DF24F97070E031E9582AFB7AFE3E2FD5C282B5A59A78A13423CA3638F27270BAA1C7089D451643FCF6D66525711A8E223EDD82D038F94FF2AB71A7E0B1D2BE59C2953209C5A7F7592965D8B5097584D47B2303E3E68B14E4652FC3F82B59625908C0BE2C0B20C78922B25963B2A83A443F8B2B7C5B6597C0475E0A96CC0BD966F1B09A1EF93F8BF71C3846824726B9D8F2B02CA7706230FDB5E1F6FFF90E3BBE033912EDFEED2A40254BF65B20497850777441C40C1442505509C2996D2546E879CF81A0015B40E1964B1D9B7B34C2F538E0FDA0416F2A5C0FB950D877EF59E8F5890A7F30CC5AA543F07E3DC61497B963C102876D3243E83DFC445029";
const DSS_Q: &str = "CEB6003113E4F295535F7073B7D51A0B72AACF2F9C8174CEACB393D3";
const DSS_G: &str = "43C32E5255648F3FB8A3B8A0DFD0F6A064B96AD53594DC9873C766403DDF42BA0AB97C8E9D6D789ED709AC656E1F55A7E1EB960CFC747C6811D8745B880561257C757124812B8FE6C5E16880E868D8FA2787B342DD8EE6389AB5F422F87AD54257E4F8060A9AC59BCF603D8074D130C34A4565AB7D37E19E9CF252F19A380DC1B8D76C37F06BE06CB6E0E806FA8BFA519E84796B67031BAB532177C7CA31ED739373C1A931A363E05C3B42F21BD91C5A820436F654FC265C164BC430E940105C26229B71916B3F10C9FE3814D9611E9E3BC3960113C52CAF1A611CF52841AC1C7DED9895814395C04C5B3A7EC9CBDD68C0C59A350BC95022A64034AC651338AD";
const DSS_Y: &str = "22328EAF0367AB7C279D30AEF21474775F892E92A6554570E8EB513C0298EE6B48217D856F878E03EB624E3B0634586B9BF157B4EB7ECE7809787406ED248893AA79BA5026C5A7AC796FEF984D5619B63345923B69E38EA127C0F6EC1C6B5305FB3FDB541C5307DC66BE2CA8244F4EAC5B099A2DEF21EC60145663C205B0B53FDBB361920BAE8B356950FD4AE04F2BCF710A0FB8BAEAD48813E404960181165AB6BCDADED9FBB201BA72FF6E4AF34C0A589B679758CA8B0A3779DD96C8D649E74191A44F1A35EEE617C756B97DBF72B012BCA207D0281841419AFF22BB46B9932063DE80DFB9B54D2FFB9D873C64FAE41CE9AD4A081013C6C0F544C919D02726";
const DSS_X: &str = "766D12D3F35B69A5B677219C26051EEF93B8BC305E4C6C4810B5BEAB";
const DSS_SIG: &str = "303D021D00ACC956B8C98D9139FFB9C28000B7C4E1DBBC6C95E582B6ADE120C3DE021C3B3F2175F8C79E5E21E620F79EC37399952E401C062641FDBC9993B5";

fn dss_pub_key() -> Term {
    list(&[
        bin(&unhex(DSS_P)),
        bin(&unhex(DSS_Q)),
        bin(&unhex(DSS_G)),
        bin(&unhex(DSS_Y)),
    ])
}

fn dss_priv_key() -> Term {
    list(&[
        bin(&unhex(DSS_P)),
        bin(&unhex(DSS_Q)),
        bin(&unhex(DSS_G)),
        bin(&unhex(DSS_X)),
    ])
}

#[test]
fn dss_cross_verifies_otp() {
    let tbl = BifTable::new();
    let sig = unhex(DSS_SIG);

    // 1. DREAM verifies the OTP DSA signature.
    let ok = call(
        &tbl,
        "verify",
        5,
        &[
            atom_term("dss"),
            atom_term("sha256"),
            bin(MSG),
            bin(&sig),
            dss_pub_key(),
        ],
    );
    assert!(as_bool(ok), "DSS: OTP signature must verify");

    // 2. DREAM signs -> DREAM verifies (round-trip; DSA is randomized).
    let dream_sig = call(
        &tbl,
        "sign",
        4,
        &[
            atom_term("dss"),
            atom_term("sha256"),
            bin(MSG),
            dss_priv_key(),
        ],
    );
    let rt = call(
        &tbl,
        "verify",
        5,
        &[
            atom_term("dss"),
            atom_term("sha256"),
            bin(MSG),
            dream_sig,
            dss_pub_key(),
        ],
    );
    assert!(as_bool(rt), "DSS: DREAM sign/verify round-trip");

    // 3. Tampered message -> false.
    let mut bad = MSG.to_vec();
    bad[0] ^= 0x01;
    let ko = call(
        &tbl,
        "verify",
        5,
        &[
            atom_term("dss"),
            atom_term("sha256"),
            bin(&bad),
            bin(&sig),
            dss_pub_key(),
        ],
    );
    assert!(!as_bool(ko), "DSS: tampered message must not verify");
}

#[test]
fn dss_generate_key_self_consistent() {
    // A freshly generated DSA key over the OTP domain params signs + verifies.
    let tbl = BifTable::new();
    let params = list(&[bin(&unhex(DSS_P)), bin(&unhex(DSS_Q)), bin(&unhex(DSS_G))]);
    let (y, x) = tuple2_bytes(call(&tbl, "generate_key", 2, &[atom_term("dss"), params]));

    let priv_key = list(&[
        bin(&unhex(DSS_P)),
        bin(&unhex(DSS_Q)),
        bin(&unhex(DSS_G)),
        bin(&x),
    ]);
    let pub_key = list(&[
        bin(&unhex(DSS_P)),
        bin(&unhex(DSS_Q)),
        bin(&unhex(DSS_G)),
        bin(&y),
    ]);

    let sig = call(
        &tbl,
        "sign",
        4,
        &[atom_term("dss"), atom_term("sha256"), bin(MSG), priv_key],
    );
    let ok = call(
        &tbl,
        "verify",
        5,
        &[
            atom_term("dss"),
            atom_term("sha256"),
            bin(MSG),
            sig,
            pub_key,
        ],
    );
    assert!(as_bool(ok), "generated DSA key must sign/verify");
}

// ---------------------------------------------------------------------------
// supports/* advertising reflects the added algorithms (feature build only).
// ---------------------------------------------------------------------------

fn supports(tbl: &BifTable, category: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cursor = call(tbl, "supports", 1, &[atom_term(category)]);
    loop {
        match cursor.view() {
            ReprView::Nil => break,
            ReprView::Cons(h, t) => {
                if let ReprView::Atom(a) = h.view() {
                    out.push(a.atom().as_str().to_string());
                }
                let tail = t.clone();
                drop(cursor);
                cursor = tail;
            }
            other => panic!("supports({category}) not a list: {other:?}"),
        }
    }
    out
}

#[test]
fn supports_reflects_c_openssl_algorithms() {
    let tbl = BifTable::new();
    let pkeys = supports(&tbl, "public_keys");
    assert!(
        pkeys.contains(&"dss".to_string()),
        "public_keys must list dss"
    );
    assert!(
        pkeys.contains(&"ec_gf2m".to_string()),
        "public_keys must list ec_gf2m"
    );

    let curves = supports(&tbl, "curves");
    for want in [
        "x448",
        "ed448",
        "brainpoolP160r1",
        "brainpoolP224t1",
        "brainpoolP256r1",
        "brainpoolP512r1",
        "sect163k1",
        "sect571r1",
    ] {
        assert!(
            curves.contains(&want.to_string()),
            "curves must list {want}"
        );
    }
    // Never wider than capability: a NIST/SEC prime curve OTP lists but the
    // backend has no arm for (secp112r1) must NOT be advertised.
    assert!(
        !curves.contains(&"secp112r1".to_string()),
        "must not advertise an unbacked curve"
    );

    let rsa_opts = supports(&tbl, "rsa_opts");
    assert!(
        rsa_opts.contains(&"rsa_x931_padding".to_string()),
        "rsa_opts must list the OpenSSL-backed X9.31 signature mode"
    );
}
