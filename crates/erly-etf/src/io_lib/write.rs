//! Term rendering: the `io_lib:write/1,2` form (`~w`/`~W`) and the
//! single-line `io_lib_pretty` form (`~p`/`~P`).
//!
//! Two rendering modes share one term walk:
//!
//! - **write mode** (`~w`/`~W`, the `write`/`write_limited` API): matches
//!   `io_lib.erl::write1/4`. Lists always render as `[..]` (no
//!   printable-string detection); binaries as `<<..>>`.
//! - **print mode** (`~p`/`~P`): matches `io_lib_pretty.erl`'s
//!   *single-line* form. Printable lists render as `"..."` strings,
//!   printable binaries as `<<"...">>`, atoms quoted identically. The
//!   multi-line column-breaking layout is not rendered.
//!
//! Both modes take OTP's output encoding from the `t` modifier. Without it
//! (`latin1`, also the `write`/`write_limited` API, as `io_lib:write/1`), an
//! atom character above `ÿ` prints as `\x{...}`. With it (`unicode`) the
//! character prints as itself, and `~tp` renders a printable UTF-8 binary as
//! `<<"..."/utf8>>`.
//!
//! `depth` mirrors OTP's `D`: `< 0` is unlimited and uses explicit
//! continuation frames. A positive caller-selected depth follows OTP's
//! countdown: each element of a compound term is written one level deeper,
//! a compound term reached at depth `1` abbreviates (`[...]`, `{...}`,
//! `<<...>>`), elements past the countdown collapse to `...`, and an atomic
//! term prints in full at any depth above `0`. Depth `0` prints `...`.
//!
//! References: `io_lib.erl::write1/4`, `write_tail/4`, `write_tuple/5`,
//! `write_map/4`, `write_binary/3`, `printable_latin1_list/1`,
//! `printable_unicode_list/1`, `write_string/2`; `io_lib_pretty.erl`
//! `print_length/7`.

use std::fmt::Write as _;

use crate::{BigInt, Sign, Term};

use super::float::fwrite_g_shortest;

/// The printable-character range that decides which codepoints `~p`/`~tp`
/// treat as part of a string (rendered `"..."`) versus a raw integer list.
///
/// Mirrors OTP's `io:printable_range/0`, which an OTP node takes from the
/// `+pc` emulator flag (`erl(1)`) and which defaults to latin1. A Rust caller
/// selects either variant per call, as with
/// [`format_with_printable_range`](super::format_with_printable_range); the
/// default is `Latin1`. Per OTP's `io_lib_pretty.erl`
/// routing the range is consulted *only* by the `t`-modified controls
/// (`~tp`/`~tP`); plain `~p`/`~P` are always Latin1 (the fold lives in the
/// crate-private `print_single_line` entry point).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum PrintableRange {
    /// `+pc latin1` (default): only Latin-1 codepoints are printable.
    #[default]
    Latin1,
    /// `+pc unicode`: the full Unicode printable set is printable.
    Unicode,
}

/// Look up a node channel in the rendering runtime.
pub(crate) type NodeChannelResolver<'a> = &'a dyn Fn(&str) -> Option<u32>;

#[derive(Clone, Copy)]
pub(crate) enum Mode<'a> {
    /// `~w` / `io_lib:write`: no string detection. `unicode` is the `t`
    /// modifier; `sort_map_keys` is the `k` modifier (`maps_order =>
    /// ordered`).
    Write {
        unicode: bool,
        sort_map_keys: bool,
        node_channel: Option<NodeChannelResolver<'a>>,
    },
    /// `~p`: printable lists/binaries render as strings; `strings`
    /// controls whether detection is enabled (the `l` modifier disables it);
    /// `unicode` is the `t` modifier and `range` the host printable range,
    /// which only the `t`-modified controls consult (see
    /// [`print_single_line`]); `sort_map_keys` is the `k` modifier
    /// (`maps_order => ordered`).
    Print {
        strings: bool,
        unicode: bool,
        range: PrintableRange,
        sort_map_keys: bool,
        node_channel: Option<NodeChannelResolver<'a>>,
    },
}

impl Mode<'_> {
    /// Whether map entries render sorted by key (the `k` modifier).
    fn sort_map_keys(self) -> bool {
        match self {
            Mode::Write { sort_map_keys, .. } => sort_map_keys,
            Mode::Print { sort_map_keys, .. } => sort_map_keys,
        }
    }

    /// Whether the output encoding is `unicode` (the `t` modifier).
    fn unicode(self) -> bool {
        match self {
            Mode::Write { unicode, .. } | Mode::Print { unicode, .. } => unicode,
        }
    }

    fn node_channel(self, node: &str) -> Result<Option<u32>, super::IoLibError> {
        match self {
            Mode::Write { node_channel, .. } | Mode::Print { node_channel, .. } => node_channel
                .map(|resolve| {
                    resolve(node).ok_or_else(|| super::IoLibError::MissingIdentityNodeChannel {
                        node: node.to_owned(),
                    })
                })
                .transpose(),
        }
    }
}

/// Render a term with no depth limit in write mode (`io_lib:write/1`).
///
/// As in `io_lib:write/1`, the output encoding is latin1: an atom character
/// above `ÿ` prints as an escape, so the atom `'ħ'` renders as `'\x{127}'`.
pub fn write(term: &Term) -> String {
    write_limited(term, -1)
}

/// Render a term like [`write`](fn@write), but in the unicode output encoding:
/// `io_lib:write(Term, [{encoding, unicode}])`, the `~tw` form. An atom
/// character above `ÿ` prints as itself, so `'ħ'` renders as `'ħ'`.
pub fn write_unicode(term: &Term) -> String {
    write_mode(term, -1, true, false)
}

/// Render a term in `io_lib:write/1` form with runtime identity channels.
///
/// `node_channel` receives each pid, port, or reference's canonical node name
/// and returns the rendering runtime's dist-table channel: `0` for the current
/// node and that node's atom index for a remote node.
///
/// # Errors
///
/// Returns [`super::IoLibError::MissingIdentityNodeChannel`] when the resolver
/// returns `None` for an identity node.
pub fn write_with_node_channels(
    term: &Term,
    node_channel: impl Fn(&str) -> Option<u32>,
) -> Result<String, super::IoLibError> {
    write_mode_with_node_channels(term, -1, false, false, Some(&node_channel))
}

