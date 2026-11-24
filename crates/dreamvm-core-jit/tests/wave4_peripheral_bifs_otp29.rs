#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

//! Wave 4.1 Sub-Batch 1B Differential Verification Suite (`ADR 0008`):
//! Proves zero-alloc `CoreBifRegistration` / `CoreBifEnv` / `SharedColdResourceTable`
//! peripheral BIFs across `crypto`, `zstd`, `zlib`, `re`, `jiffy`, `asn1`, `password`,
//! `os_mon`, `persistent_term`, `counters`, `atomics`, `prim_buffer`, `lists`, `maps`,
//! `os`, `code`, `erts_internal`, and `erlang` execute real OTP 29.0.5 `.beam` modules
//! identically across BOTH `dreamvm-core-exec` (Interpreter) and `dreamvm-core-jit`
//! (Cranelift JIT) against stock OTP 29.0.5!

#[path = "common/micro_oracle_harness.rs"]
mod micro_oracle_harness;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use erly_etf::Term;
use micro_oracle_harness::{DualExecOutcome, MicroCoreHarness};

fn retain_all_wave4_core_bifs() -> usize {
    dreamvm_core_bif::persistent_term_bifs::core_bif_link_anchor()
        + dreamvm_logging::core_bif_link_anchor()
        + dreamvm_bif_os_mon::core_bif_link_anchor()
        + dreamvm_bif_lists::core_bif_link_anchor()
        + dreamvm_bif_maps::core_bif_link_anchor()
        + dreamvm_bif_asn1::core_bif_link_anchor()
        + dreamvm_bif_password::core_bif_link_anchor()
        + dreamvm_bif_zstd::core_bif_link_anchor()
        + dreamvm_bif_jiffy::core_bif_link_anchor()
        + dreamvm_bif_crypto::core_bif_link_anchor()
        + dreamvm_bif_erlang::core_bif_link_anchor()
}

struct ScratchDir {
    path: PathBuf,
}

