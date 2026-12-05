#![forbid(unsafe_code)]

//! Content-addressed compiled expression cache for a single
//! `dreamvm elixir -e '<expr>'` or `--eval '<expr>'`. On Unix the cache
//! directory is private to the current user (owner-checked, mode `0o700`);
//! other targets skip those checks.

use std::fs;
use std::path::{Path, PathBuf};

use dreamvm_core_code::RuntimeBundle;
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;
use sha2::{Digest as _, Sha256};

use super::boot_cache::{
    encode_hex, enforce_bounded_cache, ensure_private_dir, next_unique_tmp_path, plain_args_to_etf,
    private_cache_subdir,
};

const MAX_EVAL_CACHE_ENTRIES: usize = 128;

pub(super) enum EvalCachePlan {
    None,
    /// A cached module. If the VM refuses to load it, the boot module
    /// compiles `expr` again and publishes it through `tmp_path`.
    Hit {
        mod_atom: String,
        beam_bytes: Vec<u8>,
        post_argv: Vec<String>,
        expr: String,
        tmp_path: PathBuf,
        final_path: PathBuf,
    },
    CompileAndCache {
        expr: String,
        mod_atom: String,
        post_argv: Vec<String>,
        tmp_path: PathBuf,
        final_path: PathBuf,
    },
}

pub(super) fn eval_cache_disabled() -> bool {
    std::env::var("DREAMVM_NO_EVAL_CACHE").as_deref() == Ok("1")
}

/// The cache key: SHA-256 over a version tag and the three inputs, each field
/// terminated by a NUL byte except the last.
///
/// `otp_sha256` and `elixir_sha256` are the lowercase hex archive digests
/// (`EmbeddedArchive::sha256`), which never contain NUL, so the framing is
/// unambiguous; the expression is the final, unterminated field. Archive
/// digests cover the Elixir compiler that produces the cached module. The
/// `eval-cache-vN` tag must change with any incompatible change to the
/// compile wrapper (`try_compile_eval_module` in `dreamvm_boot.erl`) or to the
/// plan tuples it receives, so old entries stop matching.
pub(super) fn eval_cache_key(otp_sha256: &str, elixir_sha256: &str, expr: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"eval-cache-v2\0");
    hasher.update(otp_sha256.as_bytes());
    hasher.update([0]);
    hasher.update(elixir_sha256.as_bytes());
    hasher.update([0]);
    hasher.update(expr.as_bytes());
    let digest: [u8; 32] = hasher.finalize().into();
    encode_hex(&digest)
}

fn extract_single_elixir_eval(plain_args: &[String]) -> Option<(&str, &[String])> {
    let [flag, expr, rest @ ..] = plain_args else {
        return None;
    };
    if !matches!(flag.as_str(), "-e" | "--eval") {
        return None;
    }
    // Only cache when every argument after `-e <expr>` is a positional `System.argv()`
    // value (not another CLI flag/switch such as `--no-halt`, `-r`, `-pa`, `--color`).
    if rest
        .iter()
        .any(|arg| arg.starts_with('-') || arg.starts_with('+'))
    {
        return None;
    }
    Some((expr.as_str(), rest))
}

pub(super) fn plan_elixir_eval_cache(
    bundle: &RuntimeBundle,
    plain_args: &[String],
) -> EvalCachePlan {
    if eval_cache_disabled() {
        return EvalCachePlan::None;
    }
    let Some((expr, rest)) = extract_single_elixir_eval(plain_args) else {
        return EvalCachePlan::None;
    };
    let Some(otp) = bundle.otp_archive() else {
        return EvalCachePlan::None;
    };
    let Some(elixir) = bundle.elixir_archive() else {
        return EvalCachePlan::None;
    };
    let Some(cache_dir) = private_cache_subdir("eval-cache") else {
        return EvalCachePlan::None;
    };
    let key = eval_cache_key(&otp.sha256(), &elixir.sha256(), expr);
    plan_in_cache_dir(&cache_dir, &key, expr, rest)
}

