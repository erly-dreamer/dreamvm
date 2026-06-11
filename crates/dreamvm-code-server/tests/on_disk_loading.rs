//! On-disk lazy module loading via the runtime code path (ADR 0010 / D1).
//!
//! These tests prove the headline of D1: DREAM resolves a module name to a
//! `.beam` on disk through a code search path and loads it lazily -- the way
//! `erl` does -- NOT from a committed `include_bytes!` fixture.
//!
//! The reference toolchain is the `mise`-pinned OTP (`mise.toml`: erlang
//! 29.0.1). The OTP install lays apps out as `<root>/lib/<app>-<vsn>/ebin`,
//! which is exactly the `ERL_LIBS` structure (`<lib>/<app>/ebin`), so the
//! same `CodePathSources::erl_libs` expansion that a release uses also
//! discovers the stdlib here.
//!
//! If the pinned OTP is not installed (`mise install` not run), these tests
//! skip with a clear message rather than fail -- the committed-fixture
//! differential oracles still exercise the loader without a toolchain.

use std::path::{Path, PathBuf};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::{CodePath, CodePathSources, CodeServer, EnsureLoaded};
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_loader::ModuleRepr;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// OTP discovery + lowering harness
// ---------------------------------------------------------------------------

/// Locate the `lib` directory of the `mise`-pinned OTP install.
///
/// Returns `None` if the install is absent so tests can skip cleanly.
fn otp_lib_dir() -> Option<PathBuf> {
    // The mise install path is stable for a pinned version (mise.toml: 29.0.1).
    // Resolve `$HOME` rather than hardcoding the user.
    let home = std::env::var_os("HOME")?;
    let lib = Path::new(&home)
        .join(".local/share/mise/installs/erlang/29.0.1/lib")
        .to_path_buf();
    lib.is_dir().then_some(lib)
}

/// An `AtomLowerer` over a real `AtomTable` (the production lowering path).
struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

/// Lower a resolved `ModuleRepr` to a `DreamModule`, the way the VM does.
///
/// This is the closure `CodeServer::ensure_loaded` threads the VM's atom
/// table + BIF resolver through. Returning the IR error lets `ensure_loaded`
/// surface it as `CodeServerError::Lower`.
fn lower_repr(
    atom_table: &AtomTable,
    bif_table: &BifTable,
    repr: &ModuleRepr,
) -> Result<DreamModule, dreamvm_ir::IrError> {
    lower(repr, &TableLowerer(atom_table), bif_table)
}

/// A stdlib module that lowers cleanly under the current opcode set and is
/// present in every OTP install. `erlang` is preloaded/small and a safe
/// resolve target on the code path (its `.beam` lives in `erts-*/ebin`,
/// discovered via the same `lib` expansion when present, else `stdlib`).
///
/// We pick `lists` as the primary target (the ADR's named example) and fall
/// back through a short list if a given module trips an unimplemented opcode
/// during lowering -- the point of the test is to prove on-disk resolution +
/// lazy load, not to assert the interpreter covers every stdlib module.
const CANDIDATE_MODULES: &[&str] = &["lists", "string", "proplists", "dict", "queue"];

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn loads_a_real_otp_module_from_disk_via_the_code_path() {
    let Some(lib) = otp_lib_dir() else {
        eprintln!("SKIP: mise OTP 29.0.1 not installed; run `mise install`");
        return;
    };

    // Treat <otp>/lib as an ERL_LIBS entry: its <app>-<vsn>/ebin children are
    // the code path, exactly as a release's ERL_LIBS would be.
    let sources = CodePathSources {
        erl_libs: Some(lib.to_string_lossy().into_owned()),
        ..Default::default()
    };
    let path = CodePath::from_sources(&sources);
    assert!(
        !path.is_empty(),
        "OTP lib expansion must discover */ebin dirs"
    );

    let atom_table = AtomTable::default();
    let bif_table = BifTable::new();
    let mut cs = CodeServer::new();

    // Find a candidate the loader+IR can ingest end-to-end. `which` proves
    // on-disk resolution; `ensure_loaded` proves the lazy load.
    let mut loaded = None;
    for name in CANDIDATE_MODULES {
        let atom = Atom::from_utf8(name.as_bytes()).unwrap();
        // The module must resolve on the path (it is NOT a committed fixture).
        let Some(beam) = path.which(&atom) else {
            continue;
        };
        assert!(
            beam.is_file() && beam.starts_with(&lib),
            "resolved .beam must live under the OTP install, not in-repo: {beam:?}"
        );

        match cs.ensure_loaded(&atom, &path, |repr| {
            lower_repr(&atom_table, &bif_table, repr)
        }) {
            Ok(EnsureLoaded::Loaded) => {
                loaded = Some(*name);
                // The module is now registered in the two-version model.
                assert!(
                    cs.is_loaded(&atom),
                    "module {name} must be loaded after ensure_loaded"
                );
                // Second ensure_loaded must short-circuit (already loaded).
                let again = cs
                    .ensure_loaded(&atom, &path, |repr| {
                        lower_repr(&atom_table, &bif_table, repr)
                    })
                    .expect("second ensure_loaded");
                assert_eq!(
                    again,
                    EnsureLoaded::AlreadyLoaded,
                    "second ensure_loaded must not re-read disk"
                );
                break;
            }
            // A fresh CodeServer never reports AlreadyLoaded here; treat it as
            // success for exhaustiveness.
            Ok(EnsureLoaded::AlreadyLoaded) => {
                loaded = Some(*name);
                break;
            }
            // Lowering tripped an opcode the interpreter does not yet cover --
            // try the next candidate. (Resolution + read + parse all worked.)
            Err(e) => {
                eprintln!("candidate {name} not loadable yet: {e}");
            }
        }
    }

    assert!(
        loaded.is_some(),
        "at least one OTP stdlib module ({CANDIDATE_MODULES:?}) must load from \
         disk end-to-end; none did"
    );
    eprintln!("loaded OTP module from disk via code path: {loaded:?}");
}