/// Render a term with a depth limit in write mode (`io_lib:write/2`).
///
/// `depth < 0` is unlimited; `depth == 0` renders `"..."` (matching OTP's
/// `write(Term, 0, ...)` short-circuit).
pub fn write_limited(term: &Term, depth: i32) -> String {
    write_mode(term, depth, false, false)
}

/// `io_lib:write/2` with the `t` and `k` modifiers exposed.
///
/// Backs the `~w`/`~W` directives: `unicode` selects the `unicode` output
/// encoding (`~tw`), and `sort_map_keys` renders map entries sorted by
/// exact Erlang key order (`maps_order => ordered`). The public
/// [`write_limited`] wraps this with both off, as `io_lib:write/2`.
pub(crate) fn write_mode(term: &Term, depth: i32, unicode: bool, sort_map_keys: bool) -> String {
    write_mode_with_node_channels(term, depth, unicode, sort_map_keys, None)
        .expect("context-free rendering cannot reject an identity node")
}

pub(crate) fn write_mode_with_node_channels(
    term: &Term,
    depth: i32,
    unicode: bool,
    sort_map_keys: bool,
    node_channel: Option<NodeChannelResolver<'_>>,
) -> Result<String, super::IoLibError> {
    let mut out = String::new();
    if depth == 0 {
        out.push_str("...");
        return Ok(out);
    }
    write_term(
        &mut out,
        term,
        depth,
        Mode::Write {
            unicode,
            sort_map_keys,
            node_channel,
        },
    )?;
    Ok(out)
}

/// Entry point used by the `~p` directive. Single-line pretty form.
///
/// `unicode` is the `t` modifier (`~tp`); `range` is the host
/// [`PrintableRange`] (`io:printable_range/0`). OTP's `io_lib_pretty.erl`
/// only consults the printable range for the `t`-modified controls: plain
/// `~p` formats with `latin1` encoding and always uses the Latin-1 predicate,
/// while `~tp` defers to `io_lib:printable_list/1 -> io:printable_range/0`.
/// So the *effective* list range is `Unicode` only when both the `t` modifier
/// is present and the host range is `Unicode`; otherwise it is `Latin1`.
pub(crate) fn print_single_line(
    term: &Term,
    depth: i32,
    strings: bool,
    unicode: bool,
    sort_map_keys: bool,
    range: PrintableRange,
) -> String {
    print_single_line_with_node_channels(term, depth, strings, unicode, sort_map_keys, range, None)
        .expect("context-free rendering cannot reject an identity node")
}

pub(crate) fn print_single_line_with_node_channels(
    term: &Term,
    depth: i32,
    strings: bool,
    unicode: bool,
    sort_map_keys: bool,
    range: PrintableRange,
    node_channel: Option<NodeChannelResolver<'_>>,
) -> Result<String, super::IoLibError> {
    let mut out = String::new();
    if depth == 0 {
        out.push_str("...");
        return Ok(out);
    }
    write_term(
        &mut out,
        term,
        depth,
        Mode::Print {
            strings,
            unicode,
            range,
            sort_map_keys,
            node_channel,
        },
    )?;
    Ok(out)
}

