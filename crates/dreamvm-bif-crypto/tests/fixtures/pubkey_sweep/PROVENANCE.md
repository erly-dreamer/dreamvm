# pubkey_sweep fixtures

## Purpose

PEM key/cert fixtures used by DREAM's crypto differentials. Current readers:

- `crates/dreamvm-cli/tests/cli_net_crypto_diff/dream_pubkey_ssh_csr_diff.rs`
  (`rsa_private_2048.pem`, `ec_private_p256.pem`)
- `crates/dreamvm-bif-crypto/tests/pki_deep_certificate_diff.rs`
  (`cert_rsa.pem`)

They were generated for a scheduler-level differential sweep
(`crates/dreamvm/tests/pubkey_crypto_diff.rs`, since removed) that ran OTP's
`public_key` module on the DREAM VM and verified the output matched OTP
29.0.1, the workspace pin of that era, on every checked operation.

## Files

| File | Contents |
|------|----------|
| `rsa_private_2048.pem`  | RSA 2048-bit private key, PKCS#8 / PrivateKeyInfo (openssl genrsa 2048) |
| `rsa_public_spki.pem`   | RSA 2048-bit public key, SubjectPublicKeyInfo (openssl rsa -pubout) |
| `ec_private_p256.pem`   | EC secp256r1 private key, SEC1 / ECPrivateKey (openssl ecparam -name prime256v1 -genkey) |
| `cert_rsa.pem`          | Self-signed RSA X.509 certificate, 3650-day, CN=test.example.com (openssl req -new -x509) |

## Generation

Generated 2026-06-21 using the mise-pinned toolchain environment:

```
openssl genrsa -out rsa_private_2048.pem 2048
openssl rsa -in rsa_private_2048.pem -pubout -out rsa_public_spki.pem
openssl ecparam -name prime256v1 -genkey -noout -out ec_private_p256.pem
openssl req -new -x509 -key rsa_private_2048.pem -out cert_rsa.pem \
    -days 3650 -subj "/CN=test.example.com/O=TestOrg/C=SE"
```

`openssl genrsa` already writes PKCS#8 PrivateKeyInfo, so a former
`pkcs8_rsa.pem` (produced with `openssl pkcs8 -topk8 -nocrypt`) was
byte-identical to `rsa_private_2048.pem`; that unread duplicate was removed.

Verified against OTP 29.0.1: `public_key:pem_decode/1` parses all files
without error; `pem_entry_decode/1` decodes each entry to the expected key
record type; sign/verify round-trips succeed.

## Stability

These fixtures are stable -- the private keys never change. Test vectors
derived from them stay pinned to the bytes above. RSA PKCS1v1.5 signatures
are deterministic (KAT-eligible); ECDSA signatures are nondeterministic and
are cross-validated instead.

Do not regenerate these files: regeneration would rotate the keys and
invalidate anything pinned to their bytes. `rsa_public_spki.pem` currently
has no tracked reader and is kept as the matching public half of
`rsa_private_2048.pem`.
