//! Textual-format parsers for PIDs, references, and node names.
//!
//! These parsers handle the OTP textual representations of identity types
//! so the CLI can accept `<0.NNN.M>` and `#Ref<a.b.c.d>` on the command line.
//!
//! Reference: `erts/preloaded/src/erlang.erl::list_to_pid/1`,
//! `erts/preloaded/src/erlang.erl::list_to_ref/1`.

use rizer_symbols::{Atom, NodeName, Pid, Ref};

use crate::error::CliError;

// ---------------------------------------------------------------------------
// PID textual format: <X.NNN.M>
// ---------------------------------------------------------------------------

/// Parse a PID in OTP textual format `<X.NNN.M>`.
///
/// OTP's `pid_to_list/1` emits `<X.N.M>` where:
/// - `X` is a node tag (0 for the emitting node's local pids, distinct
///   positive integers for each connected remote node).
/// - `N` is the pid id.
/// - `M` is the pid serial.
///
/// Creation is *not* in the textual form. To reconstruct a wire-valid Pid
/// the caller supplies `node_atom` (typically the `--node` flag's atom) and
/// `peer_creation` (the creation negotiated for that peer; available from
/// `DistConnection::peer().creation`). The parsed `X` field is accepted but
/// otherwise ignored -- the bound node atom carries the full node identity.
///
/// Reference: `erts/preloaded/src/erlang.erl::list_to_pid/1`.
pub fn parse_pid(s: &str, node_atom: Atom, peer_creation: u32) -> Result<Pid, CliError> {
    let inner = s
        .strip_prefix('<')
        .and_then(|s| s.strip_suffix('>'))
        .ok_or_else(|| {
            CliError::usage(format!(
                "invalid PID format {s:?}: expected <X.N.M> (e.g. <0.42.0>)"
            ))
        })?;

    let parts: Vec<&str> = inner.split('.').collect();
    if parts.len() != 3 {
        return Err(CliError::usage(format!(
            "invalid PID format {s:?}: expected exactly three dot-separated numbers"
        )));
    }

    // parts[0] is the node tag (ignored; we bind to --node's atom).
    // parts[1] is the pid id.
    // parts[2] is the pid serial.
    let _node_tag: u32 = parts[0].parse().map_err(|_| {
        CliError::usage(format!(
            "invalid PID format {s:?}: first field is not a valid integer"
        ))
    })?;
    let id: u32 = parts[1].parse().map_err(|_| {
        CliError::usage(format!(
            "invalid PID format {s:?}: second field is not a valid integer"
        ))
    })?;
    let serial: u32 = parts[2].parse().map_err(|_| {
        CliError::usage(format!(
            "invalid PID format {s:?}: third field is not a valid integer"
        ))
    })?;

    Ok(Pid::new(node_atom, id, serial, peer_creation))
}

// ---------------------------------------------------------------------------
// Reference textual format: #Ref<a.b.c.d>
// ---------------------------------------------------------------------------

/// Parse a reference in OTP textual format `#Ref<a.b.c.d>`.
///
/// OTP's `ref_to_list/1` emits `#Ref<a.b.c.d>` where the four numbers are
/// the creation and the three 32-bit ref words (for newer OTP the word count
/// may be 5). We parse as many words as are present after the first
/// (creation) field.
///
/// The parsed reference is bound to `node_atom`. The caller supplies the node
/// because the textual form only carries the creation counter, not the node.
///
/// Reference: `erts/preloaded/src/erlang.erl::list_to_ref/1`.
pub fn parse_ref(s: &str, node_atom: Atom, creation: u32) -> Result<Ref, CliError> {
    // Expected shape: #Ref<a.b.c.d>
    let inner = s
        .strip_prefix("#Ref<")
        .and_then(|s| s.strip_suffix('>'))
        .ok_or_else(|| {
            CliError::usage(format!("invalid Ref format {s:?}: expected #Ref<a.b.c.d>"))
        })?;

    let parts: Vec<&str> = inner.split('.').collect();
    if parts.len() < 4 {
        return Err(CliError::usage(format!(
            "invalid Ref format {s:?}: expected at least four dot-separated numbers"
        )));
    }

    // parts[0] is the 'a' field: `ref_channel_no` in OTP's
    // `erts/emulator/beam/erl_printf_term.c`. It is a node-local channel tag,
    // not the creation; like `pid_to_list/1`'s channel field, it is not
    // meaningful for remote-reference lookup. We use the caller-supplied
    // creation (negotiated at handshake time) to reconstruct the Ref identity.
    // parts[1..] are the ref word(s).
    // parts[0] (channel number) is intentionally skipped; parts[1..] are the
    // reference word(s) in OTP's printed order (reversed relative to internal
    // storage). Reverse them after parsing to restore internal forward order,
    // matching what OTP's list_to_ref/1 does:
    //   bif.c lines 4746-4747: `for (n = 0; i > 0; i--) refn[n++] = ints[i]`
    let mut words: Vec<u32> = parts[1..]
        .iter()
        .map(|p| p.parse::<u32>())
        .collect::<Result<Vec<u32>, _>>()
        .map_err(|_| {
            CliError::usage(format!(
                "invalid Ref format {s:?}: word fields are not valid integers"
            ))
        })?;
    words.reverse();

    Ref::new(node_atom, creation, &words)
        .map_err(|e| CliError::usage(format!("could not construct ref from {s:?}: {e}")))
}