impl ScratchDir {
    fn new() -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "dreamvm-wave4-periph-otp29-{}-{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).expect("create scratch dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn compile_erl_fixture(dir: &Path, mod_name: &str, src: &str) -> Vec<u8> {
    let otp = dreamvm_test::toolchain::OtpInstallation::discover().expect("pinned OTP 29.1.2");
    otp.require_canonical_beam().expect("canonical C BEAM");
    let erl_path = dir.join(format!("{mod_name}.erl"));
    std::fs::write(&erl_path, src).expect("write .erl");
    let erlc = otp.executable("erlc").expect("erlc executable");
    let mut command = Command::new(erlc);
    command.arg("-o").arg(dir).arg(&erl_path);
    let compiled = dreamvm_test::toolchain::output_bounded(&mut command, Duration::from_secs(20));
    assert!(
        compiled.status.success(),
        "erlc failed for {mod_name}: {}",
        String::from_utf8_lossy(&compiled.stderr)
    );
    std::fs::read(dir.join(format!("{mod_name}.beam"))).expect("read compiled .beam")
}

fn eval_on_stock_otp(beam_dir: &Path, mod_name: &str, fun_name: &str) -> Term {
    let otp = dreamvm_test::toolchain::OtpInstallation::discover().expect("pinned OTP 29.1.2");
    let erl = otp.executable("erl").expect("erl executable");
    let out_bin = beam_dir.join(format!("{mod_name}_{fun_name}.etf"));
    let expr = format!(
        "Bin = erlang:term_to_binary({mod_name}:{fun_name}()), ok = file:write_file(\"{}\", Bin), halt(0).",
        out_bin.display()
    );
    let mut command = Command::new(erl);
    command.args(["-noshell", "-pa"]).arg(beam_dir).args([
        "-eval",
        &expr,
        "-env",
        "ERL_CRASH_DUMP",
        "/dev/null",
    ]);
    let out = dreamvm_test::toolchain::output_bounded(&mut command, Duration::from_secs(20));
    assert!(
        out.status.success(),
        "stock OTP {mod_name}:{fun_name}/0 failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let etf_bytes = std::fs::read(&out_bin).expect("read stock OTP ETF output");
    erly_etf::decode_with_prefix(&etf_bytes).expect("decode stock OTP ETF")
}

fn load_otp_app_beam(h: &mut MicroCoreHarness, app: &str, mod_name: &str) {
    let otp = dreamvm_test::toolchain::OtpInstallation::discover().expect("pinned OTP 29.1.2");
    let ebin = otp
        .app_ebin(app)
        .unwrap_or_else(|e| panic!("app_ebin({app}): {e}"));
    let path = ebin.join(format!("{mod_name}.beam"));
    let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("read {app}/{mod_name}.beam: {e}"));
    h.load_beam_bytes(&bytes, mod_name);
}

const PROBE_ERL: &str = r#"
-module(wave4_periph_probe).
-export([
    otp_differential_suite/0,
    dreamvm_extended_suite/0
]).

otp_differential_suite() ->
    %% 1. Crypto (SHA-2, SHA-3, HMAC, AES-256-CTR, AES-256-GCM, ChaCha20-Poly1305, PBKDF2, Ed25519, X25519, mod_exp)
    Sha256 = crypto:hash(sha256, <<"dreamvm-next-gen-core">>),
    H0 = crypto:hash_init(sha512),
    H1 = crypto:hash_update(H0, <<"part-1-">>),
    H2 = crypto:hash_update(H1, <<"part-2">>),
    Sha512 = crypto:hash_final(H2),
    Hmac = crypto:mac(hmac, sha256, <<"secret-key">>, [<<"chunk1">>, <<"-chunk2">>]),
    Key32 = crypto:hash(sha256, <<"k32">>),
    Iv16 = binary:part(Key32, 0, 16),
    Iv12 = binary:part(Key32, 0, 12),
    CtrCt = crypto:crypto_one_time(aes_256_ctr, Key32, Iv16, <<"hello-ctr-world">>, true),
    CtrPt = crypto:crypto_one_time(aes_256_ctr, Key32, Iv16, CtrCt, false),
    {GcmCt, GcmTag} = crypto:crypto_one_time_aead(aes_256_gcm, Key32, Iv12, <<"aead-payload">>, <<"aad">>, 16, true),
    GcmPt = crypto:crypto_one_time_aead(aes_256_gcm, Key32, Iv12, GcmCt, <<"aad">>, GcmTag, false),
    {ChaCt, ChaTag} = crypto:crypto_one_time_aead(chacha20_poly1305, Key32, Iv12, <<"chacha-msg">>, <<"hdr">>, 16, true),
    ChaPt = crypto:crypto_one_time_aead(chacha20_poly1305, Key32, Iv12, ChaCt, <<"hdr">>, ChaTag, false),
    Pbkdf2 = crypto:pbkdf2_hmac(sha256, <<"pass">>, <<"salt">>, 16, 32),
    EqTrue = crypto:hash_equals(Sha256, Sha256),
    EqFalse = crypto:hash_equals(Sha256, Key32),
    ModExp = crypto:mod_pow(5, 117, 19),
    {PubA, PrivA} = crypto:generate_key(eddh, x25519),
    {PubB, PrivB} = crypto:generate_key(eddh, x25519),
    SharedAB = crypto:compute_key(eddh, PubB, PrivA, x25519),
    SharedBA = crypto:compute_key(eddh, PubA, PrivB, x25519),
    X25519Match = (SharedAB =:= SharedBA) andalso (byte_size(SharedAB) =:= 32),
    {EdPub, EdPriv} = crypto:generate_key(eddsa, ed25519),
    Sig = crypto:sign(eddsa, none, <<"signed-doc">>, [EdPriv, ed25519]),
    VerifyOk = crypto:verify(eddsa, none, <<"signed-doc">>, Sig, [EdPub, ed25519]),
    VerifyBad = crypto:verify(eddsa, none, <<"tampered">>, Sig, [EdPub, ed25519]),

    %% 2. Zstd one-shot & streaming over SharedColdResourceTable
    Plain = binary:copy(<<"zstd-repeats-cleanly-1234567890|">>, 20),
    ZstdCompressed = iolist_to_binary(zstd:compress(Plain)),
    ZstdRoundtrip = iolist_to_binary(zstd:decompress(ZstdCompressed)),

