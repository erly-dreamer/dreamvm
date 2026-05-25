//! `ets` subcommand dispatch and renderers.
//!
//! Wraps `Session::{ets_all, ets_info}`.

use std::io::Write;

use rizer_cluster::ets::{
    EtsInfo, EtsInfoKey, EtsInfoKeys, EtsProtection, EtsTableId, EtsType, EtsWriteConcurrency,
};

use crate::args::{EtsInfoArgs, EtsListArgs};
use crate::connect::with_session;
use crate::error::{CliError, EXIT_SUCCESS, session_error_to_cli};
use crate::parse::str_to_atom;
use crate::render::{KeyValueTable, format_pid};

// ---------------------------------------------------------------------------
// ets list
// ---------------------------------------------------------------------------

/// Run `ets list`.
pub fn run_list(args: &EtsListArgs, stdout: &mut dyn Write, stderr: &mut dyn Write) -> u8 {
    with_session(
        &args.conn,
        stderr,
        |session, _peer_creation, rpc_timeout| {
            let tables: Vec<EtsTableId> =
                session.ets_all(rpc_timeout).map_err(session_error_to_cli)?;
            for t in &tables {
                match t {
                    EtsTableId::Name(a) => writeln!(stdout, "{}", a.as_str()).ok(),
                    EtsTableId::Reference(r) => {
                        writeln!(stdout, "#Ref<{}.{}>", r.creation(), format_ref_words(r)).ok()
                    }
                };
            }
            Ok(EXIT_SUCCESS)
        },
    )
}

fn format_ref_words(r: &rizer_symbols::Ref) -> String {
    // OTP's ref_to_list/1 prints id words in reverse order relative to
    // internal storage (erl_printf_term.c lines 500-504:
    // `for (i = ref_no_numbers-1; i >= 0; i--)`). Reverse here so the
    // textual output matches what OTP emits and can be pasted back into
    // parse_ref.
    r.ids()
        .iter()
        .rev()
        .map(|n| n.to_string())
        .collect::<Vec<_>>()
        .join(".")
}

// ---------------------------------------------------------------------------
// ets info
// ---------------------------------------------------------------------------

/// Run `ets info`.
pub fn run_info(args: &EtsInfoArgs, stdout: &mut dyn Write, stderr: &mut dyn Write) -> u8 {
    with_session(&args.conn, stderr, |session, peer_creation, rpc_timeout| {
        let table_ref = resolve_table_ref(&args.table, &args.conn.node, peer_creation)?;
        let keys = resolve_ets_info_keys(args.keys.as_deref())?;
        let info: EtsInfo = session
            .ets_info(table_ref, keys.clone(), rpc_timeout)
            .map_err(session_error_to_cli)?;

        render_ets_info(&info, &keys, stdout);
        Ok(EXIT_SUCCESS)
    })
}

fn resolve_table_ref(s: &str, node: &str, peer_creation: u32) -> Result<EtsTableId, CliError> {
    if s.starts_with("#Ref<") {
        // Bind the parsed ref to the negotiated peer creation. ets:info/2
        // looks up the table by the reference's full identity (node atom +
        // creation + id words); a creation mismatch makes the ref invalid
        // on the remote side, so we MUST use the live peer creation here
        // (mirroring how parse_pid threads peer_creation in process.rs).
        let node_atom = str_to_atom(node)?;
        let r = crate::parse::parse_ref(s, node_atom, peer_creation)?;
        Ok(EtsTableId::Reference(r))
    } else {
        let atom = str_to_atom(s)?;
        Ok(EtsTableId::Name(atom))
    }
}

fn resolve_ets_info_keys(keys_arg: Option<&str>) -> Result<EtsInfoKeys, CliError> {
    match keys_arg {
        None => Ok(EtsInfoKeys(vec![
            EtsInfoKey::Name,
            EtsInfoKey::Type,
            EtsInfoKey::Size,
            EtsInfoKey::Memory,
            EtsInfoKey::Owner,
            EtsInfoKey::Protection,
            EtsInfoKey::Keypos,
        ])),
        Some("all") => Ok(EtsInfoKeys::all()),
        Some(s) => {
            let mut keys = Vec::new();
            for part in s.split(',') {
                let k = part.trim();
                keys.push(parse_ets_info_key(k)?);
            }
            Ok(EtsInfoKeys(keys))
        }
    }
}