// ---------------------------------------------------------------------------
// NodeName from --node string
// ---------------------------------------------------------------------------

/// Parse a `NAME@HOST` string into a `NodeName`.
pub fn parse_node_name(s: &str) -> Result<NodeName, CliError> {
    NodeName::parse(s).map_err(|e| {
        CliError::usage(format!(
            "invalid node name {s:?}: {e}. Expected NAME@HOST format."
        ))
    })
}

// ---------------------------------------------------------------------------
// Atom from plain string
// ---------------------------------------------------------------------------

/// Convert a plain string to an `Atom`.
pub fn str_to_atom(s: &str) -> Result<Atom, CliError> {
    Atom::from_utf8(s.as_bytes()).map_err(|e| CliError::usage(format!("invalid atom {s:?}: {e}")))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn node_atom() -> Atom {
        Atom::from_utf8(b"test@host").expect("valid atom")
    }

    #[test]
    fn parse_local_pid() {
        let atom = node_atom();
        let pid = parse_pid("<0.42.0>", atom, 7).expect("parse local pid");
        assert_eq!(pid.id(), 42);
        assert_eq!(pid.serial(), 0);
        assert_eq!(pid.creation(), 7);
    }

    #[test]
    fn parse_distributed_pid_keeps_serial() {
        let atom = node_atom();
        let pid = parse_pid("<3.100.2>", atom, 11).expect("parse dist pid");
        assert_eq!(pid.id(), 100);
        assert_eq!(pid.serial(), 2);
        assert_eq!(pid.creation(), 11);
    }

    #[test]
    fn parse_pid_rejects_bad_format() {
        let atom = node_atom();
        assert!(parse_pid("0.42.0", atom.clone(), 1).is_err());
        assert!(parse_pid("<0.42>", atom.clone(), 1).is_err());
        assert!(parse_pid("<0.abc.0>", atom, 1).is_err());
    }

    #[test]
    fn parse_ref_basic() {
        let atom = node_atom();
        let r = parse_ref("#Ref<0.1234.5678.9012>", atom, 1).expect("parse ref");
        let _ = r; // Just check it doesn't error
    }

    #[test]
    fn parse_ref_rejects_bad_format() {
        let atom = node_atom();
        assert!(parse_ref("Ref<0.1.2.3>", atom.clone(), 1).is_err());
        assert!(parse_ref("#Ref<0.1.2>", atom.clone(), 1).is_err());
    }

    /// Round-trip: a ref string from OTP `ref_to_list/1` output must parse
    /// and then print back to the identical string.
    ///
    /// Example: `#Ref<0.100.200.300>` (creation=0, printed words 100.200.300
    /// which are the reversed internal ids [300, 200, 100]).
    /// parse_ref reverses the printed words -> internal storage [300, 200, 100].
    /// format_ref_words reverses them again -> "100.200.300".
    /// Combined: `#Ref<0.100.200.300>`.
    #[test]
    fn parse_ref_round_trips_otp_format() {
        let atom = node_atom();
        let input = "#Ref<0.100.200.300>";
        let r = parse_ref(input, atom, 0).expect("parse ref");

        // Reproduce format_ref_words (same logic as ets.rs, tested here
        // to exercise the full print/parse boundary without importing a
        // non-pub helper).
        let words: Vec<String> = r.ids().iter().rev().map(|n| n.to_string()).collect();
        let printed = format!("#Ref<{}.{}>", r.creation(), words.join("."));

        assert_eq!(printed, input, "ref round-trip failed: got {printed}");
    }

    #[test]
    fn parse_node_name_valid() {
        let nn = parse_node_name("foo@bar").expect("valid node name");
        assert_eq!(nn.as_str(), "foo@bar");
    }

    #[test]
    fn parse_node_name_invalid() {
        assert!(parse_node_name("noathost").is_err());
    }
}
