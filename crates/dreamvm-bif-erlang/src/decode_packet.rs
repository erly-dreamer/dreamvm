//! `erlang:decode_packet/3`: HTTP, line, and sized packet decoding.
//!
//! OTP exposes a BIF that parses out one "packet" from the head of a binary
//! buffer per protocol grammar. This module reproduces the OTP grammar for
//! all packet types OTP supports.
//!
//! ## Return shape
//!
//! `decode_packet(Type, Bin, Opts) -> {ok, Packet, Rest} | {more, Length}
//!  | {error, Reason}`
//!
//! - `Packet`: protocol-specific decoded term (or a plain binary for raw /
//!   sized / line / asn1 / sunrm / cdr / fcgi / tpkt types).
//! - `Rest`: the remaining buffer after the consumed packet.
//! - `{more, N}`: more bytes needed, where `N` is the projected total packet
//!   length when known (`packet_sz > bin_sz`), else the atom `undefined`
//!   (`packet_sz == 0`).
//! - `{error, invalid}`: a malformed packet. OTP returns `{error, invalid}`
//!   whenever the length or parse step fails.
//!
//! ## The two-phase OTP model
//!
//! OTP runs `packet_get_length` first to find the total packet length, then
//! (for a complete packet) `packet_parse` to decode the body. The length
//! function is the only place that consults `packet_size` / `line_length`;
//! the parse function only runs once the whole packet is present. This module
//! mirrors that split: each `parse_*` returns either a `{more,_}` / `{error,_}`
//! length verdict or a fully decoded `{ok, Packet, Rest}`.
//!
//! ## OTP semantics: `http` vs `http_bin`
//!
//! OTP's `packet_callback_args.string_as_bin` selects the string encoding used
//! by `http_bld_string`:
//!
//! - `http_bin` / `httph_bin` (`string_as_bin = 1`): unknown methods and all
//!   URI fields / header values / header onames emitted as **binaries**.
//! - `http` / `httph` (`string_as_bin = 0`): the same slots emitted as
//!   **charlists** (lists of integer codepoints).
//!
//! In both forms, well-known method names (OPTIONS GET HEAD POST PUT DELETE
//! TRACE, from `http_meth_strings[]` in `packet_parser.c:125-135`) are emitted
//! as **atoms**. Well-known header field names (the 52 entries in
//! `http_hdr_strings[]`) are also always emitted as atoms; for unknown header
//! names the encoding follows `string_as_bin`.

use dreamvm_bif_macro::bif;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{
    BifArgs, ExceptionSpec, NativeBuild, NativeBuilt, NativeCall, NativeOutcome, TermRef,
    TermRefListItem, TermRefListVisit,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_error::Exception;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{RegionSetTermBuildRejection, RegionSetTermProjectionRejection};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{ReprView, Term};

/// `erlang:decode_packet(Type, Bin, Options) -> {ok, Packet, Rest}
///                                            | {more, Length}
///                                            | {error, Reason}`
///
/// Type-dispatch + delegate to one of the per-type parsers below.
///
/// `Type` may be an atom (`raw`, `line`, `asn1`, `sunrm`, `cdr`, `fcgi`,
/// `tpkt`, `ssl_tls`, `http`, `httph`, `http_bin`, `httph_bin`) or an integer
/// (`0`, `1`, `2`, `4`).
///
/// OTP source: `erts/emulator/beam/erl_bif_port.c:decode_packet_3`
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(module = "erlang", name = "decode_packet", arity = 3, cost = 5)]
pub fn bif_decode_packet_3(
    type_term: Term,
    bin_term: Term,
    opts_term: Term,
) -> Result<Term, Exception> {
    // Decode the packet type -- atom or integer.
    let ptype = match type_term.view() {
        ReprView::Atom(a) => {
            PacketType::from_atom(a.atom().as_str()).ok_or_else(Exception::badarg_no_interner)?
        }
        ReprView::Int(i) => PacketType::from_int(i).ok_or_else(Exception::badarg_no_interner)?,
        _ => return Err(Exception::badarg_no_interner()),
    };

    // `Bin` must be a whole-byte binary. OTP guards `is_bitstring(BIF_ARG_2)`
    // and then requires byte alignment to extract the bytes, so `[]` -- which
    // is not a bitstring -- and a partial-byte bitstring are both `badarg`.
    // Probed on the pinned OTP 29.0.5: `erlang:decode_packet(raw, [], [])` and
    // `erlang:decode_packet(raw, <<1:4>>, [])` are both `error:badarg`.
    // Accepting `[]` as an empty buffer meant a caller who reached for the
    // charlist form got `{ok, <<>>, <<>>}` on DREAM and a crash on OTP.
    //
    // OTP source: `erts/emulator/beam/erl_bif_port.c` `decode_packet_3`.
    let bytes: &[u8] = match bin_term.view() {
        ReprView::Binary(b) => b,
        _ => return Err(Exception::badarg_no_interner()),
    };

    // Parse options: packet_size, line_length, line_delimiter.
    // OTP source: erl_bif_port.c:1517-1547.
    let opts = parse_options(&opts_term, ptype)?;

    Ok(packet_value_into_raw_term(
        parse_packet(ptype, bytes, &opts),
        bytes,
    ))
}

/// Parse bytes into source-free packet roles before either terminal builds.
fn parse_packet(ptype: PacketType, bytes: &[u8], opts: &Options) -> PacketValue {
    match ptype {
        PacketType::Raw => parse_raw(bytes),
        PacketType::Sized1 => parse_sized(bytes, 1, opts),
        PacketType::Sized2 => parse_sized(bytes, 2, opts),
        PacketType::Sized4 => parse_sized(bytes, 4, opts),
        PacketType::SunRm => parse_sunrm(bytes, opts),
        PacketType::Asn1 => parse_asn1(bytes, opts),
        PacketType::Cdr => parse_cdr(bytes, opts),
        PacketType::Fcgi => parse_fcgi(bytes, opts),
        PacketType::Tpkt => parse_tpkt(bytes, opts),
        PacketType::SslTls => parse_ssl_tls(bytes, opts),
        PacketType::Line => parse_line(bytes, opts),
        PacketType::Http | PacketType::HttpBin => {
            parse_http_start_line(bytes, opts, ptype == PacketType::HttpBin)
        }
        PacketType::Httph | PacketType::HttphBin => {
            parse_http_header(bytes, opts, ptype == PacketType::HttphBin)
        }
    }
}

