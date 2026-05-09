//! Build hand-crafted release tarball fixtures for rizer-release tests.
//!
//! Run via `cargo run --manifest-path crates/xtask/Cargo.toml --bin build-release-fixtures`
//! or equivalently through `cargo xtask gen-release-fixtures` (which delegates
//! to this binary when the escript-based systools approach is unavailable).
//!
//! See `crates/rizer-release/tests/fixtures/README.md` for the rationale
//! behind using hand-built tarballs instead of systools-generated ones.

use std::io::Write;

fn main() {
    let out_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("cannot find workspace root")
        .join("rizer-release/tests/fixtures");

    std::fs::create_dir_all(&out_dir).expect("creating fixtures dir");

    build_minimal(&out_dir);
    build_comprehensive(&out_dir);

    eprintln!("wrote fixtures to {}", out_dir.display());
}

// ---------------------------------------------------------------------------
// ETF helpers
// ---------------------------------------------------------------------------

/// Encode a charlist (Erlang string()) as ETF bytes (without the version prefix).
/// Uses LIST_EXT for non-empty strings.
fn etf_charlist(s: &str) -> Vec<u8> {
    if s.is_empty() {
        return vec![106]; // NIL_EXT
    }
    let bytes = s.as_bytes();
    // STRING_EXT (107) is the compact form for byte strings up to 65535 chars.
    // rizer-etf decodes STRING_EXT as List<SmallInteger>; for generation we use
    // STRING_EXT to keep things compact.
    if bytes.len() <= 65535 {
        let mut out = vec![107]; // STRING_EXT
        let len = bytes.len() as u16;
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(bytes);
        out
    } else {
        etf_charlist_long(s)
    }
}

fn etf_charlist_long(s: &str) -> Vec<u8> {
    // LIST_EXT: 108, 4-byte big-endian count, elements, tail (NIL)
    let bytes = s.as_bytes();
    let count = bytes.len() as u32;
    let mut out = vec![108];
    out.extend_from_slice(&count.to_be_bytes());
    for b in bytes {
        out.push(97); // SMALL_INTEGER_EXT
        out.push(*b);
    }
    out.push(106); // NIL tail
    out
}

/// Encode an atom as ETF (SMALL_ATOM_UTF8_EXT = 119).
fn etf_atom(s: &str) -> Vec<u8> {
    let bytes = s.as_bytes();
    assert!(bytes.len() <= 255, "atom too long");
    let mut out = vec![119, bytes.len() as u8];
    out.extend_from_slice(bytes);
    out
}

/// Encode a small tuple (arity <= 255).
fn etf_tuple(elements: Vec<Vec<u8>>) -> Vec<u8> {
    assert!(elements.len() <= 255);
    let mut out = vec![104, elements.len() as u8]; // SMALL_TUPLE_EXT
    for e in elements {
        out.extend(e);
    }
    out
}

/// Encode a proper list.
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

/// Wrap raw ETF body bytes with the version prefix byte (131).
fn etf_with_prefix(body: Vec<u8>) -> Vec<u8> {
    let mut out = vec![131];
    out.extend(body);
    out
}

/// Build the ETF bytes for a .rel file term.
///
/// `{release, {Name, Vsn}, {erts, ErtsVsn}, [{App, AppVsn} | ...]}`
fn build_rel_etf(
    name: &str,
    vsn: &str,
    erts_vsn: &str,
    apps: &[(&str, &str)],
) -> Vec<u8> {
    let apps_list = etf_list(
        apps.iter()
            .map(|(app, app_vsn)| etf_tuple(vec![etf_atom(app), etf_charlist(app_vsn)]))
            .collect(),
    );

    let body = etf_tuple(vec![
        etf_atom("release"),
        etf_tuple(vec![etf_charlist(name), etf_charlist(vsn)]),
        etf_tuple(vec![etf_atom("erts"), etf_charlist(erts_vsn)]),
        apps_list,
    ]);

    etf_with_prefix(body)
}

/// Build the ETF bytes for a .rel file with mixed application arities.
fn build_rel_etf_mixed(
    name: &str,
    vsn: &str,
    erts_vsn: &str,
    apps: &[(&str, &str, Option<&str>, Vec<&str>)],
) -> Vec<u8> {
    let apps_list = etf_list(
        apps.iter()
            .map(|(app, app_vsn, start_type, inc_apps)| {
                let name_t = etf_atom(app);
                let vsn_t = etf_charlist(app_vsn);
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
        etf_tuple(vec![etf_charlist(name), etf_charlist(vsn)]),
        etf_tuple(vec![etf_atom("erts"), etf_charlist(erts_vsn)]),
        apps_list,
    ]);

    etf_with_prefix(body)
}

/// Minimal fake .beam header (FOR IS EMPTY-ish .beam, just enough to not panic).
/// Real BEAM files start with "FOR1" IFF container; we use a placeholder.
fn stub_beam() -> Vec<u8> {
    b"FOR1\x00\x00\x00\x08BEAMAtU8\x00\x00\x00\x00".to_vec()
}

fn stub_app(app: &str, vsn: &str, modules: &[&str]) -> Vec<u8> {
    // A minimal .app file as raw text (not ETF -- .app files are Erlang term source).
    // The walker just exposes the bytes; it does not parse them.
    let mods = modules
        .iter()
        .map(|m| m.to_string())
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "{{application, {app}, [{{vsn, \"{vsn}\"}}, {{modules, [{mods}]}}]}}.\n"
    )
    .into_bytes()
}

