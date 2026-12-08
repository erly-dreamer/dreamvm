# dreamvm-bif-crypto

Internal runtime crate for DREAM. Application code should depend on [`dreamvm`][sdk] instead.

This crate supplies the native operations behind OTP's `crypto` and
`public_key` modules, including hashing, random byte generation,
encryption, and signatures. Erlang callers use the usual OTP functions,
such as `crypto:hash/2`.

Certificate and key decoding stay in the Erlang parts of OTP that call
these primitives.

## Further reading

- [BEAM compatibility matrix][guide] shows how to look up coverage for OTP applications.
- The [DREAM repository][repo] contains the source and the [Apache-2.0 license][license].

[sdk]: https://github.com/erly-dreamer/dreamvm/tree/main/crates/dreamvm
[guide]: https://github.com/erly-dreamer/dreamvm/blob/main/docs/reference/beam-compat-matrix.md
[repo]: https://github.com/erly-dreamer/dreamvm
[license]: https://github.com/erly-dreamer/dreamvm/blob/main/LICENSE