fn write_leaf(
    out: &mut String,
    term: &Term,
    depth: i32,
    mode: Mode<'_>,
) -> Result<bool, super::IoLibError> {
    match term {
        Term::SmallInteger(v) => push_i64(out, i64::from(*v)),
        Term::Integer(v) => push_i64(out, i64::from(*v)),
        Term::BigInt(b) => write_bigint(out, b),
        Term::Float(f) => out.push_str(&fwrite_g_shortest(f.value())),
        Term::Atom(a) => push_atom(out, a.as_str(), mode.unicode()),
        Term::Nil => out.push_str("[]"),
        Term::Binary(bytes) => write_binary(out, bytes, depth, mode),
        Term::BitBinary(bb) => {
            // A byte-aligned bitstring IS a binary in OTP (`<<1,2:8>>` is
            // `is_binary`), so it renders through the same mode-aware
            // route instead of the numeric bit writer.
            if bb.bits_in_last_byte() == 8 {
                write_binary(out, bb.bytes(), depth, mode)
            } else {
                write_bit_binary(out, bb, depth)
            }
        }
        // Pids, ports and refs carry node- and runtime-specific textual forms
        // that a sans-io renderer cannot reproduce in full. Funs (`Export`,
        // `NewFun`) carry their whole identity in the Term and render
        // byte-faithfully -- see their arms below.
        //
        // Pids, ports, and references share one unreproducible field and one
        // shape rule.
        //
        // The leading field is the *dist-table index* the rendering runtime
        // holds for the originating node (`pid_channel_no` /
        // `port_channel_no` / `ref_channel_no`,
        // `erl_node_container_utils.h`): `0` for the local node, a non-zero
        // insertion-ordered value for a remote one. That index is runtime
        // state, not wire state -- a sans-io renderer holding only the Term
        // cannot compute it. The context-bearing APIs require a runtime
        // resolver and reject an unknown node. The context-free APIs use the
        // creation as a stable pid/port marker and retain erly-etf's
        // channel-free reference debug form; neither claims exact remote
        // identity text.
        //
        // The *shape* is not optional and is what these arms pin: OTP always
        // prints three fields for a pid (`<0.42.0>`, never `<42.0>`), two for
        // a port (`#Port<0.3>`, never `#Port<3>`), and, when a runtime channel
        // is supplied, a reference channel before its highest-to-lowest ID
        // words (`#Ref<0.11.10.9>`).
        Term::Pid(p) => {
            // `erl_printf_term.c` PID_DEF: channel, `.`, number, `.`, serial.
            out.push('<');
            push_u64(
                out,
                u64::from(
                    mode.node_channel(p.node().as_str())?
                        .unwrap_or_else(|| p.creation()),
                ),
            );
            out.push('.');
            push_u64(out, u64::from(p.id()));
            out.push('.');
            push_u64(out, u64::from(p.serial()));
            out.push('>');
        }
        Term::Port(p) => {
            // `erl_printf_term.c` PORT_DEF: channel, `.`, number. The number
            // goes through `PRINT_UWORD64`, so it is unsigned 64-bit -- an id
            // past `i64::MAX` must not render as a negative number.
            out.push_str("#Port<");
            push_u64(
                out,
                u64::from(
                    mode.node_channel(p.node().as_str())?
                        .unwrap_or_else(|| p.creation()),
                ),
            );
            out.push('.');
            push_u64(out, p.id());
            out.push('>');
        }
        Term::Reference(r) => {
            // `erl_printf_term.c` REF_DEF: channel, followed by reference
            // words from the highest index down to zero. As for pids and
            // ports above, the sans-io term cannot recover a remote node's
            // dist-table index. The context-bearing formatter supplies that
            // index; the context-free surface keeps its documented
            // channel-free ID-word debug form.
            out.push_str("#Ref<");
            if let Some(channel) = mode.node_channel(r.node().as_str())? {
                push_u64(out, u64::from(channel));
                for id in r.ids().iter().rev() {
                    out.push('.');
                    push_u64(out, u64::from(*id));
                }
            } else {
                for (index, id) in r.ids().iter().enumerate() {
                    if index != 0 {
                        out.push('.');
                    }
                    push_i64(out, i64::from(*id));
                }
            }
            out.push('>');
        }
        Term::Export(e) => {
            out.push_str("fun ");
            erly_symbols::push_atom_name(out, e.module.as_str());
            out.push(':');
            erly_symbols::push_atom_name(out, e.function.as_str());
            out.push('/');
            push_i64(out, i64::from(e.arity));
        }
        // A local fun (closure) prints as `#Fun<module.OldIndex.OldUniq>`.
        // OTP source: `erts/emulator/beam/erl_printf_term.c:674-690` (FUN_DEF,
        // `is_local_fun`) prints the defining module's raw atom-name bytes
        // (`PRINT_BUF` of `erts_atom_get_name`) with no atom quoting, then
        // `fe->old_index` and `fe->old_uniq` separated by dots. The wire
        // NEW_FUN_EXT carries those exact values in its OldIndex / OldUniq
        // fields (decode.rs), so this render is byte-faithful sans-io --
        // unlike pids/ports/refs whose textual form depends on runtime
        // state not present in the Term.
        // `~p` and `~w` render identically (OTP has no print-mode branch here).
        Term::NewFun(nf) => {
            out.push_str("#Fun<");
            out.push_str(nf.module.as_str());
            out.push('.');
            push_i64(out, i64::from(nf.old_index));
            out.push('.');
            push_i64(out, i64::from(nf.old_uniq));
            out.push('>');
        }
        Term::List { .. } | Term::Tuple(_) | Term::Map(_) | Term::NativeRecord(_) => {
            return Ok(false);
        }
    }
    Ok(true)
}

enum RenderFrame<'a> {
    Tuple {
        elements: &'a [Term],
        next: usize,
        depth: i32,
    },
    List {
        elements: &'a [Term],
        tail: Option<&'a Term>,
        next: usize,
        depth: i32,
    },
    Map {
        entries: MapEntries<'a>,
        next: usize,
        value_next: bool,
        child_depth: i32,
        pretty: bool,
    },
    /// `depth` counts down across the fields as OTP's `write_record_1/5`
    /// and `print_length_native_record_fields/8` do: a field reached at
    /// depth `1` collapses the rest to `...`.
    NativeRecord {
        fields: &'a [(erly_symbols::Atom, Term)],
        next: usize,
        depth: i32,
        unicode: bool,
    },
}

enum MapEntries<'a> {
    Borrowed(&'a [(Term, Term)]),
    Sorted(Vec<&'a (Term, Term)>),
}

impl<'a> MapEntries<'a> {
    fn new(pairs: &'a [(Term, Term)], sort: bool) -> Self {
        if sort {
            let mut entries: Vec<&(Term, Term)> = pairs.iter().collect();
            entries.sort_by(|a, b| crate::compare_terms_exact(&a.0, &b.0));
            Self::Sorted(entries)
        } else {
            Self::Borrowed(pairs)
        }
    }

    fn get(&self, index: usize) -> Option<&'a (Term, Term)> {
        match self {
            Self::Borrowed(pairs) => pairs.get(index),
            Self::Sorted(entries) => entries.get(index).copied(),
        }
    }
}

fn child_depth(depth: i32) -> i32 {
    if depth < 0 { -1 } else { depth - 1 }
}

