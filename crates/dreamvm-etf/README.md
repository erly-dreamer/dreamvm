# dreamvm-etf

Internal runtime crate for DREAM. Application code should depend on [`dreamvm`][sdk] instead.

Erlang's External Term Format (ETF) represents terms as bytes that can be
stored or sent between nodes. This crate encodes values directly from a
DREAM heap and decodes ETF bytes back into heap values.

It handles options used by `term_to_binary` and `binary_to_term`, including
compression on encode and safe decoding with restrictions on new atoms.

## Further reading

- [Terms and codecs][guide] shows how to exchange typed values between Rust and BEAM code.
- The [DREAM repository][repo] contains the source and the [Apache-2.0 license][license].

[sdk]: https://github.com/erly-dreamer/dreamvm/tree/main/crates/dreamvm
[guide]: https://github.com/erly-dreamer/dreamvm/blob/main/docs/reference/rust-sdk/terms-and-codec.md
[repo]: https://github.com/erly-dreamer/dreamvm
[license]: https://github.com/erly-dreamer/dreamvm/blob/main/LICENSE