#[test]
fn ensure_loaded_reports_nofile_for_unresolvable_module() {
    // Empty path -> nothing resolves -> NoFile (OTP `{error, nofile}`).
    let path = CodePath::new();
    let atom_table = AtomTable::default();
    let bif_table = BifTable::new();
    let mut cs = CodeServer::new();
    let ghost = Atom::from_utf8(b"definitely_not_a_module_xyz").unwrap();

    let err = cs
        .ensure_loaded(&ghost, &path, |repr| {
            lower_repr(&atom_table, &bif_table, repr)
        })
        .unwrap_err();
    assert!(
        matches!(err, dreamvm_code_server::CodeServerError::NoFile(_)),
        "unresolvable module must surface as NoFile, got: {err:?}"
    );
}

#[test]
fn pa_dir_takes_precedence_and_loads_from_there() {
    // Prove -pa precedence end-to-end: a module placed in a -pa dir resolves
    // to that dir even when an OTP install is on the path. We use a real
    // committed fixture's bytes as the on-disk .beam (a genuine, loadable
    // module), copied into a temp -pa dir under a fresh module name's file.
    //
    // The fixture is `factorial.beam`; we write it as `factorial.beam` in the
    // -pa dir so `which(factorial)` resolves there, and ensure_loaded lowers
    // it (factorial is known to lower -- it is the v0.1 success-criterion
    // module).
    let tmp = unique_tmpdir();
    std::fs::create_dir_all(&tmp).unwrap();
    let fixture = dreamvm_test_fixtures::fixture_bytes("factorial");
    let beam_path = tmp.join("factorial.beam");
    std::fs::write(&beam_path, fixture).unwrap();

    // Build a path with the -pa dir at the front and (optionally) the OTP lib
    // behind it. factorial only exists in the -pa dir, so precedence is also
    // implicitly exercised: the resolver must find it in the prepended dir.
    let mut sources = CodePathSources {
        pa: vec![tmp.clone()],
        ..Default::default()
    };
    if let Some(lib) = otp_lib_dir() {
        sources.erl_libs = Some(lib.to_string_lossy().into_owned());
    }
    let path = CodePath::from_sources(&sources);

    // The -pa dir must be the FIRST path entry (highest precedence).
    assert_eq!(
        path.get_path().first(),
        Some(&tmp),
        "-pa dir must be prepended to the code path"
    );

    let factorial = Atom::from_utf8(b"factorial").unwrap();
    assert_eq!(
        path.which(&factorial),
        Some(beam_path),
        "which must resolve factorial to the -pa dir"
    );

    let atom_table = AtomTable::default();
    let bif_table = BifTable::new();
    let mut cs = CodeServer::new();
    let outcome = cs
        .ensure_loaded(&factorial, &path, |repr| {
            lower_repr(&atom_table, &bif_table, repr)
        })
        .expect("factorial from -pa dir must load");
    assert_eq!(outcome, EnsureLoaded::Loaded);
    assert!(cs.is_loaded(&factorial));

    let _ = std::fs::remove_dir_all(&tmp);
}

