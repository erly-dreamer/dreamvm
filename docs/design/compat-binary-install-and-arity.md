# CB-4 -- install layout + `which erl` + basename dispatch + erlexec-arity table

> The CB-4 chunk from `compat-binary-tree.md` (section 3, P1) has three
> coupled jobs: (1) a per-flag **erlexec-arity table** so the argv[0] shim
> groups flag values the way `erlexec.c` does -- the concrete fix for the
> documented `-env FOO -noshell` divergence; (2) an **FHS / `$ROOT`-shaped
> install layout** so `which erl` resolves to DREAM and OTP code that calls
> `code:root_dir/0` / resolves `$ROOT/bin/<name>.boot` finds what it
> expects; (3) the **basename-aware (busybox) dispatch** seam + the
> **asdf/mise** version-manager plugin. This doc is the implementation
> spec the CB-4 impl chunk follows. It is DESIGN-ONLY -- the CB-3 lane owns
> the launcher code (`main.rs`); nothing here edits it.

Discipline anchors: ADR 0012 (consume OTP `.beam`, do not reimplement the
launchers); simplicity.md (one multi-call binary, not twelve); no
fabrication -- every arity below and every layout fact cites
`erts/etc/common/erlexec.c` or a real OTP-29.0.1 install. The pinned
reference is OTP 29.0.1 / ERTS 17.0.1 (`mise.toml`).

Authorities used (verified, not recalled):

- `~/github/erlang/otp/erts/etc/common/erlexec.c` -- the C launcher's
  command-line scan loop (`main`, lines ~497-1108) and `NEXT_ARG_CHECK`.
- A real OTP-29.0.1 install at `$ROOT` (here:
  `.../mise/installs/erlang/29.0.1`) -- `$ROOT/bin`, `$ROOT/erts-17.0.1`,
  `$ROOT/lib/<app>-<vsn>`, `$ROOT/releases/start_erl.data`.
- `crates/dreamvm-cli/src/daemon_cmd.rs::erl_shim_wants_shell` (the
  current heuristic this spec replaces) and `main.rs` (`OTP_SHIM_NAMES`,
  `argv0_basename`, `DREAMVM_OTP_DISCOVERY`) -- read-only.

---

## 1. The erlexec-arity table (the `-env FOO -noshell` fix)

### 1.1 The divergence, precisely

Today's shim groups a flag's values by **"the consecutive non-flag tokens
that follow it"** -- `erl_shim_wants_shell` (`daemon_cmd.rs:490-494`):

```rust
let values = erl_flags[i + 1..]
    .iter()
    .take_while(|t| !is_flag(t))   // is_flag := starts_with('-') || '+'
    .count();
```

That is a *content* heuristic: a token is a value iff it does not look like
a flag. `erlexec.c` does the opposite -- a **positional** scan: each known
flag consumes a **fixed number** of *following positions regardless of
their content*, and the only token that is never accepted as a value is the
literal `"--"` (the `sep`). The guard, `NEXT_ARG_CHECK` (`erlexec.c:412`):

```c
char *sep = "--";                                  /* erlexec.c:191 */
#define NEXT_ARG_CHECK_NAMED(Option) \
    if (i+1 >= argc || strncmp(argv[i+1], sep, 3) == 0) usage(Option);
```

`strncmp(argv[i+1], "--", 3)` compares 3 bytes (`-`, `-`, `\0`), so it
matches **only the exact string `"--"`** -- not `-noshell`, not `-config`.
A leading dash does NOT stop a value scan.

`-env` is the canonical case (`erlexec.c:722-727`):

```c
} else if (strcmp(argv[i], "-env") == 0) {   /* -env VARNAME VARVALUE */
    NEXT_ARG_CHECK();          /* argv[i+1] = VARNAME, must not be "--" */
    i += 1;
    NEXT_ARG_CHECK_NAMED("-env");
    set_env(argv[i], argv[i+1]);  /* argv[i+1] = VARVALUE */
    i += 1;
}
```

So for `erl -env FOO -noshell`:

- **erlexec:** `-env` takes positions `FOO` and `-noshell` as
  VARNAME=`FOO`, VARVALUE=`-noshell`. `-noshell` is *consumed as a value*,
  never reaches the shell decision -> **shell opens**.
- **DREAM today:** `take_while(!is_flag)` stops at `-noshell` (leading `-`),
  so `-env` gets 1 value (`FOO`); the scan then sees `-noshell` as a fresh
  flag and matches `("-noshell", 0)` -> **shell suppressed**. Divergent.

The fix is to make the shim's value-grouping **positional and
table-driven**, exactly as erlexec is.

### 1.2 The arity table (data, from erlexec.c)

