//! Immutable application assets use ordinary BEAM file and socket ownership.

#![forbid(unsafe_code)]
#![cfg(all(feature = "beam-std", feature = "ports"))]

use std::io::{Cursor, Write};
use std::time::Duration;

use dreamvm_core_code::{APPLICATION_FILE_MODE, APPLICATION_INDEX_HEADER};
use dreamvm_host_runtime::{ApplicationBundle, EmbeddedApplication, RuntimeBundle, Vm, VmConfig};
use sha2::{Digest, Sha256};

fn asset() -> Vec<u8> {
    (0..262_144).map(|i| (i % 251) as u8).collect()
}

fn bundle() -> (ApplicationBundle, String) {
    let app =
        b"{application,asset_sendfile_probe,[{vsn,\"1.0.0\"},{modules,[asset_sendfile_probe]}]}.";
    let bytes = asset();
    let beam = include_bytes!("fixtures/asset_sendfile_probe-1.0.0/ebin/asset_sendfile_probe.beam");
    let entries = [
        ("ebin/asset_sendfile_probe.app", app.as_slice()),
        ("ebin/asset_sendfile_probe.beam", beam.as_slice()),
        ("priv/asset.bin", bytes.as_slice()),
    ];
    let mut index =
        format!("{APPLICATION_INDEX_HEADER}\nname=asset_sendfile_probe\nversion=1.0.0\n");
    for (path, bytes) in entries {
        let digest: String = Sha256::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        index.push_str(&format!(
            "file={path}\t{}\t{:o}\t{digest}\n",
            bytes.len(),
            APPLICATION_FILE_MODE
        ));
    }
    let mut archive = Vec::new();
    {
        let mut zip = zip::ZipWriter::new(Cursor::new(&mut archive));
        let options = zip::write::FileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .unix_permissions(APPLICATION_FILE_MODE);
        zip.start_file(".dreamvm/index", options).unwrap();
        zip.write_all(index.as_bytes()).unwrap();
        for (path, bytes) in entries {
            zip.start_file(path, options).unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap();
    }
    let application =
        EmbeddedApplication::from_zip_bytes("asset_sendfile_probe", "1.0.0", archive).unwrap();
    let path = format!("{}/priv/asset.bin", application.root());
    (ApplicationBundle::new([application]).unwrap(), path)
}

fn vm() -> (Vm, String) {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP required");
    let (applications, path) = bundle();
    let vm = Vm::start_blocking(
        VmConfig::new()
            .runtime_bundle(RuntimeBundle::minimal(applications))
            .library_dir(otp.root().join("lib"))
            .start_application("kernel"),
    )
    .unwrap();
    (vm, path)
}

#[test]
fn immutable_bundle_assets_use_standard_classic_sendfile() {
    let (vm, path) = vm();
    let summary: String = vm
        .node()
        .eval_blocking(
            "asset_sendfile_probe",
            "classic",
            &[path],
            Duration::from_secs(15),
        )
        .unwrap();
    assert_eq!(summary, "{classic,0,0,{ok,262144},true,5,5,true}");
    let _ = vm.stop_blocking();
}

#[test]
fn immutable_and_host_sendfile_ranges_and_cursors_match_stock_otp() {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    otp.require_canonical_beam()
        .expect("independent stock OTP oracle");
    let scratch = tempfile::tempdir().unwrap();
    let host_path = scratch.path().join("asset.bin");
    std::fs::write(&host_path, asset()).unwrap();
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/asset_sendfile_probe-1.0.0/ebin");
    let oracle = std::process::Command::new(otp.executable("erl").unwrap())
        .args(["+S", "2:2", "-noshell", "-pa"])
        .arg(fixture)
        .args([
            "-eval",
            "P=os:getenv(\"DREAMVM_ASSET_PATH\"),lists:foreach(fun(R)->io:format(\"asset|~s~n\",[R]) end,asset_sendfile_probe:matrix(P)++asset_sendfile_probe:roles(P)++asset_sendfile_probe:ownership(P)++[asset_sendfile_probe:continuation(P)]),halt().",
        ])
        .env("DREAMVM_ASSET_PATH", &host_path)
        .output()
        .unwrap();
    assert!(
        oracle.status.success(),
        "stock oracle: {}",
        String::from_utf8_lossy(&oracle.stderr)
    );
    let expected = String::from_utf8(oracle.stdout)
        .unwrap()
        .lines()
        .filter_map(|line| line.strip_prefix("asset|").map(str::to_owned))
        .collect::<Vec<_>>();
    assert_eq!(expected.len(), 27);
    assert_eq!(
        expected.last().map(String::as_str),
        Some("{true,true,ok,true}"),
        "the stock oracle must take the sendfile continuation"
    );
    let (vm, immutable_path) = vm();
    for path in [host_path.to_str().unwrap().to_owned(), immutable_path] {
        let actual: Vec<String> = vm
            .node()
            .eval_blocking(
                "asset_sendfile_probe",
                "matrix",
                std::slice::from_ref(&path),
                Duration::from_secs(15),
            )
            .unwrap();
        let roles: Vec<String> = vm
            .node()
            .eval_blocking(
                "asset_sendfile_probe",
                "roles",
                std::slice::from_ref(&path),
                Duration::from_secs(10),
            )
            .unwrap();
        let ownership: Vec<String> = vm
            .node()
            .eval_blocking(
                "asset_sendfile_probe",
                "ownership",
                std::slice::from_ref(&path),
                Duration::from_secs(10),
            )
            .unwrap();
        let continuation: String = vm
            .node()
            .eval_blocking(
                "asset_sendfile_probe",
                "continuation",
                &[path],
                Duration::from_secs(10),
            )
            .unwrap();
        let mut actual = actual;
        actual.extend(roles);
        actual.extend(ownership);
        actual.push(continuation);
        assert_eq!(actual, expected);
    }
    let _ = vm.stop_blocking();
}

/// `file:sendfile/5` to a `socket` takes any count a `size_t` holds.
const LARGE_COUNT_ERL: &str = r#"
-module(sendfile_count_probe).
-export([run/1]).

run(Path) ->
    [send(Path, Count) || Count <- [1 bsl 63, (1 bsl 64) - 1]].

send(Path, Count) ->
    {ok, L} = socket:open(inet, stream, tcp),
    ok = socket:bind(L, #{family => inet, addr => {127, 0, 0, 1}, port => 0}),
    ok = socket:listen(L),
    {ok, To} = socket:sockname(L),
    Parent = self(),
    spawn_link(fun() ->
        {ok, C} = socket:open(inet, stream, tcp),
        ok = socket:connect(C, To),
        Parent ! {received, receive_all(C, 0)}
    end),
    {ok, S} = socket:accept(L, 5000),
    {ok, Fd} = file:open(Path, [read, raw, binary]),
    Result = file:sendfile(Fd, S, 0, Count, []),
    [ok = socket:close(X) || X <- [S, L]],
    ok = file:close(Fd),
    Got = receive {received, N} -> N after 5000 -> timeout end,
    iolist_to_binary(io_lib:format("~0p", [{Result, Got}])).

receive_all(C, N) ->
    case socket:recv(C, 0, 5000) of
        {ok, Bytes} -> receive_all(C, N + byte_size(Bytes));
        {error, closed} -> N
    end.
"#;

#[test]
fn sendfile_takes_a_count_above_the_signed_range() {
    let probe = dreamvm_test_toolchain::OtpOraclePool::global()
        .expect("pinned OTP toolchain")
        .compile_erl(LARGE_COUNT_ERL, Duration::from_secs(15))
        .expect("the probe compiles");
    let scratch = tempfile::tempdir().unwrap();
    let host_path = scratch.path().join("asset.bin");
    std::fs::write(&host_path, asset()).unwrap();
    let (vm, immutable_path) = vm();
    vm.node().load_beam_bytes_blocking(&probe.bytes).unwrap();
    for path in [immutable_path, host_path.to_str().unwrap().to_owned()] {
        let sent: Vec<String> = vm
            .node()
            .eval_blocking(
                "sendfile_count_probe",
                "run",
                &[path],
                Duration::from_secs(20),
            )
            .unwrap();
        assert_eq!(sent, ["{{ok,262144},262144}"; 2]);
    }
    let _ = vm.stop_blocking();
}
