# SSH key fixtures -- provenance

Generated once with OpenSSH `ssh-keygen` (no passphrase). These keys are
used only in differential tests that verify `ssh_file:decode/encode` parse
parity between DREAM and OTP 29.0.1. They are NOT used for any real
authentication or connectivity.

```
ssh-keygen -t ed25519 -N "" -f id_ed25519 -C "test-ed25519@dream"
ssh-keygen -t ecdsa -b 256 -N "" -f id_ecdsa -C "test-ecdsa@dream"
ssh-keygen -t rsa -b 2048 -N "" -f id_rsa -C "test-rsa@dream"
```

Regenerate if OTP version is bumped (the key bytes are stable; the parse
semantics are what the tests assert).