The table maps each emulator flag `erlexec` knows to the number of
following tokens it **consumes positionally**. Every entry below is the
literal `i++` accounting in the cited line. Flags `erlexec` does *not*
special-case fall to `the_default` / `add_arg` and consume **0** positions
in erlexec's own scan (they are passed through to `init`, which interprets
them later).

#### `-` (dash) emulator flags

| Flag | Arity | erlexec.c evidence |
|------|------:|--------------------|
| `-env` | **2** | 722-727 (`NEXT_ARG_CHECK`; `i+=1`; `NEXT_ARG_CHECK_NAMED`; `i+=1`) -- VARNAME + VARVALUE |
| `-name` | 1 | 774-785 (`NEXT_ARG_CHECK`; `add_arg(argv[i+1])`; `i++`) |
| `-sname` | 1 | 813-818 |
| `-proto_dist` | 1 | 801-806 |
| `-epmd` | 1 | 728-731 |
| `-start_epmd` | 1 | 835-850 (validates `true`/`false`) |
| `-configfd` | 1 | 686-694 (the `0` value triggers `-noshell -noinput`) |
| `-emu_type` | 1 | 528-531 (pre-scan loop) |
| `-emu_flavor` | 1 | 532-535 (pre-scan loop) |
| `-boot` | 1 (Win32 only in erlexec) | 647-654 -- **see note A** |
| `-config` | N, >=1 (Win32 only in erlexec) | 673-683 -- **see note A** |
| `-smp` | 0 or 1 (consumes a following `auto`/`enable`/`disable` mode word only) | 498-519 (pre-scan; `i++` only on those three literals) -- conditional like `+B` |
| `-smpenable` / `-smpauto` | 0 | 517-521 (pre-scan no-ops) |
| `-smpdisable` / `-smp disable` | 0 (rejected) | 521 (`usage_notsup` "Use \"+S 1\" instead.") -- a recognised flag OTP refuses; DREAM raises faithfully |
| `-nohup` / `-no_epmd` | 0 | 788-793 (`add_arg`, forwarded to init) |
| `-noshell` | 0 | not special-cased in erlexec; interpreted by `init`/`user_sup` |
| `-noinput` | 0 (rewrites to `-noshell -noinput`) | 786-787 |
| `-nouser` | 0 | passed through (`the_default`); interpreted by `init` |
| `-detached` | 0 (injects `-noshell -noinput`) | 700-706 |
| `-compile` | 0 (injects `-noshell -noinput -s c lc_batch`) | 661-671 |
| `-make` | 0 (injects `-noshell -noinput -s make all_or_nothing`; `i=argc`) | 748-752 |
| `-man` | 0 (execs `man`; never reaches beam) | 753-768 |
| `-extra` | 0 (ends the scan) | 709-712 / 523-524 |
| `-version` | 0 | 855-860 |
| `-emu_args`/`-emu_args_exit`/`-emu_name_exit`/`-emu_qouted_cmd_exit` | 0 | 713-721 |
| any other `-xxx` | 0 (`the_default` / `add_arg`) | 863-865, 1097-1099 |

Note A (`-boot` / `-config`): in the C source the value-consuming
branches for `-boot` and `-config` are `#ifdef __WIN32__`. On Unix,
erlexec passes `-boot <v>` / `-config <v...>` through verbatim
(`add_arg`) and `init.erl` consumes the value(s). **For the DREAM shim
the relevant arity is still `-boot` = 1 and `-config` = N>=1**, because
the shim performs its own `-boot`/`-config` extraction
(`extract_boot_flag`, the multi-`-config` last-wins handling already in
`daemon_cmd.rs`) and must group their values to know where the next flag
begins. The arity table is the shim's *grouping* model; it is not a claim
about which layer ultimately interprets the flag. `-config` is variadic:
erlexec's Win32 branch (683) loops `while argv[i+1][0] != '-' && != '+'`,
i.e. **the only flag whose grouping legitimately uses the "non-flag run"
rule** -- it greedily takes every following non-`-`/`+` token.

#### `+` (plus) emulator flags

`erlexec.c:869-1101`. Every `+X` here rewrites to `-X` and forwards to the
emulator. Most bare known `+` flags take 1 following token; a glued value
form (`+S4`, `+P2000`) takes 0 because the value is part of the token.
Bare-flag value scan uses `NEXT_ARG_CHECK`, with the same `"--"`-only stop. `+B`
is the exception: bare `+B` consumes one following token only when that
token is a break-mode value (`c`, `d`, or `i`); `erl +B -noshell` leaves
`-noshell` visible and starts headless on OTP 29.

