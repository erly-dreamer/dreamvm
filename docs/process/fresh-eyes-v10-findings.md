# Fresh-eyes v10 review -- findings

Date: 2026-06-07. Worktree: `agent-slot-3` (`.claude/agent-pool/slot-3`),
base SHA `9f615b4e`.

Scope: 4 commits since v9 (`9f615b4e..HEAD`):

- `73ca3cb1` -- bif-erlang(prim_tty): wire Phase 2 terminfo NIFs
- `a9854b45` -- fix(etf): binary_to_term ignores trailing bytes; add dets foldl/traverse/select/match_object
- `9a8739f4` -- fix(bif-erlang): abort_pending_connection must return boolean, not ok
- `5b3ef599` -- fix(re): v9 F1+F2 -- \Q...\E quotation pass-through and POSIX class depth counter

Read-only review -- no source files modified. One commit at end for this
document. Severity ladder: **critical** (correctness bug on real OTP fixtures
or production-equivalent path), **important** (latent OTP-divergence or
perf/wedge hazard reachable from production code), **nit** (smell,
documentation gap, low-impact divergence).

Areas scrutinized per brief:
1. terminfo NIFs (`crates/dreamvm-bif-erlang/src/prim_tty.rs`)
2. ETF trailing-bytes fix (`crates/dreamvm-etf/src/codec.rs`)
3. `abort_pending_connection` boolean fix (`crates/dreamvm-bif-erlang/src/erts_internal.rs`)
4. PCRE `\Q\E` + POSIX depth fixes (`crates/dreamvm-bif-erlang/src/re.rs`)

---

## Target 1 -- terminfo NIFs (`prim_tty.rs`)

File: `crates/dreamvm-bif-erlang/src/prim_tty.rs`.

### F1 (nit) -- `fd_in()` match has two identical arms; dead code

`ShellState::fd_in()` (line 184-189):

```rust
fn fd_in(&self) -> BorrowedFd<'static> {
    match self.fd_in {
        0 => rustix::stdio::stdin(),
        _ => rustix::stdio::stdin(), // identical to the 0 arm
    }
}
```

Both arms return `stdin()`. The match is effectively `_ => rustix::stdio::stdin()`.
This is not a bug -- the comment explains Phase 1 only handles stdio fds and
that non-standard fds fall back to stdin defensively -- but the dead `0 =>` arm
will likely trigger a Clippy `match_same_arms` lint and misleads readers who
expect `_ =>` to differ from the explicit arm.

Fix sketch: collapse to `fn fd_in(&self) -> BorrowedFd<'static> { rustix::stdio::stdin() }`
and update the comment explaining why non-stdin fds are not yet supported.

---

### F2 (nit) -- `tigetnum/tigetflag/tigetstr` NIFs silently succeed before `setupterm_nif` is called

`tigetnum_nif`, `tigetflag_nif`, and `tigetstr_nif` all branch on:

```rust
TERMINFO_DB.get().and_then(Option::as_ref)
```

If `TERMINFO_DB` has never been initialized (i.e., `setupterm_nif` was never
called), `OnceLock::get()` returns `None`, so all three NIFs behave as if
terminfo is unavailable:

- `tigetnum_nif` returns `{error, undefined}`
- `tigetflag_nif` returns `false`
- `tigetstr_nif` returns `false`

OTP's `prim_tty.erl` always calls `setupterm()` at line 240 before any
capability query (line 337 and 344), so the boot path is correct. However, a
hypothetical direct call to `tigetnum_nif` without a prior `setupterm_nif` call
silently returns "not found" rather than signalling "not initialized". This
matches ncurses' own contract (calling `tigetnum` before `setupterm` returns
-2 / "not a terminal capability"), so the behavior is OTP-compatible even if
not explicitly documented.

No code fix needed. Documented for auditability.

---

### F3 (nit) -- `tputs_nif` truncates i64 parameters to i32 without range check

`tputs_nif` at line 1115:

```rust
params[slot] = Parameter::Number(n as i32);
```

`n` is an `i64` extracted from `Repr::Int`. The `as i32` cast silently truncates
values outside `i32::MIN..=i32::MAX`. For terminfo parameters (screen row/column
coordinates) this is benign in practice -- all real `tparm` parameters are small
positive integers. However, OTP's `tputs_nif` calls `tparm` whose ABI accepts
`long` (64-bit on Linux), so oversized inputs that OTP would handle correctly
become silently wrong in DREAM.