impl<'a> RenderFrame<'a> {
    fn next_child(&mut self, out: &mut String) -> Option<(&'a Term, i32)> {
        match self {
            Self::Tuple {
                elements,
                next,
                depth,
            } => {
                if let Some(child) = elements.get(*next) {
                    if *depth == 1 {
                        out.push_str(",...}");
                        return None;
                    }
                    if *next != 0 {
                        out.push(',');
                    }
                    *next += 1;
                    *depth = child_depth(*depth);
                    Some((child, *depth))
                } else {
                    out.push('}');
                    None
                }
            }
            Self::List {
                elements,
                tail,
                next,
                depth,
            } => {
                if let Some(child) = elements.get(*next) {
                    if *depth == 1 {
                        out.push_str("|...]");
                        return None;
                    }
                    if *next != 0 {
                        out.push(',');
                    }
                    *next += 1;
                    *depth = child_depth(*depth);
                    return Some((child, *depth));
                }
                if let Some(tail) = tail.take() {
                    if *depth == 1 {
                        out.push_str("|...]");
                        return None;
                    }
                    out.push('|');
                    return Some((tail, child_depth(*depth)));
                }
                out.push(']');
                None
            }
            Self::Map {
                entries,
                next,
                value_next,
                child_depth,
                pretty,
            } => {
                let entry = entries.get(*next);
                // Write mode emits a marker when the countdown ends, even
                // at the end of the map. Pretty mode checks exhaustion first.
                if !*value_next
                    && *child_depth >= 0
                    && *next == *child_depth as usize
                    && (!*pretty || entry.is_some())
                {
                    out.push_str(",...}");
                    return None;
                }
                let Some((key, value)) = entry else {
                    out.push('}');
                    return None;
                };
                if *value_next {
                    *value_next = false;
                    *next += 1;
                    out.push_str(" => ");
                    Some((value, *child_depth))
                } else {
                    if *next != 0 {
                        out.push(',');
                    }
                    *value_next = true;
                    Some((key, *child_depth))
                }
            }
            Self::NativeRecord {
                fields,
                next,
                depth,
                unicode,
            } => {
                if let Some((field, value)) = fields.get(*next) {
                    if *next != 0 {
                        out.push(',');
                    }
                    if *depth == 1 {
                        out.push_str("...}");
                        return None;
                    }
                    push_atom(out, field.as_str(), *unicode);
                    out.push_str(" = ");
                    *next += 1;
                    *depth = child_depth(*depth);
                    Some((value, *depth))
                } else {
                    out.push('}');
                    None
                }
            }
        }
    }
}

fn write_term(
    out: &mut String,
    root: &Term,
    depth: i32,
    mode: Mode<'_>,
) -> Result<(), super::IoLibError> {
    if write_leaf(out, root, depth, mode)? {
        return Ok(());
    }

    let Some(mut active) = begin_compound(out, root, depth, mode) else {
        return Ok(());
    };
    let mut parents = Vec::new();

    loop {
        if let Some((child, depth)) = active.next_child(out) {
            if !write_leaf(out, child, depth, mode)?
                && let Some(child_frame) = begin_compound(out, child, depth, mode)
            {
                parents.push(active);
                active = child_frame;
            }
        } else if let Some(parent) = parents.pop() {
            active = parent;
        } else {
            return Ok(());
        }
    }
}

fn begin_compound<'a>(
    out: &mut String,
    term: &'a Term,
    depth: i32,
    mode: Mode<'_>,
) -> Option<RenderFrame<'a>> {
    match term {
        Term::Tuple(elements) => {
            if elements.is_empty() {
                out.push_str("{}");
                return None;
            }
            if depth == 1 {
                out.push_str("{...}");
                return None;
            }
            out.push('{');
            Some(RenderFrame::Tuple {
                elements,
                next: 0,
                depth,
            })
        }
        Term::List { elements, tail } => {
            if depth == 1 {
                out.push_str("[...]");
                return None;
            }
            if let Mode::Print {
                strings: true,
                unicode,
                range,
                ..
            } = mode
                && matches!(tail.as_ref(), Term::Nil)
                && elements_are_printable(elements, list_range(unicode, range))
            {
                write_quoted_terms(out, elements);
                return None;
            }

            out.push('[');
            Some(RenderFrame::List {
                elements,
                tail: (!matches!(tail.as_ref(), Term::Nil)).then_some(tail.as_ref()),
                next: 0,
                depth,
            })
        }
        Term::Map(pairs) => {
            out.push_str("#{");
            let pretty = matches!(mode, Mode::Print { .. });
            if pairs.is_empty() || depth == 1 {
                if pretty && !pairs.is_empty() {
                    out.push_str("...");
                }
                out.push('}');
                return None;
            }
            Some(RenderFrame::Map {
                entries: MapEntries::new(pairs, mode.sort_map_keys()),
                next: 0,
                value_next: false,
                child_depth: child_depth(depth),
                pretty,
            })
        }
        Term::NativeRecord(record) => {
            out.push('#');
            push_atom(out, record.module.as_str(), mode.unicode());
            out.push(':');
            push_atom(out, record.name.as_str(), mode.unicode());
            out.push('{');
            if record.fields.is_empty() {
                out.push('}');
                return None;
            }
            // Write mode counts the fields down from the record's own depth
            // (`io_lib:write_record_1/5`). Pretty mode starts one level
            // deeper (`io_lib_pretty:print_length_native_record/7`), except
            // at depth 1, where it delegates to `io_lib:write/2`.
            let depth = match mode {
                Mode::Print { .. } if depth != 1 => child_depth(depth),
                _ => depth,
            };
            Some(RenderFrame::NativeRecord {
                fields: &record.fields,
                next: 0,
                depth,
                unicode: mode.unicode(),
            })
        }
        _ => unreachable!("leaf terms are rendered before compound traversal"),
    }
}

/// OTP `io_lib_pretty`'s `?CHARS`: printable binary bytes made visible by
/// each remaining depth level.
const PRINTABLE_BINARY_BYTES_PER_DEPTH: usize = 4;

/// `io_lib:write_binary/3` (write mode) and the printable-binary `~p` path.
fn write_binary(out: &mut String, bytes: &[u8], depth: i32, mode: Mode<'_>) {
    out.push_str("<<");
    if depth == 1 && !bytes.is_empty() {
        out.push_str("...>>");
        return;
    }

    if let Mode::Print {
        strings: true,
        unicode,
        range,
        ..
    } = mode
    {
        // io_lib_pretty `printable_bin/5`: `~tp` first reads the binary as
        // UTF-8 text under the host range and falls back to the latin1 reading
        // only when the bytes are not UTF-8. `~p` reads latin1 bytes.
        let text = if unicode {
            printable_utf8_binary(bytes, depth, range)
        } else {
            Utf8Text::NotUtf8
        };
        match text {
            Utf8Text::Printable { len, ascii } => {
                let text = std::str::from_utf8(&bytes[..len])
                    .expect("the printable prefix is valid UTF-8");
                write_quoted_codepoints(out, text.chars().map(u32::from));
                if !ascii {
                    out.push_str("/utf8");
                }
                if len == bytes.len() {
                    out.push_str(">>");
                } else {
                    out.push_str("...>>");
                }
                return;
            }
            Utf8Text::NotPrintable => {}
            Utf8Text::NotUtf8 => {
                if let Some(printable_len) = printable_binary_prefix(bytes, depth) {
                    write_quoted_codepoints(
                        out,
                        bytes[..printable_len].iter().map(|byte| u32::from(*byte)),
                    );
                    if printable_len == bytes.len() {
                        out.push_str(">>");
                    } else {
                        out.push_str("...>>");
                    }
                    return;
                }
            }
        }
    }
    let mut d = depth;
    for (i, b) in bytes.iter().enumerate() {
        if d == 1 {
            if i != 0 {
                out.push(',');
            }
            out.push_str("...");
            out.push_str(">>");
            return;
        }
        if i > 0 {
            out.push(',');
        }
        push_i64(out, i64::from(*b));
        d = child_depth(d);
    }
    out.push_str(">>");
}