fn parse_ets_info_key(s: &str) -> Result<EtsInfoKey, CliError> {
    match s {
        "name" => Ok(EtsInfoKey::Name),
        "type" => Ok(EtsInfoKey::Type),
        "size" => Ok(EtsInfoKey::Size),
        "memory" => Ok(EtsInfoKey::Memory),
        "owner" => Ok(EtsInfoKey::Owner),
        "protection" => Ok(EtsInfoKey::Protection),
        "keypos" => Ok(EtsInfoKey::Keypos),
        "heir" => Ok(EtsInfoKey::Heir),
        "read_concurrency" => Ok(EtsInfoKey::ReadConcurrency),
        "write_concurrency" => Ok(EtsInfoKey::WriteConcurrency),
        "compressed" => Ok(EtsInfoKey::Compressed),
        _ => Err(CliError::usage(format!(
            "unknown ets:info key {s:?}; valid keys: \
             name, type, size, memory, owner, protection, keypos, heir, \
             read_concurrency, write_concurrency, compressed"
        ))),
    }
}

fn render_ets_info(info: &EtsInfo, keys: &EtsInfoKeys, out: &mut dyn Write) {
    let mut t = KeyValueTable::new();

    if let Some(n) = &info.name {
        t.push("name", n.as_str().to_owned());
    }
    if let Some(tt) = info.table_type {
        t.push("type", format_ets_type(tt));
    }
    if let Some(sz) = info.size {
        t.push("size", sz.to_string());
    }
    if let Some(m) = info.memory {
        // memory is in words; annotate as such (not bytes -- ETS docs say words)
        t.push("memory", format!("{m} words"));
    }
    if let Some(owner) = &info.owner {
        t.push("owner", format_pid(owner));
    }
    if let Some(prot) = info.protection {
        t.push("protection", format_ets_protection(prot));
    }
    if let Some(kp) = info.keypos {
        t.push("keypos", kp.to_string());
    }
    // `heir` is Option<Pid>: Some(pid) when a pid heir is set, None when OTP
    // returned the atom `none` (no heir) OR when the key was not requested.
    // We only emit the row when Heir was in the requested set, so that
    // `--keys all` and `--keys heir` produce visible output when no heir is
    // configured, matching the `registered_name` "(none)" convention.
    if let Some(heir) = &info.heir {
        t.push("heir", format_pid(heir));
    } else if keys.0.contains(&EtsInfoKey::Heir) {
        t.push("heir", "(none)".to_owned());
    }
    if let Some(rc) = info.read_concurrency {
        t.push("read_concurrency", rc.to_string());
    }
    if let Some(wc) = info.write_concurrency {
        t.push("write_concurrency", format_write_concurrency(wc));
    }
    if let Some(c) = info.compressed {
        t.push("compressed", c.to_string());
    }

    t.render(out).ok();
}

fn format_ets_type(t: EtsType) -> String {
    match t {
        EtsType::Set => "set".to_owned(),
        EtsType::OrderedSet => "ordered_set".to_owned(),
        EtsType::Bag => "bag".to_owned(),
        EtsType::DuplicateBag => "duplicate_bag".to_owned(),
    }
}

fn format_ets_protection(p: EtsProtection) -> String {
    match p {
        EtsProtection::Public => "public".to_owned(),
        EtsProtection::Protected => "protected".to_owned(),
        EtsProtection::Private => "private".to_owned(),
    }
}

fn format_write_concurrency(wc: EtsWriteConcurrency) -> String {
    match wc {
        EtsWriteConcurrency::False => "false".to_owned(),
        EtsWriteConcurrency::True => "true".to_owned(),
        EtsWriteConcurrency::Auto => "auto".to_owned(),
    }
}
