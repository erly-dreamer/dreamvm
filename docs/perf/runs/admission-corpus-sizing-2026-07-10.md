# Admission-generalization corpus sizing (task #31, measure-only)

Static model of DREAM's JIT **native-recursion admission** (post lane-S
widening, `sieve-native-recursion-2026-07-10.md`) applied to real OTP-29.0.1
`.beam` code. Answers: what fraction of recursive OTP code does recursion mode
accept today, and which reject reason, if lifted next, unlocks the most. No VM
code changed; no DREAM execution -- the corpus is read with OTP's own
`beam_disasm` and classified against a faithful static model of the admission
predicates in `crates/dreamvm-jit-cranelift/src/compiler.rs`.

## TL;DR

- **Recursion mode accepts ~3.6% of body-recursive OTP functions today** (209 of
  5,783). Lane S's widening took that from 36 to 209 (a 5.8x jump), but the
  absolute fraction stays small.
- **Every one of the 173 lane-S wins came from the Y-register increment (W1).**
  The non-member single-shot call-out increment (W2) admitted **zero** functions
  beyond sieve's exact shape in this 8-app corpus -- it is sieve-specific.
- **The SCC forward-closure cap (`RECURSION_SCC_MAX=8`) is the only blocker for
  0 functions.** Lifting it alone unlocks nothing; it always co-occurs with an
  opcode blocker.
- **Best next lever: finish the Y-register story** -- add Y-register support to
  `get_tuple_element` and `put_tuple2` (the tuple analogs of the list
  cons-widening lane S just shipped). That is the sole blocker for 189 functions
  and would nearly double the accepted set. `ext_call` nominally unlocks more
  (231) but 74% of those are compiler-generated helpers blocked only by a cold
  `erlang:error` tail.

## Corpus

OTP 29.0.1 (mise-pinned), 8 apps: `stdlib`, `kernel`, `compiler`, `ssl`,
`public_key`, `syntax_tools`, `parsetools`, `runtime_tools`.

| metric | value |
| --- | ---: |
| modules | 406 |
| functions (total) | 33,909 |
| recursive functions (self or same-module SCC) | 8,809 |
| -- body-recursive (recursion-mode target) | 5,783 |
| -- pure self-tail (S3b lever, orthogonal to lane S) | 3,026 |
| -- filter-rem shim heads | 0 |

"Recursive" = the function has a self-call or lives in a same-module SCC of size
> 1, over local `call`/`call_only`/`call_last` edges. **Body-recursive** = the
head sits on a non-tail `Call` cycle (self *or* mutual, e.g. fib) or a
multi-function tail cycle -- exactly the shapes recursion mode targets. **Pure
self-tail** loops (accumulator loops) are handled by the separate S3b leaf lever,
not recursion mode, so they are split out and not folded into the acceptance
buckets below.

## Acceptance table (body-recursive)

| bucket | count | % count | weight | % weight |
| --- | ---: | ---: | ---: | ---: |
| pre-widening accepted (X-only self/mutual, no call-outs) | 36 | 0.6% | 3,474 | 0.3% |
| **newly accepted by lane S** | 173 | 3.0% | 20,035 | 1.6% |
| rejected | 5,574 | 96.4% | 1,246,782 | 98.1% |

Weight = `ncode x hot_factor`, `hot_factor` = 8 for a BEAM-hot module
(collections / scan-parse / compiler passes -- see the list in
`corpus-analyze.escript`), else 1. It is a coarse hotness proxy, not profile
data; treat weight columns as directional.

**Lane S ~5.8x'd the accepted set (36 -> 209 = 3.6% of body-recursive, 2.4% of
all recursive functions).** All 173 additions are W1 (Y-register `get_list`
dest / `put_list` source); **W2 (non-member call-out) added 0** -- confirmed by
`uses_w1=true, uses_w2=false` on all 173 rows. This is the sharpest result: the
Y-register increment is doing all the corpus work; the call-out increment is a
sieve point-fix.