The error path (`slot >= 9`) correctly raises `badarg` for too many parameters.
The overflow is a secondary gap reachable only with intentionally pathological
inputs.

Fix sketch: add a range guard: `if n < i32::MIN as i64 || n > i32::MAX as i64 { return Err(badarg()); }` before the cast.

---

### F4 (nit) -- `tty_init_raw_on_non_tty_returns_enotsup` test leaks a raw fd

In the test at line 1718-1723:

```rust
let dev_null_fd = std::fs::OpenOptions::new()
    .write(true)
    .open("/dev/null")
    .expect("open /dev/null");
let fd = std::os::fd::IntoRawFd::into_raw_fd(dev_null_fd);
let state = ShellState::new(fd, fd);
```

`into_raw_fd` transfers ownership out of the `File` (prevents `File::drop` from
closing the fd). `ShellState` stores the raw integer `fd` but never closes it on
drop (the drop logic calls `tcsetattr` on a rustix stdio borrow, not on `fd`).
The descriptor is leaked for the lifetime of the test binary.

In CI this is harmless (ephemeral runner). In a test environment with repeated
runs or many parallel tests it contributes to fd exhaustion. Cleanup would
require either wrapping the fd in an `OwnedFd` that `ShellState` holds, or
closing explicitly at the end of the test.

---

### F5 (nit) -- Module doc comment references `decode_with_prefix` (now replaced)

The module-level comment for `prim_tty.rs` is unrelated, but the `codec.rs`
module doc at line 4 still says:

```
These wrap the [`crate::conv`] conversion with erly-etf's
`encode_with_prefix` / `decode_with_prefix`
```

After the trailing-bytes fix, `binary_to_term` and `binary_to_term_with_opts`
both call the new private `decode_one_term_from_prefix` (which uses `decode_term`
internally), not `decode_with_prefix`. The module doc is stale.

*(Filed here for cross-target completeness; the actual location is `codec.rs`.)*

---

### F6 (pass) -- OnceLock initialization for TERMINFO_DB is race-free

`TERMINFO_DB.get_or_init(|| terminfo::Database::from_env().ok())` is an
atomic-init operation. Concurrent calls from multiple scheduler threads (in a
future multi-scheduler DREAM) would have the second caller observe the already-
initialized value without re-running the closure. The `None` branch is correctly
stored: a failing `from_env()` populates the lock with `Some(None)` (i.e.,
`OnceLock<Option<Database>>` contains `Some(None)`), which subsequent calls
observe as "terminfo not available" without re-attempting the load. Correct.

---

### F7 (pass) -- TERM unset path is handled correctly

`terminfo::Database::from_env()` reads the `TERM` environment variable. When
`TERM` is unset, `from_env()` returns `Err(...)`, which `.ok()` converts to
`None`. `setupterm_nif` then stores `None` in `TERMINFO_DB` and returns
`{error, {no_term, <<"setupterm">>}}`. OTP's `prim_tty.erl:240` checks
`setupterm() =:= ok` and sets `have_termcap = false` on mismatch.
The downstream `init_term/1` clause at line 335 gates on
`State#state.have_termcap orelse error(enotsup)`, so the boot path gracefully
degrades when `TERM` is unset. No bug.

---

### F8 (pass) -- cap-name aliases for "co" and "xn" are correct

`tigetnum_nif` calls `TERMINFO_DB.get().and_then(Option::as_ref)` and passes
the cap name directly to `db.raw(cap)`. The `terminfo` crate's `raw()` method
consults a generated `ALIASES` phf map before looking up in the parsed terminfo
entries. Confirmed: `"co"` -> `"columns"` and `"xn"` -> `"eat_newline_glitch"`
are both present in the ALIASES table (verified from the crate's build output).

OTP's `prim_tty.erl` calls `tigetnum("co")` and `tigetflag("xn")` (two-letter
termcap short names). DREAM correctly resolves them to the long terminfo names
stored in the compiled binary entry. The test assertion
`assert_eq!(inner, &Term(Repr::Int(80)))` for `"co"` against the xterm-256color
database is valid.