| Flag (bare form) | Arity bare | Glued form | erlexec.c |
|------------------|-----------:|-----------|-----------|
| `+a +A +C +e +i +n +P +Q +t +T +R +W +K` | 1 | `+S4` style: 0 | 871-891 |
| `+Di` | 1 | -- | 892-901 |
| `+IOt +IOp +IOPt +IOPp +IOs` | 1 | -- | 902-934 |
| `+J` | 1 | -- | 936-942 |
| `+S +SP +SDcpu +SDPcpu +SDio` | 1 | glued: 0 | 943-966 |
| `+B` | 0 or 1 (`+Bi/+Bc/+Bd` glued = 0; bare `+B i` = 1; bare `+B -noshell` = 0) | -- | 967-988 |
| any other `+xxx` | 0 (`the_default`) | -- | 1097-1099 |

For the shim's purposes the `+` flags matter only for **value grouping**
(so the scan finds the next real flag); none of them affect the
shell decision. A pragmatic, faithful encoding: a bare known `+letter`
(token length 2) takes 1 value; a glued one (length > 2) takes 0; `+B`
uses the conditional break-mode check above.

### 1.3 How the shim consults the table

Replace the content heuristic in `erl_shim_wants_shell` with a positional
scan driven by `flag_arity`. Pseudocode (the impl lane writes the real
Rust; this is the contract):

```text
fn flag_arity(tok: &str) -> usize:
    match tok:
        "-env"                                   -> 2
        "-name" | "-sname" | "-proto_dist"
          | "-epmd" | "-start_epmd" | "-configfd"
          | "-emu_type" | "-emu_flavor" | "-boot" -> 1
        "-config"                                -> CONFIG_VARIADIC   // see below
        "-extra"                                 -> STOP
        t if is_plus_flag_taking_one(t)          -> 1   // bare known +letter
        _                                        -> 0   // unknown -/+ : 0 (the_default)

fn erl_shim_wants_shell(flags):
    wants = true
    i = 0
    while i < len:
        tok = flags[i]
        if tok == "-extra": break
        init_n = consecutive following non-flag tokens
        skip_n = number of value tokens erlexec consumes (see grouping rule)
        // decide shell from the flag's user_sup arity, before skipping:
        match (tok, init_n):
            ("-noshell"|"-noinput"|"-nouser", 0) -> wants = false
            ("-oldshell", 0) if !detached        -> wants = true
            ("-user"|"-master", 1)               -> wants = false
            ("-detached"|"-make"|"-compile", _)  -> wants = false
            ("-S", _)                            -> return false
            ("-configfd", _) if flags[i+1]=="0"  -> wants = false
            _                                    -> {}
        i += 1 + skip_n
    wants
```

Grouping rule (the positional model):

1. **`-env` and the arity-1 flags:** consume exactly that many following
   tokens **regardless of leading dash**, stopping only at end-of-argv or
   a literal `"--"` token (mirror `NEXT_ARG_CHECK`; a `"--"` where a value
   is required is a usage error in OTP -- the shim may treat it as
   end-of-values rather than aborting, since the shim's job is the shell
   decision, not strict validation).
2. **`-config` (variadic):** consume the maximal run of following tokens
   whose first char is neither `-` nor `+` (erlexec.c:683). This is the
   one flag where the "non-flag run" rule is correct, and it is already
   how multi-`-config` last-wins is handled in `daemon_cmd.rs`.
3. **Unknown `-`/`+` flags:** consume **0** values (they pass through to
   `init`). This is the load-bearing inversion from today's heuristic:
   today an unknown flag greedily eats following bare words; erlexec does
   not. (E.g. `erl -myflag foo -noshell`: erlexec leaves `foo` and
   `-noshell` as separate tokens; `-noshell` IS seen -> shell suppressed.
   The table reproduces this because `-myflag` has arity 0.)

The shell-decision clauses (`-noshell`, `-user`, etc.) stay anchored in
`user_sup:check_flags/3` semantics (last-match-wins; see the existing
doc-comment at `daemon_cmd.rs:450-476`, which is correct and should be
preserved). That is why the implementation keeps two counts: the
`user_sup` arity for the current flag, and the erlexec positional skip
that decides where the scan resumes. The **only** change is *how the scan
lands on the next flag*. The `-detached` pre-scan that gates `-oldshell`
uses the same erlexec skip, so a token consumed as another flag's value
does not act like a real detached flag.

### 1.4 Why this is faithful + the regression that proves it