The 173 W1 wins are the "saved-head cons" recursion -- `[H | f(T)]` where `H` is
bound and spilled to a Y slot across the recursive call. Real examples:
`dict:append_bkt/3` and the other bucket ops, `ordsets:union/2` /
`intersection/2`, `orddict:store/3`, `base64:encode_list_to_string/3`,
`io_lib_format:chars/2`, `string:strip_right/2`, and a cluster of `beam_ssa*`
compiler passes (`used_args/1`, `init_xregs/1`, `collect_chains/2`, ...).

## Reject-reason histogram (5,574 rejected body-recursive)

A rejected function usually trips **several** admission constraints; the model
collects the full blocker set per function, so three views matter.

**Primary reason** (the "real obstacle" -- opcode blockers ranked above the
structural cap), by count:

| reason | count | % | reason | count | % |
| --- | ---: | ---: | --- | ---: | ---: |
| ext_call | 3,990 | 71.6% | err_terminal | 71 | 1.3% |
| exception | 480 | 8.6% | bit_syntax | 71 | 1.3% |
| fun_call | 240 | 4.3% | callonly_nonmember | 61 | 1.1% |
| yreg | 191 | 3.4% | update_record | 54 | 1.0% |
| trim | 147 | 2.6% | callout | 50 | 0.9% |
| receive_op | 117 | 2.1% | jump | 21 | 0.4% |
| cmp_op | 78 | 1.4% | other / bif0 | 3 | 0.1% |

**Blocker presence** (fraction of rejected functions that carry this blocker
*anywhere*), by count: `ext_call` 85.0%, `yreg` 79.4%, `callout` 63.6%,
`err_terminal` 51.1%, `trim` 48.2%, `scc_size` (cap) 48.0%, `callonly_nonmember`
45.0%, `jump` 36.4%, `callonly_yopen` 27.0%, `cmp_op` 17.5%. So cross-module
calls and disallowed Y-register positions are near-ubiquitous in recursive OTP
code, and most rejected functions are multiply-blocked.

**Marginal unlock** -- functions whose *only* blocker is this class, i.e. lifting
exactly this one constraint admits them (the number that actually matters):

| class | fns unlocked | weight |
| --- | ---: | ---: |
| **ext_call** | **231** | 27,231 |
| **yreg** | **189** | 21,802 |
| callonly_nonmember | 36 | 9,899 |
| cmp_op | 28 | 4,677 |
| bit_syntax | 11 | 711 |
| callout | 10 | 506 |
| jump | 8 | 545 |
| trim | 5 | 272 |
| fun_call | 4 | 529 |
| err_terminal / update_record / other | 7 | 1,926 |
| **scc_size (the cap)** | **0** | **0** |

### The cap does not gate anything on its own

The forward-closure cap `RECURSION_SCC_MAX=8` (applied to the forward-reachable
`call`/`call_only` closure from the head, *before* the true-SCC restriction, so
it counts one-way helper call-outs too) is present on 2,677 rejected functions
(48%), but is **the sole blocker on 0 of them**. Every cap-blocked function also
makes a cross-module call or hits a disallowed opcode -- a function big enough to
forward-reach 9+ locals always calls a BIF. Raising the cap is not a lever.

### What lifting `yreg` unlocks, precisely

Among the 189 `yreg`-only functions the blocking Y-positions are:

| Y-position | count |
| --- | ---: |
| `get_tuple_element` with a Y operand | 111 |
| `put_tuple2` with a Y operand | 81 |
| `swap` with a Y operand | 10 |
| get_hd / get_tl / select_val / put_map / is_eq_exact / put_list-Ydst | 8 |

These are the **tuple analogs of the list cons-widening lane S already did**:
destructuring a saved tuple (`get_tuple_element` reading/writing Y) and building
a tuple with a saved element (`put_tuple2` with a Y source). The exact same
"spill the Y slot to a scratch X immediately around the shim" mechanic
(`move_y_x` / `encode_process_operand`) that admitted `get_list`/`put_list`
Y-operands applies. (118 of the 189 are compiler-generated helpers, 71 are source
functions.)

## Top-20 hottest still-rejected body-recursive functions

All are large compiler / parser / evaluator dispatchers, and every one carries a
**broad** blocker set -- they are structurally outside recursion mode's reach no
matter which single class is lifted:

| weight | function | blockers |
| ---: | --- | --- |
| 17,200 | `erl_eval:expr/6` | bif0, bit_syntax, callonly_*, callout, cmp_op, err_terminal, exception, ext_call, fun_call, jump, scc_size, trim, yreg |
| 15,936 | `beam_ssa_codegen:cg_block/3` | bit_syntax, callonly_*, callout, cmp_op, err_terminal, jump, scc_size, trim, yreg |
| 10,656 | `v3_core:expr/2` | + exception, ext_call, update_record |
| 10,280 | `erl_pp:lexpr/3` | callonly_*, callout, cmp_op, err_terminal, ext_call, jump, scc_size, trim, yreg |
| 9,824 | `erl_expand_records:expr/2` | + update_record |
| 9,696 | `cerl_trees:mapfold/4` | err_terminal, ext_call, fun_call, trim, yreg |
| 9,656 | `erl_parse:yeccpars2_133/7` | callonly_nonmember, callout, err_terminal, ext_call, jump, scc_size, yreg |
| 9,544 | `erl_lint:expr/3` | (broad, incl. ext_call, update_record) |
| 8,616 | `cerl_trees:label/3` | callout, err_terminal, ext_call, jump, trim, yreg |
| 6,176 | `cerl:meta_1/2` | callonly_nonmember, callout, err_terminal, ext_call, jump, scc_size, trim, yreg |
| 5,944 | `erl_parse:yeccpars2_290/7` | callonly_nonmember, callout, err_terminal, ext_call, jump, scc_size, yreg |
| 5,904 | `beam_core_to_ssa:expr/3` | (broad) |
| 5,656 | `sys_core_fold:expr/3` | (broad, incl. pdict) |
| 5,536 | `v3_core:cexpr/3` | callout, err_terminal, ext_call, other, scc_size, trim, update_record, yreg |
| 5,512 | `erl_parse:yeccpars2/7` | (broad) |
| 5,432 | `erl_parse:modify_anno1/3` | err_terminal, fun_call, jump, trim, yreg |
| 5,024 | `string:take_t/3` | (broad, incl. bit_syntax) |
| 4,912 | `cerl_trees:map_1/2` | err_terminal, ext_call, fun_call, trim, yreg |
| 4,904 | `v3_core:uexpr/3` | (broad) |
| 4,880 | `beam_core_to_ssa:uexpr/3` | (broad) |

The hot recursive code in real OTP is fundamentally higher-order (funs),
exception-carrying, cross-module, and bit-syntax-heavy. Recursion mode's reach is
the small, pure, list/tuple-shaped arithmetic/collection recursions -- not the
compiler pipeline. That is a **structural** result, not a tuning gap.

## The one class to lift next: finish the Y-register widening

**Recommendation: `get_tuple_element` + `put_tuple2` Y-register support** -- the
direct continuation of lane S's own list cons-widening, applied to tuples.

- Unlocks **189** functions (the `yreg`-only set), nearly doubling the accepted
  body-recursive set (209 -> ~398), and pulls in real hot code (`dict`/`sofs`/
  `beam_ssa*` tuple destructuring recursions -- the record/pair-walking analog of
  the list workers lane S already captured).
- Cheapest and highest-confidence: identical shim-spill mechanic to what already
  ships for `get_list`/`put_list` Y-operands; no new machinery, no cross-module
  compile, no single-shot gating. The `unsupported_name` arms for
  `GetTupleElement`/`PutTuple2` already reject exactly on `is_y_reg`/`reg_is_y`;
  the change mirrors the `get_list`/`put_list` Y-flag encoding.

`ext_call` (231) is the only class that unlocks more, but it is a much larger
feature (cross-module compile + single-shot gating), and **170 of the 231 are
compiler-generated `-lc$`/`-fun` helpers whose sole blocker is a cold
`erlang:error(bad_generator)` / `nif_error` tail** that never returns. A narrow
follow-on -- treat a *never-returning* cross-module call (`erlang:error/1`,
`erlang:nif_error/1`) as a single-shot call-out (it can only raise, which the
existing deopt/unwind handles) -- would capture those 170 cheaply and is worth
pairing with the Y-register work. Full cross-module-call support is a wave-5+
question, not a quick lever.

