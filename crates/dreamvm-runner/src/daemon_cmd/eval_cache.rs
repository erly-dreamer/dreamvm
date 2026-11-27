#![forbid(unsafe_code)]

//! Content-addressed private (`0o700`) `-eval` / `-e` compiled expression cache
//! for `dreamvm elixir -e '<expr>'`.

use std::fs;
use std::path::PathBuf;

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
    Hit {
        mod_atom: String,
        beam_bytes: Vec<u8>,
        post_argv: Vec<String>,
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
    let mod_atom = format!("Elixir.DreamVM.EvalCache.{key}");
    let final_path = cache_dir.join(format!("{key}.beam"));
    let post_argv: Vec<String> = rest.to_vec();

    if let Ok(bytes) = fs::read(&final_path) {
        if bytes.starts_with(b"FOR1") && bytes.len() >= 16 {
            return EvalCachePlan::Hit {
                mod_atom,
                beam_bytes: bytes,
                post_argv,
            };
        }
        let _ = fs::remove_file(&final_path);
    }

    if ensure_private_dir(&cache_dir).is_err() {
        return EvalCachePlan::None;
    }
    let seen_path = cache_dir.join(format!("{key}.seen"));
    if !seen_path.exists() {
        enforce_bounded_cache(&cache_dir, "seen", MAX_EVAL_CACHE_ENTRIES, Some(&seen_path));
        let _ = fs::write(&seen_path, b"");
        return EvalCachePlan::None;
    }
    let _ = fs::remove_file(&seen_path);
    enforce_bounded_cache(
        &cache_dir,
        "beam",
        MAX_EVAL_CACHE_ENTRIES,
        Some(&final_path),
    );
    let tmp_path = next_unique_tmp_path(&cache_dir, &format!("{key}.beam"));
    EvalCachePlan::CompileAndCache {
        expr: expr.to_owned(),
        mod_atom,
        post_argv,
        tmp_path,
        final_path,
    }
}

pub(super) fn eval_plan_to_etf(plan: EvalCachePlan) -> EtfTerm {
    match plan {
        EvalCachePlan::None => EtfTerm::Atom(Atom::known("none")),
        EvalCachePlan::Hit {
            mod_atom,
            beam_bytes,
            post_argv,
        } => {
            let ma =
                Atom::from_utf8(mod_atom.as_bytes()).unwrap_or_else(|_| Atom::known("undefined"));
            EtfTerm::Tuple(vec![
                EtfTerm::Atom(Atom::known("cached_eval")),
                EtfTerm::Atom(ma),
                EtfTerm::Binary(beam_bytes),
                plain_args_to_etf(&post_argv),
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
                EtfTerm::Binary(tmp_path.to_string_lossy().into_owned().into_bytes()),
                EtfTerm::Binary(final_path.to_string_lossy().into_owned().into_bytes()),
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

    #[test]
    fn eval_cache_key_changes_with_expr_and_archive_hashes() {
        let k1 = eval_cache_key("otp1", "abc", "IO.puts(1)");
        let k2 = eval_cache_key("otp1", "abc", "IO.puts(2)");
        let k3 = eval_cache_key("otp1", "def", "IO.puts(1)");
        let k4 = eval_cache_key("otp2", "abc", "IO.puts(1)");
        assert_ne!(k1, k2);
        assert_ne!(k1, k3);
        assert_ne!(k1, k4);
    }
}
