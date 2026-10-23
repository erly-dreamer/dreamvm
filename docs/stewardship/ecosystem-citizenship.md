# Ecosystem citizenship

DREAM participates in the BEAM ecosystem. It follows OTP behavior and formats,
works with existing language toolchains, and sends useful ambiguities or bugs
back upstream.

## Use OTP as the authority

When DREAM behavior depends on what OTP does, verify it in
the pinned OTP source tree or the published OTP documentation. Cite the source
module or function in the change. A small pinned-OTP probe is appropriate when
the behavior is observable but not documented clearly.

Memory and training data are useful starting points, not evidence for a
compatibility decision.

## Report useful upstream findings

When differential work exposes an OTP ambiguity, documentation gap, or likely
bug:

- reduce it to a small reproducer;
- check another relevant OTP release when practical;
- open a focused `erlang/otp` issue when clarification would help users or
  other implementers; and
- record the issue beside DREAM's owning limitation or compatibility test.

DREAM still needs a defined behavior while an issue is open. Match the
documented or established behavior unless the maintained limitation explains a
different temporary result.

Two project-wide registers keep these findings discoverable:

- [Upstream issues](../process/upstream-issues.md) tracks findings worth reporting,
  public issue links, and the first supported release containing a fix.
- [Upstream footguns](../process/upstream-footguns.md) is the inward-facing checklist
  for ecosystem behavior likely to surprise another implementer.

Some findings belong in both. Keep the owning scope document and regression
test focused on DREAM's behavior; put upstream status and cross-project history
in the issue register.

## Preserve canonical formats

- ETF uses the tags and encoding rules defined by OTP.
- Erlang distribution uses the standard handshake and wire protocol.
- `.beam` input follows the IFF chunks and semantics expected by OTP tooling.
- When DREAM ships a standard diagnostic artifact such as a crash dump, it
  should be consumable by the corresponding BEAM tools.

Additive DREAM protocols or transports must have separate names and capability
contracts. They do not alter standard files or wire formats silently.

## Bump OTP deliberately

The reference toolchain is pinned in `mise.toml`. An OTP bump includes:

- updating the pin;
- regenerating committed fixtures and oracles;
- reviewing behavioral diffs instead of accepting them mechanically; and
- updating supported-peer claims or code when the release changes an
  interoperable protocol surface.

A crate may support peers across a wider OTP range than the single pinned
reference. Name that range in the owning scope document and test the relevant
wire behavior. Do not infer a supported range from a successful compile.

## Work with the ecosystem

Run ordinary applications without DREAM-specific patches where the compatible
surface should suffice. Match long-standing OTP quirks when real code depends
on them, and pursue cleanup upstream separately. Describe comparisons with OTP
in technical terms rather than presenting DREAM as a replacement ecosystem.

Durable docs reference OTP functions or published pages rather than local line
numbers alone, because source moves between releases. Commit messages may add
the exact file and range used during the investigation.