fn write_bit_binary(out: &mut String, bb: &crate::BitBinary, depth: i32) {
    out.push_str("<<");
    let bytes = bb.bytes();
    let bits = bb.bits_in_last_byte();
    if depth == 1 && !bytes.is_empty() {
        out.push_str("...>>");
        return;
    }
    // All bytes but the last are whole; the last carries `bits` significant
    // bits rendered as `value:bits` (io_lib write_binary_body trailing case).
    let (whole, last) = if bits == 8 || bytes.is_empty() {
        (bytes, None)
    } else {
        (&bytes[..bytes.len() - 1], bytes.last().copied())
    };
    let mut first = true;
    let mut d = depth;
    for b in whole {
        if d == 1 {
            if !first {
                out.push(',');
            }
            out.push_str("...>>");
            return;
        }
        if !first {
            out.push(',');
        }
        first = false;
        push_i64(out, i64::from(*b));
        d = child_depth(d);
    }
    if let Some(byte) = last {
        if d == 1 {
            if !first {
                out.push(',');
            }
            out.push_str("...>>");
            return;
        }
        if !first {
            out.push(',');
        }
        // Trailing partial byte: the significant bits are the high `bits`.
        let value = byte >> (8 - bits);
        push_i64(out, i64::from(value));
        out.push(':');
        push_i64(out, i64::from(bits));
    }
    out.push_str(">>");
}

fn write_bigint(out: &mut String, b: &BigInt) {
    // Zero magnitude carries no sign -- OTP has no `-0` bignum, and the
    // radix formatter normalizes the same way.
    let mag = bigint_decimal(&b.digits);
    if matches!(b.sign, Sign::Negative) && mag != "0" {
        out.push('-');
    }
    out.push_str(&mag);
}

/// Convert little-endian base-256 digits to a decimal string.
fn bigint_decimal(digits: &[u8]) -> String {
    // Repeated division of the big-endian digit vector by 10.
    let mut be: Vec<u32> = digits.iter().rev().map(|&d| u32::from(d)).collect();
    let mut start = be.iter().position(|&d| d != 0).unwrap_or(be.len());
    if start == be.len() {
        return "0".to_string();
    }
    let mut out = Vec::new();
    while start < be.len() {
        let mut rem = 0u32;
        for d in &mut be[start..] {
            let acc = rem * 256 + *d;
            *d = acc / 10;
            rem = acc % 10;
        }
        out.push(b'0' + rem as u8);
        // Trim every leading zero so `start == be.len()` terminates without
        // rescanning the active magnitude.
        while start < be.len() && be[start] == 0 {
            start += 1;
        }
    }
    out.reverse();
    String::from_utf8(out).expect("decimal digits are ASCII")
}

// ---------------------------------------------------------------------------
// Printable-string detection (io_lib_pretty single-line path)
// ---------------------------------------------------------------------------

/// Whether `elements` is a printable proper-list string for the given
/// `range`: `io_lib:printable_latin1_list/1` for [`Latin1`] and
/// `io_lib:printable_unicode_list/1` for [`Unicode`].
///
/// OTP routing (`lib/stdlib/src/io_lib_pretty.erl::printable_list/4`,
/// `lib/stdlib/src/io_lib_format.erl`): `~p` formats with `encoding => latin1`
/// and the `latin1` clause of `printable_list/4` calls `printable_latin1_list/1`
/// *unconditionally*, so `~p` is ALWAYS the latin1 range. `~tp` formats with
/// `encoding => unicode`, whose clause defers to `io_lib:printable_list/1` ->
/// `io:printable_range/0`; the unicode codepoint range is reached only under
/// `+pc unicode`. The caller ([`print_single_line`]) folds that routing into
/// the effective `range` it passes here.
///
/// `printable_latin1_list/1`: every element a printable latin1 char, namely
/// `0x20..=0x7E`, `0xA0..=0xFF`, plus the named escapes `\t \n \v \f \r \b \e`.
///
/// [`Latin1`]: PrintableRange::Latin1
/// [`Unicode`]: PrintableRange::Unicode
fn elements_are_printable(elements: &[Term], range: PrintableRange) -> bool {
    if elements.is_empty() {
        // The empty list is `[]`, never `""` -- handled by Term::Nil; an
        // empty `elements` slice cannot occur for a List variant.
        return false;
    }
    let printable = match range {
        PrintableRange::Latin1 => is_printable_latin1,
        PrintableRange::Unicode => is_printable_unicode,
    };
    elements
        .iter()
        .all(|element| char_value(element).is_some_and(printable))
}

/// The payload prefix `io_lib_pretty:printable_bin0/5` selects for quoted
/// latin1 rendering, or `None` when the binary must use numeric rendering.
///
/// Unlimited printing requires every byte to be printable. At an explicit
/// depth, OTP inspects at most `4 * (depth - 1)` bytes. A bad byte inside
/// that window still permits the printable prefix when it contains at least
/// `depth - 1` bytes; the bad byte itself is never included.
fn printable_binary_prefix(bytes: &[u8], depth: i32) -> Option<usize> {
    if bytes.is_empty() {
        return None;
    }
    if depth < 0 {
        return bytes
            .iter()
            .all(|byte| is_printable_latin1(u32::from(*byte)))
            .then_some(bytes.len());
    }
    if depth <= 1 {
        return None;
    }

    let remaining_depth =
        usize::try_from(depth - 1).expect("depth above one has a positive remainder");
    let inspected_len = remaining_depth
        .saturating_mul(PRINTABLE_BINARY_BYTES_PER_DEPTH)
        .min(bytes.len());
    let printable_len = bytes[..inspected_len]
        .iter()
        .take_while(|byte| is_printable_latin1(u32::from(**byte)))
        .count();

    if printable_len == inspected_len || printable_len >= remaining_depth {
        Some(printable_len)
    } else {
        None
    }
}