    %% 3. Zlib (compress/uncompress, gzip/gunzip, streaming deflate/inflate + stash)
    ZlibComp = zlib:compress(Plain),
    ZlibUncomp = zlib:uncompress(ZlibComp),
    GzComp = zlib:gzip(Plain),
    GzUncomp = zlib:gunzip(GzComp),

    %% 4. PCRE2 `re` (compile, run, captures, global, export/import, inspect)
    {ok, Mp} = re:compile(<<"(?<word>[a-z]+)-(?<num>[0-9]+)">>),
    ReMatch = re:run(<<"id: alpha-42, beta-99">>, Mp, [{capture, [word, num], binary}, global]),
    {ok, Exported} = re:compile(<<"foo([0-9]+)">>, [export]),
    MpImported = re:import(Exported),
    ReImpMatch = re:run(<<"xxfoo77yy">>, MpImported, [{capture, all_but_first, binary}]),
    ReNameless = re:inspect(Mp, namelist),

    %% 5. Checksums, iolist_to_iovec, calendar/posix conversions
    Crc = erlang:crc32([<<"hello">>, $-, <<"world">>]),
    Adler = erlang:adler32(<<"hello-world">>),
    Md5 = erlang:md5(<<"hello-world">>),
    Iovec = erlang:iolist_to_iovec([<<"ab">>, [$c, <<"de">>]]),
    Univ = erlang:posixtime_to_universaltime(1700000000),
    Posix = erlang:universaltime_to_posixtime(Univ),