## S3b (pure self-tail) note

3,026 recursive functions are pure self-tail loops, handled by the S3b leaf lever
(accumulator loops), independent of lane S. Of these, 664 (22%) are opcode-clean
by the recursion whitelist (a proxy for S3b admissibility); the rest carry the
same cross-module/exception/bit-syntax blockers. Reported for completeness; not a
lane-S concern.

## Model faithfulness and caveats

The model is a **static** proxy for the real admission predicates; it was
validated against the truths task #31 named:

- `fib/1` -> pre-widening accepted; `ie/1`+`io_/1` (mutual) -> pre-widening
  accepted. PASS.
- `sieve/1` (Y-saved head + `rem =/= 0` comprehension helper) -> newly accepted
  (W1+W2), and its `-sieve/1-lc$^0/1-0-` helper -> filter-rem shim head. PASS.
- a `try`/`catch` recursion -> rejected (exception). PASS.
  (`sanity/sanity_fib.erl` compiled with the pinned `erlc`.)

What the static model **cannot** see, and where it may diverge from the real JIT:

1. **It reads OTP's `beam_disasm`, not DREAM's loader/IR.** The opcode->IR
   rosetta (`{test,is_*}` unwrap, `{tr,Reg,Type}` typed-register unwrap,
   `call_last`->`Deallocate`+`CallOnly`, `call_ext_last`->`CallExtOnly`) is
   hand-mapped from `dreamvm-ir/src/lower.rs`. Opcodes DREAM lowers but the model
   doesn't enumerate fall to a conservative reject; the top-level tag + test
   sub-tag frequency was swept (`corpus-optags.escript`) to make the classifier
   exhaustive over the corpus.
2. **Call-out single-shot (W2) is approximated conservatively** -- a cross-module
   or fun-calling callee is treated as not-single-shot; the real
   `plan_recursion_call_outs` actually Cranelift-compiles the callee. Because W2
   unlocked **0** functions in the corpus regardless, this conservatism does not
   move the numbers.
3. **The leaf `plan_ext_caller` path is not modeled** -- it admits certain
   cross-module *leaf* callers, but it is orthogonal to recursion heads (a
   recursion head's `CallExt` is rejected by `recursion_admit`).
4. **~29% of rejected body-recursive functions (1,643 / 5,574) are
   compiler-generated `-lc$`/`-fun` helpers.** Their `ext_call`/`fun_call`
   rejects are partly cold-error-tail / higher-order artifacts of codegen, not
   hand-written recursion. Acceptance %s are over every function in the `.beam`
   (faithful to "fraction of code"), but the rejected population is inflated by
   this glue.
5. **Hotness weight is a proxy** (`ncode x 8` for hot modules), not a profile.
   Count columns are the load-bearing numbers.
6. **`y_open` tracking after a rejected `trim`** can drift (the JIT lowers `trim`
   as a no-op and rejects it; the model rejects it too but keeps scanning for the
   full blocker set, so a later `callonly_yopen` on a trimming function may be
   mis-attributed). `trim` is already a hard blocker on those functions, so it
   does not affect accept/reject, only secondary blocker bookkeeping.
7. **The filter-rem shim matches only the exact `X rem P =/= 0` comprehension**
   (0 occurrences in this corpus outside the sieve test) -- faithful to the real
   17-instruction matcher, which is equally specific.

## Files (scratchpad, prefix `corpus-`)

- `corpus-analyze.escript` -- the model / analyzer.
- `corpus-per-fn.csv` -- raw per-function classification (module, fn/arity,
  ncode, scc_size, shape, category, primary reason, full reason string, W1, W2,
  hot, weight).
- `corpus-full-output.txt` -- the aggregate report (all histograms + top-20).
- `corpus-optags.escript` -- corpus-wide opcode/test-tag frequency (built the
  classifier's coverage).
- `corpus-probe.escript` / `corpus-probe2.escript` -- disasm-format probes.
- `sanity/` -- validation fixtures (`sanity_fib.erl`/`.beam`, `sanity.csv`).