fn plan_in_cache_dir(cache_dir: &Path, key: &str, expr: &str, rest: &[String]) -> EvalCachePlan {
    // A hit loads the cached file as code, so reading needs the same private
    // directory custody as writing.
    if ensure_private_dir(cache_dir).is_err() {
        return EvalCachePlan::None;
    }

    let mod_atom = format!("Elixir.DreamVM.EvalCache.{key}");
    let final_path = cache_dir.join(format!("{key}.beam"));
    let post_argv: Vec<String> = rest.to_vec();
    let tmp_path = || next_unique_tmp_path(cache_dir, &format!("{key}.beam"));

    if let Ok(bytes) = fs::read(&final_path) {
        if bytes.starts_with(b"FOR1") && bytes.len() >= 16 {
            return EvalCachePlan::Hit {
                mod_atom,
                beam_bytes: bytes,
                post_argv,
                expr: expr.to_owned(),
                tmp_path: tmp_path(),
                final_path,
            };
        }
        let _ = fs::remove_file(&final_path);
    }

    let seen_path = cache_dir.join(format!("{key}.seen"));
    if !seen_path.exists() {
        enforce_bounded_cache(cache_dir, "seen", MAX_EVAL_CACHE_ENTRIES, Some(&seen_path));
        let _ = fs::write(&seen_path, b"");
        return EvalCachePlan::None;
    }
    let _ = fs::remove_file(&seen_path);
    enforce_bounded_cache(cache_dir, "beam", MAX_EVAL_CACHE_ENTRIES, Some(&final_path));
    EvalCachePlan::CompileAndCache {
        expr: expr.to_owned(),
        mod_atom,
        post_argv,
        tmp_path: tmp_path(),
        final_path,
    }
}

/// The boot module passes these bytes to the file calls unchanged, so any
/// native path, Unicode or not, names the same file on both sides.
fn path_to_etf(path: PathBuf) -> EtfTerm {
    EtfTerm::Binary(path.into_os_string().into_encoded_bytes())
}