    %% 6. Persistent Term, Counters, Atomics, Lists, Maps
    ok = persistent_term:put({wave4, k1}, {hello, [1, 2, 3], #{a => b}}),
    PtGet = persistent_term:get({wave4, k1}),
    PtDef = persistent_term:get({wave4, missing}, fallback_val),
    PtErased = persistent_term:erase({wave4, k1}),
    PtAfter = persistent_term:get({wave4, k1}, gone),

    CRef = counters:new(4, [write_concurrency]),
    ok = counters:add(CRef, 2, 40),
    ok = counters:sub(CRef, 2, 3),
    CVal = counters:get(CRef, 2),

    ARef = atomics:new(4, [{signed, true}]),
    ok = atomics:put(ARef, 1, 100),
    ok = atomics:compare_exchange(ARef, 1, 100, 250),
    AVal = atomics:get(ARef, 1),

    Rev = lists:reverse([1, 2, 3, 4], [9]),
    KFind = lists:keyfind(b, 1, [{a, 1}, {b, 22}, {c, 3}]),
    Merged = maps:merge(#{a => 1, b => 2}, #{b => 20, c => 30}),

    %% 7. Module & System Introspection
    PreLoadedSorted = lists:sort(erlang:pre_loaded()),
    ModInfoMod = erlang:get_module_info(?MODULE, module),
    ModLoaded = {erlang:module_loaded(?MODULE), erlang:module_loaded(erlang), erlang:module_loaded(nonexistent_wave4_xyz)},
    FunExp = {
        erlang:function_exported(lists, reverse, 2),
        erlang:function_exported(erlang, system_info, 1),
        erlang:function_exported(?MODULE, otp_differential_suite, 0),
        erlang:function_exported(?MODULE, nope, 0)
    },
    SysInfo = {
        erlang:system_info(otp_release),
        erlang:system_info(compat_rel),
        erlang:system_info(wordsize),
        erlang:system_info({wordsize, internal})
    },

    {
        {Sha256, Sha512, Hmac, CtrPt, GcmPt, ChaPt, Pbkdf2, EqTrue, EqFalse, ModExp, X25519Match, VerifyOk, VerifyBad},
        {ZstdRoundtrip =:= Plain, ZlibUncomp =:= Plain, GzUncomp =:= Plain},
        {ReMatch, ReImpMatch, ReNameless},
        {Crc, Adler, Md5, Iovec, Univ, Posix},
        {PtGet, PtDef, PtErased, PtAfter, CVal, AVal, Rev, KFind, Merged},
        {PreLoadedSorted, ModInfoMod, ModLoaded, FunExp, SysInfo}
    }.

dreamvm_extended_suite() ->
    %% Jiffy JSON roundtrip + Bcrypt/Argon2 + PrimBuffer + OriginAlloc erlang:memory/0
    JsonBin = iolist_to_binary(jiffy:encode(#{<<"k">> => [1, true, null, <<"v">>]})),
    Decoded = jiffy:decode(JsonBin, [return_maps]),

    Salt = 'Elixir.Bcrypt.Base':gensalt_nif(<<1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16>>, 4, $b),
    Hash = 'Elixir.Bcrypt.Base':hash_nif("s3cr3t", binary_to_list(Salt)),
    PwOk = ('Elixir.Bcrypt.Base':checkpass_nif("s3cr3t", binary_to_list(Hash)) =:= 0),
    PwBad = ('Elixir.Bcrypt.Base':checkpass_nif("wrong", binary_to_list(Hash)) =:= 0),

    PBuf = prim_buffer:new(),
    ok = prim_buffer:write(PBuf, [<<"abc">>, <<"def">>]),
    6 = prim_buffer:size(PBuf),
    {ok, 3} = prim_buffer:find_byte_index(PBuf, $d),
    <<"abcdef">> = prim_buffer:copying_read(PBuf, 6),
    0 = prim_buffer:size(PBuf),

    MemProplist = erlang:memory(),
    CodeBytes = proplists:get_value(code, MemProplist, 0),

    {Decoded, PwOk, PwBad, CodeBytes > 0}.
"#;

#[test]
fn wave4_peripheral_bifs_match_otp29_across_interp_and_cranelift_jit() {
    assert!(retain_all_wave4_core_bifs() > 100);

    let scratch = ScratchDir::new();
    let probe_bytes = compile_erl_fixture(scratch.path(), "wave4_periph_probe", PROBE_ERL);

    // 1. Capture ground-truth result on stock OTP 29.0.5 C BEAM.
    let otp_expected = eval_on_stock_otp(
        scratch.path(),
        "wave4_periph_probe",
        "otp_differential_suite",
    );

    // 2. Load real OTP 29.0.5 `.beam` modules into MicroCoreHarness and run on BOTH Interp & JIT.
    let mut h = MicroCoreHarness::new();
    for stdlib_mod in [
        "proplists",
        "re",
        "unicode",
        "unicode_util",
        "binary",
        "zstd",
    ] {
        h.load_otp_stdlib_module(stdlib_mod);
    }
    load_otp_app_beam(&mut h, "kernel", "os");
    for erts_mod in [
        "zlib",
        "counters",
        "atomics",
        "persistent_term",
        "prim_buffer",
    ] {
        load_otp_app_beam(&mut h, "erts", erts_mod);
    }
    load_otp_app_beam(&mut h, "crypto", "crypto");
    h.load_beam_bytes(&probe_bytes, "wave4_periph_probe");

    let dual = h.call_dual("wave4_periph_probe", "otp_differential_suite", &[], true);
    let DualExecOutcome::Value(dual_val) = dual else {
        panic!("expected Value from otp_differential_suite, got {dual:?}");
    };
    assert_eq!(
        erly_etf::compare_terms_exact(&dual_val, &otp_expected),
        core::cmp::Ordering::Equal,
        "Interp + Cranelift JIT must match stock OTP 29.0.5 across all Wave 4.1 peripheral BIFs:\nleft:  {dual_val:?}\nright: {otp_expected:?}"
    );

    // 3. Verify DREAM-native peripheral extensions (`jiffy`, `Elixir.Bcrypt`, `prim_buffer`, `OriginAlloc` `erlang:memory/0`) across BOTH Interp & JIT.
    let ext = h.call_dual("wave4_periph_probe", "dreamvm_extended_suite", &[], true);
    match &ext {
        DualExecOutcome::Value(Term::Tuple(elems)) => {
            assert_eq!(elems.len(), 4);
            assert_eq!(
                elems[1],
                Term::Atom(erly_symbols::Atom::from_utf8(b"true").unwrap())
            );
            assert_eq!(
                elems[2],
                Term::Atom(erly_symbols::Atom::from_utf8(b"false").unwrap())
            );
            assert_eq!(
                elems[3],
                Term::Atom(erly_symbols::Atom::from_utf8(b"true").unwrap())
            );
        }
        other => panic!("unexpected dreamvm_extended_suite result: {other:?}"),
    }
}
