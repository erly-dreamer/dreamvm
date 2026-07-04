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
| `pkcs8_enc_aes192_sha256.pem` | RSA 2048-bit key, PBES2 AES-192-CBC + PBKDF2-HMAC-SHA256, password "secretpassword" (openssl pkcs8 -topk8 -v2 aes-192-cbc -v2prf hmacWithSHA256) |
| `pkcs8_enc_des3_sha256.pem`   | RSA 2048-bit key, PBES2 DES-EDE3-CBC + PBKDF2-HMAC-SHA256, password "secretpassword" (openssl pkcs8 -topk8 -v2 des-ede3-cbc -v2prf hmacWithSHA256) |

The two `pkcs8_enc_*` fixtures back the `legacy_pkcs8_decrypt.rs` differential:
OTP 29.0.1 decrypts both to the same RSA modulus (verified live), so DREAM's
PBES2 AES-192-CBC / DES-EDE3-CBC decrypt must recover the identical inner key.
The modulus (uppercase hex) both recover:
`92490512751697561D2B67C3C2F22197933EE943EE6A7261F61BD09F0AD7AD999C669D6E4434B7854AFCC48CA2A53D9597DDF08A455D79BDBF87E06D87B3ED3CEF0BE1A88946890579CA2674CE8AA2E68A57AF6F1B8E44E9B8A474FF32D890EA1433167BF402DB31CCEF52FB7324356DB35BB1FCD2ADFD4D594C55BD81920EE31283C7866F7CB36B01A66DA64A602BD9F750B9BD889503CE073B388A2EC76937F67374BFF36C330F2CE0B6B0B89BF386EF1B203DA38FB5C1313E543C8465A2B0C6963204A1483DB41B609D2556D6442738144B9E36D5807CE0F82F96B9E95FC39AE4EE718660FFE1384BE6E9BA8D40C37FDF778686FEC3ED8D2BBEF0E0534C2B`.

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