pub(super) fn eval_plan_to_etf(plan: EvalCachePlan) -> EtfTerm {
    match plan {
        EvalCachePlan::None => EtfTerm::Atom(Atom::known("none")),
        EvalCachePlan::Hit {
            mod_atom,
            beam_bytes,
            post_argv,
            expr,
            tmp_path,
            final_path,
        } => {
            let ma =
                Atom::from_utf8(mod_atom.as_bytes()).unwrap_or_else(|_| Atom::known("undefined"));
            EtfTerm::Tuple(vec![
                EtfTerm::Atom(Atom::known("cached_eval")),
                EtfTerm::Atom(ma),
                EtfTerm::Binary(beam_bytes),
                plain_args_to_etf(&post_argv),
                EtfTerm::Binary(expr.into_bytes()),
                path_to_etf(tmp_path),
                path_to_etf(final_path),
            ])
        }
        EvalCachePlan::CompileAndCache {
            expr,
            mod_atom,
            post_argv,
            tmp_path,
            final_path,
        } => {
            let ma =
                Atom::from_utf8(mod_atom.as_bytes()).unwrap_or_else(|_| Atom::known("undefined"));
            EtfTerm::Tuple(vec![
                EtfTerm::Atom(Atom::known("compile_and_cache_eval")),
                EtfTerm::Binary(expr.into_bytes()),
                EtfTerm::Atom(ma),
                plain_args_to_etf(&post_argv),
                path_to_etf(tmp_path),
                path_to_etf(final_path),
            ])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_single_eval_accepts_positional_argv_and_rejects_switches() {
        let ok_args = vec![
            "-e".to_owned(),
            "IO.puts(1)".to_owned(),
            "arg1".to_owned(),
            "arg2".to_owned(),
        ];
        assert_eq!(
            extract_single_elixir_eval(&ok_args),
            Some(("IO.puts(1)", &ok_args[2..]))
        );
        let long_args = vec![
            "--eval".to_owned(),
            "IO.puts(1)".to_owned(),
            "arg1".to_owned(),
        ];
        assert_eq!(
            extract_single_elixir_eval(&long_args),
            Some(("IO.puts(1)", &long_args[2..]))
        );

        let multi_eval = vec![
            "-e".to_owned(),
            "a = 1".to_owned(),
            "-e".to_owned(),
            "IO.puts(a)".to_owned(),
        ];
        assert_eq!(extract_single_elixir_eval(&multi_eval), None);

        let with_no_halt = vec![
            "-e".to_owned(),
            "IO.puts(1)".to_owned(),
            "--no-halt".to_owned(),
        ];
        assert_eq!(extract_single_elixir_eval(&with_no_halt), None);
    }

    fn framed_module() -> Vec<u8> {
        let mut bytes = b"FOR1".to_vec();
        bytes.resize(16, 0);
        bytes
    }

    #[test]
    fn a_private_cache_directory_hits_and_names_the_entry_to_replace() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = tmp.path().join("u1");
        fs::create_dir(&dir).expect("cache dir");
        fs::write(dir.join("k.beam"), framed_module()).expect("cached module");

        let EvalCachePlan::Hit {
            expr,
            tmp_path,
            final_path,
            ..
        } = plan_in_cache_dir(&dir, "k", "1", &[])
        else {
            panic!("a framed entry in a private directory is a hit");
        };
        assert_eq!(expr, "1");
        assert_eq!(tmp_path.parent(), Some(dir.as_path()));
        assert_eq!(final_path, dir.join("k.beam"));
    }

    #[cfg(unix)]
    #[test]
    fn a_cache_directory_that_fails_custody_is_never_read() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let real = tmp.path().join("elsewhere");
        fs::create_dir(&real).expect("real dir");
        fs::write(real.join("k.beam"), framed_module()).expect("planted module");
        let link = tmp.path().join("u1");
        std::os::unix::fs::symlink(&real, &link).expect("symlinked cache dir");

        assert!(matches!(
            plan_in_cache_dir(&link, "k", "1", &[]),
            EvalCachePlan::None
        ));
    }

    /// The boot module writes, renames and deletes with the exact bytes it
    /// receives, so a directory that is not Unicode text stays cacheable.
    #[cfg(unix)]
    #[test]
    fn a_cache_directory_that_is_not_unicode_keeps_its_native_bytes() {
        use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};

        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = tmp.path().join(std::ffi::OsStr::from_bytes(b"u-\xff"));
        assert!(matches!(
            plan_in_cache_dir(&dir, "k", "1", &[]),
            EvalCachePlan::None
        ));
        let plan = plan_in_cache_dir(&dir, "k", "1", &[]);
        let EvalCachePlan::CompileAndCache { final_path, .. } = &plan else {
            panic!("the second sighting compiles and publishes");
        };
        let expected = final_path.clone().into_os_string().into_vec();
        let EtfTerm::Tuple(fields) = &eval_plan_to_etf(plan) else {
            panic!("a publication plan is a tuple");
        };
        assert_eq!(fields.last(), Some(&EtfTerm::Binary(expected)));
    }

    #[test]
    fn eval_cache_key_changes_with_expr_and_archive_hashes() {
        let k1 = eval_cache_key("otp1", "abc", "IO.puts(1)");
        let k2 = eval_cache_key("otp1", "abc", "IO.puts(2)");
        let k3 = eval_cache_key("otp1", "def", "IO.puts(1)");
        let k4 = eval_cache_key("otp2", "abc", "IO.puts(1)");
        assert_ne!(k1, k2);
        assert_ne!(k1, k3);
        assert_ne!(k1, k4);
        // The same inputs always name the same entry.
        assert_eq!(k1, eval_cache_key("otp1", "abc", "IO.puts(1)"));
        // Field boundaries are part of the key, not just the concatenation.
        assert_ne!(
            eval_cache_key("otp1", "ab", "cIO.puts(1)"),
            eval_cache_key("otp1", "abc", "IO.puts(1)")
        );
    }
}
