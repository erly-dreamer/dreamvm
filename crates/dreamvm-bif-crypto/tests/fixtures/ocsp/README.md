# OCSP validation fixtures

Hermetic PKI + OCSP responses minted with OpenSSL 3.x against the mise-pinned
OTP 29 as the differential oracle (`public_key:pkix_ocsp_validate/5`).

- `ca.der`   -- self-signed test CA (RSA-2048, CA:TRUE, keyCertSign+digitalSignature).
- `leaf.der` -- server cert CN=localhost, SAN DNS:localhost, EKU serverAuth,
                signed by the CA (sha256WithRSAEncryption).
- `resp_good.der`         -- issuer-signed OCSP response, certStatus good (CA embedded).
- `resp_good_nocerts.der` -- good, `-resp_no_certs` (issuer-append verify path).
- `resp_revoked.der`      -- certStatus revoked (revocationTime 2026-01-01).
- `resp_unknown.der`      -- certStatus unknown (serial absent from responder index).
- `resp_good_nonce.der`   -- good, carries an id-pkix-ocsp-nonce response extension
                             (extnValue 041011CD9B367C332B6A27F2B44E19F5B0AD).

OTP 29 gold verdicts (all via pkix_ocsp_validate/5, no is_trusted_responder_fun):
  good/nocerts/nonce-match/nonce-absent-but-requested -> {ok, _}
  revoked -> {error,{bad_cert,{revoked,_}}}
  unknown / nonce-mismatch -> {error,{bad_cert,{revocation_status_undetermined,_}}}

Regenerate: scratchpad oracle.escript (see lane notes).
