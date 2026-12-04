//! Shared SCM-URL recognition for the build-tool parsers.
//!
//! Both the Mix and rebar3 tree parsers need to decide whether a source-tag
//! string is an SCM URL. Mix uses it to disambiguate a git dep from a path dep
//! (a path tag can contain `/` or `.` too); rebar3's `tree --verbose` uses it
//! to detect the bare URL it prints in place of the `git repo` / `hg repo`
//! marker (see `rebar_prv_deps_tree:type/2`, which emits
//! `io_lib:format("~ts", [element(2, Source)])` -- the URL only -- for git and
//! hg sources under `--verbose`).

/// Recognise an SCM dep URL by its prefix: a git/hg-capable scheme
/// (`https://`, `http://`, `git://`, `ssh://`) or the SCP-style `git@`
/// host prefix. Only prefixes are checked; host and path structure is
/// not validated and remains the consuming tool's concern.
///
/// Mix's `redact_uri/1` and rebar3's raw `{git|hg, Url, _}` source tuples both
/// produce URLs in this set. Used to distinguish a recognized SCM URL from a
/// path tag that merely happens to contain `/` or `.`. A URI-shaped tag with
/// any other scheme does not assert provenance: `Mix.SCM.Git.format/1` and
/// `Mix.SCM.Path.format/1` can emit the identical label (Git prints its
/// `:git` URL, Path prints its `:path` verbatim), so the tree output alone
/// cannot tell them apart, and such tags stay `SourceTag::Unknown`.
pub(crate) fn has_scm_uri_scheme(s: &str) -> bool {
    s.starts_with("https://")
        || s.starts_with("http://")
        || s.starts_with("git://")
        || s.starts_with("ssh://")
        || s.starts_with("git@")
}
