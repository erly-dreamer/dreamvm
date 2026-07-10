# Recursion-admission W3b: never-returning call-out + is_tuple/test_arity Y-src, 2026-07-11

Lane JR, increments 3 + 4 of the consolidated compiler.rs residuals (#61). Two
admission widenings that close the W3 corpus predictions, plus the corpus
measurement that reprioritised them.

## Part 1 -- never-returning cross-module call-out (erlang:error/1, nif_error/1)

The corpus doc (`admission-corpus-sizing-2026-07-10.md`) and the W3a run doc
(`admission-w3-2026-07-11.md`, part b) flagged this as a deferred follow-on: a
`call_ext` / `call_ext_only` to `erlang:error/1` or `erlang:nif_error/1` is a
single-shot call-out that can ONLY raise, so it need not block native admission.

### Lowering

`is_never_returning_error_call` recognises the pair. The call lowers to an
UNCONDITIONAL jump to the deopt/unwind block -- no shim call, no lattice flush,
the same convention every fixnum-guard-miss deopt already uses. The interpreter
re-runs the faulting op (leaf mode: from the entry args; recursion mode: from the
unwind resume-ip = the error call itself) and raises the exact OTP exception,
while the function's HOT recursive path runs native. Three wiring points beyond
the predicate + gate:

- exempted from the `head_has_ext` ext-caller trigger (so a function whose only
  cross-module call is the error tail takes the leaf/recursion path, not
  `plan_ext_caller` which would reject it);
- admitted in `unsupported_name` (returns `None`);
- marked a `recursion_terminates_block` terminator (like `raise`) so the
  depth-join check does not spuriously reject the dead code after a base-clause
  error tail.

No error box is allocated on the JIT side (unlike an unguarded `shim_bif1`),
so there is no leak on the cold error path.

### Corpus unlock (static model, measured)

`admission_corpus_analyze.escript` updated to admit the two error BIFs; re-run
over the 8-app OTP-29.0.1 corpus (stdlib, kernel, compiler, ssl, public_key,
syntax_tools, parsetools, runtime_tools):

| metric | pre-W3b | post-W3b |
|--------|--------:|---------:|
| accepted body-recursive (newly_accepted) | 353 | **768** |
| rejected | 5,394 | 4,969 |

**+415 newly-accepted body-recursive functions (353 -> 768)** -- well above the
corpus doc's ~170 estimate. This is the large class of compiler-generated
list-comprehension (`-lc$`) and `fun` helpers whose sole cross-module call is a
cold `erlang:error(bad_generator)`-style tail.

### Correctness

`jit_error_tail` fixture (`tests/w3b_error_tail`), all now admit + are
byte-identical to the interpreter:
- `sum_pos/1` -- body recursion with an `erlang:error(badarg)` tail clause;
  success path matches, error path (a non-positive element) raises in both.
- `prod/1` -- body recursion with an `erlang:nif_error(...)` base clause; same.
- `lc_double/1` -- a real list comprehension whose generated `-lc$` helper
  carries the `erlang:error({bad_generator, _})` tail (the exact unlock shape);
  the differential validates it end-to-end.

Real-module validation: the full `dreamvm` integration suite (539 tests, real
OTP modules through the JIT under `unsafe-jit`) is green with the +415 admission
active -- no mis-compiled newly-admitted function.

## Part 2 -- is_tuple / test_arity on a Y-register src

The W3a shortfall (189 predicted vs 180 achieved) was attributed to functions
co-blocked by `is_tuple` / `test_arity` on a Y operand (the `keywalk` shape: a
Y-saved tuple guard-tested after a call). This admits that Y src -- the type-test
analog of the W3a `get_tuple_element` Y-src admission.

Both shims (`shim_is_tuple`, `shim_test_arity`) already decode a Y slot via
`decode_operand`, so the change is an encoder swap (`encode_cmp_operand` ->
`encode_process_operand`, byte-identical for X / literal operands) plus opening
the two admission gates. `keywalk/1` added to the `jit_ytuple` fixture
(`is_tuple {y}` + `test_arity {y}` + a W3a `get_tuple_element {y}`) admits and
matches the interpreter (`tests/w3_ytuple`).

### Corpus: NO net unlock (honest)

Re-running the analyzer with is_tuple/test_arity Y admitted leaves
newly_accepted UNCHANGED at 353 (measured pre and post in isolation). Every
yreg-blocked body-recursive function in the 8-app corpus is ALSO blocked by
other opcodes (callout / ext_call / trim / ...), so removing the
is_tuple/test_arity-Y blocker frees none of them. This is a
correctness/completeness win (the `keywalk` guard shape now runs native, and it
completes the W3a tuple-Y story -- a Y-saved tuple whose destructure guard
previously deopted), NOT a corpus-count win. The "~9 co-blocked" the W3a doc
named are multi-blocked, not sole-blocked.

## No-regression on already-admitted rows

Both parts only ADD admission arms / a lowering branch reached exclusively for
the newly-admitted shapes; for `fib` / `sieve` / `mutual` (which contain neither
an `erlang:error` tail nor an is_tuple/test_arity on a Y operand) the generated
code is byte-identical by construction. The type-test encoder swap is
byte-identical for X/literal operands (the only operands the still-gated type
tests receive), and the error-call branch is only entered for the two error
BIFs. Confirmed transitively by the green `dreamvm` integration suite (which
exercises `fib`/`sieve`-shaped compiled code end-to-end).

## Commits (branch agent-slot-3, not pushed)

1. `perf(jit): recursion-admission W3b -- never-returning error call-out + is_tuple/test_arity Y-src`
