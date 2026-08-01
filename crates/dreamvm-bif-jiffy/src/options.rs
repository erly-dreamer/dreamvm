//! Option-list parsing for `jiffy:encode/2` and `jiffy:decode/2`.
//!
//! jiffy's arity-2 entry points take a proplist of options. Unrecognised or
//! malformed options raise `error(badarg)` (verified against the jiffy 2.0.1
//! NIF: `jiffy:decode(<<"1">>, [bogus])` -> `{error, badarg}`).
//!
//! The option sets mirror `jiffy.erl`'s `decode_option()` / `encode_option()`
//! typespecs at tag 2.0.1:
//!
//! - decode: `return_maps`, `use_nil`, `return_trailer`, `dedupe_keys`,
//!   `copy_strings`, `{null_term, Term}`, `{bytes_per_red, N}`,
//!   `{bytes_per_iter, N}`.
//! - encode: `uescape`, `pretty`, `force_utf8`, `use_nil`,
//!   `escape_forward_slashes`, `{bytes_per_red, N}`, `{bytes_per_iter, N}`.
//!
//! `copy_strings` has no observable effect because DREAM always allocates fresh
//! binaries. The scheduling controls select the same effective
//! bytes-per-reduction value as jiffy: `bytes_per_red` is direct, while
//! `bytes_per_iter` is divided by jiffy's 4,000-reduction slice size. Zero is
//! clamped to one and later options win.

use dreamvm_error::Exception;
use dreamvm_term::{ReprOwned, ReprView, Term};

use crate::jiffy_error;

/// Parsed `decode/2` options.
pub struct DecodeOptions {
    /// `return_maps`: decode JSON objects to `#{}` maps instead of the default
    /// EJSON `{[{K, V}]}` tuple.
    pub return_maps: bool,
    /// The term substituted for JSON `null`. Defaults to the atom `null`;
    /// `use_nil` sets it to the atom `nil`; `{null_term, T}` sets it to `T`.
    pub null_term: Term,
    /// `return_trailer`: if non-whitespace follows the first JSON term, return
    /// `{has_trailer, Term, Rest}` instead of raising `invalid_trailing_data`.
    pub return_trailer: bool,
    /// `dedupe_keys`: collapse repeated object keys, keeping each key at its
    /// last position with its last value.
    pub dedupe_keys: bool,
    /// Approximate input bytes completed per reduction. Jiffy defaults to 10.
    pub bytes_per_red: u32,
}

impl Default for DecodeOptions {
    fn default() -> Self {
        DecodeOptions {
            return_maps: false,
            null_term: atom("null"),
            return_trailer: false,
            dedupe_keys: false,
            bytes_per_red: 10,
        }
    }
}

/// Parsed `encode/2` options.
#[derive(Clone)]
pub struct EncodeOptions {
    /// `uescape`: escape every non-ASCII scalar as `\uXXXX` (uppercase hex;
    /// surrogate pairs for astral codepoints) to produce 7-bit-clean output.
    pub uescape: bool,
    /// `pretty`: two-space indentation with `"key" : value` object members.
    pub pretty: bool,
    /// `force_utf8`: repair invalid UTF-8 in strings (via lossy replacement)
    /// instead of raising `{invalid_string, _}`.
    pub force_utf8: bool,
    /// `use_nil`: encode the atom `nil` as JSON `null` (otherwise `nil` encodes
    /// as the string `"nil"` like any other atom).
    pub use_nil: bool,
    /// `escape_forward_slashes`: emit `/` as `\/`.
    pub escape_forward_slashes: bool,
    /// Approximate output bytes completed per reduction. Jiffy defaults to 10.
    pub bytes_per_red: u32,
}

impl Default for EncodeOptions {
    fn default() -> Self {
        Self {
            uescape: false,
            pretty: false,
            force_utf8: false,
            use_nil: false,
            escape_forward_slashes: false,
            bytes_per_red: 10,
        }
    }
}

