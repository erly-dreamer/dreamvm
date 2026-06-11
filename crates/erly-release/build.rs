//! Build script for erly-release.
//!
//! Generates the test fixture tarballs into `tests/fixtures/` at build time
//! if they do not already exist. Committed fixtures take precedence; this
//! script is a fallback for fresh checkouts or CI environments where the
//! binary blobs are not present.
//!
//! The fixtures are hand-built using the `tar` and `flate2` crates (pure Rust,
//! no OTP required). See `tests/fixtures/README.md` for the rationale.

use std::io::Write;

fn main() {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    let fixtures_dir = std::path::Path::new(&manifest_dir).join("tests/fixtures");

    std::fs::create_dir_all(&fixtures_dir).expect("creating fixtures dir");

    let minimal_path = fixtures_dir.join("minimal_release.tar");
    let comprehensive_path = fixtures_dir.join("comprehensive_release.tar.gz");

    if !minimal_path.exists() {
        let tar_bytes = build_minimal_tar();
        std::fs::write(&minimal_path, &tar_bytes).expect("writing minimal_release.tar");
        eprintln!("cargo:warning=generated {}", minimal_path.display());
    }

    if !comprehensive_path.exists() {
        let gz_bytes = build_comprehensive_tar_gz();
        std::fs::write(&comprehensive_path, &gz_bytes)
            .expect("writing comprehensive_release.tar.gz");
        eprintln!("cargo:warning=generated {}", comprehensive_path.display());
    }

    // Re-run only if build.rs itself changes.
    println!("cargo:rerun-if-changed=build.rs");
}

// ---------------------------------------------------------------------------
// Erlang source-text helpers
// ---------------------------------------------------------------------------

/// Quote a string value for an Erlang term.
///
/// Double-quotes and backslashes inside the value are escaped.
fn erlang_quote_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

/// Build Erlang source-text bytes for
/// `{release, {Name, Vsn}, {erts, ErtsVsn}, Apps}.`
///
/// OTP's `systools:make_tar/2,3` copies the `.rel` file verbatim from disk
/// into the tarball.  `.rel` files are Erlang source text (period-terminated
/// term in `file:consult/1` format), not ETF.  Fixtures must match what real
/// OTP tarballs contain.
fn build_rel_source(
    name: &str,
    vsn: &str,
    erts_vsn: &str,
    apps: &[(&str, &str, Option<&str>, &[&str])],
) -> Vec<u8> {
    let apps_str: Vec<String> = apps
        .iter()
        .map(|(app, app_vsn, start_type, inc_apps)| {
            let vsn_s = erlang_quote_string(app_vsn);
            match (start_type, inc_apps.is_empty()) {
                (None, true) => format!("{{{app}, {vsn_s}}}"),
                (Some(t), true) => format!("{{{app}, {vsn_s}, {t}}}"),
                (None, false) => {
                    let incs = inc_apps.join(", ");
                    format!("{{{app}, {vsn_s}, [{incs}]}}")
                }
                (Some(t), false) => {
                    let incs = inc_apps.join(", ");
                    format!("{{{app}, {vsn_s}, {t}, [{incs}]}}")
                }
            }
        })
        .collect();

    let name_s = erlang_quote_string(name);
    let vsn_s = erlang_quote_string(vsn);
    let erts_vsn_s = erlang_quote_string(erts_vsn);
    let apps_joined = apps_str.join(", ");

    format!("{{release, {{{name_s}, {vsn_s}}}, {{erts, {erts_vsn_s}}}, [{apps_joined}]}}.\n")
        .into_bytes()
}

/// A stub BEAM file header (IFF "FOR1" container signature + minimal valid structure).
fn stub_beam() -> Vec<u8> {
    // Minimal BEAM: FOR1 <size:32> BEAM AtU8 <chunk-size:32> [no atoms]
    // This is enough for the walker (which does not parse BEAM content).
    let mut out = Vec::new();
    // IFF header: "FOR1", total content size (big-endian u32), "BEAM"
    out.extend_from_slice(b"FOR1");
    // Content = "BEAM" (4) + "AtU8" (4) + chunk-size (4) = 12 bytes.
    out.extend_from_slice(&12u32.to_be_bytes());
    out.extend_from_slice(b"BEAM");
    // AtU8 chunk: id + size (0) -- minimal valid chunk
    out.extend_from_slice(b"AtU8");
    out.extend_from_slice(&0u32.to_be_bytes()); // chunk size = 0
    out
}