// ---------------------------------------------------------------------------
// Minimal fixture
// ---------------------------------------------------------------------------

fn build_minimal(out_dir: &std::path::Path) {
    let vsn = "1.0.0";
    let erts_vsn = "14.0";

    let rel_bytes = build_rel_etf(
        "myapp",
        vsn,
        erts_vsn,
        &[
            ("kernel", "9.0"),
            ("stdlib", "5.0"),
            ("sasl", "4.2"),
            ("myapp", "1.0.0"),
        ],
    );

    let mut builder = tar::Builder::new(Vec::new());

    // lib/kernel-9.0/
    add_bytes_entry(&mut builder, "lib/kernel-9.0/ebin/kernel.beam", &stub_beam());
    add_bytes_entry(&mut builder, "lib/kernel-9.0/ebin/kernel.app", &stub_app("kernel", "9.0", &["kernel"]));

    // lib/stdlib-5.0/
    add_bytes_entry(&mut builder, "lib/stdlib-5.0/ebin/stdlib.beam", &stub_beam());
    add_bytes_entry(&mut builder, "lib/stdlib-5.0/ebin/stdlib.app", &stub_app("stdlib", "5.0", &["stdlib"]));

    // lib/sasl-4.2/
    add_bytes_entry(&mut builder, "lib/sasl-4.2/ebin/sasl.beam", &stub_beam());
    add_bytes_entry(&mut builder, "lib/sasl-4.2/ebin/alarm_handler.beam", &stub_beam());
    add_bytes_entry(&mut builder, "lib/sasl-4.2/ebin/sasl.app", &stub_app("sasl", "4.2", &["sasl", "alarm_handler"]));

    // lib/myapp-1.0.0/
    add_bytes_entry(&mut builder, "lib/myapp-1.0.0/ebin/myapp.beam", &stub_beam());
    add_bytes_entry(&mut builder, "lib/myapp-1.0.0/ebin/myapp_worker.beam", &stub_beam());
    add_bytes_entry(&mut builder, "lib/myapp-1.0.0/ebin/myapp.app", &stub_app("myapp", "1.0.0", &["myapp", "myapp_worker"]));

    // releases/1.0.0/
    add_bytes_entry(&mut builder, &format!("releases/{vsn}/myapp.rel"), &rel_bytes);

    let tar_bytes = builder.into_inner().expect("tar builder");
    std::fs::write(out_dir.join("minimal_release.tar"), &tar_bytes).expect("write minimal");
    eprintln!("  minimal_release.tar: {} bytes", tar_bytes.len());
}

// ---------------------------------------------------------------------------
// Comprehensive fixture
// ---------------------------------------------------------------------------

