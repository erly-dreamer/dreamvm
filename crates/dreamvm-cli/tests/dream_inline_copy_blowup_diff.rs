//! The `inline` term-copy blow-up, as an executable gate.
//!
//! DREAM allocates without bound compiling a module whose `-compile([...])`
//! attribute carries `inline`. The fixture beside this test
//! (`fixtures/inline-copy-blowup/`) is a reduced `gleam_stdlib` module: C BEAM
//! compiles it in about 0.23 s, DREAM passes 56 GB of RSS and is still
//! climbing when killed. Deleting `inline` alone drops DREAM to 535 ms, so
//! that one option is the entire trigger.
//!
//! ## Why this test exists rather than only a register row
//!
//! Because the workaround is invisible once it works. The Gleam stages pass
//! `ERL_COMPILER_OPTIONS=[no_inline]` to BOTH engines, which sidesteps the
//! trigger without touching the defect — after which every Gleam thing in the
//! tree is green and nothing on a normal run says a parity gap is still open.
//! A prose entry is easy to read past; a test that flips from failing to
//! passing is not. When this passes, the defect is fixed, and
//! `NO_INLINE_COMPILER_OPTIONS` in xtask comes out in the same change.
//!
//! ## These now pass
//!
//! The cause was `maps:put/3`: DREAM keeps HAMT interiors off-heap, so a put
//! into a map past the 32-entry flat-map boundary detached -- deep-copied --
//! its value on every insert, and the copy carried no sharing memo, so a value
//! that was a compact DAG was unfolded into a tree, once per put. The copy now
//! memoises, and the tests stay as the regression gate: they run under an
//! address-space rlimit and a wall clock, so a return of the blow-up fails
//! here in seconds instead of taking the host's memory with it.

mod support;

use support::otp_root;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

/// Address-space ceiling for the DREAM run, in kilobytes.
///
/// Low enough that a blow-up aborts in seconds instead of taking the host's
/// memory with it, and far above what compiling a 15 KB module can legitimately
/// need — the same module without `inline` compiles inside it comfortably.
const ADDRESS_SPACE_LIMIT_KB: u64 = 8_000_000;

/// Wall ceiling for one compile. C BEAM needs 0.23 s and DREAM needs 0.54 s
/// without `inline`, so this is two orders of magnitude of headroom: exceeding
/// it means unbounded work, not a slow host.
const WALL: Duration = Duration::from_secs(90);

fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm missing: {bin:?}");
    bin
}

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/inline-copy-blowup")
}

/// Compile `source` on DREAM under an address-space cap, returning whether it
/// produced a `.beam` within the cap and the wall it took.
fn dream_compile(source: &Path, outdir: &Path, extra_env: &[(&str, &str)]) -> (bool, Duration) {
    let script = format!(
        "case compile:file(\"{}\", [{{outdir, \"{}\"}}]) of {{ok,_}} -> halt(0); _ -> halt(3) end.",
        source.display(),
        outdir.display()
    );
    // `ulimit -v` rather than a Rust-side rlimit: it has to apply to the whole
    // process tree DREAM starts, and it converts the blow-up into a prompt
    // allocation failure instead of an OOM kill somewhere else on the host.
    // `export` inside the script, NOT a `KEY=value` prefix on the whole
    // string: a prefix binds to the first command, which here is `ulimit`, so
    // the variable would never reach the VM and this would silently test
    // nothing.
    let exports: String = extra_env
        .iter()
        .map(|(key, value)| format!("export {key}={value}; "))
        .collect();
    let shell = format!(
        "{exports}ulimit -v {ADDRESS_SPACE_LIMIT_KB}; exec {} erl -noshell -eval '{script}'",
        dream_bin().display()
    );

    let started = Instant::now();
    let mut child = Command::new("bash")
        .args(["-c", &shell])
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn DREAM compile");
    loop {
        match child.try_wait().expect("poll DREAM compile") {
            Some(status) => return (status.success(), started.elapsed()),
            None if started.elapsed() >= WALL => {
                let _ = child.kill();
                let _ = child.wait();
                return (false, started.elapsed());
            }
            None => std::thread::sleep(Duration::from_millis(200)),
        }
    }
}

