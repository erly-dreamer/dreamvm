//! End-to-end `.beam` differential for `erlang:list_to_existing_atom/1` and
//! `erlang:binary_to_existing_atom/1,2` vs OTP 29.0.5.
//!
//! The `badarg`-on-absent path has constructed-input unit coverage in
//! `dreamvm-bif-erlang`, but there was no faithful end-to-end `.beam`
//! differential pinning the *membership* semantics through the full dispatch
//! path: a compiled module that references an atom as a literal (so it lives in
//! the atom table at load) must let `*_existing_atom` resolve it, while a
//! never-referenced name must raise `badarg`, and a name that only becomes
//! "existing" after a runtime `list_to_atom/1` must flip from `badarg` to the
//! atom across that call.
//!
//! Two `*_existing_atom` BEAM facts the escript leans on:
//!
//! - erlc constant-folds `list_to_atom("literal")` (and the `binary` variants)
//!   into an *atom literal* in the compiled module, so any name that appears as
//!   a literal argument is already in the table at load. The runtime-membership
//!   boundary (case `d`) therefore builds its name with `string:tokens/2` +
//!   `lists:join/2`, which erlc does NOT fold, so the atom is genuinely absent
//!   until the runtime `list_to_atom/1` creates it.
//! - `binary_to_existing_atom/2` encoding: an existing ASCII atom resolves under
//!   both `utf8` and `latin1`; a lone high byte (`<<200>>`) is valid `latin1`
//!   (codepoint 200) but invalid `utf8` (-> `badarg`), and the same codepoint
//!   reached via the two-byte utf8 sequence `<<16#C3,16#88>>` resolves to the
//!   one atom created under either encoding.

mod support;

use support::{TempFile, otp_root, tempfile};

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn otp_bin(otp_root: &Path, name: &str) -> PathBuf {
    otp_root.join("bin").join(name)
}

fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm missing: {bin:?}");
    bin
}

fn write_escript(tag: &str, body: &str) -> TempFile {
    tempfile(&format!("existing-atom-{tag}"), ".escript", body)
}

fn run_escript(bin: &Path, prefix: &[&str], script: &Path, otp_root: &Path) -> String {
    let mut cmd = Command::new(bin);
    cmd.args(prefix)
        .arg(script)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let out = cmd.output().expect("spawn escript");
    assert!(
        out.status.success(),
        "escript {bin:?} failed: status={}\nstdout:\n{}\nstderr:\n{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    // Keep only tag=value lines (lines containing '=').
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| l.contains('='))
        .map(|l| format!("{l}\n"))
        .collect()
}

