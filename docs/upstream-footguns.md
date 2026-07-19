# Upstream footguns

This is the maintainer checklist for OTP and ecosystem behavior that is easy
to reproduce incorrectly. It complements
[Upstream issues](upstream-issues.md): an issue describes what DREAM should
report outward, while a footgun records what DREAM contributors must remember
even when upstream behavior is intentional or cannot change yet.

Keep this list selective. Add behavior that would plausibly mislead another
implementer, and include the audit question, mechanism, mitigation, and test.

## Native APIs with status and output values

### `ResourceArc::new` has no supported initialization behavior

- **Audit:** does a Rustler compatibility layer let a module initialization
  callback inherit ordinary-call resource allocation authority?
- **What bit us:** Rustler 0.37.4's `ResourceArc::new` unconditionally calls
  `enif_alloc_resource`. OTP's ERTS source has an internal checked-build
  assertion that the resource type already has its committed owner links and
  marks the call "not allowed in load/upgrade"; upstream defines no supported
  result. The safe-looking Rust constructor does not guard this context itself,
  and Rustler 0.37 exposes no upgrade callback.
- **DREAM behavior:** its load callback may register resource types but may not
  allocate them. The shim masks any outer normal-call capability; an attempted
  constructor marks a sticky initialization violation before panicking, so user
  `catch_unwind` cannot bypass the load veto. The rejection publishes no
  candidate set and drops the payload once.
- **Mitigation and proof:** keep allocation authority exclusive to normal calls
  for an exact committed generation. Use the focused shim rejection test and
  source verification rather than running undefined, assertion-protected
  behavior as a stock-runtime oracle. Same-VM abort/retry remains covered by
  `aborted_resource_registration_does_not_leak_a_searchable_type` in the code
  server lifecycle tests.
- **Authority:** Rustler 0.37.4 `src/resource/arc.rs::ResourceArc::new`; pinned
  OTP `erts/emulator/beam/erl_nif.c::enif_alloc_resource`; OTP ERTS NIF
  reference, resource-object lifecycle section.

### `erts_active_export_entry` does not mean “currently loaded function”

- **Audit:** does a safe `EXPORT_EXT` decoder treat OTP's
  `erts_active_export_entry(M,F,A)` as a simple loaded/exported-function test?
- **What bit us:** the function delegates to `erts_find_export_entry` at the
  active code index. That export table can contain an inactive error-handler
  entry introduced by imports or code staging, even when
  `function_exported(M,F,A)` is false. A trusted NIF decode can build a staging
  stub, but pinned OTP does not make that stub immediately visible to the next
  safe decode.
- **DREAM behavior:** the current safe ETF path conservatively accepts builtins
  and loaded exports. Track import/staging entry creation and lifecycle as a
  core parity row; do not promote trusted decode into safe visibility merely
  because the trusted call succeeded.
- **Mitigation and proof:** pre-admit unique module/function atoms separately,
  then pin safe-before `None`, trusted success, and immediate safe-after `None`
  in the stock-Rustler/DREAM oracle. Test loaded-import and staging entries
  separately when the export registry grows that state.
- **Authority:** pinned OTP `external.c:4985-5022`, `export.h:175-183`, and
  `export.c::erts_find_export_entry`.

### OTP zstd boolean parameter reads return the status, not the value

- **Audit:** when mirroring a native API that returns status and writes through
  an output pointer, are the public result and the status being kept separate?
- **What bit us:** OTP's `get_compress_parameter_nif` returns the successful
  libzstd status code for boolean parameters. Zero becomes `false`, regardless
  of the value written through the output pointer.
- **DREAM behavior:** match OTP 29 at the BEAM-visible boundary so existing
  `zstd.beam` observes `false`. Keep the reason next to the implementation; do
  not “simplify” it into returning DREAM's tracked value until the supported
  OTP contract changes.
- **Mitigation and proof:** `dreamvm-bif-zstd` tracks set values for the other
  parameter kinds and deliberately returns `false` for flags.
  `dream_get_parameter_matches_otp_29` pins the behavior.
- **Upstream status:** [noted for reporting](upstream-issues.md#otp-zstd-boolean-parameter-readback).

## Classic inet driver options

### A successful IPv6 `multicast_if` call does not prove the descriptor changed

- **Audit:** are you treating `inet:setopts(Socket, [{multicast_if, Index}])`
  returning `ok` as evidence that `IPV6_MULTICAST_IF` changed?
- **What bit us:** pinned `inet_drv` converts the interface index with
  `htonl`, although the IPv6 socket option takes a host-order integer, and does
  not propagate the resulting host error. The public call can succeed while
  the descriptor remains on interface zero.
- **DREAM behavior:** preserve the pinned BEAM-visible result, but use the raw
  socket option to test descriptor state. Do not reuse the IPv4 address
  conversion for IPv6 interface indices.
- **Mitigation and proof:** the IPv6 multicast differential compares the
  public results and raw `{raw, 41, 17, 4}` read on little-endian Linux. The
  direct resource test verifies the same descriptor contract.
- **Upstream status:** [noted for reporting](upstream-issues.md#otp-inet-ipv6-multicast-if-write).

### The named IPv6 `multicast_if` getter is not usable as an oracle

- **Audit:** are you using `inet:getopts(Socket, [multicast_if])` to establish
  expected IPv6 descriptor state or to generate a stable fixture?
- **What bit us:** the classic driver's special result shape needs both a
  family and an interface value. Its buffer-growth macro resets the write
  pointer, leaving the returned value slot untouched and writing the interface
  beyond the returned range.
- **DREAM behavior:** do not fabricate the resulting bytes or freeze them into
  a differential fixture. Query raw `IPV6_MULTICAST_IF` when the descriptor is
  the subject of the test; keep malformed public input behavior covered
  separately.
- **Mitigation and proof:** `dream_inet_udp_ipv6_multicast_diff` uses the raw
  getter, and the inet crate scope states why the named getter is excluded.
- **Upstream status:** [noted for reporting](upstream-issues.md#otp-inet-ipv6-multicast-if-read).
