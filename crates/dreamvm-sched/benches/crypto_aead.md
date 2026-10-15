# Complete-tag ChaCha20-Poly1305 consumer

The `crypto_aead` normal-library workload calls the real compiled
`crypto.beam` wrappers and registered owning crypto provider on one original
scheduler home, pinned to CPU2 on a final16MiB thread. Both peers use the
same `crypto-aead-bench` support; only direct
`dreamvm-bif-crypto/chacha-full-tag-decrypt` varies. No observers or test
library builds may participate. The original truncated-tag decrypt and all
encryption paths remain controls; this comparison does not resolve duplicate
work for truncated tags.

`crypto_aead_inputs.json` fixes twelve rows and1024 actual AEAD calls per row.
Reduced semantic replays make four calls with the SAME payloads. Empty,
16-byte and16384-byte rows have equal call counts, not equal byte counts.
One-time encryption, full-tag success/failure, truncated1/15-byte tags,
tampered ciphertext and genuine reusable decrypt resources are distinct rows.
Resource rows use the public `crypto_one_time_aead_init/4` and
`crypto_one_time_aead/4` wrappers; no state is fabricated.

The committed `crypto_chacha_decrypt_perf` fixture's `vectors/0` is run on
the pinned canonical OTP runtime to author a separate committed ETF input
asset containing sizes0/16/16384, independently authored plaintext and exact
ciphertext/tag. The fixture source and that byte asset must be bound in both
peers. The measured fixture NEVER creates its expected cipher/tag using the
candidate. Rust independently checks every input plaintext equals the authored
byte7 pattern, lengths and full tag width. Each real BEAM call matches its
entire result against the original plaintext, exact expected ciphertext/tag,
or authentication-failure atom. Rust then validates the entire final tuple,
case, original runtime PID, exact call count and retained input graphs.

The actor performs its actual resource preparation then reaches a real empty
receive park before Ready. Go supplies its original runtime PID. Shared
absolute phase budgets are preparation600, work600 and teardown600 seconds;
the outer process bound is TERM2100/KILL10. Between-step deadline checks do
not preempt one synchronous scheduler operation. After normal completion,
service the same scheduler until full original Store census including Closing,
kernel membership, LiveSet and all owner-exit/service/action queues prove
physical retirement. Only canonical Drained results park through the existing
1ms adapter. No forced halt or hidden reset supplies cleanup.

Whole-command measurements include input publication, module loading, resource
construction, all complete-value checks and physical teardown. Warmup and
seven A/A plus seven interleaved A/B pairs must bind normal opt3/debug0,
test=false crypto and runtime libraries, identical full feature graphs except
the direct candidate flag, pinned toolchain/source/fixtures, CPU/FD/environment
and frozen binaries. Report instructions, cycles, CPU, RSS, ranges and paired
signs; separate allocation diagnostics must use these normal binaries.
No isolated primitive latency, TLS/application throughput, constant total
runtime across successful and failed authentication, or memory saving follows
from this component consumer alone.

Fixture bytes, pinned-OTP vector asset/provenance and functional qualification
must be completed before any measurement. The original
`stateful_gcm_and_short_chacha_tags_match_pinned_otp` differential remains an
independent compatibility control.
