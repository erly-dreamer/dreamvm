//! Build script for rizer-release.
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
// ETF encoding helpers (minimal -- no external crate in build.rs)
// ---------------------------------------------------------------------------

/// Encode a string as ETF `STRING_EXT` (107).
fn etf_string(s: &str) -> Vec<u8> {
    let bytes = s.as_bytes();
    if s.is_empty() {
        return vec![106]; // NIL_EXT
    }
    assert!(bytes.len() <= 65535, "string too long for STRING_EXT");
    let mut out = vec![107]; // STRING_EXT
    let len = bytes.len() as u16;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(bytes);
    out
}

/// Encode an atom as ETF `SMALL_ATOM_UTF8_EXT` (119).
fn etf_atom(s: &str) -> Vec<u8> {
    let bytes = s.as_bytes();
    assert!(bytes.len() <= 255, "atom too long");
    let mut out = vec![119, bytes.len() as u8];
    out.extend_from_slice(bytes);
    out
}

/// Encode a small tuple (arity <= 255) as `SMALL_TUPLE_EXT` (104).
fn etf_tuple(elements: Vec<Vec<u8>>) -> Vec<u8> {
    assert!(elements.len() <= 255);
    let mut out = vec![104, elements.len() as u8];
    for e in elements {
        out.extend(e);
    }
    out
}

/// Encode a proper list as `LIST_EXT` (108), or `NIL_EXT` (106) if empty.
fn etf_list(elements: Vec<Vec<u8>>) -> Vec<u8> {
    if elements.is_empty() {
        return vec![106]; // NIL_EXT
    }
    let count = elements.len() as u32;
    let mut out = vec![108]; // LIST_EXT
    out.extend_from_slice(&count.to_be_bytes());
    for e in elements {
        out.extend(e);
    }
    out.push(106); // NIL tail
    out
}

/// Prepend ETF version prefix byte (131).
fn etf_with_prefix(body: Vec<u8>) -> Vec<u8> {
    let mut out = vec![131];
    out.extend(body);
    out
}

/// Build ETF bytes for `{release, {Name, Vsn}, {erts, ErtsVsn}, Apps}`.
fn build_rel_etf(
    name: &str,
    vsn: &str,
    erts_vsn: &str,
    apps: &[(&str, &str, Option<&str>, &[&str])],
) -> Vec<u8> {
    let apps_list = etf_list(
        apps.iter()
            .map(|(app, app_vsn, start_type, inc_apps)| {
                let name_t = etf_atom(app);
                let vsn_t = etf_string(app_vsn);
                match (start_type, inc_apps.is_empty()) {
                    (None, true) => etf_tuple(vec![name_t, vsn_t]),
                    (Some(t), true) => etf_tuple(vec![name_t, vsn_t, etf_atom(t)]),
                    (None, false) => {
                        let inc = etf_list(inc_apps.iter().map(|a| etf_atom(a)).collect());
                        etf_tuple(vec![name_t, vsn_t, inc])
                    }
                    (Some(t), false) => {
                        let inc = etf_list(inc_apps.iter().map(|a| etf_atom(a)).collect());
                        etf_tuple(vec![name_t, vsn_t, etf_atom(t), inc])
                    }
                }
            })
            .collect(),
    );
    let body = etf_tuple(vec![
        etf_atom("release"),
        etf_tuple(vec![etf_string(name), etf_string(vsn)]),
        etf_tuple(vec![etf_atom("erts"), etf_string(erts_vsn)]),
        apps_list,
    ]);
    etf_with_prefix(body)
}

/// A stub BEAM file header (IFF "FOR1" container signature + minimal valid structure).
fn stub_beam() -> Vec<u8> {
    // Minimal BEAM: FOR1 <size:32> BEAM AtU8 <chunk-size:32> [no atoms]
    // This is enough for the walker (which does not parse BEAM content).
    let mut out = Vec::new();
    // IFF header: "FOR1", total content size (big-endian u32), "BEAM"
    out.extend_from_slice(b"FOR1");
    out.extend_from_slice(&8u32.to_be_bytes()); // content len: just "BEAM" + empty AtU8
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

    let rel_bytes = build_rel_etf(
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

    let rel_bytes = build_rel_etf(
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
    let boot_bytes = b"\x83placeholder_boot_bytes" as &[u8];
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