---

## Target 2 -- ETF trailing-bytes fix (`codec.rs`)

File: `crates/dreamvm-etf/src/codec.rs`.

### F9 (pass) -- version byte check is preserved; only trailing bytes are relaxed

`decode_one_term_from_prefix` (line 567-579):

```rust
if bytes[0] != VERSION_BYTE {
    return Err(EtfError::Decode(erly_etf::DecodeError::BadVersionByte(bytes[0])));
}
let (etf, _trailing) = decode_term(&bytes[1..]).map_err(EtfError::Decode)?;
```

The version byte (`131`) is still checked first. A missing or wrong version byte
is still a hard error, matching OTP. Only trailing bytes after a successfully-
decoded term are silently discarded. The `malformed_bytes_error` test at line 812
covers `[130, 97, 1]` (wrong version byte -> error) and `[131, 97]` (truncated
SMALL_INTEGER_EXT -> error). Both cases remain errors. No regression.

---

### F10 (nit) -- module doc references `decode_with_prefix` after it was replaced

See F5 above. The module-level comment (line 4) still mentions
`decode_with_prefix`, but the actual call site now uses `decode_term` from
`erly_etf`. The doc should read "`decode_term`" (the term-only decoder that
returns `(etf, remaining_bytes)` without enforcing no-trailing-bytes).

Fix sketch: update line 4 to: "...erly-etf's `encode_with_prefix` / `decode_term`".

---

### F11 (nit) -- `check_depth` is a conservative over-approximation; may reject wide-container payloads

The doc comment at line 667-672 states this explicitly:

> This is a conservative upper-bound check: it counts every container open, not
> just the deepest path, so it may reject payloads whose actual deepest path is
> within the limit when the payload has many wide containers at the same level.

The comment is accurate. For a flat map with 300 keys at depth 1 (and
`max_depth = 2`), the depth counter would reach 2 on the first value and pass.
But if each key/value pair is itself a tuple, the algorithm increments depth
for each tuple within the loop. The critical point: `depth_stack.len() as u32`
is the depth of the currently-active container nesting, not a global maximum.
The algorithm correctly tracks depth via push/pop rather than a monotonically
increasing counter.

Actually the implementation is correct, not over-approximating for deep-uniform
inputs. The caveat in the doc (about wide containers) is a degenerate case that
would require many containers at the same depth with nested containers among
their children. In practice the check is sound for its stated purpose
(preventing C-stack overflow in the actual decoder).

No fix needed. Filed for traceability.

---

## Target 3 -- `abort_pending_connection` boolean fix (`erts_internal.rs`)

File: `crates/dreamvm-bif-erlang/src/erts_internal.rs`.

### F12 (pass) -- boolean return is correct; OTP caller contract satisfied

OTP `net_kernel.erl:1885`:

```erlang
case erts_internal:abort_pending_connection(Node, CID) of
    false -> ...;   %% raced to connected
    true  -> ...    %% abort succeeded
end
```

The previous stub returned `ok` which raised `{case_clause, ok}` and crashed
`net_kernel`. The fix returns `atom_true()`. For DREAM's v0.6 stub (no dist
state machine), always returning `true` ("abort succeeded") is the correct
semantic: no connection can have raced to the `up` state without a real dist
entry. All callers that receive `true` proceed to cleanup, which is safe.

The two new tests (`abort_pending_connection_returns_true` and
`abort_pending_connection_any_args_returns_true`) cover both the basic call and
the real-shaped conn_id tuple form. The sweep table comment at line 129 is also
updated to document the correct return spec. Pass.

---

### F13 (nit) -- `erts_internal.rs` sweep table has duplicate and stale entries

The MISSING section (lines 99-140) contains entries that are now WIRED (e.g.,
`erts_internal:garbage_collect/1` at line 103 says "WIRED (crate::process)" yet
it appears in the MISSING section header). This is consistent with the pattern
of leaving old MISSING entries in place when their status changed. Not a code
bug but a doc maintenance debt.

---

## Target 4 -- PCRE `\Q\E` + POSIX depth fixes (`re.rs`)

File: `crates/dreamvm-bif-erlang/src/re.rs`.

