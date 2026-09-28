# Stock OTP Rustler oracle

This directory retains the stock BEAM side of DREAM's former Rustler port
comparison. The Elixir wrapper, corpus, and Rustler NIF are useful as an
independent OTP oracle when a selected-runtime NIF port is built. The legacy
DREAM port and assembly manifests were removed with the owning-term native
callback authority; this directory is not a DREAM worked example.

The oracle source lives in [`native/rustler/src/lib.rs`](native/rustler/src/lib.rs),
the unchanged Elixir NIF wrapper in
[`lib/ported_nif/native.ex`](lib/ported_nif/native.ex), and the corpus in
[`lib/ported_nif.ex`](lib/ported_nif.ex). The earlier three-way comparison and
its measurements remain in Git history.