`erl -env FOO -noshell` -> shell opens (erlexec consumes `-noshell` as
`-env`'s VARVALUE). `erl -env FOO bar -noshell` -> suppressed.
`erl -noshell` -> suppressed. `erl -noshell foo` -> shell opens because
`user_sup` sees a non-zero arity `noshell` flag. `erl -myflag x -noshell`
-> suppressed (`-myflag` arity 0). `erl +A -noshell` -> shell opens
because bare `+A` consumes the following token; `erl +B -noshell` remains
suppressed because `-noshell` is not a break-mode value. `erl -noshell
-env FOO -detached -oldshell` -> shell opens because `-env` consumes the
dash-looking value and the later `-oldshell` is not gated by a real
`-detached` flag.

The differential gate (section 4) compares DREAM's shell-vs-noshell
decision against C BEAM for each of these argv vectors. The failing-test-
first discipline: add the `-env FOO -noshell` case as a unit test of the
new `erl_shim_wants_shell` *before* swapping the heuristic -- it fails
under the content heuristic (asserts shell, gets noshell), passes after.

---

## 2. FHS / `$ROOT`-shaped install layout + `which erl`

### 2.1 What OTP installs (verified against the OTP-29.0.1 tree)

`code:root_dir()` on the pinned install returns `$ROOT`. Its shape:

```
$ROOT/
  bin/                         <- on PATH; what `which erl` resolves
    erl                        sh wrapper (1452 bytes) -> erlexec  [POSIX shell]
    erlc escript dialyzer typer ct_run erl_call   [ELF C front-ends, copies]
    epmd run_erl to_erl start start_erl heart ... [symlinks/copies of erts/bin]
    no_dot_erlang.boot start_clean.boot start.boot start_sasl.boot
    start.script start_clean.script ...
  erts-17.0.1/
    bin/  beam.smp erlexec erl erlc escript epmd heart run_erl to_erl
          erl_call ct_run dialyzer typer erl_child_setup inet_gethost ...
  lib/
    kernel-<vsn>/ebin/ stdlib-<vsn>/ebin/ compiler-<vsn>/ebin/ ...
  releases/
    start_erl.data            "17.0.1 29"   (ERTS-vsn  release-vsn)
    <relvsn>/                 (per-release sys.config, vm.args, .boot, RELEASES)
  usr/ misc/ ...
```

Verified facts (not recalled):

- `file $ROOT/bin/erl` -> POSIX shell script (1452 bytes); `erlc`,
  `escript` -> ELF C front-ends. `$ROOT/bin/epmd` -> symlink
  `../erts-17.0.1/bin/epmd`.
- `$ROOT/bin/erl` finds `ROOTDIR` by walking up for `erts-<vsn>` and
  execs `$ROOTDIR/erts-<vsn>/bin/erlexec` (per `compat-binary-tree.md` 1
  + `bin/erl.src`).
- `$ROOT/releases/start_erl.data` = `17.0.1 29` (ERTS vsn, then release
  vsn) -- `release_layout.rs` already parses this
  (`erlexec.c::get_start_erl_data`).
- The named `.boot` scripts live in **`$ROOT/bin`**
  (`no_dot_erlang.boot`, `start_clean.boot`, ...). CB-0's
  `resolve_boot_value` already falls back to `$ROOT/bin/<name>.boot`.

### 2.2 DREAM's analogue (the decision)

DREAM is **one multi-call binary**, not a versioned ERTS tree, so it does
not need the `erts-<vsn>` indirection that `bin/erl` walks for. But the
install must still expose a **`$ROOT`-shaped layout** so:

- OTP code that calls `code:root_dir/0` gets a real directory;
- the Class-A launchers that resolve `$ROOT/bin/<name>.boot` (CB-0) find
  the `.boot` files;
- the OTP stdlib/kernel/compiler `.beam` set DREAM consumes (ADR 0012)
  lives where `erl_prim_loader`/`code_server` expect it.

**Decision -- the DREAM install tree:**

```
$PREFIX/                       (e.g. /usr/local, or a mise/asdf install dir)
  bin/
    dreamvm                    the real multi-call binary
    erl erlc escript iex elixir mix dialyzer typer ct_run epmd erl_call
                               -> symlinks to ../bin/dreamvm   (busybox pattern)
  lib/<app>-<vsn>/ebin/        OTP stdlib/kernel/compiler/... .beam (vendored
                               from the pinned OTP, ADR 0012)
  releases/
    start_erl.data             "<dream-erts-shim-vsn> <relvsn>"   (see below)
  bin/*.boot                   no_dot_erlang.boot start_clean.boot start.boot
                               (the OTP-shipped .boot files, in $ROOT/bin)
  OTP_VERSION                  the OTP release string release tooling reads
                               (mix/kerl/mise/asdf); set to the OTP version
                               DREAM is .beam-compatible with (29.0.1)
```

Two faithful simplifications, both justified:

- **No `erts-<vsn>/bin` tree.** DREAM has no `beam.smp`/`erlexec`; the
  emulator IS `dreamvm`. `code:root_dir/0` works without it. The one place
  C code expects `erts-<vsn>` is `bin/erl`'s ROOTDIR walk -- which DREAM's
  `erl` symlink does not perform (it dispatches in-process). If a tool
  shells out expecting `$ROOT/erts-<vsn>/bin/<x>`, provide a single
  `erts-<ertsvsn>/bin` directory of symlinks back to `$PREFIX/bin/dreamvm`
  as a **contingent** follow-up (not in the CB-4 MVP; no current tool
  on the v0.6 first-day flow needs it -- `rebar3`/`mix`/`gleam` resolve
  via `which erl` + `code:root_dir`, verified in CB-1/CB-2). Record the
  ERTS version DREAM reports (`erlang:system_info(version)`) so
  `start_erl.data`'s first field is consistent with what the VM claims.
- **`bin/*` are symlinks to `dreamvm`, not copies.** OTP copies the C
  front-ends because they are distinct binaries; DREAM has one binary, so
  symlinks are both simpler and the busybox-canonical form. A
  tiny-exec-wrapper fallback (a 2-line `#!/bin/sh exec dreamvm ...`) is the
  alternative for filesystems without symlinks; symlink is the default.

### 2.3 `which erl` resolution

`which erl` resolves to `$PREFIX/bin/erl` -> (symlink) `$PREFIX/bin/dreamvm`.
When invoked, `dreamvm` reads `argv[0]`, computes the basename `erl`
(`argv0_basename`, already implemented), and dispatches the `erl` shim.
This is exactly OTP's `which erl` -> `$ROOT/bin/erl` resolution, minus the
sh-wrapper indirection.

**Recursion guard (already present):** when DREAM's `erl` resolves OTP's
`$ROOT` by spawning the `erl` on PATH to read `code:root_dir()`
(`discover_otp_root`), that spawn could re-enter DREAM's own `erl`
symlink. `DREAMVM_OTP_DISCOVERY=1` (set on the discovery spawn,
`daemon_cmd.rs:2143`; bail at `main.rs:604`) prevents the loop. CB-4 must
preserve this: the install puts DREAM's `erl` first on PATH, so discovery
of an *external* OTP `$ROOT` (for the vendored-`.beam` source) must target
the real OTP install, not DREAM's own symlink -- the env guard is what
makes that safe.

---

## 3. Basename-aware dispatch + version-manager plugin

### 3.1 Basename dispatch (busybox pattern -- the decision)

The seam exists: `main.rs` computes `argv0_basename(&argv0)` and matches
it against `OTP_SHIM_NAMES = ["erl","iex","elixir","mix"]` plus the
dedicated `erlc`/`escript`/`dialyzer`/`typer` launchers (which prepend a
flag prefix and are NOT pass-through members). CB-4 does **not** rewrite
this dispatch -- the CB-3 lane owns `main.rs`. CB-4's contribution is:

1. **The install symlink set** that makes the basenames reachable:
   `erl erlc escript iex elixir mix dialyzer typer ct_run epmd erl_call`
   -> `dreamvm`. (The dispatch *targets* for `ct_run`/`epmd`/`erl_call`
   land in their own chunks CB-10/CB-5/CB-6; the symlinks are installed
   when those land, not before -- a symlink to an unimplemented basename
   would surface a confusing error. CB-4 installs symlinks only for the
   basenames whose dispatch already exists: `erl erlc escript iex elixir
   mix dialyzer typer`.)
2. **The arity table from section 1**, which the `erl`/`iex`/`elixir`/`mix`
   pass-through path consults via `erl_shim_wants_shell`. The dedicated
   launchers (`erlc` etc.) assemble a fixed prefix and do not need the
   table for the shell decision (they always inject `-noshell`/`-noinput`
   /`-mode minimal`), but routing their assembled flags through the same
   positional grouping keeps one code path.

`dreamvm-compat-bins` umbrella crate (twelve `[[bin]]`) stays **rejected**
(`compat-binary-tree.md` section 5): one `dreamvm` + symlinks.

### 3.2 Version-manager plugin (the decision)

- **asdf/mise plugin: YES** (one plugin serves both -- mise consumes asdf
  plugins). A thin `bin/{list-all,download,install}` shell-script set that
  fetches a DREAM release artifact and lays out the section-2.2 `$PREFIX`
  tree (the `bin/` symlinks + the vendored OTP `lib/<app>-<vsn>/ebin` +
  `releases/start_erl.data` + `bin/*.boot`). After it lands, `mise install
  dream@<vsn>` + `mise use` puts DREAM's `erl` on PATH and `which erl`
  resolves to DREAM. Priority **low / CONTINGENT** -- packaging, not
  capability; lands after the install layout (CB-4 core) is real.
- **kerl: NO** (out-of-domain). kerl builds OTP **from source**; DREAM is
  not OTP-from-source, so a kerl plugin is a category error. Declined,
  not deferred.

The plugin is a separate chunk (CB-11 in the parent doc); CB-4 ships the
**install layout** the plugin automates, so the layout must be scriptable
(a documented `dream install --prefix <dir>` or an `Install`-style script
that materialises section 2.2 deterministically).

---

## 4. Sequenced chunks + gates

CB-4 splits into landable sub-chunks, each with a concrete gate. The
arity fix is independent of the install layout and lands first (it is the
documented divergence + the smallest change).

**CB-4a -- erlexec-arity table + positional shell scan.**
Replace the content heuristic in `erl_shim_wants_shell` with the
table-driven positional scan (section 1.3). Add `flag_arity`.
*Owned by the CB-3 launcher lane if it touches `main.rs`/`daemon_cmd.rs`
shell code; this spec is the contract.*
- Gate (failing-test-first): a unit test asserting `erl -env FOO
  -noshell` -> shell, `erl -myflag x -noshell` -> noshell, `erl -env FOO
  bar -noshell` -> noshell, `erl -noshell foo` -> shell, `erl +A
  -noshell` -> shell, and `erl +B -noshell` -> noshell. The `-env FOO
  -noshell` and `+A -noshell` cases fail under the old heuristic, pass
  after.
- Gate (differential, ADR 0008): for each argv vector above, compare
  DREAM's shell decision against C BEAM 29.0.1 (observe: does an
  interactive prompt appear / does `init:get_argument(noshell)` answer
  `{ok,[[]]}`). Reuse the existing daemon/`-noshell` differential
  harness.

