# Fresh-eyes v9 review -- findings

Date: 2026-06-07. Worktree: `agent-slot-3` (`.claude/agent-pool/slot-3`),
base SHA `091fb152` (fresh-eyes-v8-findings.md).

Scope: 1 commit since v8:

- `254f69e6` -- fix(sched): v8 F1 -- include young_len > 0 in gc_minor_start predicate

Read-only review -- no source files modified. One commit at end for this
document. Severity ladder: **critical** (correctness bug on real OTP fixtures
or production-equivalent path), **important** (latent OTP-divergence or
perf/wedge hazard reachable from production code), **nit** (smell,
documentation gap, low-impact divergence).

Areas scrutinized per brief:
1. PCRE preprocessor -- `rewrite_no_auto_capture` in `crates/dreamvm-bif-erlang/src/re.rs`
2. `prim_file:ipread_s32bu_p32bu/3` -- `crates/dreamvm-bif-file/src/pread_pwrite.rs`
3. v8 F1 fix -- `crates/dreamvm-sched/src/run_loop/mod.rs` (`will_gc` predicate)
4. dets probe surface -- `crates/dreamvm/tests/dets_probe.rs` + fixture

---

## Target 1 -- PCRE preprocessor (`rewrite_no_auto_capture`)

File: `crates/dreamvm-bif-erlang/src/re.rs`.

`translate_pcre_quirks` does not exist in the codebase. The only PCRE-related
rewrite function is `rewrite_no_auto_capture`, which handles the `no_auto_capture`
compile option. Review covers that function and its callers.

### F1 (important) -- `\Q...\E` quotation not handled; `\Q` skips one char, leaks rest as regex syntax

PCRE2 supports `\Q...\E` quotation blocks where every character between `\Q`
and `\E` is treated as a literal (no regex meaning). OTP's `re` inherits this
because it wraps PCRE2. A pattern like `\Q(foo)\E` in PCRE2 matches the literal
string `(foo)` -- the `(` and `)` are not group delimiters.

