//! OTP 29.0.1 vectors for RSA X9.31 signatures.

#![cfg(feature = "c-openssl")]

use dreamvm_bif_crypto::BifTable;
use dreamvm_error::NativeOutcome;
use dreamvm_term::{ReprOwned, Term};
use erly_symbols::Atom;
use sha2::{Digest, Sha256};

const E: &str = "010001";
const N: &str = "CA2A975505FC5AA5B2A0619ABA72B770A75844202051801AE29FA91C26B602BE\
    B459A090F422476FA0E4F018733B0BC9A9BC5EE05F822D1AB18E2B776E6EB9BC\
    1EA238C980C596FF442E9320C3497B9341A3699458EFD377E488E371F07ECF638\
    532A364ED9F86CA3A6D6990B5E4B22E8CF2582A7F18ED968E3C8BCA08B3A0EF";
const D: &str = "2938C400A726CC88EAC23F04A0ADD16F9BFFA86C708A8DB76DAC267C41FC6CD4\
    DBCB46AD27CA718C765F1801B4453EE310C4030877110107675AD8CC126D6B5B\
    6E18700C6AD69F0B03AD8CAC5CBC0B5DADCA9E3A60C6DD3978AB44672E93E51E\
    F588A41638951B834E7312C37E0A904D7D90B039F406FC858EF1AF3EC7EFF289";
const P: &str = "FBA3F76A50E349E07295A528A066864D42F3B79BD16D103C5008946AB7211205\
    44F63ED460621C5893A876ACE20AB832F9E2F432CB6966F3FC53ECC6D59FDF1D";
const Q: &str = "CDAB3493D56C106FD24B9F71E48A692963CFF999AE5B78881DA7636C16895DE8\
    E642E9E22B20F2344F6C7008C44683FDCC9AFE894138B38C74137412682FC67B";
const DP: &str = "89839323704CA50498D99A45D751EFB6AD0DCE9AC2199DB3B7F0D85A70F50B8\
    A01A3A7B61B6DC21BCDA5542529E9BDBB6DBF4EBFAB555043A8F29C04149DA729";
const DQ: &str = "2EDA7BE5D9CEFE879AEEE369FCD893507C8E9A9C2A1E687D09D4624FF36A63DC\
    74E87583B2B394B9DA062817B72F214EA65800F89FC51D1238375E4FFB303715";
const QINV: &str = "C09E18C88E44BF96142399F12B4E311703DD2ED6CB4B8F3548A3B3A56C3747B\
    58A7092927BF98BEBD49FB5615A911D68FAECFC5A26E9B00B5A98D7E3DF19C0DC";
const OTP_SIGNATURE: &str = "5AD5AEDAF8FCE3679C83BA4F4705CB11F3D724D605DDC846D3390B4644C2232B\
    236463CD060B1934D1073F428D51FCD9F6B559719134F625417DB121F518019AAD\
    7BA468AAC6C85DA8BB249C6FF1392417BDA4ADF120B0CBC67F8A39D75ADA6F370\
    E1890E7137E96FA5333D35A182BEE316D69F51EB0A5173D51F2DEC4C78445";

fn atom(name: &str) -> Term {
    Term::atom(name.parse::<Atom>().expect("valid atom"))
}

fn unhex(value: &str) -> Vec<u8> {
    let compact: String = value.chars().filter(|c| !c.is_whitespace()).collect();
    compact
        .as_bytes()
        .chunks_exact(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}

fn bin(value: &str) -> Term {
    Term::binary(unhex(value))
}

fn list(items: impl IntoIterator<Item = Term>) -> Term {
    let mut items: Vec<_> = items.into_iter().collect();
    let mut result = Term::nil();
    while let Some(item) = items.pop() {
        result = Term::cons(item, result);
    }
    result
}

fn options() -> Term {
    list([Term::tuple(vec![
        atom("rsa_padding"),
        atom("rsa_x931_padding"),
    ])])
}

fn public_key() -> Term {
    list([bin(E), bin(N)])
}

fn private_key() -> Term {
    list([
        bin(E),
        bin(N),
        bin(D),
        bin(P),
        bin(Q),
        bin(DP),
        bin(DQ),
        bin(QINV),
    ])
}

fn dispatch(table: &BifTable, name: &str, args: &[Term]) -> Term {
    let bif = table
        .lookup("crypto", name, args.len() as u32)
        .unwrap_or_else(|| panic!("crypto:{name}/{} is registered", args.len()));
    match table.dispatch(bif, args).expect("X9.31 operation succeeds") {
        NativeOutcome::Return(term) => term,
        other => panic!("crypto:{name} returned {other:?}"),
    }
}

fn binary(term: Term) -> Vec<u8> {
    match term.into_repr_owned() {
        ReprOwned::Binary(bytes) => bytes,
        other => panic!("expected binary, got {other:?}"),
    }
}

#[test]
fn sign_matches_otp_and_verify_accepts_the_otp_signature() {
    let table = BifTable::new();
    let message = Term::binary(b"DREAM X9.31 oracle".to_vec());

    let signature = dispatch(
        &table,
        "sign",
        &[
            atom("rsa"),
            atom("sha256"),
            message.clone(),
            private_key(),
            options(),
        ],
    );
    assert_eq!(binary(signature), unhex(OTP_SIGNATURE));

    let verified = dispatch(
        &table,
        "verify",
        &[
            atom("rsa"),
            atom("sha256"),
            message,
            bin(OTP_SIGNATURE),
            public_key(),
            options(),
        ],
    );
    assert!(matches!(
        verified.into_repr_owned(),
        ReprOwned::Atom(value) if value.atom().as_str() == "true"
    ));

    let digest = Sha256::digest(b"DREAM X9.31 oracle").to_vec();
    let prehashed = Term::tuple(vec![atom("digest"), Term::binary(digest)]);
    let signature = dispatch(
        &table,
        "sign",
        &[
            atom("rsa"),
            atom("sha256"),
            prehashed,
            private_key(),
            options(),
        ],
    );
    assert_eq!(
        binary(signature),
        unhex(OTP_SIGNATURE),
        "the prehashed form must not hash the digest a second time"
    );

    let mut tampered = unhex(OTP_SIGNATURE);
    tampered[0] ^= 1;
    let verified = dispatch(
        &table,
        "verify",
        &[
            atom("rsa"),
            atom("sha256"),
            Term::binary(b"DREAM X9.31 oracle".to_vec()),
            Term::binary(tampered),
            public_key(),
            options(),
        ],
    );
    assert!(matches!(
        verified.into_repr_owned(),
        ReprOwned::Atom(value) if value.atom().as_str() == "false"
    ));
}