**CB-4f: flag-surface support-class + raise-on-unsupported discovery
engine (LANDED).** Extends CB-4a's flag enumeration into a discovery discipline.
The arity table (section 1.2) already enumerates the recognised flag
surface for grouping; give each flag (per binary: `erl`, `erlc`,
`escript`, `elixir`/`iex`/`mix`) a **support class**:
- `supported` -- DREAM honours it (today's behaviour).
- `passthrough` -- forwarded verbatim to the boot/`init:get_argument`
  layer (e.g. `-pa`/`-config`/`-name`), no special handling needed.
- `raise-not-yet` -- a recognised OTP flag DREAM does not yet implement:
  the launcher RAISES a precise, uniform error
  (`dream: <tool>: flag '-X' not yet supported`) AND records it (a
  structured log line / a `DREAM_COMPAT_REPORT` sink), rather than
  silently ignoring or diverging.
Rationale (Daniel, 2026-06-15): "support the same args and flags; if we
don't support them yet, raise initially and use that to eventually get to
a point where we know what's still missing." Running the real tools then
emits the exact map of missing flags -- a self-generating backlog of
compat gaps, instead of discovering them one user-bug-report at a time.
The default for an UNRECOGNISED flag stays OTP-faithful (OTP passes
unknown `-`/`+` flags to `init` as plain args); `raise-not-yet` is only
for flags we KNOW are real OTP flags with real semantics we haven't built.
- Gate: a recognised-but-unimplemented flag (pick a real one DREAM lacks)
  raises the uniform error + is recorded; a supported flag and a
  passthrough flag are unaffected; an unrecognised flag stays
  OTP-faithful (passed to init). The accumulated report is dumpable.
Implementation: `daemon_cmd::run_as_erl_tool` validates the expanded
launcher flag stream before boot. It stops at `-extra`, uses the same
erlexec positional skip as the CB-4a shell scanner, reports recognised
unsupported flags with the stable user-facing tool name, and appends a
tab-separated `DREAM_COMPAT_REPORT` record when that environment variable
names a file. The regression suite covers `-env`, tool-specific error text,
unrecognised pass-through, `-extra`, consumed dash-looking values, supported
and passthrough flags, glued `+` forms DREAM does not yet parse, the `-smp`
family (no-op `-smp auto`/`-smpenable`/`-smpauto` = passthrough; the OTP usage
error `-smpdisable` / `-smp disable` = raise-and-record, matching erlexec.c:521),
`-nohup`/`-no_epmd` passthrough, and an `erl` symlink e2e with the report sink.

**Recognised-flag coverage (completeness of the discovery surface).** Every
`-`/`+` flag `erlexec.c` recognises now lands in an explicit support class
(`supported` / `passthrough` / `raise-not-yet`) -- a recognised flag must not
fall through the classifier as if it were an unknown user flag, or the
self-generating "missing flags" map under-reports. The full erlexec `-` set
(`-smp*`, `-nohup`, `-no_epmd`, ...) is classified; truly unknown `-xxx`/`+xxx`
flags stay OTP-faithful (passed to `init`).

**Per-tool classification (scoped follow-up).** The support classes are
currently tool-AGNOSTIC: a flag classifies the same regardless of which compat
binary is invoked. This is sound for the shipped launchers because each
launcher injects its tool-specific flags AFTER `-extra` (where the scan stops)
-- `mix`'s `-S mix`, `iex`'s `+iex`, `escript`'s script tail -- so no launcher
trips a raise on its own injected flags (verified: the `*_erl_flags`
assemblers place tool flags post-`-extra` or use only supported/passthrough
flags pre-`-extra`). A genuinely per-tool table (e.g. a flag `supported` for
`elixir` but `raise-not-yet` for `erl`) is a follow-up that earns its place
only when a real divergence appears; the engine already threads the `tool`
name through `check_compat_flag_support`, so adding a per-tool dimension is a
localised change to `compat_flag_support`'s signature, not a re-architecture.
The Elixir/`iex`/`mix` user-facing flag surface (`-e`, `-r`, `-S`, `--erl`,
`--no-halt`, `--dot-iex`, ...) is consumed by the `:elixir` CLI past `-extra`
and is therefore out of the erlexec-arity classifier's scope by construction;
classifying it requires a dedicated Elixir-CLI arity table.

**CB-4f Elixir follow-up (LANDED).** That Elixir-CLI table now exists:
`check_elixir_cli_flag_support` (`daemon_cmd.rs`) classifies the
`elixir`/`iex`/`mix` user-facing flag surface, run from `run_as_erl_tool` over
the post-`-extra` slice for the Elixir family. Its arities mirror the `bin/elixir`
launcher's own `C`/`S` argument scanner (Elixir 1.19; verified via
`ELIXIR_CLI_DRY_RUN=1`), the authority for how many tokens each flag groups:

- `passthrough` (copied verbatim into the `:elixir` CLI arg stream, or
  translated to an `erl -logger`/`-hidden`-style pair forwarded to `init`):
  `+elixirc`, `+iex`, `-v`, `--no-halt`, `--color`, `--no-color` (C=1); `-e`,
  `-r`, `-pr`, `-pa`, `-pz`, `--eval`, `--remsh`, `--dot-iex`, `--dbg` (C=2);
  `--rpc-eval` (C=3); `--logger-otp-reports`, `--logger-sasl-reports` (S=2).
- `supported` (translates to an `erl` flag DREAM honours): `--hidden` (S=1);
  `--erl`, `--cookie`, `--sname`, `--name`, `--erl-config`, `--vm-args`,
  `--boot` (S=2); `--boot-var` (S=3).
- `raise-not-yet`: `--pipe-to` (S=3 -- the `run_erl` detached wrapper; DREAM
  has no `run_erl`). Raises the uniform `dream: <tool>: flag '--pipe-to' not
  yet supported` + records the gap, exactly like the erlexec classifier.

`-S SCRIPT` (and any bare script path) is NOT in `bin/elixir`'s case list: it
falls to the `*)` branch which breaks the scan (`Kernel.CLI` then matches
`[~c"-S", h | t]`, `lib/elixir/lib/kernel/cli.ex:238`). So the Elixir-CLI
classifier stops at the first unrecognised token -- the script / `-S` tail is
the Elixir CLI's job (the Elixir analogue of `-extra`), and per-task `mix` flags
past the script remain the scoped follow-up. `iex` shares the `elixir` table
(`bin/iex` = `elixir --no-halt --erl "-user elixir" +iex "$@"`); `mix` is
`elixir -S mix <args>` (`bin/mix` is `#!/usr/bin/env elixir` running
`Mix.CLI.main()`), so the mix-LEVEL surface is `elixir` plus the `-S mix` break.

