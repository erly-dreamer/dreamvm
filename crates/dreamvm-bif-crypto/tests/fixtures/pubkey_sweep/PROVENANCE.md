# pubkey_sweep fixtures

## Purpose

PEM key/cert fixtures for the `crates/dreamvm/tests/pubkey_crypto_diff.rs`
differential sweep test. The sweep runs OTP's `public_key` module
(pure-BEAM bytecode) on the DREAM VM and verifies the output matches OTP
29.0.1 on every checked operation.

## Files

| File | Contents |
|------|----------|
| `rsa_private_2048.pem`  | RSA 2048-bit private key, PKCS#8 / PrivateKeyInfo (openssl genrsa 2048) |
| `rsa_public_spki.pem`   | RSA 2048-bit public key, SubjectPublicKeyInfo (openssl rsa -pubout) |
| `ec_private_p256.pem`   | EC secp256r1 private key, SEC1 / ECPrivateKey (openssl ecparam -name prime256v1 -genkey) |
| `cert_rsa.pem`          | Self-signed RSA X.509 certificate, 3650-day, CN=test.example.com (openssl req -new -x509) |
| `pkcs8_rsa.pem`         | RSA private key wrapped in PKCS#8 PrivateKeyInfo, unencrypted (openssl pkcs8 -topk8 -nocrypt) |

## Generation

Generated 2026-06-21 using the mise-pinned toolchain environment:

```
openssl genrsa -out rsa_private_2048.pem 2048
openssl rsa -in rsa_private_2048.pem -pubout -out rsa_public_spki.pem
openssl ecparam -name prime256v1 -genkey -noout -out ec_private_p256.pem
openssl req -new -x509 -key rsa_private_2048.pem -out cert_rsa.pem \
    -days 3650 -subj "/CN=test.example.com/O=TestOrg/C=SE"
openssl pkcs8 -topk8 -nocrypt -in rsa_private_2048.pem -out pkcs8_rsa.pem
```

Verified against OTP 29.0.1: `public_key:pem_decode/1` parses all files
without error; `pem_entry_decode/1` decodes each entry to the expected key
record type; sign/verify round-trips succeed.

## Stability

These fixtures are stable -- the private keys never change. Test vectors
derived from them (hash/MAC KATs in `pubkey_crypto_diff.rs`) are pinned to
the OTP 29.0.1 output. RSA PKCS1v1.5 signatures are deterministic (KAT-
eligible); ECDSA signatures are nondeterministic and are cross-validated
instead.

Do not regenerate these files unless the sweep test is being rebuilt from
scratch; regeneration would invalidate the pinned RSA signature vectors
(they would need to be recaptured from OTP 29.0.1).