/// Decode packet arguments while they remain under the caller's lexical
/// resident owner, then install the source-free result in one destination
/// transaction. OTP validates type, bitstring/list classes, options, and
/// finally whole-byte alignment in that order.
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(module = "erlang", name = "decode_packet", arity = 3, cost = 5)]
pub fn bif_decode_packet_3<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let result = selected_packet_arguments(args).and_then(|(ptype, opts)| {
        args.with_term_ref(1, |source| {
            let bytes = source
                .copy_aligned_bitstring_bytes()
                .map_err(crate::arith::selected_projection_exception)?
                .ok_or(ExceptionSpec::Badarg)?;
            let value = parse_packet(ptype, &bytes, &opts);
            call.return_built(args, &[], move |builder| {
                let result = build_packet_value(builder, value, source)?;
                builder.select(result)
            })
            .map_err(crate::arith::selected_install_exception)
        })
        .map_err(crate::arith::selected_access_exception)?
    });
    match result {
        Ok(outcome) => outcome,
        Err(exception) => call
            .raise(exception)
            .expect("rejected packet operation leaves the exception terminal available"),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_packet_arguments(args: BifArgs<'_>) -> Result<(PacketType, Options), ExceptionSpec> {
    let ptype = args
        .with_term_ref(0, |value| {
            if let Some(atom) = value.as_atom()? {
                Ok(PacketType::from_atom(atom.as_str()))
            } else {
                Ok(value.as_small().and_then(PacketType::from_int))
            }
        })
        .map_err(crate::arith::selected_access_exception)?
        .map_err(crate::arith::selected_projection_exception)?
        .ok_or(ExceptionSpec::Badarg)?;

    let bitstring = args
        .with_term_ref(1, |value| value.bitstring_bit_len())
        .map_err(crate::arith::selected_access_exception)?
        .map_err(crate::arith::selected_projection_exception)?;
    if bitstring.is_none() {
        return Err(ExceptionSpec::Badarg);
    }

    let opts = args
        .with_term_ref(2, |value| selected_parse_options(value, ptype))
        .map_err(crate::arith::selected_access_exception)??;

    Ok((ptype, opts))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_option_pair(
    value: TermRef<'_>,
) -> Result<Option<(erly_symbols::Atom, i64)>, RegionSetTermProjectionRejection> {
    if value.tuple_arity()? != Some(2) {
        return Ok(None);
    }
    let Some(Some(key)) = value
        .with_tuple_element(0, |field| field.as_atom())?
        .transpose()?
    else {
        return Ok(None);
    };
    let Some(Some(integer)) = value.with_tuple_element(1, |field| field.as_small())? else {
        return Ok(None);
    };
    Ok(Some((key, integer)))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_parse_options(value: TermRef<'_>, ptype: PacketType) -> Result<Options, ExceptionSpec> {
    let mut out = Options {
        packet_size: None,
        line_length: None,
        delimiter: b'\n',
    };
    let mut failure = None;
    let walk = value
        .visit_list(usize::MAX, |item| {
            let TermRefListItem::Element(element) = item else {
                failure = Some(ExceptionSpec::Badarg);
                return false;
            };
            let pair = match selected_option_pair(element) {
                Ok(Some(pair)) => pair,
                Ok(None) => {
                    failure = Some(ExceptionSpec::Badarg);
                    return false;
                }
                Err(rejection) => {
                    failure = Some(crate::arith::selected_projection_exception(rejection));
                    return false;
                }
            };
            let (key, integer) = pair;
            let Some(value) = u32::try_from(integer).ok() else {
                failure = Some(ExceptionSpec::Badarg);
                return false;
            };
            match key.as_str() {
                "packet_size" => out.packet_size = (value != 0).then_some(value as usize),
                "line_length" => out.line_length = (value != 0).then_some(value as usize),
                "line_delimiter" if ptype == PacketType::Line && value <= 255 => {
                    out.delimiter = value as u8;
                }
                _ => {
                    failure = Some(ExceptionSpec::Badarg);
                    return false;
                }
            }
            true
        })
        .map_err(crate::arith::selected_projection_exception)?;
    if let Some(failure) = failure {
        return Err(failure);
    }
    match walk {
        TermRefListVisit::Proper { .. } => Ok(out),
        TermRefListVisit::Improper { .. }
        | TermRefListVisit::Stopped { .. }
        | TermRefListVisit::Limit { .. }
        | TermRefListVisit::Cycle { .. } => Err(ExceptionSpec::Badarg),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn build_packet_value<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    value: PacketValue,
    source: TermRef<'_>,
) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
    match value {
        PacketValue::Atom(atom) => builder.atom(atom),
        PacketValue::Integer(integer) => builder.signed_integer(integer),
        PacketValue::Binary(bytes) => builder.binary(bytes),
        PacketValue::InputRange { start, len } => {
            let start =
                u64::try_from(start).map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            let len =
                u64::try_from(len).map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            let range = source
                .prepare_binary_part_range(start, len)
                .map_err(|rejection| match rejection {
                    RegionSetTermProjectionRejection::Allocation => {
                        RegionSetTermBuildRejection::Allocation
                    }
                    _ => RegionSetTermBuildRejection::InvalidBuiltTerm,
                })?
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            builder.binary_part_range(range)
        }
        PacketValue::ByteList(bytes) => {
            let mut tail = builder.nil()?;
            for byte in bytes.into_iter().rev() {
                let head = builder.small(i64::from(byte))?;
                tail = builder.cons(head, tail)?;
            }
            Ok(tail)
        }
        PacketValue::Tuple(fields) => {
            let mut built = Vec::new();
            built
                .try_reserve_exact(fields.len())
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            for field in fields {
                built.push(build_packet_value(builder, field, source)?);
            }
            builder.tuple(&built)
        }
        PacketValue::Nil => builder.nil(),
    }
}

// ---------------------------------------------------------------------------
// Options
// ---------------------------------------------------------------------------

/// Decoded `decode_packet/3` options.
///
/// OTP source: `erl_bif_port.c:1517-1547`. `packet_size` caps body length
/// (`max_plen`), `line_length` truncates over-long lines (`trunc_len`), and
/// `line_delimiter` overrides the `\n` line terminator (only valid for `line`).
struct Options {
    /// `max_plen`: packet body length cap. `None` = no limit (OTP `0`).
    packet_size: Option<usize>,
    /// `trunc_len`: line truncation length. `None` = no limit (OTP `0`).
    line_length: Option<usize>,
    /// `delimiter`: line terminator byte. Defaults to `\n`.
    delimiter: u8,
}

/// Walk the option list, recognising `{packet_size, N}`, `{line_length, N}`,
/// and `{line_delimiter, B}` (the last only for `line`). Anything else is a
/// badarg, matching OTP's `default: BIF_ERROR(BADARG)` in the option loop.
///
/// OTP treats `0` as "no limit" for both `packet_size` and `line_length`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn parse_options(opts: &Term, ptype: PacketType) -> Result<Options, Exception> {
    let mut out = Options {
        packet_size: None,
        line_length: None,
        delimiter: b'\n',
    };
    let mut cur = opts;
    loop {
        match cur.view() {
            ReprView::Nil => return Ok(out),
            ReprView::Cons(head, tail) => {
                let ReprView::Tuple(items) = head.view() else {
                    return Err(Exception::badarg_no_interner());
                };
                if items.len() != 2 {
                    return Err(Exception::badarg_no_interner());
                }
                let ReprView::Atom(key) = items[0].view() else {
                    return Err(Exception::badarg_no_interner());
                };
                let ReprView::Int(val) = items[1].view() else {
                    return Err(Exception::badarg_no_interner());
                };
                if val < 0 {
                    return Err(Exception::badarg_no_interner());
                }
                let val = u32::try_from(val).map_err(|_| Exception::badarg_no_interner())? as usize;
                match key.atom().as_str() {
                    "packet_size" => out.packet_size = (val != 0).then_some(val),
                    "line_length" => out.line_length = (val != 0).then_some(val),
                    "line_delimiter" if ptype == PacketType::Line && val <= 255 => {
                        out.delimiter = val as u8;
                    }
                    _ => return Err(Exception::badarg_no_interner()),
                }
                cur = tail;
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
}

/// Detached packet-result tree shared by the raw and resident terminals.
///
/// HTTP byte strings use a flat byte-list role, so a long valid header does
/// not create a recursive owning cons chain before destination admission.
enum PacketValue {
    Atom(erly_symbols::Atom),
    Integer(i64),
    Binary(Vec<u8>),
    InputRange { start: usize, len: usize },
    ByteList(Vec<u8>),
    Tuple(Vec<Self>),
    Nil,
}

impl PacketValue {
    fn atom(value: erly_symbols::Atom) -> Self {
        Self::Atom(value)
    }

    fn int(value: i64) -> Self {
        Self::Integer(value)
    }

    fn binary(value: Vec<u8>) -> Self {
        Self::Binary(value)
    }

    fn input_range(start: usize, len: usize) -> Self {
        Self::InputRange { start, len }
    }

    /// Keep a source-relative range when OTP's callback builds a subbinary;
    /// use fresh bytes for transformed or literal protocol strings.
    fn binary_view(source: &[u8], bytes: &[u8]) -> Self {
        let source_start = source.as_ptr() as usize;
        let bytes_start = bytes.as_ptr() as usize;
        if let Some(start) = bytes_start.checked_sub(source_start)
            && let Some(end) = start.checked_add(bytes.len())
            && source.get(start..end) == Some(bytes)
        {
            return Self::input_range(start, bytes.len());
        }
        Self::binary(bytes.to_vec())
    }

    fn tuple(value: Vec<Self>) -> Self {
        Self::Tuple(value)
    }

    fn nil() -> Self {
        Self::Nil
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn packet_value_into_raw_term(value: PacketValue, source: &[u8]) -> Term {
    match value {
        PacketValue::Atom(atom) => Term::atom(atom),
        PacketValue::Integer(integer) => Term::int(integer),
        PacketValue::Binary(bytes) => Term::binary(bytes),
        PacketValue::InputRange { start, len } => {
            let end = start.checked_add(len).expect("packet source range fits");
            Term::binary(
                source
                    .get(start..end)
                    .expect("packet source range remains in input")
                    .to_vec(),
            )
        }
        PacketValue::ByteList(bytes) => bytes.into_iter().rev().fold(Term::nil(), |tail, byte| {
            Term::cons(Term::int(i64::from(byte)), tail)
        }),
        PacketValue::Tuple(fields) => Term::tuple(
            fields
                .into_iter()
                .map(|field| packet_value_into_raw_term(field, source))
                .collect(),
        ),
        PacketValue::Nil => Term::nil(),
    }
}

// ---------------------------------------------------------------------------
// PacketType -- closed enum of the supported types
// ---------------------------------------------------------------------------

/// The set of packet types supported by `erlang:decode_packet/3`.
///
/// OTP source: `erl_bif_port.c:decode_packet_3` switch on `BIF_ARG_1`.
/// The SSL/TLS packet form uses the same OTP packet callback as HTTP and is
/// exercised directly by `decode_packet_SUITE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PacketType {
    Raw,      // 0 or `raw`
    Sized1,   // 1
    Sized2,   // 2
    Sized4,   // 4
    SunRm,    // `sunrm` (4-byte length, high bit = record marker)
    Asn1,     // `asn1`
    Cdr,      // `cdr`
    Fcgi,     // `fcgi`
    Tpkt,     // `tpkt`
    SslTls,   // `ssl_tls`
    Line,     // `line`
    Http,     // `http`
    HttpBin,  // `http_bin`
    Httph,    // `httph`
    HttphBin, // `httph_bin`
}

impl PacketType {
    fn from_atom(s: &str) -> Option<Self> {
        match s {
            "raw" => Some(Self::Raw),
            "line" => Some(Self::Line),
            "asn1" => Some(Self::Asn1),
            "sunrm" => Some(Self::SunRm),
            "cdr" => Some(Self::Cdr),
            "fcgi" => Some(Self::Fcgi),
            "tpkt" => Some(Self::Tpkt),
            "ssl_tls" => Some(Self::SslTls),
            "http" => Some(Self::Http),
            "http_bin" => Some(Self::HttpBin),
            "httph" => Some(Self::Httph),
            "httph_bin" => Some(Self::HttphBin),
            _ => None,
        }
    }

    fn from_int(i: i64) -> Option<Self> {
        match i {
            0 => Some(Self::Raw),
            1 => Some(Self::Sized1),
            2 => Some(Self::Sized2),
            4 => Some(Self::Sized4),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// Length-verdict helper: mirror OTP's packet_get_length return contract.
// ---------------------------------------------------------------------------

/// OTP's `packet_get_length` returns: `> 0` total packet length, `0` need
/// more (unknown total), `< 0` error. This enum captures the same three
/// outcomes for the binary-header packet types so the body slice happens in
/// one shared place.
enum LengthVerdict {
    /// Full packet length known and `<= buffer`.
    Complete(usize),
    /// `{more, N}` -- total known (`> buffer`) or unknown (`None`).
    More(Option<usize>),
    /// `{error, invalid}`.
    Error,
}

/// Slice an "as is" packet (no special body parse: asn1/sunrm/cdr/fcgi/tpkt)
/// into the OTP `{ok, Body, Rest}` shape. `body_strip_tail` carves padding off
/// the body tail (FCGI); for the others it is zero and the body is the whole
/// packet. OTP source: `packet_get_body` (these types pass through "as is").
fn finish_as_is(bytes: &[u8], verdict: LengthVerdict, body_strip_tail: usize) -> PacketValue {
    match verdict {
        LengthVerdict::Error => error_tuple(atom_named("invalid")),
        LengthVerdict::More(Some(total)) => more_known(total),
        LengthVerdict::More(None) => more_undefined(),
        LengthVerdict::Complete(total) => {
            let body = &bytes[..total - body_strip_tail];
            let rest = &bytes[total..];
            ok_packet(PacketValue::binary_view(bytes, body), bytes, rest)
        }
    }
}

/// Apply OTP's `remain:` label: given header length and decoded body length,
/// produce a length verdict. `packet_size` caps the *body* length (`plen`),
/// not the total. OTP source: `packet_parser.c` `remain:`.
fn remain(bytes_len: usize, hlen: usize, plen: usize, packet_size: Option<usize>) -> LengthVerdict {
    if let Some(max) = packet_size
        && plen > max
    {
        return LengthVerdict::Error;
    }
    let total = hlen + plen;
    if bytes_len < total {
        LengthVerdict::More(Some(total))
    } else {
        LengthVerdict::Complete(total)
    }
}

// ---------------------------------------------------------------------------
// raw (Type = 0 / `raw`)
// ---------------------------------------------------------------------------

/// Return the entire buffer as one packet.
///
/// OTP: `TCP_PB_RAW` -- if n == 0 return `{more, undefined}`, else return n.
/// OTP source: `packet_parser.c:packet_get_length`, `TCP_PB_RAW` branch.
fn parse_raw(bytes: &[u8]) -> PacketValue {
    if bytes.is_empty() {
        return more_undefined();
    }
    ok_packet(PacketValue::input_range(0, bytes.len()), bytes, b"")
}

// ---------------------------------------------------------------------------
// Sized (Type = 1 / 2 / 4)
// ---------------------------------------------------------------------------

/// Parse a length-prefixed packet: `[Header(hlen) | Body(plen)]`.
///
/// - `{more, undefined}` when fewer than `hlen` header bytes are present.
/// - `{more, hlen + plen}` when the full body isn't in the buffer.
/// - `{error, invalid}` when the body exceeds `packet_size`.
/// - `{ok, BodyBin, RestBin}` on success; the header prefix is stripped from
///   the body (OTP `packet_get_body`).
///
/// OTP source: `packet_parser.c:TCP_PB_1/2/4` + `remain:`; `packet_get_body`.
fn parse_sized(bytes: &[u8], hlen: usize, opts: &Options) -> PacketValue {
    if bytes.len() < hlen {
        return more_undefined();
    }
    let plen = read_be(&bytes[..hlen]);
    match remain(bytes.len(), hlen, plen, opts.packet_size) {
        LengthVerdict::Error => error_tuple(atom_named("invalid")),
        LengthVerdict::More(Some(total)) => more_known(total),
        LengthVerdict::More(None) => more_undefined(),
        LengthVerdict::Complete(total) => {
            // Sized types strip the header prefix from the body.
            let body = &bytes[hlen..total];
            let rest = &bytes[total..];
            ok_packet(PacketValue::binary_view(bytes, body), bytes, rest)
        }
    }
}

/// `sunrm` (Sun RPC record marking): 4-byte big-endian length whose top bit is
/// a record-end marker (masked off). The 4-byte header is *not* stripped from
/// the body -- OTP returns the whole packet "as is".
///
/// OTP source: `packet_parser.c:TCP_PB_RM`.
fn parse_sunrm(bytes: &[u8], opts: &Options) -> PacketValue {
    const HLEN: usize = 4;
    if bytes.len() < HLEN {
        return more_undefined();
    }
    let plen = (read_be(&bytes[..HLEN]) as u32 & 0x7fff_ffff) as usize;
    let verdict = remain(bytes.len(), HLEN, plen, opts.packet_size);
    finish_as_is(bytes, verdict, 0)
}

/// `asn1` BER: a tag byte (with a long-tag continuation form) followed by a
/// length field in short or long form. The full TLV is returned "as is".
///
/// OTP source: `packet_parser.c:TCP_PB_ASN1`.
fn parse_asn1(bytes: &[u8], opts: &Options) -> PacketValue {
    let n = bytes.len();
    if n < 2 {
        return more_undefined();
    }
    // tptr indexes into bytes; nn counts bytes remaining from tptr (OTP nn).
    let mut tptr = 0usize;
    let mut nn = n - 1; // OTP: nn-- after consuming the first tag byte.
    // Long tag format: low 5 bits of the tag are all set.
    if (bytes[tptr] & 0x1f) == 0x1f {
        tptr += 1;
        while nn != 0 && (bytes[tptr] & 0x80) == 0x80 {
            tptr += 1;
            nn -= 1;
        }
        if nn < 2 {
            return more_undefined();
        }
        tptr += 1;
        nn -= 1;
    } else {
        tptr += 1;
    }
    // tptr now points at the length field; nn bytes remain from there.
    let length = (bytes[tptr] & 0x7f) as usize;
    let plen = if (bytes[tptr] & 0x80) == 0x80 {
        // Long length format: `length` big-endian length bytes follow.
        tptr += 1;
        nn -= 1;
        if nn < length {
            return more_undefined();
        }
        match length {
            0 => 0,
            1..=4 => {
                let p = read_be(&bytes[tptr..tptr + length]);
                tptr += length;
                p
            }
            _ => return error_tuple(atom_named("invalid")),
        }
    } else {
        tptr += 1;
        length
    };
    let hlen = tptr;
    let verdict = remain(n, hlen, plen, opts.packet_size);
    finish_as_is(bytes, verdict, 0)
}

/// `cdr` (CORBA GIOP): a 12-byte header beginning with the `GIOP` magic, a
/// byte-order flag, and a 4-byte message size. The full message is returned
/// "as is".
///
/// OTP source: `packet_parser.c:TCP_PB_CDR`, `struct cdr_head`.
fn parse_cdr(bytes: &[u8], opts: &Options) -> PacketValue {
    const HLEN: usize = 12; // sizeof(struct cdr_head)
    if bytes.len() < HLEN {
        return more_undefined();
    }
    if &bytes[..4] != b"GIOP" {
        return error_tuple(atom_named("invalid"));
    }
    // struct cdr_head: magic[4], major, minor, flags, message_type, size[4].
    let little = bytes[6] & 0x01 != 0; // flags byte, bit 0 = byte ordering.
    let size = &bytes[8..12];
    let plen = if little {
        u32::from_le_bytes([size[0], size[1], size[2], size[3]]) as usize
    } else {
        u32::from_be_bytes([size[0], size[1], size[2], size[3]]) as usize
    };
    let verdict = remain(bytes.len(), HLEN, plen, opts.packet_size);
    finish_as_is(bytes, verdict, 0)
}

/// `fcgi` (FastCGI): an 8-byte record header. The body length is the content
/// length plus padding; OTP strips the padding from the returned body but the
/// 8-byte header is *not* stripped.
///
/// OTP source: `packet_parser.c:TCP_PB_FCGI`, `struct fcgi_head`;
/// `packet_get_body` (FCGI strips `paddingLength` from the tail).
fn parse_fcgi(bytes: &[u8], opts: &Options) -> PacketValue {
    const HLEN: usize = 8; // sizeof(struct fcgi_head)
    if bytes.len() < HLEN {
        return more_undefined();
    }
    if bytes[0] != 1 {
        // FCGI_VERSION_1
        return error_tuple(atom_named("invalid"));
    }
    let content_len = ((bytes[4] as usize) << 8) | bytes[5] as usize;
    let padding = bytes[6] as usize;
    let plen = content_len + padding;
    let verdict = remain(bytes.len(), HLEN, plen, opts.packet_size);
    finish_as_is(bytes, verdict, padding)
}

/// `tpkt` (RFC 1006): version byte (must be 3), reserved byte, then a 2-byte
/// big-endian total length (header included). The full TPKT is returned
/// "as is".
///
/// OTP source: `packet_parser.c:TCP_PB_TPKT`, `struct tpkt_head`.
fn parse_tpkt(bytes: &[u8], opts: &Options) -> PacketValue {
    const HLEN: usize = 4; // sizeof(struct tpkt_head)
    const TPKT_VRSN: u8 = 3;
    if bytes.len() < HLEN {
        return more_undefined();
    }
    if bytes[0] != TPKT_VRSN {
        return error_tuple(atom_named("invalid"));
    }
    // total = get_int16(packet_length); plen = total - hlen.
    let total = ((bytes[2] as usize) << 8) | bytes[3] as usize;
    if total < HLEN {
        // OTP computes plen = total - hlen as unsigned; an undersized total
        // wraps and trips the `remain:` wrap-around guard -> error.
        return error_tuple(atom_named("invalid"));
    }
    let plen = total - HLEN;
    let verdict = remain(bytes.len(), HLEN, plen, opts.packet_size);
    finish_as_is(bytes, verdict, 0)
}

/// Decode either an SSLv2 client hello or a five-byte TLS record header.
///
/// OTP source: `packet_parser.c` `TCP_PB_SSL_TLS` and `packet_parse_ssl`,
/// `erl_bif_port.c::ssl_tls_erl`. SSLv2 is rewritten into a handshake payload
/// with a four-byte handshake header, while TLS keeps the record body.
fn parse_ssl_tls(bytes: &[u8], opts: &Options) -> PacketValue {
    const HEADER: usize = 5;
    if bytes.len() < HEADER {
        return more_undefined();
    }
    let ssl_v2_hello = bytes[0] & 0x80 != 0 && bytes[2] == 1;
    let body_len = if ssl_v2_hello {
        let record_len = usize::from(u16::from_be_bytes([bytes[0], bytes[1]]) & 0x7fff);
        let Some(body_len) = record_len.checked_sub(3) else {
            return error_tuple(atom_named("invalid"));
        };
        body_len
    } else {
        usize::from(u16::from_be_bytes([bytes[3], bytes[4]]))
    };
    let total = match remain(bytes.len(), HEADER, body_len, opts.packet_size) {
        LengthVerdict::Error => return error_tuple(atom_named("invalid")),
        LengthVerdict::More(Some(total)) => return more_known(total),
        LengthVerdict::More(None) => return more_undefined(),
        LengthVerdict::Complete(total) => total,
    };
    let (content_type, major, minor, payload) = if ssl_v2_hello {
        let handshake_len = total - 3;
        let mut payload = Vec::with_capacity(handshake_len + 4);
        payload.push(1);
        payload.extend_from_slice(&[
            ((handshake_len >> 16) & 0xff) as u8,
            ((handshake_len >> 8) & 0xff) as u8,
            (handshake_len & 0xff) as u8,
        ]);
        payload.extend_from_slice(&bytes[3..total]);
        (22, bytes[3], bytes[4], payload)
    } else {
        (bytes[0], bytes[1], bytes[2], bytes[HEADER..total].to_vec())
    };
    let packet = PacketValue::tuple(vec![
        atom_named("ssl_tls"),
        PacketValue::nil(),
        PacketValue::int(i64::from(content_type)),
        PacketValue::tuple(vec![
            PacketValue::int(i64::from(major)),
            PacketValue::int(i64::from(minor)),
        ]),
        PacketValue::binary(payload),
    ]);
    ok_packet(packet, bytes, &bytes[total..])
}

// ---------------------------------------------------------------------------
// line (Type = `line`)
// ---------------------------------------------------------------------------

/// Return one delimiter-terminated line (delimiter included) as a packet.
///
/// - No delimiter found: if `packet_size` is set and `n > packet_size`,
///   `{error, invalid}`; else if `line_length` is set and `n >= line_length`,
///   return `line_length` bytes (a forced split with no delimiter); else
///   `{more, undefined}`.
/// - Delimiter found at `len`: `{error, invalid}` if `len > packet_size`;
///   truncate to `line_length` bytes if `len > line_length`; else `{ok, Line,
///   Rest}` with the delimiter included.
///
/// OTP source: `packet_parser.c:TCP_PB_LINE_LF`.
fn parse_line(bytes: &[u8], opts: &Options) -> PacketValue {
    let n = bytes.len();
    let trunc = opts.line_length;
    let max = opts.packet_size;

    let Some(nl_pos) = bytes.iter().position(|&b| b == opts.delimiter) else {
        if let Some(m) = max
            && n > m
        {
            return error_tuple(atom_named("invalid"));
        }
        if let Some(t) = trunc
            && n >= t
        {
            // Buffer reached the truncation length with no delimiter: split.
            let line = &bytes[..t];
            let rest = &bytes[t..];
            return ok_packet(PacketValue::binary_view(bytes, line), bytes, rest);
        }
        return more_undefined();
    };

    let len = nl_pos + 1; // delimiter included, per OTP TCP_PB_LINE_LF.
    if let Some(m) = max
        && len > m
    {
        return error_tuple(atom_named("invalid"));
    }
    let take = match trunc {
        Some(t) if len > t => t,
        _ => len,
    };
    let line = &bytes[..take];
    let rest = &bytes[take..];
    ok_packet(PacketValue::binary_view(bytes, line), bytes, rest)
}

// ---------------------------------------------------------------------------
// Known HTTP methods / header field names -- from packet_parser.c.
// ---------------------------------------------------------------------------

/// Well-known HTTP method names that OTP emits as atoms.
/// Matches `http_meth_strings[]` in `packet_parser.c:125-135` exactly.
static KNOWN_HTTP_METHODS: &[&str] = &["OPTIONS", "GET", "HEAD", "POST", "PUT", "DELETE", "TRACE"];

/// Well-known HTTP header field names that OTP emits as atoms.
/// Matches `http_hdr_strings[]` in `packet_parser.c` exactly.
/// The 1-based index into this array is the `bit` field in `http_header` tuples.
static KNOWN_HTTP_HEADERS: &[&str] = &[
    "Cache-Control",       // index 1
    "Connection",          // index 2
    "Date",                // index 3
    "Pragma",              // index 4
    "Transfer-Encoding",   // index 5
    "Upgrade",             // index 6
    "Via",                 // index 7
    "Accept",              // index 8
    "Accept-Charset",      // index 9
    "Accept-Encoding",     // index 10
    "Accept-Language",     // index 11
    "Authorization",       // index 12
    "From",                // index 13
    "Host",                // index 14
    "If-Modified-Since",   // index 15
    "If-Match",            // index 16
    "If-None-Match",       // index 17
    "If-Range",            // index 18
    "If-Unmodified-Since", // index 19
    "Max-Forwards",        // index 20
    "Proxy-Authorization", // index 21
    "Range",               // index 22
    "Referer",             // index 23
    "User-Agent",          // index 24
    "Age",                 // index 25
    "Location",            // index 26
    "Proxy-Authenticate",  // index 27
    "Public",              // index 28
    "Retry-After",         // index 29
    "Server",              // index 30
    "Vary",                // index 31
    "Warning",             // index 32
    "Www-Authenticate",    // index 33
    "Allow",               // index 34
    "Content-Base",        // index 35
    "Content-Encoding",    // index 36
    "Content-Language",    // index 37
    "Content-Length",      // index 38
    "Content-Location",    // index 39
    "Content-Md5",         // index 40
    "Content-Range",       // index 41
    "Content-Type",        // index 42
    "Etag",                // index 43
    "Expires",             // index 44
    "Last-Modified",       // index 45
    "Accept-Ranges",       // index 46
    "Set-Cookie",          // index 47
    "Set-Cookie2",         // index 48
    "X-Forwarded-For",     // index 49
    "Cookie",              // index 50
    "Keep-Alive",          // index 51
    "Proxy-Connection",    // index 52
];

/// Title-case an HTTP header name: first byte and every byte after a `-` are
/// uppercased (ASCII); all others are lowercased.
///
/// OTP applies this transform to the `Name` (3rd) element of
/// `{http_header, Bit, Name, Oname, Value}` for *unknown* headers
/// (`erl_bif_port.c` `http_header` branch, `packet_parser.c` `http_hdr_name`).
/// Known headers are returned as atoms (no transform needed).
/// The raw wire bytes go into `Oname` (4th element) unchanged.
///
/// Examples:
///   `"AB-CD"` -> `"Ab-Cd"`
///   `"x-custom-header"` -> `"X-Custom-Header"`
///   `"TE"` -> `"Te"`
fn http_header_title_case(name: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(name.len());
    let mut after_dash = true;
    for &b in name {
        if after_dash {
            out.push(b.to_ascii_uppercase());
            after_dash = false;
        } else {
            out.push(b.to_ascii_lowercase());
            if b == b'-' {
                after_dash = true;
            }
        }
    }
    out
}

/// Build a string term from raw bytes according to `binary_form`.
///
/// `binary_form` true (http_bin / httph_bin): `Repr::Binary`. false (http /
/// httph): a charlist. OTP's `http_bld_string` does the same switch
/// (`erl_bif_port.c:1275-1291`).
fn build_http_string(source: &[u8], bytes: &[u8], binary_form: bool) -> PacketValue {
    if binary_form {
        PacketValue::binary_view(source, bytes)
    } else {
        bytes_to_charlist(bytes)
    }
}

/// Convert a byte slice to an Erlang charlist (a proper list of small integers).
fn bytes_to_charlist(bytes: &[u8]) -> PacketValue {
    PacketValue::ByteList(bytes.to_vec())
}

/// Look up a header field name in the canonical `KNOWN_HTTP_HEADERS` table
/// using a case-insensitive ASCII comparison. Returns `Some((1-based index,
/// canonical name))` on a match, `None` otherwise.
///
/// OTP normalises to Title-Case before hashing; `eq_ignore_ascii_case` on the
/// raw bytes yields the same membership decision.
fn lookup_known_header(name: &[u8]) -> Option<(usize, &'static str)> {
    KNOWN_HTTP_HEADERS
        .iter()
        .enumerate()
        .find(|&(_, s)| s.as_bytes().eq_ignore_ascii_case(name))
        .map(|(i, &s)| (i + 1, s))
}

// ---------------------------------------------------------------------------
// HTTP start-line parser (Type = :http_bin / :http)
//
// OTP source: packet_parser.c:packet_parse_http (the `*statep == 0` branch).
// Two-phase: packet_get_length finds the line (terminated by `\n`), then the
// HTTP grammar runs over exactly that slice.
// ---------------------------------------------------------------------------

fn parse_http_start_line(bytes: &[u8], opts: &Options, binary_form: bool) -> PacketValue {
    // Phase 1: find the line. For request/response (statep==0) OTP terminates
    // at the first `\n`; line_length folds into packet_size when packet_size
    // is unset (backward-compat). OTP source: TCP_PB_HTTP branch.
    let max_plen = http_effective_max(opts);
    let Some(nl) = bytes.iter().position(|&b| b == b'\n') else {
        if let Some(m) = max_plen
            && bytes.len() >= m
        {
            return error_tuple(atom_named("invalid"));
        }
        return more_undefined();
    };
    let packet_sz = nl + 1;
    if let Some(m) = max_plen
        && packet_sz > m
    {
        return error_tuple(atom_named("invalid"));
    }

    // Phase 2: parse the `packet_sz`-byte line (CRLF included).
    let line = &bytes[..packet_sz];
    let rest = &bytes[packet_sz..];
    let packet = parse_http_request_or_response(bytes, line, binary_form);
    ok_packet(packet, bytes, rest)
}

/// Decode a request-line or status-line slice (delimiter included) into the
/// `{http_request,...}` / `{http_response,...}` / `{http_error,Line}` term.
///
/// OTP source: `packet_parser.c:packet_parse_http` (`*statep == 0` branch).
fn parse_http_request_or_response(source: &[u8], line: &[u8], binary_form: bool) -> PacketValue {
    let body = http_strip_eol(line);
    // OTP uses a case-sensitive "HTTP/" prefix test for the status line. A
    // lowercase "http/" prefix is not a status line and also cannot start a
    // valid request (lowercase "http" is not a known method and `/` is a
    // tspecial separator), so it falls to http_error in both paths.
    if body.len() >= 5 && &body[..5] == b"HTTP/" {
        if let Some(resp) = parse_status_line(source, body, binary_form) {
            return resp;
        }
        return http_error_term(source, line, binary_form);
    }
    parse_request_line(source, body, binary_form)
        .unwrap_or_else(|| http_error_term(source, line, binary_form))
}

/// Status-Line = "HTTP/" major "." minor SP status SP phrase.
/// Returns `{http_response, {Major,Minor}, Status, Phrase}` or `None` on a
/// malformed status line (caller emits `http_error`).
///
/// OTP source: `packet_parse_http` HTTP/ branch (status-line parse).
fn parse_status_line(source: &[u8], body: &[u8], binary_form: bool) -> Option<PacketValue> {
    let mut p = 5; // past "HTTP/"
    let major = scan_digits(body, &mut p)?;
    if p >= body.len() || body[p] != b'.' {
        return None;
    }
    p += 1;
    let minor = scan_digits(body, &mut p)?;
    // At least one SP before the status code.
    if !skip_sp_required(body, &mut p) {
        return None;
    }
    let status = scan_int(body, &mut p);
    // SP* before phrase; OTP requires at least one SP unless nothing remains.
    let before = p;
    skip_sp(body, &mut p);
    if p == before && p < body.len() {
        return None;
    }
    let phrase = &body[p..];
    Some(PacketValue::tuple(vec![
        atom_named("http_response"),
        PacketValue::tuple(vec![
            PacketValue::int(major as i64),
            PacketValue::int(minor as i64),
        ]),
        PacketValue::int(status as i64),
        build_http_string(source, phrase, binary_form),
    ]))
}

/// Request-Line = Method SP Request-URI SP HTTP-Version. OTP is lenient: a
/// two-token line (method + URI, no version) yields version `{0,9}`.
///
/// `body` is the CRLF-stripped line. Returns `None` on a malformed line; the
/// caller then emits `{http_error, Line}` with the original CRLF.
///
/// OTP source: `packet_parse_http` request-line branch.
fn parse_request_line(source: &[u8], body: &[u8], binary_form: bool) -> Option<PacketValue> {
    let mut p = 0;
    // Method: run of non-tspecial bytes.
    while p < body.len() && !is_tspecial(body[p]) {
        p += 1;
    }
    let method = &body[..p];
    // Must be non-empty and followed by SP.
    if method.is_empty() || p >= body.len() || !is_sp(body[p]) {
        return None;
    }
    skip_sp(body, &mut p);
    // URI: run of non-SP bytes.
    let uri_start = p;
    while p < body.len() && !is_sp(body[p]) {
        p += 1;
    }
    let uri = &body[uri_start..p];
    if uri.is_empty() {
        return None;
    }
    skip_sp(body, &mut p);

    let method_term = if KNOWN_HTTP_METHODS.iter().any(|&m| m.as_bytes() == method) {
        atom_named(std::str::from_utf8(method).unwrap_or(""))
    } else {
        build_http_string(source, method, binary_form)
    };

    // No version token: HTTP/0.9-style request, version {0,9}.
    if p >= body.len() {
        let uri_term = parse_request_target(source, uri, binary_form);
        return Some(http_request_term(method_term, uri_term, 0, 9));
    }
    // Version: "HTTP/" major "." minor (requires >= 8 remaining bytes).
    if body.len() - p < 8 || &body[p..p + 5] != b"HTTP/" {
        return None;
    }
    p += 5;
    let major = scan_digits(body, &mut p)?;
    if p >= body.len() || body[p] != b'.' {
        return None;
    }
    p += 1;
    let minor = scan_digits(body, &mut p)?;
    let uri_term = parse_request_target(source, uri, binary_form);
    Some(http_request_term(method_term, uri_term, major, minor))
}

fn http_request_term(method: PacketValue, uri: PacketValue, major: u32, minor: u32) -> PacketValue {
    PacketValue::tuple(vec![
        atom_named("http_request"),
        method,
        uri,
        PacketValue::tuple(vec![
            PacketValue::int(major as i64),
            PacketValue::int(minor as i64),
        ]),
    ])
}

/// Decode the request-target into one of OTP's tagged forms.
///
/// OTP source: `packet_parser.c:http_parse_uri` + `erl_bif_port.c:http_bld_uri`.
///
/// - `*` (exactly one char) -> atom `'*'`.
/// - len <= 1, or first char `/` -> `{abs_path, Str}`.
/// - `http://...` / `https://...` -> `{absoluteURI, Scheme, Host, Port, Path}`.
/// - has a `:` -> `{scheme, Scheme, Rest}`.
/// - otherwise -> bare `Str` (URI_STRING).
fn parse_request_target(source: &[u8], target: &[u8], binary_form: bool) -> PacketValue {
    if target.len() == 1 && target[0] == b'*' {
        return atom_named("*");
    }
    if target.len() <= 1 || target[0] == b'/' {
        return PacketValue::tuple(vec![
            atom_named("abs_path"),
            build_http_string(source, target, binary_form),
        ]);
    }
    if target.len() >= 7 && target[..7].eq_ignore_ascii_case(b"http://") {
        return absolute_uri(source, "http", &target[7..], binary_form);
    }
    if target.len() >= 8 && target[..8].eq_ignore_ascii_case(b"https://") {
        return absolute_uri(source, "https", &target[8..], binary_form);
    }
    match target.iter().position(|&b| b == b':') {
        Some(i) => PacketValue::tuple(vec![
            atom_named("scheme"),
            build_http_string(source, &target[..i], binary_form),
            build_http_string(source, &target[i + 1..], binary_form),
        ]),
        // URI_STRING: bare string, NOT wrapped in abs_path.
        None => build_http_string(source, target, binary_form),
    }
}

/// `{absoluteURI, Scheme, Host, Port|undefined, Path}` for an `http://` /
/// `https://` target. `after` is the portion past the `scheme://`.
///
/// OTP source: `packet_parser.c:http_parse_absoluteURI`.
fn absolute_uri(source: &[u8], scheme: &str, after: &[u8], binary_form: bool) -> PacketValue {
    // host[:port] is everything up to the first `/`; path is the remainder
    // (defaulting to "/").
    let path_start = after.iter().position(|&b| b == b'/').unwrap_or(after.len());
    let authority = &after[..path_start];
    let path: &[u8] = if path_start < after.len() {
        &after[path_start..]
    } else {
        b"/"
    };
    let colon = authority.iter().position(|&b| b == b':');
    let closing_bracket = authority.iter().position(|&b| b == b']');
    let (host_bytes, port_bytes) = match (colon, closing_bracket) {
        (Some(_), Some(close)) if authority.first() == Some(&b'[') => {
            let end = close + 1;
            let port = if authority.get(end) == Some(&b':') {
                Some(&authority[end + 1..])
            } else {
                None
            };
            (&authority[..end], port)
        }
        (Some(colon), _) => (&authority[..colon], Some(&authority[colon + 1..])),
        (None, _) => (authority, None),
    };
    let port_term = port_bytes
        .and_then(|bytes| std::str::from_utf8(bytes).ok())
        .and_then(|digits| digits.parse::<u32>().ok())
        .filter(|&port| port != 0)
        .map(|port| PacketValue::int(i64::from(port)))
        .unwrap_or_else(|| atom_named("undefined"));
    PacketValue::tuple(vec![
        atom_named("absoluteURI"),
        atom_named(scheme),
        build_http_string(source, host_bytes, binary_form),
        port_term,
        build_http_string(source, path, binary_form),
    ])
}

// ---------------------------------------------------------------------------
// HTTP header parser (Type = :httph_bin / :httph)
// ---------------------------------------------------------------------------

/// Parse one HTTP header line. The defining OTP subtlety: a header is only
/// "complete" once a `\n` is found that is *not* followed by a folded
/// continuation line (SP/TAB). When the terminating `\n` is the last byte in
/// the buffer, OTP returns `{more, undefined}` -- it cannot yet rule out a
/// continuation. The lone exception is the blank line: a buffer that is
/// *exactly* `\n` or `\r\n` is the end-of-headers marker and decodes to
/// `http_eoh` immediately, even though its newline is the final byte. OTP
/// short-circuits this before the folding scan (`packet_parser.c:398`:
/// `((plen==1) && NL(ptr)) || ((plen==2) && CRNL(ptr)) -> goto done`); a blank
/// line can never be folded, so there is nothing to wait for.
///
/// OTP source: `packet_parser.c:TCP_PB_HTTPH` (length, with `*statep = 1`) +
/// `packet_parse_http` (the `*statep != 0` header branch).
fn parse_http_header(bytes: &[u8], opts: &Options, binary_form: bool) -> PacketValue {
    let n = bytes.len();
    let max_plen = http_effective_max(opts);

    // OTP's blank-line short-circuit (packet_parser.c:398). A buffer that is
    // exactly `\n` or `\r\n` is the end-of-headers blank line: it goes straight
    // to `done` (the folding scan is skipped) and decodes to `http_eoh`.
    // Without this, the trailing `\r\n\r\n` of every complete request leaves a
    // final `\r\n` buffer that the folding scan below would (wrongly) report as
    // `{more, undefined}` -- a continuation that can never arrive -- so an
    // incremental reader like Bandit would block forever waiting on http_eoh.
    if bytes == b"\n" || bytes == b"\r\n" {
        return ok_packet(atom_named("http_eoh"), bytes, b"");
    }

    // Phase 1: find the header's terminating newline, honouring folding.
    // OTP scans for `\n`; if the byte after it is SP/TAB *and* there are bytes
    // beyond, the value continues on the next line and the scan resumes.
    let mut search_from = 0usize;
    let packet_sz = loop {
        let Some(rel) = bytes[search_from..].iter().position(|&b| b == b'\n') else {
            if let Some(m) = max_plen
                && n >= m
            {
                return error_tuple(atom_named("invalid"));
            }
            return more_undefined();
        };
        let plen = search_from + rel + 1;
        if plen < n {
            // At least one byte follows this newline.
            if is_sp(bytes[plen]) && plen > 2 {
                // Folded continuation -- keep scanning past this newline.
                search_from = plen;
                continue;
            }
            if let Some(m) = max_plen
                && plen > m
            {
                return error_tuple(atom_named("invalid"));
            }
            break plen;
        } else {
            // Newline is the final byte: cannot rule out a continuation.
            if let Some(m) = max_plen
                && plen > m
            {
                return error_tuple(atom_named("invalid"));
            }
            return more_undefined();
        }
    };

    // Phase 2: parse exactly the `packet_sz`-byte slice.
    let line = &bytes[..packet_sz];
    let rest = &bytes[packet_sz..];
    let body = http_strip_eol(line);

    // Blank line at head = end of headers.
    if body.is_empty() {
        return ok_packet(atom_named("http_eoh"), bytes, rest);
    }

    // Header name = run of non-tspecial bytes; must be followed by `:`.
    let mut p = 0;
    while p < body.len() && !is_tspecial(body[p]) {
        p += 1;
    }
    let name = &body[..p];
    if name.is_empty() || p >= body.len() || body[p] != b':' {
        return http_error_ok(bytes, line, rest, binary_form);
    }
    p += 1; // past ':'
    // Skip leading SP/TAB after the colon. Trailing whitespace is preserved
    // (OTP only skips post-colon SP, never trims the value tail).
    skip_sp(body, &mut p);
    let value = &body[p..];

    // {http_header, Bit, Name, Oname, Value}.
    //
    // Known headers -> atom from the canonical table; no transform needed.
    // Unknown headers -> OTP title-cases the Name (3rd) element
    //   (`erl_bif_port.c` `http_header` branch) while Oname (4th) keeps the
    //   raw wire bytes.  Apply the same transform here.
    let (bit_term, name_term) = match lookup_known_header(name) {
        Some((idx, canonical)) => (PacketValue::int(idx as i64), atom_named(canonical)),
        None => {
            let title_cased = http_header_title_case(name);
            (
                PacketValue::int(0),
                build_http_string(bytes, &title_cased, binary_form),
            )
        }
    };
    let oname_term = build_http_string(bytes, name, binary_form);
    let value_term = build_http_string(bytes, value, binary_form);

    let packet = PacketValue::tuple(vec![
        atom_named("http_header"),
        bit_term,
        name_term,
        oname_term,
        value_term,
    ]);
    ok_packet(packet, bytes, rest)
}

// ---------------------------------------------------------------------------
// HTTP shared helpers
// ---------------------------------------------------------------------------

/// OTP's "backward compatibility" fold: for the HTTP types, when `packet_size`
/// is unset, `line_length` (`trunc_len`) is used as the max packet length.
/// OTP source: `packet_parser.c` HTTP branch (`if (!max_plen) max_plen = trunc_len;`).
fn http_effective_max(opts: &Options) -> Option<usize> {
    opts.packet_size.or(opts.line_length)
}

/// Strip a trailing `\r\n` (or bare `\n`) from a line, matching OTP's
/// `packet_parse_http` preamble.
fn http_strip_eol(line: &[u8]) -> &[u8] {
    let n = line.len();
    if n >= 2 && line[n - 2] == b'\r' && line[n - 1] == b'\n' {
        &line[..n - 2]
    } else if n >= 1 && line[n - 1] == b'\n' {
        &line[..n - 1]
    } else {
        line
    }
}

/// `{http_error, Line}` term. The line carries its original CRLF, matching
/// OTP's `http_error_erl(buf, len)` where `len` is the full packet length.
fn http_error_term(source: &[u8], line_with_eol: &[u8], binary_form: bool) -> PacketValue {
    PacketValue::tuple(vec![
        atom_named("http_error"),
        build_http_string(source, line_with_eol, binary_form),
    ])
}

/// `{ok, {http_error, Line}, Rest}`.
fn http_error_ok(
    source: &[u8],
    line_with_eol: &[u8],
    rest: &[u8],
    binary_form: bool,
) -> PacketValue {
    ok_packet(
        http_error_term(source, line_with_eol, binary_form),
        source,
        rest,
    )
}

/// OTP's `tspecial` set: control chars (0..=32), DEL/high bytes (>=127), and
/// the explicit separators `()<>@,;:\"/[]?={} \t`. Tokens (methods, header
/// names) are runs of non-tspecial bytes.
///
/// OTP source: `packet_parser.c:http_init` + `is_tspecial` macro.
fn is_tspecial(c: u8) -> bool {
    if c <= 32 || c >= 127 {
        return true;
    }
    matches!(
        c,
        b'(' | b')'
            | b'<'
            | b'>'
            | b'@'
            | b','
            | b';'
            | b':'
            | b'\\'
            | b'"'
            | b'/'
            | b'['
            | b']'
            | b'?'
            | b'='
            | b'{'
            | b'}'
            | b' '
            | b'\t'
    )
}

fn is_sp(c: u8) -> bool {
    c == b' ' || c == b'\t'
}

fn skip_sp(body: &[u8], p: &mut usize) {
    while *p < body.len() && is_sp(body[*p]) {
        *p += 1;
    }
}

/// Skip at least one SP/TAB; returns false if none were present.
fn skip_sp_required(body: &[u8], p: &mut usize) -> bool {
    let start = *p;
    skip_sp(body, p);
    *p > start
}

/// Scan a run of ASCII digits as a `u32`. Returns `None` if no digit present.
fn scan_digits(body: &[u8], p: &mut usize) -> Option<u32> {
    let start = *p;
    let val = scan_int(body, p);
    if *p == start { None } else { Some(val) }
}

/// Scan a run of ASCII digits as a `u32`, tolerating an empty run (returns 0).
fn scan_int(body: &[u8], p: &mut usize) -> u32 {
    let mut val: u32 = 0;
    while *p < body.len() && body[*p].is_ascii_digit() {
        val = val.wrapping_mul(10).wrapping_add((body[*p] - b'0') as u32);
        *p += 1;
    }
    val
}

// ---------------------------------------------------------------------------
// PacketValue-shape helpers
// ---------------------------------------------------------------------------

/// Read a big-endian unsigned integer from up to 8 header bytes.
fn read_be(bytes: &[u8]) -> usize {
    let mut v: usize = 0;
    for &b in bytes {
        v = (v << 8) | b as usize;
    }
    v
}

fn atom_named(s: &str) -> PacketValue {
    PacketValue::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("static atom"))
}

/// `{ok, Packet, RestBin}` -- the success shape.
fn ok_packet(packet: PacketValue, source: &[u8], rest: &[u8]) -> PacketValue {
    PacketValue::tuple(vec![
        atom_named("ok"),
        packet,
        PacketValue::binary_view(source, rest),
    ])
}

/// `{more, undefined}`.
fn more_undefined() -> PacketValue {
    PacketValue::tuple(vec![atom_named("more"), atom_named("undefined")])
}

/// `{more, N}`.
fn more_known(total: usize) -> PacketValue {
    PacketValue::tuple(vec![atom_named("more"), PacketValue::int(total as i64)])
}

/// `{error, Reason}`.
fn error_tuple(reason: PacketValue) -> PacketValue {
    PacketValue::tuple(vec![atom_named("error"), reason])
}

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests;