/// The `~tp` reading of a binary as UTF-8 text
/// (`io_lib_pretty:printable_bin/5` with a unicode encoding).
enum Utf8Text {
    /// The first `len` bytes render as quoted text; `ascii` when each of
    /// those characters is one byte, which omits the `/utf8` suffix.
    Printable { len: usize, ascii: bool },
    /// UTF-8 text that is not printable within the inspected window, so the
    /// binary renders numerically.
    NotPrintable,
    /// A malformed UTF-8 sequence inside the inspected window: OTP falls back
    /// to the latin1 reading.
    NotUtf8,
}

/// Read `bytes` as printable UTF-8 text the way
/// `io_lib_pretty:printable_unicode_bin/3` does.
///
/// The window is the whole binary when unlimited, else `4 * (depth - 1)`
/// characters, counted against the byte length. Text that stops short of
/// the end, at a non-printable character or the window's end, still prints
/// as a prefix when it holds at least `depth - 1` characters; unlimited
/// printing has no prefix form.
fn printable_utf8_binary(bytes: &[u8], depth: i32, range: PrintableRange) -> Utf8Text {
    if bytes.is_empty() || depth == 0 || depth == 1 {
        return Utf8Text::NotPrintable;
    }
    let window = if depth < 0 {
        bytes.len()
    } else {
        usize::try_from(depth - 1)
            .expect("depth above one has a positive remainder")
            .saturating_mul(PRINTABLE_BINARY_BYTES_PER_DEPTH)
            .min(bytes.len())
    };
    let printable = match range {
        PrintableRange::Latin1 => is_printable_latin1,
        PrintableRange::Unicode => is_printable_unicode,
    };
    // Validate only what the scan can reach: the window's characters plus one
    // character of lookahead, each at most four bytes.
    let reach = window.saturating_add(1).saturating_mul(4).min(bytes.len());
    let valid = bytes[..reach]
        .utf8_chunks()
        .next()
        .map_or("", |chunk| chunk.valid());

    let mut chars = 0;
    let mut len = 0;
    for c in valid.chars() {
        if chars == window || !printable(u32::from(c)) {
            break;
        }
        chars += 1;
        len += c.len_utf8();
    }
    if len == bytes.len() {
        return Utf8Text::Printable {
            len,
            ascii: chars == len,
        };
    }
    if len == valid.len() {
        // The scan reached a byte that does not start a UTF-8 character.
        return Utf8Text::NotUtf8;
    }
    if depth > 1 && chars >= (depth - 1) as usize {
        Utf8Text::Printable {
            len,
            ascii: chars == len,
        }
    } else {
        Utf8Text::NotPrintable
    }
}

/// The printable-list range for a `~p` control: the host range for `~tp`,
/// always latin1 for `~p` (`io_lib_pretty:printable_list/4`).
fn list_range(unicode: bool, range: PrintableRange) -> PrintableRange {
    if unicode {
        range
    } else {
        PrintableRange::Latin1
    }
}

/// Write an atom in the output encoding. The `latin1` encoding escapes a
/// character above `ÿ` as `\x{HEX}` (`io_lib:write_atom_as_latin1/1`).
/// Only a quoted atom can hold such a character, and the quoted form keeps
/// it unescaped, so rewriting it after quoting is exact.
fn push_atom(out: &mut String, name: &str, unicode: bool) {
    if unicode || name.chars().all(|c| u32::from(c) <= 0xFF) {
        erly_symbols::push_atom_name(out, name);
        return;
    }
    let mut quoted = String::new();
    erly_symbols::push_atom_name(&mut quoted, name);
    for c in quoted.chars() {
        if u32::from(c) > 0xFF {
            let _ = write!(out, "\\x{{{:X}}}", u32::from(c));
        } else {
            out.push(c);
        }
    }
}

/// The codepoint an integer element names, whichever integer variant
/// stores it, or `None` for a non-integer or a value outside `u32`.
fn char_value(t: &Term) -> Option<u32> {
    crate::term_to_u64(t).and_then(|value| u32::try_from(value).ok())
}

/// `io_lib:printable_latin1_list/1` per-char predicate.
fn is_printable_latin1(c: u32) -> bool {
    matches!(c, 0x20..=0x7E | 0xA0..=0xFF) || is_named_escape(c)
}

/// `io_lib:printable_unicode_list/1` per-char predicate (the `+pc unicode`
/// range). OTP `lib/stdlib/src/io_lib.erl::printable_unicode_list/1`: printable
/// ASCII `0x20..=0x7E`, then the Unicode printable set excluding the surrogate
/// block (`0xD800..=0xDFFF`) and the non-characters `0xFFFE`/`0xFFFF`. The
/// printable ranges are `0xA0..=0xD7FF`, `0xE000..=0xFFFD`,
/// `0x10000..=0x10FFFF`, plus the same named escapes as latin1
/// (`\t \n \v \f \r \b \e`).
fn is_printable_unicode(c: u32) -> bool {
    matches!(c,
        0x20..=0x7E
        | 0xA0..=0xD7FF
        | 0xE000..=0xFFFD
        | 0x10000..=0x10FFFF
    ) || is_named_escape(c)
}

/// The control characters with named escapes that both printable predicates
/// accept: `\n \r \t \v \b \f \e`.
fn is_named_escape(c: u32) -> bool {
    matches!(c, 0x08 | 0x09 | 0x0A | 0x0B | 0x0C | 0x0D | 0x1B)
}