### F14 (pass) -- v9 F1 fix correctly handles `\Q...\E` quotation blocks

The new `\Q...\E` arm in `rewrite_no_auto_capture` (line 350-361):

```rust
if chars.peek() == Some(&'Q') {
    chars.next(); // consume 'Q'
    loop {
        match chars.next() {
            None => break,
            Some('\\') if chars.peek() == Some(&'E') => {
                chars.next(); // consume 'E'
                break;
            }
            Some(c) => escape_regex_meta(c, &mut out),
        }
    }
}
```

The v9 F1 finding was that `\Q(foo)\E` had `(` rewritten to `(?:`. The fix
detects `\Q`, enters a sub-loop, and emits each character via `escape_regex_meta`
(which escapes regex metacharacters). The eight new tests cover: plain literal
span, parens not rewritten, bracket escaped, unterminated span, `\Q\E` then group,
integration compile, POSIX class depth, and bracket-inside-class integration.
All tests are well-targeted to the specific failure modes.

---

### F15 (pass) -- nested `\Q\\E\E` is parsed correctly

The brief asked about correctness under nested escapes inside `\Q\E` spans,
specifically `\Q\\E\E`:

Input characters: `\`, `Q`, `\`, `\`, `E`, `\`, `E`

Trace through the fix:
1. See `\` -> peek `Q` -> enter `\Q` loop.
2. Loop iteration 1: `chars.next()` = `\`; peek = `\`, not `E` -> arm
   `Some('\\') if chars.peek() == Some(&'E')` does NOT fire.
3. Falls through to `Some(c)` where `c = '\'` -> `escape_regex_meta('\\', out)`
   emits `\\`.
