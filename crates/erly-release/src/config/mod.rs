//! Parse OTP `sys.config`, `app.config`, and `vm.args` files into
//! typed values.
//!
//! Two independent parsers cover the two config-file formats OTP
//! releases use: [`parse_sys_config`] reads Erlang-term-shaped
//! application environment files, [`parse_vm_args`] reads the BEAM
//! startup flag file conventionally written one flag per line. Both
//! take bytes and return typed values; neither performs I/O.
//!
//! ## Quick start
//!
//! ```
//! use erly_release::config::{parse_sys_config, parse_vm_args};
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
//! with string-include directives. `vm.args` is the BEAM startup flag
//! file, conventionally written one flag per line. The `erl` launcher
//! itself tokenizes `-args_file` content as one flat argv-like stream
//! (`erlexec.c` `build_args_from_string`); [`parse_vm_args`] follows
//! the release-file convention of line-based flag grouping instead
//! (the known divergences are documented there). Together the two
//! files describe how a release boots and what environment each
//! application starts with.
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
//! - [`SysConfig::resolved_with`] - resolve `Include` directives and validate
//!   duplicate application and environment keys before projecting the map.
//! - [`parse_vm_args`] / [`VmArgs`] / [`VmFlag`] - parse and walk
//!   `vm.args`.
//! - [`tokenize_erlexec_bytes`] - split a file or `ERL_FLAGS` value into
//!   arguments exactly as the `erl` launcher does.
//! - [`VmArgs::flags_named`] - iterate every occurrence of a flag by
//!   exact name.
//! - [`SysConfigError`] / [`VmArgsError`] - typed errors for each
//!   parser.
//! - [`render_sys_config`] - structural round-trip emitter, used by
//!   property tests; not a pretty-printer.
//!
//! ## Related crates
//!
//! - [`erly_symbols`] - the [`Atom`] type used for
//!   application names and proplist keys.
//! - [`erly_etf`] - the [`Term`] enum carrying env
//!   values.
//! - [`erly_etf::consult`] - the Erlang-term scanner behind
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

mod sys_config;
mod vm_args;

// Name the underlying term syntax error separately from the config errors.
pub use erly_etf::Term;
pub use erly_etf::consult::ParseError as ErlTermParseError;
pub use erly_symbols::Atom;

pub use sys_config::{
    RedactedSysConfigError, ResolveError, SysConfig, SysConfigEntry, SysConfigError,
    describe_redacted_term, otp_config_path_os, parse_sys_config, render_sys_config,
    strip_otp_config_suffix, sys_config_allows_includes,
};
pub use vm_args::{
    VmArgs, VmArgsError, VmFlag, flag_operands_are_public, is_sensitive_field, parse_vm_args,
    tokenize_erlexec_bytes,
};