/// A stub .app file (Erlang source term -- just bytes, not ETF).
fn stub_app(app: &str, vsn: &str, modules: &[&str]) -> Vec<u8> {
    let mods = modules.join(", ");
    format!("{{application, {app}, [{{vsn, \"{vsn}\"}}, {{modules, [{mods}]}}]}}.\n").into_bytes()
}

// ---------------------------------------------------------------------------
// Tar entry helper
// ---------------------------------------------------------------------------

fn add_entry(builder: &mut tar::Builder<Vec<u8>>, path: &str, data: &[u8]) {
    let mut header = tar::Header::new_gnu();
    header.set_size(data.len() as u64);
    header.set_mode(0o644);
    header.set_mtime(0);
    header.set_cksum();
    builder
        .append_data(&mut header, path, data)
        .unwrap_or_else(|e| panic!("append {path}: {e}"));
}

// ---------------------------------------------------------------------------
// Minimal tarball (uncompressed)
// ---------------------------------------------------------------------------

fn build_minimal_tar() -> Vec<u8> {
    let vsn = "1.0.0";
    let erts_vsn = "14.0";

    let rel_bytes = build_rel_source(
        "myapp",
        vsn,
        erts_vsn,
        &[
            ("kernel", "9.0", None, &[]),
            ("stdlib", "5.0", None, &[]),
            ("sasl", "4.2", None, &[]),
            ("myapp", "1.0.0", None, &[]),
        ],
    );

    let mut b = tar::Builder::new(Vec::new());

    // kernel
    add_entry(&mut b, "lib/kernel-9.0/ebin/kernel.beam", &stub_beam());
    add_entry(
        &mut b,
        "lib/kernel-9.0/ebin/kernel.app",
        &stub_app("kernel", "9.0", &["kernel"]),
    );

    // stdlib
    add_entry(&mut b, "lib/stdlib-5.0/ebin/stdlib.beam", &stub_beam());
    add_entry(
        &mut b,
        "lib/stdlib-5.0/ebin/stdlib.app",
        &stub_app("stdlib", "5.0", &["stdlib"]),
    );

    // sasl
    add_entry(&mut b, "lib/sasl-4.2/ebin/sasl.beam", &stub_beam());
    add_entry(&mut b, "lib/sasl-4.2/ebin/alarm_handler.beam", &stub_beam());
    add_entry(
        &mut b,
        "lib/sasl-4.2/ebin/sasl.app",
        &stub_app("sasl", "4.2", &["sasl", "alarm_handler"]),
    );

    // myapp
    add_entry(&mut b, "lib/myapp-1.0.0/ebin/myapp.beam", &stub_beam());
    add_entry(
        &mut b,
        "lib/myapp-1.0.0/ebin/myapp_worker.beam",
        &stub_beam(),
    );
    add_entry(
        &mut b,
        "lib/myapp-1.0.0/ebin/myapp.app",
        &stub_app("myapp", "1.0.0", &["myapp", "myapp_worker"]),
    );

    // releases
    add_entry(&mut b, &format!("releases/{vsn}/myapp.rel"), &rel_bytes);

    b.into_inner().expect("tar build")
}

// ---------------------------------------------------------------------------
// Comprehensive tarball (gzip-compressed)
// ---------------------------------------------------------------------------