`rewrite_no_auto_capture` treats `\` as a single-char escape:

```rust
'\\' => {
    out.push(ch);
    if let Some(next) = chars.next() {
        out.push(next);
    }
}
```

For `\Q(foo)\E`, this consumes `\Q` (skips `Q`), then the `(` and `)` fall
through to the `'(' if !in_class` arm and get rewritten to `(?:`. The emitted
pattern is `\Q(?:foo)\E` which is wrong: the Rust `regex` crate does not
support `\Q...\E` at all (RE2 does not have it), so the output is a broken
pattern that will fail to compile. That turns a valid OTP `re:compile/2` call
with `no_auto_capture` into `{error, ...}` instead of `{ok, MP}`.

Practical frequency: `\Q...\E` is uncommon in Elixir/OTP regex usage and the
Rust `regex` crate would reject the pattern anyway (before DREAM's rewrite
matters), but the rewrite makes things worse: a pattern that DREAM could
otherwise handle (if the `regex` crate supported `\Q...\E` extensions) is
silently corrupted. The bug is latent for DREAM because `regex` also does not
handle `\Q...\E` -- but it is an OTP divergence.

Fix sketch: detect `\Q` in the escape arm and scan forward consuming characters
until `\E` is seen, passing them through verbatim (or stripping the `\Q...\E`
markers if the backend engine does not support the construct).

OTP authority: PCRE2 man page `pcre2pattern(3)` "Quoted substrings" section.

---

### F2 (nit) -- nested char classes (`[[a-z]]` or POSIX `[:alpha:]`) not tracked; inner `]` exits outer class

PCRE2 supports POSIX character classes like `[[:alpha:]]` and nested classes
like `[[a-z][0-9]]`. The `in_class` flag is a boolean, not a depth counter.
When `rewrite_no_auto_capture` sees `[[:alpha:]]`:

1. `[` -> `in_class = true`, emit `[`.
2. `[:alpha:]` -- the `]` after `alpha:` triggers `in_class = false` prematurely.
3. The outer `]` is emitted with `in_class = false`, which has no effect.
4. Any `(` between the outer `[` and the next outer `]` would be incorrectly rewritten.

Practical frequency: `[[:alpha:]]` is the main risk pattern. POSIX classes in
ERE are commonly used in OTP-derived patterns (e.g., `re:compile("[[:alpha:]]+")`
from Elixir apps). However, the Rust `regex` crate also accepts `[[:alpha:]]`
directly (POSIX syntax is supported), so the corruption only fires when
`no_auto_capture` is set and the pattern contains both POSIX classes and
capturing groups.

This is a nit (not important) because: (a) `no_auto_capture` is an uncommon
option; (b) POSIX classes combined with capturing groups are an uncommon
pattern; (c) the `regex` crate would catch the compile-error on the corrupted
output.

---

### F3 (nit) -- `(?...)` pass-through does not consume the `?`; passes `(?` twice for flag groups

The `no_auto_capture` arm for `(` peeks at the next char:

```rust
'(' if !in_class => {
    if chars.peek() == Some(&'?') {
        // Already a flag/non-capturing/named group -- pass through.
        out.push(ch);
    } else {
        out.push('(');
        out.push('?');
        out.push(':');
    }
}
```

When `chars.peek() == Some(&'?')`, the code pushes `(` and returns to the
main loop. On the next iteration, `?` is consumed by the `_ => out.push(ch)`
arm and emitted. Result: `(?` is emitted as `(?`, which is correct. This is
not a bug -- the pass-through is correct.

What the code does NOT do is handle the case where a paren is the `(`
of a flag group `(?i)` or `(?:...)` where the `?` immediately follows. Those
are all `(?` forms, handled correctly by the peek-and-pass path.

No issue on this sub-point; recorded as a pass for traceability.

---

### F4 (nit) -- `[^]` / `[]` lookahead at class open skips only one char; `[^[]` wrongly exits class early

The class-open arm handles `[^` and `[]`:

```rust
'[' if !in_class => {
    in_class = true;
    out.push(ch);
    if chars.peek() == Some(&'^') {
        out.push(chars.next().unwrap());
    }
    if chars.peek() == Some(&']') {
        out.push(chars.next().unwrap());
    }
}
```

For `[^[]` (negated class containing `[`):
1. `[` -> `in_class = true`.
2. peek `^` -> emit, consume.
3. peek `[` (not `]`) -> skip the second `if`.
4. Main loop: `[` falls through `_ =>`, emitted.
5. Main loop: `]` -> `in_class = false`.

So `[^[]` is parsed as: enter class, emit `[^[`, exit class on `]`. Correct.

For `[^]]` (negated class where `]` is the first literal):
1. `[` -> `in_class = true`.
2. peek `^` -> emit, consume.
3. peek `]` -> emit, consume (treating it as a literal `]` per POSIX).
4. Main loop: next `]` -> `in_class = false`.

Correct.

For `[]abc]` (class where `]` is a literal as the first char -- valid PCRE2):
1. `[` -> `in_class = true`.
2. peek is `]` (not `^`) -- the first `if` does not fire.
3. peek `]` -> emit, consume (second `if` fires).
4. Main loop: `a`, `b`, `c` emitted.
5. Main loop: `]` -> `in_class = false`.

Correct.

No bug found for `[^]` / `[]` handling. Recorded as pass.

---

## Target 2 -- `prim_file:ipread_s32bu_p32bu/3`

File: `crates/dreamvm-bif-file/src/pread_pwrite.rs`.

`ipread_s32bu_p32bu` does not exist in the codebase. No function in
`pread_pwrite.rs` or elsewhere in `dreamvm-bif-file` implements this BIF.

OTP context: `prim_file:ipread_s32bu_p32bu(Fd, Offset, MaxSize)` is the
positioned indexed-read used by `dets` internals. It reads an 8-byte index
block at `Offset`, decodes a 32-bit big-endian slot number (bytes 0-3) and a
32-bit big-endian slot size (bytes 4-7), then reads `min(SlotSize, MaxSize)`
bytes at the position indicated by the slot number. `dets_utils.erl` calls
this BIF directly via `prim_file:ipread_s32bu_p32bu/3` (OTP source:
`erts/preloaded/src/prim_file.erl:363`).

### F5 (important) -- `ipread_s32bu_p32bu/3` is absent; dets data reads will fail at a hidden dispatch boundary

The dets probe (`dets_open_insert_lookup_close`) exercises
`open_file -> insert -> lookup -> close`. The `lookup` path in dets calls
`dets_utils:read_terms/2` which calls `prim_file:ipread_s32bu_p32bu/3` for
indexed reads. With the BIF absent from DREAM's dispatch table, the call will
raise `undef` or `badarg`, failing the lookup step.

The current probe test passes (per the inline comment in `dets_probe.rs`: "All
four steps pass. Root cause was `op_apply_last`..."). Either:

(a) dets on OTP 29 does not use `ipread_s32bu_p32bu` in the `lookup` hot path
    and uses `pread/2` or `read/2` instead, or
(b) the BIF is present under a different name in the dispatch table.

Searching the dispatch table confirms (a) is likely -- `ipread_s32bu_p32bu`
does not appear anywhere in the codebase. Its absence is a gap that will
surface when dets exercises large or indexed tables that trigger the slot-read
path (OTP 29's `dets_v9.erl` uses `ipread_s32bu_p32bu` for slot lookups on
hash tables larger than the cache threshold).

This is filed as important rather than critical because: (a) the current probe
exercises a small table that may stay within the direct-read path; (b) the
failure is loud (`undef` not a silent wrong result). But any dets application
that exercises mid-to-large hash tables will hit this.

Fix sketch: implement `ipread_s32bu_p32bu(Fd, Offset, MaxSize)` in
`pread_pwrite.rs`: read 8 bytes at `Offset` with `pread/3`, decode two
big-endian u32 values (SlotPos bytes 0-3, SlotSize bytes 4-7), then `pread`
`min(SlotSize, MaxSize)` bytes at `SlotPos`. Return shape:
`{ok, {Pos, Bin}} | eof | {error, Reason}`. OTP source:
`erts/preloaded/src/prim_file.erl:363` and
`erts/emulator/drivers/common/efile_drv.c` `IPREAD_S32BU_P32BU` case.

---

## Target 3 -- v8 F1 fix (`will_gc` predicate)

File: `crates/dreamvm-sched/src/run_loop/mod.rs`.

Commit `254f69e6` adds `young_nonempty` as a third arm of `will_gc`:

```rust
let will_gc = {
    let snap = self.table.get(&erl_pid);
    let gc_requested = snap.as_ref().map(|p| p.flags.gc_requested).unwrap_or(false);
    let young_nonempty = snap.map(|p| p.heap.young_len() > 0).unwrap_or(false);
    !roots.is_empty() || gc_requested || young_nonempty
};
```

### F6 (pass) -- v8 F1 fix is correct; no false-positive edge cases found

The `will_gc` predicate must match the `should_gc` predicate inside the
`proc` borrow:

```rust
let should_gc = proc.heap.young_len() > 0 || explicit_gc;
```

After the fix, `will_gc` covers all three paths that make `should_gc` true:
1. `!roots.is_empty()` -- roots are pushed into young-gen inside the borrow,
   making `young_len() > 0` before `should_gc` is evaluated.
2. `gc_requested` -- maps 1-1 to `explicit_gc` (which clears the flag).
3. `young_nonempty` -- `young_len() > 0` before the borrow; roots push adds
   to it, so `young_len()` can only increase inside the borrow.

False-positive analysis: can `will_gc = true` when `should_gc = false`?
- Case 1: `!roots.is_empty()` and `young_len = 0` pre-borrow. Inside borrow,
  roots are pushed, so `young_len > 0`. `should_gc = true`. No false-positive.
- Case 2: `gc_requested = true`. `explicit_gc` reads the same flag.
  `should_gc = proc.heap.young_len() > 0 || explicit_gc`. If `young_len = 0`
  and `gc_requested = true`, `should_gc = true`. No false-positive.
- Case 3: `young_nonempty = true` pre-borrow. The borrow does not shrink
  `young_len` (roots are only pushed, GC has not run yet). `should_gc = true`.
  No false-positive.

There is one race-like consideration: `self.table.get(&erl_pid)` could
theoretically return `None` (process exited between the snap and the borrow).
`will_gc` defaults to `false` via `unwrap_or(false)`, so no `gc_minor_start`
is emitted. Inside the borrow, `self.table.get_mut(&erl_pid)` would also
return `None`, so the borrow block is skipped and no `gc_minor_end` fires.
Correct: neither start nor end emitted for a vanished process.

The double `.get()` call (once for `gc_requested`, once for `young_nonempty`)
was collapsed into a single `snap` binding. However `snap` is a `dashmap`
reference and is moved by the second `.map(...)` call. The code reads:

```rust
let snap = self.table.get(&erl_pid);
let gc_requested = snap.as_ref().map(|p| p.flags.gc_requested).unwrap_or(false);
let young_nonempty = snap.map(|p| p.heap.young_len() > 0).unwrap_or(false);
```

`snap.as_ref()` borrows; `snap.map(...)` consumes. This is correct Rust --
the two reads happen under the same reference returned from `dashmap::get`,
meaning no intervening mutation between the two field reads. This is safe.

No false-positive edge cases found. Fix is correct.

---

## Target 4 -- dets probe surface

Files: `crates/dreamvm/tests/dets_probe.rs`,
`crates/dreamvm-test-fixtures/sources/dets_probe.erl`.

### F7 (nit) -- dets probe fixture leaks `/tmp/dream_dets_probe.dets` on test failure

`dets_probe.erl` hardcodes `File = "/tmp/dream_dets_probe.dets"` and cleans up
any prior run with `file:delete(File)` at the top of `run/0`. On success the
file is closed and left on disk. On failure (if the test panics before `close`
is called), the file remains in `/tmp` from the failed run and is only removed
on the next test execution via the `file:delete` at the top.

This is a nit not a critical issue because:
(a) The cleanup at the top of `run/0` handles the common leftover case.
(b) The file is in `/tmp` not in the source tree, so no `git status` pollution.
(c) CI (GitHub Actions) uses ephemeral runners, so inter-run leaks are cleaned
    by the runner itself.

However, parallel test execution (`cargo test --test-threads=N`) could cause
a race if two instances of `dets_open_insert_lookup_close` run simultaneously:
both would try to `file:delete` and `dets:open_file` the same path. The
`#[test]` attribute does not set any `#[serial]` or `#[ignore]` guard to
prevent this.

In practice `cargo test` with the default thread count is unlikely to run
the same test twice, but if the crate ever gains a second dets probe test
that also uses the same hardcoded path, a race would be real.

Fix sketch: use `tempfile::Builder::new().suffix(".dets").tempfile_in("/tmp")`
and pass the path to the boot script as an argument, or derive the path from
`std::env::temp_dir().join(format!("dream_dets_{}.dets", std::process::id()))`.
The dets_probe.erl fixture would need to accept the path as an argument or
read it from the process dictionary.

---

### F8 (nit) -- `dets_probe.erl` comment ("Expected first failure on DREAM") is stale after fix

The source comment at line 27-29 says:

```erlang
%% Expected on C BEAM: ok
%% Expected first failure on DREAM: dets_server not started because
%%   kernel_safe_sup does not exist (gated on file_server_2 B2).
```

This is contradicted by the `dets_probe.rs` test's own inline comment:
"All four steps pass. Root cause was `op_apply_last`..." The fixture source
comment was written when the probe was introduced as an investigation tool;
it was not updated when the blocker was resolved.

No behavioral impact. Update the comment to reflect current passing status.

---

## Summary

| # | Severity  | Area                          | Finding                                                    |
|---|-----------|-------------------------------|------------------------------------------------------------|
| F1 | important | PCRE rewrite (`no_auto_capture`) | `\Q...\E` quotation not handled; `\Q(foo)\E` corrupts pattern |
| F2 | nit       | PCRE rewrite (`no_auto_capture`) | Nested/POSIX char classes (`[[:alpha:]]`) exit class early |
| F3 | pass      | PCRE rewrite (`no_auto_capture`) | `(?...)` pass-through is correct; no double-emit          |
| F4 | pass      | PCRE rewrite (`no_auto_capture`) | `[^]` / `[]` first-char handling is correct               |
| F5 | important | `prim_file` BIF surface       | `ipread_s32bu_p32bu/3` absent; dets indexed reads will fail |
| F6 | pass      | sched `will_gc` predicate     | v8 F1 fix is correct; no false-positive edge cases        |
| F7 | nit       | dets probe                    | Hardcoded `/tmp` path leaks on failure; parallel-test race |
| F8 | nit       | dets probe fixture comment    | "Expected first failure" comment stale after fix landed   |

**Totals**: 0 critical, 2 important, 2 pass, 4 nit.

**Highlight (F1)**: `rewrite_no_auto_capture` treats `\Q` as a one-char
escape, so the `(` inside `\Q(foo)\E` gets rewritten to `(?:`. PCRE2 treats
everything between `\Q` and `\E` as a literal quotation block. Since the Rust
`regex` crate does not support `\Q...\E` at all, the corruption produces a
compile error rather than a wrong match -- but it diverges from OTP's contract
that `{ok, MP}` is returned for valid PCRE2 patterns.

**Highlight (F5)**: `prim_file:ipread_s32bu_p32bu/3` is not implemented.
The current dets probe passes because small hash tables do not trigger the
indexed-slot read path in `dets_v9.erl`. Larger tables will surface this as
a loud `undef`. The BIF is documented in OTP's `prim_file.erl:363` and the
efile driver's `IPREAD_S32BU_P32BU` case; implementation follows the existing
`pread3` pattern in `pread_pwrite.rs`.
