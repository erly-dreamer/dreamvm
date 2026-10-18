//! Canonical module visibility and NIF path classification.
//!
//! Mutation and callback execution retain their selected process holders and
//! the scheduler-owned CodeService. This module provides state-free path
//! classification and exact code-server visibility snapshots.

/// Read ordinary module visibility from the exact code-server publication.
///
/// Slot dispatch snapshots can retain deleted generations. Hidden direct
/// activations are executable owners but do not publish ordinary loaded code.
pub(crate) fn selected_code_visibility(
    code_server: Option<&std::sync::Mutex<dreamvm_code_server::CodeServer>>,
    query: dreamvm_process::process_bif::SelectedCodeVisibilityQuery,
) -> Result<
    dreamvm_process::process_bif::SelectedCodeVisibilitySnapshot,
    dreamvm_bif_traits::ExceptionSpec,
> {
    use dreamvm_bif_traits::ExceptionSpec;
    use dreamvm_process::process_bif::{
        SelectedCodeVisibilityQuery as Query, SelectedCodeVisibilitySnapshot as Snapshot,
    };
    let server = code_server
        .ok_or(ExceptionSpec::SystemLimit)?
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    Ok(match query {
        Query::ModuleLoaded(module) => Snapshot::Boolean(server.is_curr_loaded(&module)),
        Query::CheckOldCode(module) => Snapshot::Boolean(server.has_old_code(&module)),
        Query::Loaded => {
            let mut names = Vec::new();
            names
                .try_reserve_exact(server.len())
                .map_err(|_| ExceptionSpec::SystemLimit)?;
            names.extend(
                server
                    .iter()
                    .filter(|(name, entry)| {
                        entry.current_module().is_some() || server.has_old_code(name)
                    })
                    .map(|(name, _)| name.clone()),
            );
            names.sort_unstable();
            Snapshot::Modules(names)
        }
    })
}

/// Extract the final library path component using Unix or Windows separators.
pub(crate) fn nif_basename(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

#[cfg(test)]
mod tests {
    use super::nif_basename;
    use dreamvm_code_server::nif_interception::{FakeLoad, by_basename};

    /// `crypto:on_load/0` loads its NIF by the path
    /// `filename:join([code:priv_dir(crypto), "lib", "crypto"])`, then RETURNS
    /// the load result. If `load_nif/2` answers `{error, {load, not_supported}}`
    /// the on_load returns non-`ok`, DREAM rolls the `crypto` module back, and
    /// the module flips in/out of a loaded state -- which intermittently broke
    /// `ssh` kex (the OTP peer reported a strict-kex `send_sequence=1
    /// recv_sequence=2` violation / "Bad packet: Couldn't decrypt"). DREAM ships
    /// native `crypto` BIFs, so the NIF "load" must report `ok` ("already
    /// loaded"). This asserts the `load_nif/2` intercept resolves crypto's real
    /// load path to the registry's `AlreadyLoaded` interception.
    #[test]
    fn crypto_nif_load_path_is_classified_already_loaded() {
        // The exact basename `crypto:on_load/0` passes (priv_dir/lib/crypto).
        let crypto_path = "/opt/erlang/29.0.5/lib/crypto-5.6/priv/lib/crypto";
        assert_eq!(nif_basename(crypto_path), "crypto");
        assert_eq!(
            by_basename(nif_basename(crypto_path)).map(|e| e.fake_load),
            Some(FakeLoad::AlreadyLoaded),
            "crypto NIF load must report `ok` so crypto:on_load/0 commits the \
             module (DREAM ships native crypto BIFs); a non-ok return rolls the \
             module back and breaks ssh kex"
        );
        // The password NIFs share the same already-loaded contract.
        assert_eq!(
            by_basename("bcrypt_nif").map(|e| e.fake_load),
            Some(FakeLoad::AlreadyLoaded)
        );
        assert_eq!(
            by_basename("argon2_nif").map(|e| e.fake_load),
            Some(FakeLoad::AlreadyLoaded)
        );
        // `prim_tty` is intercepted but with the reload arm, NOT already-loaded:
        // its `load/0` wants `{error, {reload, _}}`, not `ok`.
        assert_eq!(
            by_basename("prim_tty").map(|e| e.fake_load),
            Some(FakeLoad::Reload)
        );
        // An arbitrary third-party NIF is not intercepted at all. Its direct
        // load preserves OTP's missing-library `load_failed` result family.
        assert!(by_basename("some_random_nif").is_none());
    }

    #[test]
    fn nif_basename_extracts_priv_dir_library_name() {
        // The shape `:code.priv_dir(:bcrypt_elixir)` ++ "/bcrypt_nif" produces.
        assert_eq!(
            nif_basename("/app/_build/dev/lib/bcrypt_elixir/priv/bcrypt_nif"),
            "bcrypt_nif"
        );
        assert_eq!(
            nif_basename("/app/lib/argon2_elixir/priv/argon2_nif"),
            "argon2_nif"
        );
    }

    #[test]
    fn nif_basename_bare_name_and_windows_separator() {
        assert_eq!(nif_basename("prim_tty"), "prim_tty");
        assert_eq!(nif_basename(r"C:\app\priv\bcrypt_nif"), "bcrypt_nif");
    }
}
