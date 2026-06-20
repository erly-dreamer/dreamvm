//! End-to-end differential for a LIVE `cover` coverage run on DREAM vs OTP 29.
//!
//! A prior lane (`fix(code): preserve atom load_binary filename so cover works`)
//! made the cover tool *load* on DREAM: `code:load_binary(Mod, cover_compiled,
//! Bin)` records the atom filename verbatim, so `code:which/1 =:= cover_compiled`
//! and cover's `get_compiled_still_loaded` keeps the module. That proved
//! `cover:start/compile_module/is_compiled/modules/analyse/.../reset` *run*.
//!
//! This test proves the half that matters most: the LIVE coverage *data* is
//! correct. cover recompiles a module inserting a per-clause/per-line counter
//! bump (`ets:update_counter` into cover's bump table) at every executable line
//! (`lib/tools/src/cover.erl`, the `bump` instrumentation). When DREAM executes
//! the instrumented bytecode, those bumps route through DREAM's interp + ets
//! layer. The question this test answers: does DREAM count *which lines/clauses
//! executed*, and *how many times*, identically to C BEAM?
//!
//! ## The live run
//!
//! `cover:compile_module(M)` (instrument), then call specific clauses a known
//! number of times, then `cover:analyse(M, Kind, Level)` across the full matrix:
//!   - `coverage` x `line` / `clause` / `function` / `module`
//!   - `calls`    x `line` / `function` / `module`
//!   - `cover:analyse_to_file/3` (the annotated source listing)
//!   - `cover:export/2` -> `cover:reset/1` -> `cover:import/1` round-trip
//!
//! The fixture module is built so the oracle is unambiguous:
//!   - a called clause's lines are covered (`{Cov>0, _}`), an un-called clause's
//!     lines are not (`{0, NotCov}`): `classify/1`'s `negative` clause and the
//!     whole of `run/0` are never called;
//!   - a line in a recursion runs N times: `loop/2`'s body line shows the exact
//!     iteration count in the `calls`/`line` analysis;
//!   - a hot line driven by 20 concurrent processes x 50 iterations shows
//!     exactly 1000 calls -- no lost increments, no races in the cover ets
//!     counter path under real multi-process load.
//!
//! Each driver is an escript run on *both* `dream escript` and OTP's own
//! `escript` (same pinned OTP 29.0.1 `cover.beam`/`escript.beam`, ADR 0012); the
//! stdout the script itself emits must match byte-for-byte. Only the script's
//! own `io:format` output is compared -- the escript-wrapper stack-trace tail
//! (which names internal boot modules that legitimately differ between VMs) is
//! never exercised here, every driver runs clean.
//!
//! `#[ignore]`d like the sibling `dream_dialyzer_diff` / `dream_qlc_engine_diff`
//! differentials: each driver boots the kernel + stdlib + the tools app and runs
//! cover's gen_server on DREAM's interpreter, which is seconds of CPU per driver
//! -- too heavy for the default `cargo test` gate. Run on demand:
//!   cargo test -p dreamvm-cli --test dream_cover_live_run_diff -- --ignored --nocapture
//!
//! OTP citations:
//! - `lib/tools/src/cover.erl` -- `compile_module`/`compile_beam`/`analyse`/
//!   `analyse_to_file`/`export`/`import`/`reset`; the `bump` per-line counter
//!   instrumentation and the `?COVER_TABLE` ets bump table.
//! - `lib/kernel/src/code_server.erl` -- `loaded_filename()` (the
//!   `cover_compiled` atom the prior lane preserved).

use std::path::{Path, PathBuf};
use std::process::Command;

/// The `mise`-pinned OTP install root. `None` when not installed (CI without
/// `mise install` skips rather than fails).
fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn otp_bin(otp_root: &Path, name: &str) -> PathBuf {
    otp_root.join("bin").join(name)
}

fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm-cli"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm-cli missing: {bin:?}");
    bin
}