/// `list_to_existing_atom/1` and `binary_to_existing_atom/1,2` must match OTP on
/// membership (literal-present, never-referenced, runtime-created boundary) and
/// on the `utf8`/`latin1` encoding edges.
#[test]
fn existing_atom_membership_and_encoding_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let body = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Pr = fun(Tag, V) -> io:format("~s=~0tp~n", [Tag, V]) end,
    Bg = fun(F) -> try F() catch C:E -> {C, E} end end,
    %% Force these names into the atom table as compile-time literals.
    _Keep = [dream_lte_present_zzq1, dream_btea_present_zzq2],
    %% (a) name present as a literal -> *_existing_atom resolves it
    Pr("lte_existing",  Bg(fun() -> list_to_existing_atom("dream_lte_present_zzq1") end)),
    Pr("btea_existing", Bg(fun() -> binary_to_existing_atom(<<"dream_btea_present_zzq2">>) end)),
    %% (b) never-referenced name -> badarg
    Pr("lte_absent",  Bg(fun() -> list_to_existing_atom("dream_never_referenced_qqx9") end)),
    %% Unlike list_to_atom/1, an overlong existing-only name is badarg.
    Pr("lte_overlong", Bg(fun() -> list_to_existing_atom(lists:duplicate(256, $a)) end)),
    Pr("btea_absent", Bg(fun() -> binary_to_existing_atom(<<"dream_never_referenced_qqx8">>) end)),
    Pr("bta_overlong", Bg(fun() -> binary_to_atom(binary:copy(<<"a">>, 256)) end)),
    Pr("btea_overlong", Bg(fun() -> binary_to_existing_atom(binary:copy(<<"a">>, 256)) end)),
    Pr("bta_nonbinary", Bg(fun() -> binary_to_atom(42) end)),
    Pr("bta_partial", Bg(fun() -> binary_to_atom(<<1:1>>) end)),
    <<_:1,Unaligned:24/bitstring>> = <<0:1,"abc">>,
    Pr("bta_unaligned", binary_to_atom(Unaligned)),
    %% (c) existing ASCII atom resolves under both utf8 and latin1
    Pr("btea_utf8_existing",   Bg(fun() -> binary_to_existing_atom(<<"dream_btea_present_zzq2">>, utf8) end)),
    Pr("btea_latin1_existing", Bg(fun() -> binary_to_existing_atom(<<"dream_btea_present_zzq2">>, latin1) end)),
    %% invalid utf8 byte -> badarg regardless of the table
    Pr("btea_utf8_badbyte", Bg(fun() -> binary_to_existing_atom(<<200>>, utf8) end)),
    %% (d) boundary: a runtime-built name (string:tokens/lists:join are NOT
    %%     erlc-folded) is absent until list_to_atom/1 creates it.
    Name = lists:flatten(lists:join("_", string:tokens("dream dyn boundary CCC333", " "))),
    Pr("boundary_name",   Name),
    Pr("lte_before_make", Bg(fun() -> list_to_existing_atom(Name) end)),
    _ = list_to_atom(Name),
    Pr("lte_after_make",  Bg(fun() -> list_to_existing_atom(Name) end)),
    %% (e) encoding cross-check on a high-codepoint atom (codepoint 200):
    %%     latin1 <<200>> and utf8 <<0xC3,0x88>> name the same atom; utf8 <<200>>
    %%     is invalid -> badarg.
    _C200 = binary_to_atom(<<200>>, latin1),
    Pr("btea_latin1_cp200",   Bg(fun() -> binary_to_existing_atom(<<200>>, latin1) end)),
    Pr("btea_utf8_cp200",     Bg(fun() -> binary_to_existing_atom(<<16#C3, 16#88>>, utf8) end)),
    Pr("btea_utf8_cp200_bad", Bg(fun() -> binary_to_existing_atom(<<200>>, utf8) end)),
    %% (f) Build the binary at runtime, so atom conversion remains a real call.
    %% Exactly 255 four-byte scalars fit the 1020-byte UTF-8 name bound.
    MaxUtf8 = binary:copy(<<16#F0,16#9F,16#98,16#80>>, 255),
    MaxAtom = binary_to_atom(MaxUtf8, utf8),
    Pr("bta_max_utf8_bytes", byte_size(MaxUtf8)),
    Pr("bta_max_utf8_roundtrip", atom_to_binary(MaxAtom, utf8) =:= MaxUtf8),
    Pr("btea_max_utf8_same", binary_to_existing_atom(MaxUtf8, utf8) =:= MaxAtom),
    Empty = binary:part(MaxUtf8, 0, 0),
    Pr("bta_empty", binary_to_atom(Empty)),
    Pr("btea_empty", binary_to_existing_atom(Empty)),
    %% The byte bound wins over invalid UTF-8, but an invalid encoding wins
    %% over that bound. Latin-1 has the narrower 255-byte character bound.
    InvalidTooLong = <<255,(binary:copy(<<0>>, 1020))/binary>>,
    Pr("bta_invalid_1021", Bg(fun() -> binary_to_atom(InvalidTooLong, utf8) end)),
    Pr("btea_invalid_1021", Bg(fun() -> binary_to_existing_atom(InvalidTooLong, utf8) end)),
    Latin1TooLong = binary:copy(<<200>>, 256),
    Pr("bta_latin1_256", Bg(fun() -> binary_to_atom(Latin1TooLong, latin1) end)),
    Pr("btea_latin1_256", Bg(fun() -> binary_to_existing_atom(Latin1TooLong, latin1) end)),
    Pr("bta_bad_encoding_1021", Bg(fun() -> binary_to_atom(InvalidTooLong, bogus) end)),
    Pr("btea_bad_encoding_1021", Bg(fun() -> binary_to_existing_atom(InvalidTooLong, bogus) end)),
    halt(0).
"#;
    let script = write_escript("membership", body);
    let otp_out = run_escript(&otp_bin(&otp_root, "escript"), &[], &script, &otp_root);
    let dream_out = run_escript(&dream_bin(), &["escript"], &script, &otp_root);
    assert!(!otp_out.is_empty(), "OTP produced no output; check escript");
    let boundary_tags = [
        "bta_max_utf8_bytes",
        "bta_max_utf8_roundtrip",
        "btea_max_utf8_same",
        "bta_empty",
        "btea_empty",
        "bta_invalid_1021",
        "btea_invalid_1021",
        "bta_latin1_256",
        "btea_latin1_256",
        "bta_bad_encoding_1021",
        "btea_bad_encoding_1021",
    ];
    for (engine, output) in [("OTP", &otp_out), ("DREAM", &dream_out)] {
        for tag in &boundary_tags {
            let prefix = format!("{tag}=");
            assert_eq!(
                output
                    .lines()
                    .filter(|line| line.starts_with(&prefix))
                    .count(),
                1,
                "{engine} must report boundary {tag} exactly once; output:\n{output}",
            );
        }
    }
    assert_eq!(
        dream_out, otp_out,
        "DREAM *_existing_atom diverged from OTP 29.0.5\n\
         --- OTP ---\n{otp_out}\n--- DREAM ---\n{dream_out}"
    );
}
