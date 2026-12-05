//! Error type for project detection.

use std::fs;
use std::io;
use std::path::PathBuf;

/// Errors returned by project detection.
///
/// `ProjectError` implements `std::error::Error` and `Display`. Callers
/// never need to downcast; every variant carries enough context for a
/// useful error message.
#[derive(Debug, thiserror::Error)]
pub enum ProjectError {
    /// I/O error reading a project file or directory.
    #[error("I/O error reading `{path}`: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    /// `gleam.toml` was not valid TOML. (No keys are required: a missing
    /// or non-string `name` falls back to the root's basename; this variant
    /// fires only on a TOML parse failure.)
    #[error("failed to parse `{path}`: {source}")]
    GleamConfigParse {
        path: PathBuf,
        #[source]
        source: toml::de::Error,
    },

    /// `rebar.config` is not a sequence of Erlang terms that
    /// `file:consult/1` accepts; rebar3 refuses to read such a file too.
    #[error("failed to parse `{path}`: {source}")]
    Rebar3ConfigParse {
        path: PathBuf,
        #[source]
        source: erly_etf::consult::ParseError,
    },

    /// The `mix.exs` scan found no `app:` atom literal AND the root path has
    /// no UTF-8 final component (none at all, or a non-UTF-8 one), so the
    /// directory-name fallback failed.
    #[error("could not determine Mix app name at `{root}`")]
    MixAppNameUnknown { root: PathBuf },

    /// An umbrella child's `mix.exs` declares an `app:` other than its
    /// directory name. Mix names umbrella children after their directory
    /// and refuses to load such a child.
    #[error(
        "umbrella app at `{dir}` declares app `{app}`; Mix requires the directory name to match"
    )]
    MixUmbrellaAppMismatch { dir: PathBuf, app: String },

    /// No `.app.src` file declares an application AND the directory name was
    /// non-UTF-8 (so neither the config nor the directory-name fallback can
    /// supply a name).
    #[error("could not determine rebar3 app name at `{root}`")]
    Rebar3AppNameUnknown { root: PathBuf },

    /// More than one `.app.src` file in one application's `src/`
    /// directory. Pinned rebar3 refuses such a directory before
    /// consulting any descriptor (`rebar_app_discover.erl` throws
    /// `multiple_app_files`), so discovery fails loud with the
    /// conflicting descriptor paths in sorted order instead of silently
    /// selecting one.
    #[error(
        "ambiguous rebar3 application at `{root}`: multiple .app.src \
         descriptors: {descriptors:?}"
    )]
    Rebar3MultipleAppSrc {
        /// The project root whose `src/` carries the conflict.
        root: PathBuf,
        /// The conflicting `.app.src` paths, sorted.
        descriptors: Vec<String>,
    },

    /// `rebar.config` sets `project_app_dirs` to a layout discovery does
    /// not follow: application roots are discovered from the conventional
    /// `apps/` directory only, and rebar3's default `["apps/*", "lib/*",
    /// "."]` contains roots outside it. Silently returning an empty
    /// inventory for configured roots the discovery never reads would
    /// misreport the project, so the layout surfaces as a typed error.
    #[error(
        "unsupported rebar3 project_app_dirs layout: {configured:?}; \
         only the conventional `apps/*` directory is discovered"
    )]
    Rebar3UnsupportedAppDirs { configured: Vec<String> },

    /// `gleam.toml` has no string `name` AND the supplied root path has no
    /// UTF-8 basename (`.`, `..`, or a non-UTF-8 final component), so neither
    /// the config nor the fallback can supply a name.
    #[error("could not determine Gleam package name at `{dir}`")]
    GleamAppNameUnknown { dir: PathBuf },
}

/// Convenience constructor: wrap an [`std::io::Error`] with a path.
pub(crate) fn io_err(path: impl Into<PathBuf>, source: io::Error) -> ProjectError {
    ProjectError::Io {
        path: path.into(),
        source,
    }
}

/// Stat a path: `Ok(Some(metadata))` when it exists, `Ok(None)` when
/// absent, `Err(Io)` for any other metadata failure (permission denied,
/// I/O error).
///
/// `Path::is_file` and `Path::is_dir` collapse the third case into
/// `Ok(false)`, which would report an unreadable project as "not a
/// project" instead of surfacing the I/O failure the combined detector
/// promises.
pub(crate) fn metadata_or_none(
    path: &std::path::Path,
) -> Result<Option<fs::Metadata>, ProjectError> {
    match fs::metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(io_err(path.to_path_buf(), source)),
    }
}