/// Tests for `.ez` archive loading (task cs-1).
///
/// We create a synthetic `.ez` archive from the committed `factorial.beam`
/// fixture and verify that:
///
/// 1. `CodePath::which` finds the module when a direct `.ez` file is on the path.
/// 2. `CodePath::which` finds the module when the path entry is a virtual
///    `<archive>.ez/<app>/<ebin>` path.
/// 3. `CodeServer::ensure_loaded` successfully reads, parses, and lowers the
///    module from the archive.
///
/// These tests use `factorial.beam` because it is a committed fixture known to
/// lower cleanly (the v0.1 success-criterion module). The `.ez` file is
/// constructed from those bytes using the `zip` crate so no external toolchain
/// is required; the test is self-contained.
mod ez_archive_loading {
    use super::*;
    use std::io::Write;

    /// Build a `.ez` (ZIP) archive containing a single `.beam` file at
    /// `<app_dir>/ebin/<module>.beam`.
    fn make_ez_bytes(app_dir: &str, module: &str, beam_bytes: &[u8]) -> Vec<u8> {
        use std::io::Cursor;
        let mut buf = Vec::new();
        {
            let cursor = Cursor::new(&mut buf);
            let mut zip_writer = zip::ZipWriter::new(cursor);

            // Directory entry.
            zip_writer
                .add_directory(
                    format!("{}/ebin/", app_dir),
                    zip::write::FileOptions::default(),
                )
                .expect("add_directory");

            // .beam entry with deflate compression (standard OTP layout).
            let opts = zip::write::FileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            let entry_name = format!("{}/ebin/{}.beam", app_dir, module);
            zip_writer.start_file(entry_name, opts).expect("start_file");
            zip_writer.write_all(beam_bytes).expect("write_all");

            zip_writer.finish().expect("zip finish");
        }
        buf
    }

    fn write_factorial_ez(dir: &std::path::Path) -> std::path::PathBuf {
        // Pack the committed factorial fixture into a .ez archive at
        // `factorial-1.0.ez` with entry `factorial-1.0/ebin/factorial.beam`.
        let factorial_bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
        let ez_bytes = make_ez_bytes("factorial-1.0", "factorial", factorial_bytes);
        let archive_path = dir.join("factorial-1.0.ez");
        std::fs::write(&archive_path, ez_bytes).expect("write .ez archive");
        archive_path
    }