/// `io_lib:write_string/2` with `$"` quote: emit the codepoints with the
/// standard Erlang string escapes.
fn write_quoted_terms(out: &mut String, elements: &[Term]) {
    write_quoted_codepoints(
        out,
        elements
            .iter()
            .map(|element| char_value(element).expect("printability checked before writing")),
    );
}

fn write_quoted_codepoints(out: &mut String, cps: impl IntoIterator<Item = u32>) {
    out.push('"');
    for c in cps {
        match c {
            0x22 => out.push_str("\\\""), // "
            0x5C => out.push_str("\\\\"), // backslash
            0x08 => out.push_str("\\b"),
            0x09 => out.push_str("\\t"),
            0x0A => out.push_str("\\n"),
            0x0B => out.push_str("\\v"),
            0x0C => out.push_str("\\f"),
            0x0D => out.push_str("\\r"),
            0x1B => out.push_str("\\e"),
            _ => {
                // Printable (already validated) -- push the codepoint.
                if let Some(ch) = char::from_u32(c) {
                    out.push(ch);
                }
            }
        }
    }
    out.push('"');
}

fn push_i64(out: &mut String, v: i64) {
    let _ = write!(out, "{v}");
}

fn push_u64(out: &mut String, v: u64) {
    let _ = write!(out, "{v}");
}

#[cfg(test)]
mod tests {
    use crate::{NewFun, Term};
    use erly_symbols::{Atom, Pid, Ref};

    use super::{PrintableRange, bigint_decimal, print_single_line, write};

    fn node() -> Atom {
        Atom::from_utf8(b"nonode@nohost").unwrap()
    }

    #[test]
    fn bigint_decimal_handles_zero_and_redundant_high_bytes() {
        assert_eq!(bigint_decimal(&[]), "0");
        assert_eq!(bigint_decimal(&[0, 0, 0]), "0");
        assert_eq!(bigint_decimal(&[1, 0, 0]), "1");
        assert_eq!(bigint_decimal(&[0x39, 0x30, 0, 0]), "12345");
    }

    #[test]
    fn bigint_decimal_renders_256_bit_magnitude() {
        assert_eq!(
            bigint_decimal(&[0xff; 32]),
            "115792089237316195423570985008687907853269984665640564039457584007913129639935"
        );
    }

    // A local pid (creation 0) must render as OTP's three-field form
    // `<0.Id.Serial>`. The old renderer dropped the leading node-index field,
    // producing `<Id.Serial>` -- a real divergence from C BEAM, which always
    // prints three fields. Differential against
    // `io:format(standard_error, "~p", [c:pid(0,42,0)])` -> `<0.42.0>`.
    #[test]
    fn local_pid_renders_three_field_otp_form() {
        let pid = Term::Pid(Pid::new(node(), 42, 0, 0));
        assert_eq!(write(&pid), "<0.42.0>");
        assert_eq!(
            print_single_line(&pid, -1, true, false, false, PrintableRange::Latin1),
            "<0.42.0>"
        );
    }

    #[test]
    fn local_pid_serial_field_preserved() {
        let pid = Term::Pid(Pid::new(node(), 999, 7, 0));
        assert_eq!(write(&pid), "<0.999.7>");
    }

    // A remote pid (creation != 0) cannot recover its true dist index sans-io;
    // it stays three-field shaped with a stable non-zero node marker, never the
    // old two-field form. Excluded from the differential oracle.
    #[test]
    fn remote_pid_renders_three_fields_non_zero_idx() {
        let pid = Term::Pid(Pid::new(node(), 5, 1, 2));
        let s = write(&pid);
        assert!(s.starts_with('<') && s.ends_with('>'), "{s}");
        assert_eq!(s.matches('.').count(), 2, "three fields: {s}");
        assert!(!s.starts_with("<5."), "node-idx field must precede id: {s}");
    }

    #[test]
    fn resolved_references_render_channel_then_reversed_unsigned_words() {
        let current = Atom::known("current@host");
        let remote = Atom::known("remote@host");
        let channel = |node: &str| match node {
            "current@host" => Some(0),
            "remote@host" => Some(73),
            other => panic!("unexpected identity node {other}"),
        };

        for (reference, expected) in [
            (Ref::new(current.clone(), 4, &[9]).unwrap(), "#Ref<0.9>"),
            (
                Ref::new(remote.clone(), 0, &[9, 0, u32::MAX]).unwrap(),
                "#Ref<73.4294967295.0.9>",
            ),
            (
                Ref::new(remote, 0, &[0, 1, 0, u32::MAX, 0]).unwrap(),
                "#Ref<73.0.4294967295.0.1.0>",
            ),
        ] {
            let reference = Term::Reference(reference);
            assert_eq!(
                super::write_with_node_channels(&reference, channel).unwrap(),
                expected,
            );
        }
    }

    #[test]
    fn context_free_reference_does_not_claim_a_runtime_channel() {
        let reference = Term::Reference(Ref::new(node(), 0, &[9, 10, 11]).unwrap());
        assert_eq!(write(&reference), "#Ref<9.10.11>");
        assert_eq!(
            print_single_line(&reference, -1, true, false, false, PrintableRange::Latin1),
            "#Ref<9.10.11>"
        );
    }

    fn local_new_fun(module: &str, old_index: i32, old_uniq: i32) -> Term {
        Term::new_fun(NewFun {
            size: 0,
            arity: 1,
            uniq: [0u8; 16],
            index: 7,
            module: Atom::from_utf8(module.as_bytes()).unwrap(),
            old_index,
            old_uniq,
            pid: Pid::new(node(), 0, 0, 0),
            free_vars: Vec::new(),
        })
    }

