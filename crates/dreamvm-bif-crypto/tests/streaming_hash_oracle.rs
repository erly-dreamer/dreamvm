//! Streaming-hash equivalence + advertised-set coverage.
//!
//! OTP guarantees `crypto:hash_init/update*/final` produces exactly the same
//! digest as the one-shot `crypto:hash/2` for the same total input. It also
//! accepts every algorithm in `crypto:supports(hashs)` (including `md4`,
//! which OTP classifies as a `compatibility_only_hash()` but still starts via
//! `hash_init/1`).
//!
//! This oracle asserts both properties for every fixed-length hash DREAM
//! advertises: streaming (in two chunks) must equal the one-shot digest, and
//! it must equal the OTP-captured golden bytes. A digest advertised by
//! `supports/0` that the streaming path cannot start (the `md4` gap fixed
//! alongside this test) is an observable OTP divergence.
//!
//! Golden one-shot bytes captured from OTP 29.0.5 (`mise.toml`-pinned) for the
//! input `"The quick brown fox jumps over the lazy dog"`.

use dreamvm_bif_crypto::{BifTable, PRIVATE_NIF_REGISTRY};
use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn atom(s: &str) -> Term {
    Term::atom(s.parse::<Atom>().expect("valid atom"))
}

fn bin(b: &[u8]) -> Term {
    Term::binary(b.to_vec())
}

fn call(table: &BifTable, name: &str, args: &[Term]) -> Result<Term, Exception> {
    if matches!(name, "hash_init" | "hash_update" | "hash_final") {
        let private_name = format!("{name}_nif");
        let bif = PRIVATE_NIF_REGISTRY
            .iter()
            .find(|entry| {
                entry.module == "crypto"
                    && entry.function == private_name
                    && entry.arity == args.len() as u32
            })
            .unwrap_or_else(|| {
                panic!(
                    "private NIF crypto:{private_name}/{} must be registered",
                    args.len()
                )
            });
        return match (bif.func)(args) {
            NativeOutcome::Return(term) => Ok(term),
            NativeOutcome::Except(exception) => Err(exception),
            _ => unreachable!("crypto streaming private NIFs are synchronous"),
        };
    }

    let bif_ref = table
        .lookup("crypto", name, args.len() as u32)
        .unwrap_or_else(|| panic!("crypto:{name}/{} must be registered", args.len()));
    table.dispatch(bif_ref, args).map(|br| match br {
        NativeOutcome::Return(t) => t,
        _ => unreachable!("crypto hash BIFs are synchronous, non-HO"),
    })
}

fn term_bytes(t: &Term) -> Vec<u8> {
    match t.view() {
        ReprView::Binary(v) => v.to_vec(),
        other => panic!("expected Binary, got {other:?}"),
    }
}

const DATA: &[u8] = b"The quick brown fox jumps over the lazy dog";

/// `(algo, one_shot_golden_hex)` from OTP 29.0.5. Covers the full fixed-length
/// set advertised by `crypto:supports(hashs)`.
fn fixed_hash_goldens() -> Vec<(&'static str, &'static str)> {
    vec![
        ("sha", "2fd4e1c67a2d28fced849ee1bb76e7391b93eb12"),
        (
            "sha224",
            "730e109bd7a8a32b1cb9d9a09aa2325d2430587ddbc0c38bad911525",
        ),
        (
            "sha256",
            "d7a8fbb307d7809469ca9abcb0082e4f8d5651e46d3cdb762d02d0bf37c9e592",
        ),
        (
            "sha384",
            "ca737f1014a48f4c0b6dd43cb177b0afd9e5169367544c494011e3317dbf9a509cb1e5dc1e85a941bbee3d7f2afbc9b1",
        ),
        (
            "sha512",
            "07e547d9586f6a73f73fbac0435ed76951218fb7d0c8d788a309d785436bbb642e93a252a954f23912547d1e8a3b5ed6e1bfd7097821233fa0538f3db854fee6",
        ),
        (
            "sha512_224",
            "944cd2847fb54558d4775db0485a50003111c8e5daa63fe722c6aa37",
        ),
        (
            "sha512_256",
            "dd9d67b371519c339ed8dbd25af90e976a1eeefd4ad3d889005e532fc5bef04d",
        ),
        (
            "sha3_224",
            "d15dadceaa4d5d7bb3b48f446421d542e08ad8887305e28d58335795",
        ),
        (
            "sha3_256",
            "69070dda01975c8c120c3aada1b282394e7f032fa9cf32f4cb2259a0897dfc04",
        ),
        (
            "sha3_384",
            "7063465e08a93bce31cd89d2e3ca8f602498696e253592ed26f07bf7e703cf328581e1471a7ba7ab119b1a9ebdf8be41",
        ),
        (
            "sha3_512",
            "01dedd5de4ef14642445ba5f5b97c15e47b9ad931326e4b0727cd94cefc44fff23f07bf543139939b49128caf436dc1bdee54fcb24023a08d9403f9b4bf0d450",
        ),
        ("ripemd160", "37f332f68db77bd9d7edd4969571ad671cf9dd3b"),
        (
            "sm3",
            "5fdfe814b8573ca021983970fc79b2218c9570369b4859684e2e4c3fc76cb8ea",
        ),
        ("md5", "9e107d9d372bb6826bd81d3542a419d6"),
        ("md4", "1bee69a46ba811185c194762abaeae90"),
        (
            "blake2b",
            "a8add4bdddfd93e4877d2746e62817b116364a1fa7bc148d95090bc7333b3673f82401cf7aa2e4cb1ecd90296e3f14cb5413f8ed77be73045b13914cdcd6a918",
        ),
        (
            "blake2s",
            "606beeec743ccbeff6cbcdf5d5302aa855c256c29b88c8ed331ea1a6bf3c8812",
        ),
    ]
}

/// For each advertised fixed-length hash: the one-shot digest matches OTP, and
/// the two-chunk streaming digest equals it byte-for-byte.
#[test]
fn streaming_hash_equals_one_shot_and_otp() {
    let table = BifTable::new();
    // Split point lands mid-message so streaming exercises a real cross-chunk
    // boundary for every block size.
    let (head, tail) = DATA.split_at(20);

    for (algo, golden) in fixed_hash_goldens() {
        // One-shot crypto:hash/2 must match the OTP golden bytes.
        let one_shot = call(&table, "hash", &[atom(algo), bin(DATA)])
            .unwrap_or_else(|e| panic!("hash({algo}) raised {:?}", e.value));
        assert_eq!(
            hex(&term_bytes(&one_shot)),
            golden,
            "crypto:hash({algo}) one-shot must match OTP 29.0.5"
        );

        // Streaming: init -> update(head) -> update(tail) -> final.
        let s0 = call(&table, "hash_init", &[atom(algo)])
            .unwrap_or_else(|e| panic!("hash_init({algo}) raised {:?}", e.value));
        let s1 = call(&table, "hash_update", &[s0, bin(head)])
            .unwrap_or_else(|e| panic!("hash_update({algo}) raised {:?}", e.value));
        let s2 = call(&table, "hash_update", &[s1, bin(tail)])
            .unwrap_or_else(|e| panic!("hash_update({algo}) raised {:?}", e.value));
        let digest = call(&table, "hash_final", &[s2])
            .unwrap_or_else(|e| panic!("hash_final({algo}) raised {:?}", e.value));

        assert_eq!(
            hex(&term_bytes(&digest)),
            golden,
            "streaming crypto:hash_init/update/final({algo}) must equal the one-shot OTP digest"
        );
    }
}