    /// Build a `.ez` archive containing both a `.beam` module and a sibling
    /// `.app` resource under `<app_dir>/ebin/`.
    fn make_ez_bytes_with_app(
        app_dir: &str,
        module: &str,
        beam_bytes: &[u8],
        app_name: &str,
        app_bytes: &[u8],
    ) -> Vec<u8> {
        use std::io::Cursor;
        let mut buf = Vec::new();
        {
            let cursor = Cursor::new(&mut buf);
            let mut zip_writer = zip::ZipWriter::new(cursor);
            zip_writer
                .add_directory(
                    format!("{}/ebin/", app_dir),
                    zip::write::FileOptions::default(),
                )
                .expect("add_directory");
            let opts = zip::write::FileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);

            zip_writer
                .start_file(format!("{}/ebin/{}.beam", app_dir, module), opts)
                .expect("start_file beam");
            zip_writer.write_all(beam_bytes).expect("write beam");

            zip_writer
                .start_file(format!("{}/ebin/{}", app_dir, app_name), opts)
                .expect("start_file app");
            zip_writer.write_all(app_bytes).expect("write app");

            zip_writer.finish().expect("zip finish");
        }
        buf
    }

    /// `where_is_file` must resolve a `.app` resource inside a `.ez` archive.
    ///
    /// Regression guard: `which`/`read_module_bytes` already honoured `.ez`
    /// archive entries, but `where_is_file` only scanned the real filesystem and
    /// the primary escript archive. An archived `.beam` would load while the
    /// sibling `.app` in the same archive was invisible to `application:load/1`'s
    /// `where_is_file(AppName ++ ".app")`. OTP resolves through `erl_prim_loader`,
    /// which is archive-aware (`erl_prim_loader.erl::archive_split/3`).
    #[test]
    fn where_is_file_resolves_app_resource_from_direct_ez_entry() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let factorial_bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
        let app_src = b"{application, factorial, [{vsn, \"1.0\"}, {modules, [factorial]}]}.";
        let ez_bytes = make_ez_bytes_with_app(
            "factorial-1.0",
            "factorial",
            factorial_bytes,
            "factorial.app",
            app_src,
        );
        let archive_path = tmp.path().join("factorial-1.0.ez");
        std::fs::write(&archive_path, ez_bytes).expect("write .ez archive");

        let path = CodePath::from_dirs(vec![archive_path.clone()]);

        let resolved = path.where_is_file("factorial.app");
        assert!(
            resolved.is_some(),
            "where_is_file must resolve `factorial.app` inside a direct .ez code-path entry"
        );
        let resolved = resolved.unwrap();
        assert!(
            resolved.starts_with(&archive_path),
            "resolved path must be a virtual path under the archive, got {resolved:?}"
        );
    }

    /// `where_is_file` must also resolve through a virtual `<archive>.ez/<app>/ebin`
    /// code-path entry.
    #[test]
    fn where_is_file_resolves_app_resource_from_virtual_ez_subpath() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let factorial_bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
        let app_src = b"{application, factorial, [{vsn, \"1.0\"}]}.";
        let ez_bytes = make_ez_bytes_with_app(
            "factorial-1.0",
            "factorial",
            factorial_bytes,
            "factorial.app",
            app_src,
        );
        let archive_path = tmp.path().join("factorial-1.0.ez");
        std::fs::write(&archive_path, ez_bytes).expect("write .ez archive");

        let virtual_ebin = archive_path.join("factorial-1.0/ebin");
        let path = CodePath::from_dirs(vec![virtual_ebin]);

        assert!(
            path.where_is_file("factorial.app").is_some(),
            "where_is_file must resolve `factorial.app` from a virtual .ez/app/ebin entry"
        );
        assert!(
            path.where_is_file("ghost.app").is_none(),
            "where_is_file must return None for a non-existent archive entry"
        );
    }

    /// Case 1: code-path entry IS the `.ez` file directly.
    ///
    /// `code:add_patha("/lib/myapp-1.0.ez")` -- the archive is the code-path
    /// entry; DREAM scans its top-level subdirs for `<dir>/ebin/<module>.beam`.
    #[test]
    fn which_resolves_module_from_direct_ez_entry() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let archive_path = write_factorial_ez(tmp.path());

        // Add the .ez file directly to the code path.
        let path = CodePath::from_dirs(vec![archive_path.clone()]);

        let factorial = Atom::from_utf8(b"factorial").unwrap();
        let resolved = path.which(&factorial);
        assert!(
            resolved.is_some(),
            "which must resolve `factorial` from a direct .ez code-path entry"
        );
    }

    /// Case 2: code-path entry is a virtual `<archive>.ez/<app>/ebin` path.
    ///
    /// OTP's standard layout when a `.ez` bundle is on the path:
    /// `<root>/lib/myapp-1.0.ez/myapp-1.0/ebin`.  The archive file is real;
    /// the subdirectory is inside the archive.
    #[test]
    fn which_resolves_module_from_virtual_ez_subpath_entry() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let archive_path = write_factorial_ez(tmp.path());

        // Construct the OTP-style virtual path:
        // <archive_path>/factorial-1.0/ebin
        let virtual_ebin = archive_path.join("factorial-1.0/ebin");

        let path = CodePath::from_dirs(vec![virtual_ebin]);

        let factorial = Atom::from_utf8(b"factorial").unwrap();
        let resolved = path.which(&factorial);
        assert!(
            resolved.is_some(),
            "which must resolve `factorial` from a virtual .ez/app/ebin code-path entry"
        );
    }

    /// End-to-end: `ensure_loaded` loads a real BEAM module from a `.ez` archive.
    ///
    /// This is the integration proof: the full pipeline (which -> read -> parse
    /// -> lower -> register) works for archive-backed modules.
    #[test]
    fn ensure_loaded_loads_module_from_ez_archive() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let archive_path = write_factorial_ez(tmp.path());

        let path = CodePath::from_dirs(vec![archive_path]);

        let atom_table = AtomTable::default();
        let bif_table = BifTable::new();
        let mut cs = CodeServer::new();

        let factorial = Atom::from_utf8(b"factorial").unwrap();
        let outcome = cs
            .ensure_loaded(&factorial, &path, |repr| {
                lower_repr(&atom_table, &bif_table, repr)
            })
            .expect("ensure_loaded must succeed for .ez-backed factorial module");

        assert_eq!(
            outcome,
            EnsureLoaded::Loaded,
            "module must be freshly loaded from the .ez archive"
        );
        assert!(
            cs.is_loaded(&factorial),
            "factorial must be registered after loading from .ez archive"
        );
    }
}

fn unique_tmpdir() -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "dreamvm-d1-on-disk-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    p
}
