//! Parse OTP `sys.config`, `app.config`, and `vm.args` files into
//! typed values.
//!
//! Two independent parsers cover the two config-file formats OTP
//! releases use: [`parse_sys_config`] reads Erlang-term-shaped
//! application environment files, [`parse_vm_args`] reads the
//! line-oriented BEAM startup flag file. Both take bytes and return
//! typed values; neither performs I/O.
//!
//! ## Quick start
//!
//! ```
//! use erly_config::{parse_sys_config, parse_vm_args};
//!
//! // sys.config: an Erlang term, parsed into a SysConfig value.
//! let cfg = parse_sys_config(b"[{myapp, [{port, 8080}]}].").unwrap();
//! assert_eq!(cfg.entries.len(), 1);
//!
//! // vm.args: line-oriented flags, parsed into a VmArgs value.
//! let vm_args = parse_vm_args(b"-name foo@host\n-setcookie s3cr3t\n").unwrap();
//! let cookie = vm_args.flags_named("-setcookie").next().unwrap();
//! assert_eq!(cookie.args, ["s3cr3t"]);
//! ```
//!
//! ## Background
//!
//! OTP releases carry configuration in two files. `sys.config` (and
//! its per-application sibling `app.config`) is a single Erlang term:
//! a list of `{AppName, EnvList}` tuples, optionally interspersed
//! with string-include directives. `vm.args` is the line-oriented
//! flag file the BEAM launcher reads at startup, one flag per line.
//! Together they describe how a release boots and what environment
//! each application starts with.
//!
//! If you are coming from Rust and have not worked with OTP releases:
//! these files are to an Erlang release what `Cargo.toml` plus CLI
//! flags are to a Rust binary, but the values are Erlang terms and
//! the flag vocabulary is BEAM-specific.
//!
//! ## Main entry points
//!
//! - [`parse_sys_config`] / [`SysConfig`] / [`SysConfigEntry`] - parse
//!   and walk `sys.config` and `app.config`.
//! - [`SysConfig::merged_env`] - apply OTP's last-wins merge across
//!   duplicate `App` entries and return a per-app environment map.
//! - [`SysConfig::resolved_with`] - flatten `Include` directives using
//!   a caller-supplied resolver (the crate performs no I/O itself).
//! - [`parse_vm_args`] / [`VmArgs`] / [`VmFlag`] - parse and walk
//!   `vm.args`.
//! - [`VmArgs::flags_named`] - iterate every occurrence of a flag by
//!   exact name.
//! - [`SysConfigError`] / [`VmArgsError`] - typed errors for each
//!   parser.
//! - [`render_sys_config`] - structural round-trip emitter, used by
//!   property tests; not a pretty-printer.
//!
//! ## Related crates
//!
//! - [`erly_symbols`] - the [`Atom`](erly_symbols::Atom) type used for
//!   application names and proplist keys.
//! - [`erly_etf`] - the [`Term`](erly_etf::Term) enum carrying env
//!   values.
//! - `erly-erl-term` - the Erlang-term scanner behind
//!   [`parse_sys_config`]; the sys.config parser is a structural
//!   projection over its output.
//!
//! ## Runtime stance and limitations
//!
//! Sans-io: bytes in, typed values out. No sockets, no filesystem, no
//! runtime, no threads. Include directives in `sys.config` surface as
//! [`SysConfigEntry::Include`] entries; resolving them against the
//! filesystem is the caller's job via [`SysConfig::resolved_with`].
//! The crate never panics on user-supplied input; every malformed
//! shape surfaces as a typed error.
//!
//! [`render_sys_config`] is a structural round-trip utility, not a
//! formatter. Whitespace and comments are not preserved.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod sys_config;
mod vm_args;

// The term vocabulary this crate parses over and hands back:
// `SysConfigError::InvalidEntry.term` carries a `Term` and `merged_env`
// keys by `Atom`. `ParseError` is aliased to the format it belongs to,
// following `erly-project-lock` and the sibling release-artifact
// crates: bare `ParseError` at this root would read as "the sys.config
// failed to parse", when what failed is the Erlang term syntax under it.
pub use erly_erl_term::ParseError as ErlTermParseError;
pub use erly_etf::Term;
pub use erly_symbols::Atom;

pub use sys_config::{
    ResolveError, SysConfig, SysConfigEntry, SysConfigError, parse_sys_config, render_sys_config,
};
pub use vm_args::{VmArgs, VmArgsError, VmFlag, parse_vm_args};