/// Parse the `decode/2` option list.
///
/// # Errors
///
/// Raises `error:badarg` when `opts` is not a proper list, when it holds an
/// atom or `{Key, Value}` pair `jiffy:decode/2` does not define, or when a
/// `{bytes_per_red, N}` / `{bytes_per_iter, N}` value is out of range.
pub fn parse_decode_options(opts: Term) -> Result<DecodeOptions, Exception> {
    let mut o = DecodeOptions::default();
    for opt in proper_list(opts).ok_or_else(jiffy_error::badarg)? {
        match opt.into_repr_owned() {
            ReprOwned::Atom(a) => match a.atom().as_str() {
                "return_maps" => o.return_maps = true,
                "use_nil" => o.null_term = atom("nil"),
                "return_trailer" => o.return_trailer = true,
                "dedupe_keys" => o.dedupe_keys = true,
                "copy_strings" => {} // accepted; no observable effect for DREAM
                _ => return Err(jiffy_error::badarg()),
            },
            ReprOwned::Tuple(items) if items.len() == 2 => match atom_name(&items[0]).as_deref() {
                Some("null_term") => o.null_term = items[1].clone(),
                Some("bytes_per_red") => o.bytes_per_red = scheduling_value(&items[1], false)?,
                Some("bytes_per_iter") => o.bytes_per_red = scheduling_value(&items[1], true)?,
                _ => return Err(jiffy_error::badarg()),
            },
            _ => return Err(jiffy_error::badarg()),
        }
    }
    Ok(o)
}

/// Parse the `encode/2` option list.
///
/// # Errors
///
/// Raises `error:badarg` on the same three shapes as [`parse_decode_options`],
/// against `jiffy:encode/2`'s own option set.
pub fn parse_encode_options(opts: Term) -> Result<EncodeOptions, Exception> {
    let mut o = EncodeOptions::default();
    for opt in proper_list(opts).ok_or_else(jiffy_error::badarg)? {
        match opt.into_repr_owned() {
            ReprOwned::Atom(a) => match a.atom().as_str() {
                "uescape" => o.uescape = true,
                "pretty" => o.pretty = true,
                "force_utf8" => o.force_utf8 = true,
                "use_nil" => o.use_nil = true,
                "escape_forward_slashes" => o.escape_forward_slashes = true,
                _ => return Err(jiffy_error::badarg()),
            },
            ReprOwned::Tuple(items) if items.len() == 2 => match atom_name(&items[0]).as_deref() {
                Some("bytes_per_red") => o.bytes_per_red = scheduling_value(&items[1], false)?,
                Some("bytes_per_iter") => o.bytes_per_red = scheduling_value(&items[1], true)?,
                _ => return Err(jiffy_error::badarg()),
            },
            _ => return Err(jiffy_error::badarg()),
        }
    }
    Ok(o)
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom(name: &str) -> Term {
    let a: erly_symbols::Atom = name.parse().expect("static atom name is valid");
    Term::atom(a)
}

/// Read an atom's name without consuming the term.
fn atom_name(t: &Term) -> Option<String> {
    match t.view() {
        ReprView::Atom(a) => Some(a.atom().as_str().to_string()),
        _ => None,
    }
}

/// Collect a proper list into a `Vec<Term>`. Returns `None` for a non-list or
/// an improper list (jiffy treats a malformed option list as `badarg`).
fn proper_list(t: Term) -> Option<Vec<Term>> {
    let mut out = Vec::new();
    let mut cur = t;
    loop {
        match cur.into_repr_owned() {
            ReprOwned::Nil => return Some(out),
            ReprOwned::Cons(head, tail) => {
                out.push(head);
                cur = tail;
            }
            _ => return None,
        }
    }
}

/// Require a non-negative integer (small int or bignum). jiffy's
/// `{bytes_per_red, N}` / `{bytes_per_iter, N}` demand `N >= 0`.
fn require_non_neg_int(t: &Term) -> Result<(), Exception> {
    match t.view() {
        ReprView::Int(n) if n >= 0 => Ok(()),
        ReprView::BigInt(b) if b.sign() != num_bigint::Sign::Minus => Ok(()),
        _ => Err(jiffy_error::badarg()),
    }
}

fn scheduling_value(t: &Term, per_iter: bool) -> Result<u32, Exception> {
    use num_traits::ToPrimitive as _;

    require_non_neg_int(t)?;
    let value = match t.view() {
        ReprView::Int(n) => n as u64,
        ReprView::BigInt(n) => n.to_u64().unwrap_or(u64::MAX),
        _ => unreachable!("validated as a non-negative integer"),
    };
    let value = if per_iter { value / 4_000 } else { value };
    Ok(value.clamp(1, u32::MAX as u64) as u32)
}