A genuinely per-binary table (a flag `supported` for `elixir` but
`raise-not-yet` for `erl`) is still a follow-up that earns its place only when a
real divergence appears; both classifiers already thread the `tool` name.

**CB-4c: basename symlink wiring + test-PATH validation (LANDED).** The
v0.6 goal is that the binaries **behave identically when
basename-invoked from a user's PATH**, NOT that DREAM ships an installer.
So validation does not need a system install: a TEST harness creates a
temp dir of `erl`/`erlc`/`escript`/`elixir`/`iex`/`mix` symlinks ->
the built `dreamvm`, prepends it to `PATH`, and asserts each basename
dispatches + behaves like OTP 29.0.1.
- Gate: through the temp-PATH symlinks (argv[0] basename), `erlc
  --version`, `escript -h`, `erl -noshell -eval 'halt(0).'`, and a real
  `erlc foo.erl` each run + match C BEAM stdout/exit where OTP produces a
  stable frontend result. `iex`/`elixir`/`mix` symlinks dispatch to the
  Elixir path (smoke basename resolution if CB-3 boot is incomplete).
  `which erl` (with the temp dir on PATH) resolves to the DREAM symlink.
Implementation: `integration.rs` builds the temp PATH symlink set and drives
the pinned OTP 29.0.1 frontends for comparison. `discover_otp_root` and
`discover_elixir_root` now keep scanning PATH after a candidate resolves to
DREAM's own compat symlink, which is the real drop-in layout. The escript
launcher mirrors `escript.c` by stripping leading pre-script options into
`escript:start/1` arguments and by returning the C frontend's missing-filename
error before VM boot when no script remains.