fn build_comprehensive(out_dir: &std::path::Path) {
    let vsn = "2.0.0";
    let erts_vsn = "14.0";

    // Mixed app arities: (name, vsn, start_type, included_apps)
    let rel_bytes = build_rel_etf_mixed(
        "myapp",
        vsn,
        erts_vsn,
        &[
            ("kernel", "9.0", None, vec![]),
            ("stdlib", "5.0", None, vec![]),
            ("sasl", "4.2", Some("transient"), vec![]),
            ("mylib", "1.0.0", Some("temporary"), vec![]),
            ("myapp", "2.0.0", None, vec!["mylib"]),
        ],
    );

    // A minimal relup (source-level Erlang term, not ETF -- relup files
    // are Erlang source consumed by file:consult).
    let relup_bytes =
        b"{\"2.0.0\", [{\"1.0.0\", [], [restart_new_emulator]}], [{\"1.0.0\", [], [restart_new_emulator]}]}.\n";

    let sys_config_bytes = b"[{kernel, []}, {myapp, [{port, 8080}]}].\n";
    let vm_args_bytes = b"-name myapp@localhost\n-setcookie secret\n";

    // Minimal script bytes (Erlang term -- .script is the boot script source).
    let script_bytes = b"{script, {\"myapp\", \"2.0.0\"}, []}.\n";

    // Minimal .boot bytes (binary compiled form of .script -- just placeholder bytes).
    let boot_bytes = b"\x83{script, {\"myapp\", \"2.0.0\"}, []}";

    // Mix-style extras.
    let cookie_bytes = b"SECRETCOOKIE\n";
    let start_erl_bytes = b"14.0 2.0.0\n";

    let mut builder = tar::Builder::new(Vec::new());

    // lib/kernel-9.0/
    add_bytes_entry(&mut builder, "lib/kernel-9.0/ebin/kernel.beam", &stub_beam());
    add_bytes_entry(&mut builder, "lib/kernel-9.0/ebin/kernel.app", &stub_app("kernel", "9.0", &["kernel"]));
    add_bytes_entry(&mut builder, "lib/kernel-9.0/priv/origin.txt", b"origin marker");

    // lib/stdlib-5.0/
    add_bytes_entry(&mut builder, "lib/stdlib-5.0/ebin/stdlib.beam", &stub_beam());
    add_bytes_entry(&mut builder, "lib/stdlib-5.0/ebin/stdlib.app", &stub_app("stdlib", "5.0", &["stdlib"]));

    // lib/sasl-4.2/
    add_bytes_entry(&mut builder, "lib/sasl-4.2/ebin/sasl.beam", &stub_beam());
    add_bytes_entry(&mut builder, "lib/sasl-4.2/ebin/alarm_handler.beam", &stub_beam());
    add_bytes_entry(&mut builder, "lib/sasl-4.2/ebin/sasl.app", &stub_app("sasl", "4.2", &["sasl", "alarm_handler"]));
    add_bytes_entry(&mut builder, "lib/sasl-4.2/ebin/sasl.appup", b"{\"4.2\", [], []}.\n");

    // lib/mylib-1.0.0/
    add_bytes_entry(&mut builder, "lib/mylib-1.0.0/ebin/mylib.beam", &stub_beam());
    add_bytes_entry(&mut builder, "lib/mylib-1.0.0/ebin/mylib_util.beam", &stub_beam());
    add_bytes_entry(&mut builder, "lib/mylib-1.0.0/ebin/mylib.app", &stub_app("mylib", "1.0.0", &["mylib", "mylib_util"]));

    // lib/myapp-2.0.0/
    add_bytes_entry(&mut builder, "lib/myapp-2.0.0/ebin/myapp.beam", &stub_beam());
    add_bytes_entry(&mut builder, "lib/myapp-2.0.0/ebin/myapp_server.beam", &stub_beam());
    add_bytes_entry(&mut builder, "lib/myapp-2.0.0/ebin/myapp_sup.beam", &stub_beam());
    add_bytes_entry(&mut builder, "lib/myapp-2.0.0/ebin/myapp.app", &stub_app("myapp", "2.0.0", &["myapp", "myapp_server", "myapp_sup"]));
    add_bytes_entry(&mut builder, "lib/myapp-2.0.0/ebin/myapp.appup", b"{\"2.0.0\", [{\"1.0.0\", [restart_new_emulator]}], [{\"1.0.0\", [restart_new_emulator]}]}.\n");
    add_bytes_entry(&mut builder, "lib/myapp-2.0.0/priv/static/index.html", b"<html></html>");

    // releases/2.0.0/
    add_bytes_entry(&mut builder, &format!("releases/{vsn}/myapp.rel"), &rel_bytes);
    add_bytes_entry(&mut builder, &format!("releases/{vsn}/relup"), relup_bytes);
    add_bytes_entry(&mut builder, &format!("releases/{vsn}/sys.config"), sys_config_bytes);
    add_bytes_entry(&mut builder, &format!("releases/{vsn}/vm.args"), vm_args_bytes);
    add_bytes_entry(&mut builder, &format!("releases/{vsn}/myapp.script"), script_bytes);
    add_bytes_entry(&mut builder, &format!("releases/{vsn}/myapp.boot"), boot_bytes);

    // Mix-style extras.
    add_bytes_entry(&mut builder, "releases/COOKIE", cookie_bytes);
    add_bytes_entry(&mut builder, "releases/start_erl.data", start_erl_bytes);

    let tar_bytes = builder.into_inner().expect("tar builder");

    // Gzip compress.
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(&tar_bytes).expect("gzip write");
    let gz_bytes = encoder.finish().expect("gzip finish");

    std::fs::write(out_dir.join("comprehensive_release.tar.gz"), &gz_bytes)
        .expect("write comprehensive");
    eprintln!("  comprehensive_release.tar.gz: {} bytes", gz_bytes.len());
}

// ---------------------------------------------------------------------------
// Tar builder helper
// ---------------------------------------------------------------------------

fn add_bytes_entry(builder: &mut tar::Builder<Vec<u8>>, path: &str, data: &[u8]) {
    let mut header = tar::Header::new_gnu();
    header.set_size(data.len() as u64);
    header.set_mode(0o644);
    header.set_mtime(0);
    header.set_cksum();
    builder
        .append_data(&mut header, path, data)
        .unwrap_or_else(|e| panic!("appending {path}: {e}"));
}