/// DREAM must compile the fixture WITH `inline`, the way any BEAM toolchain
/// hands it over.
///
/// Was unbounded: past 56 GB of RSS and still climbing. Now 597 ms against
/// C BEAM's 230 ms.
#[test]
fn dream_compiles_a_module_carrying_the_inline_option() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let fixture = fixture_dir().join("inline_blowup.erl");
    assert!(fixture.is_file(), "missing fixture {}", fixture.display());
    let scratch = support::tempdir("inline-copy-blowup");

    // The oracle first: if upstream ever stopped compiling this cleanly, the
    // comparison below would be meaningless, and saying so beats a mystery.
    let oracle_started = Instant::now();
    let oracle = Command::new(otp_root.join("bin").join("erlc"))
        .arg("-o")
        .arg(&scratch)
        .arg(&fixture)
        .status()
        .expect("run erlc");
    assert!(
        oracle.success(),
        "the pinned C BEAM must compile the fixture; it is a valid module"
    );
    let oracle_wall = oracle_started.elapsed();

    let (ok, wall) = dream_compile(&fixture, &scratch, &[]);
    assert!(
        ok,
        "DREAM must compile a module carrying `inline`. It did not within {WALL:?} under a \
         {} GB address-space cap (took {wall:?}); C BEAM compiled the same source in {oracle_wall:?}.\n\
         This is the recorded parity gap — see \
         crates/dreamvm-cli/tests/fixtures/inline-copy-blowup/README.md for the reduction, the \
         profile, and everything already ruled out.",
        ADDRESS_SPACE_LIMIT_KB / 1_000_000,
    );
}

/// `no_inline` still works, and still means what it says.
///
/// The Gleam stages no longer need it -- the defect it worked around is fixed
/// -- but it is OTP's own option and DREAM has to honour it, so it keeps a
/// cheap check rather than losing coverage along with the workaround.
#[test]
fn no_inline_lets_dream_compile_the_same_module() {
    if otp_root().is_none() {
        return;
    }
    let fixture = fixture_dir().join("inline_blowup.erl");
    assert!(fixture.is_file(), "missing fixture {}", fixture.display());
    let scratch = support::tempdir("inline-copy-blowup-no-inline");

    let (ok, wall) = dream_compile(
        &fixture,
        &scratch,
        &[("ERL_COMPILER_OPTIONS", "'[no_inline]'")],
    );
    assert!(
        ok,
        "ERL_COMPILER_OPTIONS=[no_inline] must let DREAM compile the fixture (took {wall:?})."
    );
}

/// The same defect without a compiler in sight: `maps:put/3` of a value with
/// internal sharing, into a map past the 32-entry flat-map boundary.
///
/// Two hundred puts of a 20-deep shared DAG. C BEAM does it in 0 ms because it
/// stores a pointer. DREAM detaches -- deep-copies -- the value on every put,
/// and the copy unfolds the DAG into a tree, so it runs out of memory. The
/// flat-map half of the same fixture stays under 32 keys and passes on both
/// engines, which is what localises this to the HAMT path rather than to
/// `maps:put` generally.
///
/// The narrowest statement of the defect, and the one to read first if this
/// file ever fails again.
#[test]
fn dream_puts_a_shared_value_into_a_large_map() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let source = fixture_dir().join("hamt_put_sharing.erl");
    assert!(source.is_file(), "missing fixture {}", source.display());
    let scratch = support::tempdir("hamt-put-sharing");

    let compiled = Command::new(otp_root.join("bin").join("erlc"))
        .arg("-o")
        .arg(&scratch)
        .arg(&source)
        .status()
        .expect("run erlc");
    assert!(compiled.success(), "the fixture must compile on C BEAM");

    let script = "hamt_put_sharing:main().";
    let shell = format!(
        "ulimit -v {ADDRESS_SPACE_LIMIT_KB}; exec {} erl +S 1 -noshell -pa {} -eval '{script}'",
        dream_bin().display(),
        scratch.display()
    );
    let started = Instant::now();
    let status = Command::new("bash")
        .args(["-c", &shell])
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .expect("run the shared-value map fixture");
    assert!(
        status.success(),
        "DREAM must put a shared value into a large map without exhausting memory \
         (took {:?}). C BEAM does 200 such puts in 0 ms. See \
         crates/dreamvm-cli/tests/fixtures/inline-copy-blowup/README.md.",
        started.elapsed()
    );
}