**CB-4b (DE-EMPHASISED, packaging, not a v0.6 goal): `$ROOT`-shaped
install layout + scriptable install.**
Per Daniel (2026-06-15): we do NOT need to ship a system installer for
v0.6; a test PATH dir (CB-4c) suffices to prove drop-in behaviour. Defer
the full `$PREFIX/bin/dreamvm` + vendored OTP `lib/<app>-<vsn>/ebin` +
`releases/start_erl.data` + `bin/*.boot` + `dream install --prefix`
packaging until there is a real distribution/packaging need. The
*behaviour* (CB-4a/c/f) is the priority; the *install mechanism* is later.

**CB-4d (CONTINGENT) -- `erts-<vsn>/bin` shim directory.**
Only if a downstream tool is found to shell out to
`$ROOT/erts-<vsn>/bin/<x>`. Symlinks back to `dreamvm`. Not in the MVP.

**End-to-end CB-4 gate (the headline):** a real `dreamvm` install ->
`which erl` resolves to DREAM -> `erl -env FOO -noshell -eval
'io:format("~p~n",[{init:get_argument(noshell), os:getenv("FOO")}]),
halt().'` behaves like C BEAM: the shell is suppressed by the `-eval`/
non-interactive path *not* by mis-grouping `-noshell` as `-env`'s value
(verify `FOO` was set to `-noshell` exactly as OTP does, and the
`-noshell` token did not independently register). The differential oracle
compares the full `{noshell, FOO}` tuple + exit code against OTP-29.0.1.

The asdf/mise plugin (CB-11) and `epmd`/`erl_call` symlink activation
(CB-5/CB-6) follow their own chunks; CB-4 ships the layout + arity fix
they build on.

---

## 5. OTP citations (authority index)

- **Arity table:** `erts/etc/common/erlexec.c` -- `sep="--"` (191);
  `NEXT_ARG_CHECK` (412-418); `-env` 2-value consume (722-727); `-name`
  (774-785); `-sname` (813-818); `-proto_dist` (801-806); `-epmd`
  (728-731); `-start_epmd` (835-850); `-configfd` (686-694); `-emu_type`/
  `-emu_flavor` (528-535); `-config` variadic run (673-683, Win32 branch);
  `-noinput` rewrite (786-787); `-detached` (700-706); `-compile`
  (661-671); `-make` (748-752); `-extra` (709-712, 523-524);
  `the_default` 0-arity passthrough (1097-1099); `+`-flag 1-value block
  (869-966); `+B` (967-988).
- **Install layout:** real OTP-29.0.1 install -- `$ROOT/bin/erl` is a
  1452-byte POSIX sh script; `erlc`/`escript` are ELF front-ends;
  `$ROOT/bin/epmd` symlinks `../erts-17.0.1/bin/epmd`; `.boot` files in
  `$ROOT/bin`; `$ROOT/releases/start_erl.data` = `17.0.1 29`;
  `$ROOT/erts-17.0.1/bin/{beam.smp,erlexec,...}`; `$ROOT/lib/<app>-<vsn>/
  ebin`. `bin/erl` ROOTDIR walk + `erlexec` exec per `bin/erl.src` and
  `compat-binary-tree.md` section 1.
- **Boot resolution (CB-0, consumed here):** `init.erl::get_boot/2`
  search (`<value>.boot` then `$ROOT/bin/<name>.boot`); mirrored in
  `daemon_cmd.rs::resolve_boot_value`.
- **Current shim (replaced):** `daemon_cmd.rs::erl_shim_wants_shell`
  (450-507); `main.rs` `OTP_SHIM_NAMES` (45), `argv0_basename` (316),
  `DREAMVM_OTP_DISCOVERY` guard (604, 2143).
- **ADR 0012** (consume OTP `.beam`); **ADR 0008** (differential oracle);
  **simplicity.md** (one multi-call binary).