fn build_comprehensive_tar_gz() -> Vec<u8> {
    let vsn = "2.0.0";
    let erts_vsn = "14.0";

    let rel_bytes = build_rel_source(
        "myapp",
        vsn,
        erts_vsn,
        &[
            ("kernel", "9.0", None, &[]),
            ("stdlib", "5.0", None, &[]),
            ("sasl", "4.2", Some("transient"), &[]),
            ("mylib", "1.0.0", Some("temporary"), &[]),
            ("myapp", "2.0.0", None, &["mylib"]),
        ],
    );

    let relup_bytes = b"{\"2.0.0\", [{\"1.0.0\", [], [restart_new_emulator]}], [{\"1.0.0\", [], [restart_new_emulator]}]}.\n" as &[u8];
    let sys_config_bytes = b"[{kernel, []}, {myapp, [{port, 8080}]}].\n" as &[u8];
    let vm_args_bytes = b"-name myapp@localhost\n-setcookie secret\n" as &[u8];
    let script_bytes = b"{script, {\"myapp\", \"2.0.0\"}, []}.\n" as &[u8];
    // Valid ETF for `{script, {"myapp", "2.0.0"}, []}` (the source-text form
    // above, `term_to_binary`-encoded). OTP writes `.boot` as ETF via
    // `file:write_file(BootFile, term_to_binary(Script))`, so the fixture must
    // be real ETF for `Release::boot` to parse it. Generated with
    // `erly_boot_script::encode_bytes`.
    let boot_bytes = b"\x83\x68\x03\x77\x06\x73\x63\x72\x69\x70\x74\x68\x02\x6b\x00\x05\x6d\x79\x61\x70\x70\x6b\x00\x05\x32\x2e\x30\x2e\x30\x6a" as &[u8];
    let cookie_bytes = b"SECRETCOOKIE\n" as &[u8];
    let start_erl_bytes = b"14.0 2.0.0\n" as &[u8];

    let mut b = tar::Builder::new(Vec::new());

    // kernel
    add_entry(&mut b, "lib/kernel-9.0/ebin/kernel.beam", &stub_beam());
    add_entry(
        &mut b,
        "lib/kernel-9.0/ebin/kernel.app",
        &stub_app("kernel", "9.0", &["kernel"]),
    );
    add_entry(&mut b, "lib/kernel-9.0/priv/origin.txt", b"origin marker");

    // stdlib
    add_entry(&mut b, "lib/stdlib-5.0/ebin/stdlib.beam", &stub_beam());
    add_entry(
        &mut b,
        "lib/stdlib-5.0/ebin/stdlib.app",
        &stub_app("stdlib", "5.0", &["stdlib"]),
    );

    // sasl
    add_entry(&mut b, "lib/sasl-4.2/ebin/sasl.beam", &stub_beam());
    add_entry(&mut b, "lib/sasl-4.2/ebin/alarm_handler.beam", &stub_beam());
    add_entry(
        &mut b,
        "lib/sasl-4.2/ebin/sasl.app",
        &stub_app("sasl", "4.2", &["sasl", "alarm_handler"]),
    );
    add_entry(
        &mut b,
        "lib/sasl-4.2/ebin/sasl.appup",
        b"{\"4.2\", [], []}.\n",
    );

    // mylib
    add_entry(&mut b, "lib/mylib-1.0.0/ebin/mylib.beam", &stub_beam());
    add_entry(&mut b, "lib/mylib-1.0.0/ebin/mylib_util.beam", &stub_beam());
    add_entry(
        &mut b,
        "lib/mylib-1.0.0/ebin/mylib.app",
        &stub_app("mylib", "1.0.0", &["mylib", "mylib_util"]),
    );

    // myapp
    add_entry(&mut b, "lib/myapp-2.0.0/ebin/myapp.beam", &stub_beam());
    add_entry(
        &mut b,
        "lib/myapp-2.0.0/ebin/myapp_server.beam",
        &stub_beam(),
    );
    add_entry(&mut b, "lib/myapp-2.0.0/ebin/myapp_sup.beam", &stub_beam());
    add_entry(
        &mut b,
        "lib/myapp-2.0.0/ebin/myapp.app",
        &stub_app("myapp", "2.0.0", &["myapp", "myapp_server", "myapp_sup"]),
    );
    add_entry(&mut b, "lib/myapp-2.0.0/ebin/myapp.appup", b"{\"2.0.0\", [{\"1.0.0\", [restart_new_emulator]}], [{\"1.0.0\", [restart_new_emulator]}]}.\n");
    add_entry(
        &mut b,
        "lib/myapp-2.0.0/priv/static/index.html",
        b"<html></html>",
    );

    // releases
    add_entry(&mut b, &format!("releases/{vsn}/myapp.rel"), &rel_bytes);
    add_entry(&mut b, &format!("releases/{vsn}/relup"), relup_bytes);
    add_entry(
        &mut b,
        &format!("releases/{vsn}/sys.config"),
        sys_config_bytes,
    );
    add_entry(&mut b, &format!("releases/{vsn}/vm.args"), vm_args_bytes);
    add_entry(
        &mut b,
        &format!("releases/{vsn}/myapp.script"),
        script_bytes,
    );
    add_entry(&mut b, &format!("releases/{vsn}/myapp.boot"), boot_bytes);

    // Mix-style extras
    add_entry(&mut b, "releases/COOKIE", cookie_bytes);
    add_entry(&mut b, "releases/start_erl.data", start_erl_bytes);

    let tar_bytes = b.into_inner().expect("tar build");

    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(&tar_bytes).expect("gzip write");
    encoder.finish().expect("gzip finish")
}