/// A unique scratch dir; the `.erl` source + the escript + any cover output all
/// live here, and the escript is run with this as the cwd so `cover:compile_
/// module(M)` finds `M.erl` and `cover:analyse_to_file` writes here.
fn tempdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    p.push(format!("dream-cover-{tag}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&p).expect("create tempdir");
    p
}

/// Run `script` (an escript file) on a VM (`bin`), with `subcommand` true for
/// DREAM (`dream escript <file>`) and false for OTP (`escript <file>`), from
/// `cwd`. Returns the script's own stdout. `RUST_LOG=off` + DREAM's quiet mode
/// keep `dreamvm daemon:` progress lines out of stdout (the CB-2 contract).
fn run_escript(bin: &Path, subcommand: bool, otp_root: &Path, cwd: &Path, script: &Path) -> String {
    let mut cmd = Command::new(bin);
    if subcommand {
        cmd.arg("escript");
    }
    let out = cmd
        .arg(script)
        .current_dir(cwd)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn escript");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// The annotated-source header carries a generation timestamp
/// (`File generated from <path> by COVER <date> at <time>`) that obviously
/// differs run-to-run -- and run-to-run between the two VMs, which start a few
/// milliseconds apart. The path also embeds the per-run tempdir name. Both are
/// chrome around the coverage contract (the `N..|` annotated lines), not part of
/// it. The line appears verbatim inside the `analyse_to_file` body, which this
/// test prints inside an `A2F <<...>>` wrapper, so the marker is not at line
/// start; match it anywhere in the line and drop the whole line.
fn strip_cover_timestamp(s: &str) -> String {
    s.lines()
        .filter(|l| !l.contains("File generated from "))
        .map(|l| format!("{l}\n"))
        .collect()
}

/// Compile the fixture `.erl` into `dir`, write `driver` as an escript there,
/// run it on both VMs from `dir`, and assert the script's stdout matches
/// byte-for-byte after stripping the cover timestamp header line.
fn assert_cover_run_matches(tag: &str, module: &str, src: &str, driver: &str) {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: {tag} requires the mise-pinned OTP 29.0.1 (run `mise install`)");
        return;
    };
    let dir = tempdir(tag);
    std::fs::write(dir.join(format!("{module}.erl")), src).expect("write fixture .erl");
    let script = dir.join("driver.escript");
    std::fs::write(&script, driver).expect("write driver escript");

    let otp = strip_cover_timestamp(&run_escript(
        &otp_bin(&otp_root, "escript"),
        false,
        &otp_root,
        &dir,
        &script,
    ));
    let dream = strip_cover_timestamp(&run_escript(&dream_bin(), true, &otp_root, &dir, &script));

    // Sanity: the oracle produced real coverage data, not an empty/error run.
    assert!(
        otp.contains("OKMARK"),
        "[{tag}] OTP oracle did not complete the cover run:\n{otp}"
    );
    assert_eq!(
        dream, otp,
        "[{tag}] DREAM cover coverage data diverged from OTP\n--- OTP ---\n{otp}\n--- DREAM ---\n{dream}"
    );
}

/// `classify/1`: distinct clauses, one (`negative`) never called.
/// `loop/2`: a recursion -- its body line runs an exact number of times.
/// `run/0`: never called -- all its lines stay not-covered.
const ANALYSE_MATRIX_SRC: &str = "-module(covtarget).\n\
-export([classify/1, loop/2, run/0]).\n\
\n\
classify(N) when N > 0 ->\n\
    positive;\n\
classify(0) ->\n\
    zero;\n\
classify(N) when N < 0 ->\n\
    negative.\n\
\n\
loop(0, Acc) ->\n\
    Acc;\n\
loop(N, Acc) ->\n\
    loop(N - 1, Acc + N).\n\
\n\
run() ->\n\
    A = classify(5),\n\
    B = classify(0),\n\
    C = loop(3, 0),\n\
    {A, B, C}.\n";

/// The full analyse matrix + analyse_to_file + export/reset/import round-trip.
/// `classify(5)`,`classify(7)` -> positive clause (line 5, count 2);
/// `classify(0)` -> zero clause (line 7); the negative clause (line 9) is never
/// reached. `loop(3, 0)` runs the body line 14 three times. `run/0` is never
/// called, so lines 17-20 stay `{0, _}`.
const ANALYSE_MATRIX_DRIVER: &str = "#!/usr/bin/env escript\n\
%%! -noshell\n\
main(_) ->\n\
    {ok, _} = cover:start(),\n\
    {ok, covtarget} = cover:compile_module(covtarget),\n\
    positive = covtarget:classify(5),\n\
    positive = covtarget:classify(7),\n\
    zero = covtarget:classify(0),\n\
    6 = covtarget:loop(3, 0),\n\
    show(\"COV_LINE\", cover:analyse(covtarget, coverage, line)),\n\
    show(\"COV_CLAUSE\", cover:analyse(covtarget, coverage, clause)),\n\
    show(\"COV_FUN\", cover:analyse(covtarget, coverage, function)),\n\
    show(\"COV_MOD\", cover:analyse(covtarget, coverage, module)),\n\
    show(\"CALLS_LINE\", cover:analyse(covtarget, calls, line)),\n\
    show(\"CALLS_FUN\", cover:analyse(covtarget, calls, function)),\n\
    show(\"CALLS_MOD\", cover:analyse(covtarget, calls, module)),\n\
    show(\"DEFAULT\", cover:analyse(covtarget)),\n\
    io:format(\"MODS ~p~n\", [cover:modules()]),\n\
    io:format(\"ISCOMPILED ~p~n\", [cover:is_compiled(covtarget) =/= false]),\n\
    {ok, _} = cover:analyse_to_file(covtarget, \"covtarget.COVER.out\", []),\n\
    {ok, Body} = file:read_file(\"covtarget.COVER.out\"),\n\
    io:format(\"A2F <<~s>>~n\", [Body]),\n\
    ok = cover:export(\"covtarget.coverdata\", covtarget),\n\
    ok = cover:reset(covtarget),\n\
    show(\"AFTER_RESET\", cover:analyse(covtarget, calls, function)),\n\
    ok = cover:import(\"covtarget.coverdata\"),\n\
    show(\"AFTER_IMPORT\", cover:analyse(covtarget, calls, function)),\n\
    ok = cover:stop(),\n\
    io:format(\"OKMARK~n\", []).\n\
\n\
show(Tag, {ok, V}) -> io:format(\"~s ~p~n\", [Tag, V]).\n";

/// A live cover run over the full `analyse/2,3` matrix, the annotated-source
/// listing, and the export/reset/import round-trip. DREAM must produce coverage
/// data, call counts, the annotated listing, and the round-tripped counts
/// byte-identical to OTP -- proving the per-line/per-clause counter
/// instrumentation executes correctly on DREAM's interp + ets layer.
#[test]
#[ignore = "boots kernel+stdlib+tools and runs cover's gen_server on DREAM's \
            interpreter (seconds of CPU); run on demand with --ignored --nocapture"]
fn dream_cover_analyse_matrix_matches_otp() {
    assert_cover_run_matches(
        "matrix",
        "covtarget",
        ANALYSE_MATRIX_SRC,
        ANALYSE_MATRIX_DRIVER,
    );
}

/// Branch coverage (`case`), guard clauses, a crash inside an instrumented
/// function, and counters bumped from a *spawned* process.
const BRANCH_SRC: &str = "-module(covbranch).\n\
-export([pick/1, spin/1, guarded/1, crashy/1]).\n\
\n\
pick(X) ->\n\
    case X of\n\
        a -> one;\n\
        b -> two;\n\
        _ -> other\n\
    end.\n\
\n\
spin(0) -> done;\n\
spin(N) ->\n\
    _ = N * 2,\n\
    spin(N - 1).\n\
\n\
guarded(X) when is_integer(X), X rem 2 =:= 0 -> even;\n\
guarded(X) when is_integer(X) -> odd;\n\
guarded(_) -> nan.\n\
\n\
crashy(0) -> error(boom);\n\
crashy(N) -> N.\n";

/// `pick/1` exercises two of three case arms (the `b` arm stays uncovered).
/// `spin(100)` runs its body line 100 times. `guarded/1` covers two of three
/// clauses. `crashy(0)` raises inside the instrumented fn from a spawned
/// process -- the line that reached `error/1` must still register its count.
const BRANCH_DRIVER: &str = "#!/usr/bin/env escript\n\
%%! -noshell\n\
main(_) ->\n\
    {ok, _} = cover:start(),\n\
    {ok, covbranch} = cover:compile_module(covbranch),\n\
    one = covbranch:pick(a),\n\
    other = covbranch:pick(z),\n\
    other = covbranch:pick(z),\n\
    done = covbranch:spin(100),\n\
    even = covbranch:guarded(4),\n\
    odd = covbranch:guarded(3),\n\
    Parent = self(),\n\
    spawn(fun() ->\n\
        R = try covbranch:crashy(0) catch C:E -> {C, E} end,\n\
        Parent ! {crashed, R}\n\
    end),\n\
    receive {crashed, _} -> ok after 2000 -> erlang:error(timeout) end,\n\
    5 = covbranch:crashy(5),\n\
    show(\"CALLS_LINE\", cover:analyse(covbranch, calls, line)),\n\
    show(\"COV_CLAUSE\", cover:analyse(covbranch, coverage, clause)),\n\
    ok = cover:stop(),\n\
    io:format(\"OKMARK~n\", []).\n\
\n\
show(Tag, {ok, V}) -> io:format(\"~s ~p~n\", [Tag, V]).\n";

/// A live cover run over `case`/guard branch coverage and a crash inside an
/// instrumented function whose counter is bumped from a spawned process. Proves
/// DREAM's branch-clause counting and the cross-process counter bump route
/// match OTP exactly, including the line count of a clause that raises.
#[test]
#[ignore = "boots kernel+stdlib+tools and runs cover's gen_server on DREAM's \
            interpreter (seconds of CPU); run on demand with --ignored --nocapture"]
fn dream_cover_branch_and_crash_matches_otp() {
    assert_cover_run_matches("branch", "covbranch", BRANCH_SRC, BRANCH_DRIVER);
}

/// A hot line driven by many concurrent processes -- stresses the cover ets
/// counter path for lost increments / races.
const HOT_SRC: &str = "-module(covhot).\n\
-export([work/1, hot/0]).\n\
\n\
hot() ->\n\
    ok.\n\
\n\
work(0) -> 0;\n\
work(N) ->\n\
    hot(),\n\
    1 + work(N - 1).\n";

/// 20 processes x 50 iterations each -> `hot/0` (line 5) bumped exactly 1000
/// times. If DREAM lost a single increment under concurrent ets:update_counter
/// the count would diverge; the byte-exact match proves it does not.
const HOT_DRIVER: &str = "#!/usr/bin/env escript\n\
%%! -noshell\n\
main(_) ->\n\
    {ok, _} = cover:start(),\n\
    {ok, covhot} = cover:compile_module(covhot),\n\
    Parent = self(),\n\
    NProc = 20,\n\
    PerProc = 50,\n\
    [spawn(fun() -> covhot:work(PerProc), Parent ! done end)\n\
     || _ <- lists:seq(1, NProc)],\n\
    [receive done -> ok end || _ <- lists:seq(1, NProc)],\n\
    show(\"CALLS_LINE\", cover:analyse(covhot, calls, line)),\n\
    show(\"CALLS_FUN\", cover:analyse(covhot, calls, function)),\n\
    show(\"COV_MOD\", cover:analyse(covhot, coverage, module)),\n\
    ok = cover:stop(),\n\
    io:format(\"OKMARK~n\", []).\n\
\n\
show(Tag, {ok, V}) -> io:format(\"~s ~p~n\", [Tag, V]).\n";

/// A live cover run under a 20-process concurrent counter-heavy load: the hot
/// line is bumped exactly 1000 times. Proves DREAM's cover ets counter path
/// loses no increments and races nowhere under real multi-process pressure --
/// the count matches OTP exactly.
#[test]
#[ignore = "boots kernel+stdlib+tools and runs cover's gen_server on DREAM's \
            interpreter (seconds of CPU); run on demand with --ignored --nocapture"]
fn dream_cover_concurrent_counters_match_otp() {
    assert_cover_run_matches("hot", "covhot", HOT_SRC, HOT_DRIVER);
}