4. Loop iteration 2: `chars.next()` = `\`; peek = `E` -> arm fires: consume `E`,
   break.
5. Back in main loop: see `\`, peek `E` -> regular escape arm: emit `\E`.

Result: `\\` followed by `\E`. In the Rust `regex` crate, `\\` is a literal
backslash, and `\E` is a literal `E` (unrecognized simple escape treated as the
literal character). The PCRE2 interpretation of `\Q\\E\E`: the quotation spans
from `\Q` to the first `\E` (at positions 3-5 of the input); inside the span is
`\\` (one literal backslash). Then `\E` outside the span is a no-op escape for
`E`. So the overall result matches a literal backslash followed by `E`. DREAM's
output `\\` + `\E` in regex syntax matches exactly that. Correct.

---

### F16 (pass) -- v9 F2 fix correctly tracks POSIX class depth

The `in_class: bool` -> `class_depth: usize` change (line 341) fixes the
premature-exit issue for `[[:alpha:]]` (inner `]` after `alpha:` no longer
terminates the outer class). The increment/decrement logic:

- `'[' if class_depth == 0 =>`: sets `class_depth = 1`, handles `[^` and `[]` lookaheads.
- `'[' if class_depth > 0 =>`: increments `class_depth` (nested `[` inside a class).
- `']' if class_depth > 0 =>`: decrements `class_depth`.

For `[[:alpha:]]`:
1. First `[` -> `class_depth = 1`.
2. Second `[` (inside class) -> `class_depth = 2`.
3. First `]` (after `alpha:`) -> `class_depth = 1`.
4. Second `]` -> `class_depth = 0`.

`(x)` after the outer `]` is now correctly inside `class_depth = 0` and gets
rewritten to `(?:x)`. Correct.

The test `rewrite_no_auto_capture_posix_class_depth` at line 1795 verifies this
exact pattern. Pass.

---

### F17 (nit) -- `escape_regex_meta` includes `&` and `~` which are not regex metacharacters

`escape_regex_meta` (line 326) escapes:

```rust
'.' | '+' | '*' | '?' | '(' | ')' | '|' | '[' | ']' | '{' | '}' | '^' | '$' | '#' | '&'
| '~' | '\\'
```

The Rust `regex` crate's metacharacter set does not include `&` or `~`. These
are ordinary literal characters that need no escaping. Unnecessarily escaping
them produces `\&` and `\~` which the `regex` engine treats as the literal
characters `&` and `~` (unrecognized single-char escapes are treated as their
literal values), so behavior is correct -- just slightly over-escaped.

This is a nit: the extra escapes are harmless (no wrong matches, no compile
errors) but they add noise to the generated pattern string and could confuse
readers comparing to the `regex` crate's documented metacharacter set.

Fix sketch: remove `'&' | '~'` from the match arm.

---

### F18 (nit) -- `\Q...\E` inside a character class context: `class_depth` not updated during scan

Inside `rewrite_no_auto_capture`, the `\Q...\E` sub-loop at line 352-361 emits
characters via `escape_regex_meta` but does NOT update `class_depth`. If a `[`
or `]` appears inside a `\Q...\E` span that itself appears inside a character
class, the depth counter is not incremented/decremented. However, this is
correct behavior:

- `escape_regex_meta` escapes `[` as `\[` and `]` as `\]`.
- The emitted `\[` and `\]` are literal characters inside the class (not
  class-open/close delimiters).
- The outer class remains open and `class_depth` stays at its prior value.

The implicit invariant holds: `escape_regex_meta` converts any bracket inside
`\Q...\E` to its escaped form, so the emitted output never introduces an
unmatched class delimiter that would confuse `class_depth` tracking after the
sub-loop exits. Pass with note.

---

## Summary

| #   | Severity  | Area                      | Finding                                                         |
|-----|-----------|---------------------------|-----------------------------------------------------------------|
| F1  | nit       | prim_tty `fd_in()`        | Match has two identical arms; dead `0 =>` branch               |
| F2  | nit       | prim_tty terminfo NIFs    | Calling capability NIFs before `setupterm_nif` silently works  |
| F3  | nit       | prim_tty `tputs_nif`      | `n as i32` truncates i64 params without range check            |
| F4  | nit       | prim_tty test             | `tty_init_raw_on_non_tty` test leaks raw fd from `/dev/null`   |
| F5  | nit       | ETF codec.rs module doc   | Module doc references `decode_with_prefix` (now `decode_term`) |
| F6  | pass      | prim_tty OnceLock         | TERMINFO_DB initialization is race-free                        |
| F7  | pass      | prim_tty TERM unset       | Unset TERM -> `{error, {no_term, _}}` -> graceful degradation  |
| F8  | pass      | prim_tty cap aliases      | "co" and "xn" resolve correctly via ALIASES table              |
| F9  | pass      | ETF version byte          | Version byte check preserved; only trailing bytes relaxed      |
| F10 | nit       | ETF codec.rs module doc   | Same stale `decode_with_prefix` reference (see F5)             |
| F11 | nit       | ETF `check_depth`         | Doc caveat about over-approximation is accurate but misleading |
| F12 | pass      | erts_internal abort conn  | `true` return is correct; net_kernel case-clause satisfied     |
| F13 | nit       | erts_internal sweep table | Duplicate/stale entries in MISSING section (doc debt)          |
| F14 | pass      | re.rs v9 F1 fix           | `\Q...\E` sub-loop correctly handles quotation blocks          |
| F15 | pass      | re.rs nested `\Q\\E\E`    | Nested backslash inside `\Q\E` parses correctly                |
| F16 | pass      | re.rs v9 F2 fix           | `class_depth: usize` correctly tracks POSIX class nesting      |
| F17 | nit       | re.rs `escape_regex_meta` | `&` and `~` are not regex metacharacters; over-escaped         |
| F18 | pass      | re.rs `\Q\E` in class     | class_depth not updated in `\Q` span; behavior is correct      |

**Totals**: 0 critical, 0 important, 7 pass, 7 nit (F5 and F10 are the same issue counted once in practice).

**Highlights**:

- The four v10 fixes (terminfo NIFs, ETF trailing bytes, `abort_pending_connection`
  boolean, PCRE `\Q\E` + POSIX depth) are all correct. No critical or important
  issues found in any of them.

- The highest-value nit is **F3** (`tputs_nif` `n as i32` truncation): the only
  path where a correctly-written OTP program could get a wrong result from DREAM
  rather than an error or a match. Fix is a one-liner range guard.

- **F1** (`fd_in()` dead arm) and **F17** (`escape_regex_meta` over-escaping)
  are cosmetic but worth cleaning up before the code ages further.

- **F5/F10** (stale `decode_with_prefix` in module doc) should be fixed in the
  same pass that touches `codec.rs` next.