    // A local closure must render as OTP's `#Fun<module.OldIndex.OldUniq>`
    // form, NOT the placeholder `#Fun<...>`. OTP source
    // `erts/emulator/beam/erl_printf_term.c:674-690` (FUN_DEF, is_local_fun):
    // prints `#Fun<`, the defining module atom, `.`, `fe->old_index`, `.`,
    // `fe->old_uniq`, `>`. The wire NEW_FUN_EXT OldIndex/OldUniq fields
    // (decode.rs:711-713) carry exactly those values. `~p` and `~w` render
    // identically. Differential against the pinned OTP:
    // `io:format("~p",[fun(X)->X+N end])` -> `#Fun<clop.42.130099583>`.
    #[test]
    fn local_closure_renders_otp_module_index_uniq() {
        let f = local_new_fun("clop", 42, 130_099_583);
        assert_eq!(write(&f), "#Fun<clop.42.130099583>");
        assert_eq!(
            print_single_line(&f, -1, true, false, false, PrintableRange::Latin1),
            "#Fun<clop.42.130099583>"
        );
    }

    // A module name needing quoting in ordinary atom position is emitted
    // RAW inside `#Fun<...>`: the C branch prints the atom-name bytes with
    // PRINT_BUF and no quoting (erl_printf_term.c:681-682).
    #[test]
    fn local_closure_prints_module_name_raw() {
        let f = local_new_fun("has space", 0, 5);
        assert_eq!(write(&f), "#Fun<has space.0.5>");
    }

    // A zero-magnitude BigInt with a negative sign prints without the
    // sign: OTP has no `-0` bignum, and `-0` would mislead. The shape of
    // the digit storage does not matter.
    #[test]
    fn negative_zero_bigint_prints_without_sign() {
        let t = Term::BigInt(crate::BigInt {
            sign: crate::Sign::Negative,
            digits: vec![0, 0],
        });
        assert_eq!(write(&t), "0");
        let padded = Term::BigInt(crate::BigInt {
            sign: crate::Sign::Negative,
            digits: vec![0; 17],
        });
        assert_eq!(write(&padded), "0");
    }

    // A byte-aligned bit binary IS a binary in OTP (`<<1,2:8>>` is
    // `is_binary`), so it renders through the same mode-aware route as
    // `Term::Binary`: `~w` prints bytes numerically, `~p` quotes printable
    // bytes. A genuinely partial final byte keeps the numeric bit form.
    #[test]
    fn aligned_bit_binary_renders_through_the_binary_route() {
        let printable = Term::BitBinary(crate::BitBinary::new(vec![104, 105], 8).unwrap());
        assert_eq!(write(&printable), "<<104,105>>");
        assert_eq!(
            print_single_line(&printable, -1, true, false, false, PrintableRange::Latin1),
            "<<\"hi\">>"
        );
        let raw = Term::BitBinary(crate::BitBinary::new(vec![0], 8).unwrap());
        assert_eq!(
            print_single_line(&raw, -1, true, false, false, PrintableRange::Latin1),
            "<<0>>"
        );
        let partial = Term::BitBinary(crate::BitBinary::new(vec![0b1010_0000], 4).unwrap());
        // OTP prints the significant bits' value: `<<160:4>>` displays as
        // `<<10:4>>` on the pinned OTP shell.
        assert_eq!(write(&partial), "<<10:4>>");
        assert_eq!(
            print_single_line(&partial, -1, true, false, false, PrintableRange::Latin1),
            "<<10:4>>"
        );
    }

    /// A proper list of integer codepoints (`tail = Nil`).
    fn charlist(cps: &[i32]) -> Term {
        Term::List {
            elements: cps.iter().map(|&c| Term::Integer(c)).collect(),
            tail: Box::new(Term::Nil),
        }
    }

    // The `+pc` printable-range gap. A CJK codepoint (中, U+4E2D) is printable
    // under the Unicode range but not under Latin-1. OTP's `io_lib_pretty.erl`
    // only consults the range for the `t`-modified controls (`~tp`), and plain
    // `~p` is always Latin-1 regardless of the host range. Differential against
    // The pinned OTP `io_lib:format`:
    //   +pc unicode, "~tp", [[20013]]  -> "\"中\""  (codepoints [34,20013,34])
    //   +pc latin1,  "~tp", [[20013]]  -> "[20013]"
    //   +pc unicode, "~p",  [[20013]]  -> "[20013]" (plain ~p ignores the range)
    #[test]
    fn cjk_codepoint_printable_under_unicode_escaped_under_latin1() {
        let cjk = charlist(&[0x4E2D]); // 中
        // ~tp under +pc unicode: detected as a printable string.
        assert_eq!(
            print_single_line(&cjk, -1, true, true, false, PrintableRange::Unicode),
            "\"\u{4E2D}\""
        );
        // ~tp under +pc latin1: CJK is not Latin-1 printable -> raw list.
        assert_eq!(
            print_single_line(&cjk, -1, true, true, false, PrintableRange::Latin1),
            "[20013]"
        );
        // Plain ~p (no `t` modifier) is always Latin-1, even when the host
        // range is Unicode -- the routing fold in `print_single_line`.
        assert_eq!(
            print_single_line(&cjk, -1, true, false, false, PrintableRange::Unicode),
            "[20013]"
        );
    }

    // A Latin-1 printable char (e-acute, U+00E9) is in both ranges, so `~tp`
    // renders it as a string under either host range.
    #[test]
    fn latin1_printable_char_is_string_under_both_ranges() {
        let e_acute = charlist(&[0xE9]); // é
        assert_eq!(
            print_single_line(&e_acute, -1, true, true, false, PrintableRange::Unicode),
            "\"\u{E9}\""
        );
        assert_eq!(
            print_single_line(&e_acute, -1, true, true, false, PrintableRange::Latin1),
            "\"\u{E9}\""
        );
    }

    // The Unicode predicate excludes the surrogate block and the non-characters
    // 0xFFFE/0xFFFF (OTP `printable_unicode_list/1`): such a codepoint keeps the
    // list out of the printable-string form even under the Unicode range.
    #[test]
    fn non_character_codepoint_not_printable_under_unicode() {
        let non_char = charlist(&[0xFFFF, 0x41]); // 0xFFFF is a non-character
        assert_eq!(
            print_single_line(&non_char, -1, true, true, false, PrintableRange::Unicode),
            "[65535,65]"
        );
    }
}
