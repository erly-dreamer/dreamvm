//! Zero-AST Rustler `0.37.4` `serde` serializer and deserializer operating
//! directly over [`super::Env`] and [`super::Term`].

use core::fmt::{Display, Formatter};
use std::iter;

use dreamvm_core_word::RawWord;
use serde::{
    de::{
        self, Deserialize, DeserializeSeed, Deserializer as _, EnumAccess, MapAccess, SeqAccess,
        VariantAccess, Visitor,
    },
    forward_to_deserialize_any,
    ser::{self, Serialize},
};

use super::{
    Atom, Binary, Decoder, Encoder, Env, Error as NifError, ListIterator, MapIterator, NifResult,
    Term, TermType, types::tuple,
};

/// Pre-interned standard atoms used by [`Serializer`] and [`Deserializer`].
pub mod atoms {
    use super::{Atom, Encoder, Env, Error, Term};

    super::super::atoms! {
        /// Elixir `:nil` absence / unit atom.
        nil,
        /// `Result::Ok` `:ok` tag.
        ok,
        /// `Result::Err` `:error` tag.
        error,
        /// Boolean `:true` atom.
        true_ = "true",
        /// Boolean `:false` atom.
        false_ = "false",
        /// Conventional `:undefined` atom.
        undefined,
        /// Non-finite `:nan` marker.
        nan,
        /// Non-finite `:inf` marker.
        inf,
        /// Non-finite `:neg_inf` marker.
        neg_inf,
        /// Elixir struct marker key `:__struct__`.
        __struct__,
    }

    /// Resolve `string` as an existing atom in `env`, falling back to a UTF-8 binary term.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidStringable`] if `string` exceeds 255 bytes or cannot be probed.
    pub fn str_to_term<'a>(env: &Env<'a>, string: &str) -> Result<Term<'a>, Error> {
        match Atom::try_from_bytes(*env, string.as_bytes()) {
            Ok(Some(atom)) => Ok(atom.encode(*env)),
            Ok(None) => Ok(string.encode(*env)),
            Err(_) => Err(Error::InvalidStringable),
        }
    }

    /// Extract the UTF-8 string of an atom term.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidStringable`] if `term` is not an atom, or [`Error::InvalidAtom`]
    /// if atom resolution fails.
    pub fn term_to_string(term: &Term<'_>) -> Result<String, Error> {
        if term.is_atom() {
            term.atom_to_string().or(Err(Error::InvalidAtom))
        } else {
            Err(Error::InvalidStringable)
        }
    }
}

/// Rustler `0.37.4` high-level Serde conversion failure.
#[derive(Debug, PartialEq, Eq)]
#[allow(missing_docs)]
pub enum CoreSerdeError {
    DeserializationError(String),
    TypeHintsRequired,
    InvalidAtom,
    InvalidBoolean,
    InvalidNumber,
    InvalidStringable,
    InvalidList,
    InvalidTuple,
    InvalidSequenceElement,
    ExpectedAtom,
    ExpectedBoolean,
    ExpectedBinary,
    ExpectedNumber,
    ExpectedChar,
    ExpectedStringable,
    ExpectedNil,
    ExpectedList,
    ExpectedTuple,
    ExpectedEnum,
    ExpectedMap,
    ExpectedStruct,
    ExpectedStructName,
    ExpectedStructValue,
    ExpectedUnitVariant,
    ExpectedNewtypeStruct,
    ExpectedNewtypeVariant,
    ExpectedTupleVariant,
    ExpectedStructVariant,

    SerializationError(String),
    InvalidVariantName,
    InvalidStructName,
    InvalidBinary,
    InvalidMap,
    InvalidStruct,
    InvalidStructKey,

    NonFiniteFloat,
}
pub use self::CoreSerdeError as Error;

impl Display for Error {
    fn fmt(&self, f: &mut Formatter<'_>) -> core::fmt::Result {
        write!(f, "{self:?}")
    }
}

impl From<Error> for NifError {
    fn from(err: Error) -> Self {
        Self::RaiseTerm(Box::new(err.to_string()))
    }
}

impl std::error::Error for Error {}

impl ser::Error for Error {
    fn custom<T: Display>(msg: T) -> Self {
        Self::SerializationError(msg.to_string())
    }
}

impl de::Error for Error {
    fn custom<T: Display>(msg: T) -> Self {
        Self::DeserializationError(msg.to_string())
    }
}

/// Transparent wrapper implementing [`Encoder`] and [`Decoder`] via `serde`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct CoreSerdeTerm<T>(
    /// Wrapped Rust value converted via `serde`.
    pub T,
);
pub use self::CoreSerdeTerm as SerdeTerm;

impl<T: Serialize> Encoder for SerdeTerm<T> {
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        to_term(env, &self.0).expect("SerdeTerm serialization succeeded")
    }
}

impl<'a, T: Deserialize<'a> + 'a> Decoder<'a> for SerdeTerm<T> {
    fn decode(term: Term<'a>) -> NifResult<Self> {
        from_term(term).map(SerdeTerm).map_err(Into::into)
    }
}

// ============================================================================
// Internal Term Parsing Utilities (`0` `panic_bounds_check`)
// ============================================================================

#[inline]
fn str_to_term_or_bin<'a>(env: &Env<'a>, string: &str) -> Result<Term<'a>, Error> {
    atoms::str_to_term(env, string).or_else(|_| Ok(string.encode(*env)))
}

#[inline]
fn term_to_str(term: &Term<'_>) -> Result<String, Error> {
    atoms::term_to_string(term)
        .or_else(|_| term.decode())
        .or(Err(Error::ExpectedStringable))
}

#[inline]
fn is_nil(term: &Term<'_>) -> bool {
    atoms::nil() == *term
}

#[inline]
fn parse_bool(term: &Term<'_>) -> Result<bool, Error> {
    if atoms::true_() == *term {
        Ok(true)
    } else if atoms::false_() == *term {
        Ok(false)
    } else {
        Err(Error::ExpectedBoolean)
    }
}

#[inline]
fn parse_binary<'a>(term: Term<'a>) -> Result<&'a [u8], Error> {
    if !term.is_binary() {
        return Err(Error::ExpectedBinary);
    }
    let bin = Binary::from_term(term).or(Err(Error::ExpectedBinary))?;
    Ok(bin.as_slice())
}

#[inline]
fn parse_str<'a>(term: Term<'a>) -> Result<&'a str, Error> {
    let bytes = parse_binary(term)?;
    core::str::from_utf8(bytes).or(Err(Error::ExpectedStringable))
}

#[inline(always)]
fn parse_number<'a, T: Decoder<'a>>(term: &Term<'a>) -> Result<T, Error> {
    if !term.is_number() {
        return Err(Error::InvalidNumber);
    }
    T::decode(*term).or(Err(Error::ExpectedNumber))
}

fn validate_tuple(term: Term<'_>, expected_len: Option<usize>) -> Result<Vec<Term<'_>>, Error> {
    if !term.is_tuple() {
        return Err(Error::ExpectedTuple);
    }
    let elems = tuple::get_tuple(term).or(Err(Error::ExpectedTuple))?;
    if let Some(len) = expected_len
        && elems.len() != len
    {
        return Err(Error::InvalidTuple);
    }
    Ok(elems)
}

fn validate_struct<'a>(term: &Term<'a>, expected_name: Option<&str>) -> Result<Term<'a>, Error> {
    if !term.is_map() {
        return Err(Error::ExpectedMap);
    }
    let struct_key = atoms::__struct__().to_term(term.get_env());
    let struct_name_term = term.map_get(struct_key).or(Err(Error::ExpectedStruct))?;
    if let Some(name) = expected_name {
        let name_term = str_to_term_or_bin(&term.get_env(), name)?;
        if struct_name_term != name_term {
            return Err(Error::ExpectedStruct);
        }
    }
    Ok(struct_name_term)
}

// ============================================================================
// Direct Zero-AST `Serializer<'a>`
// ============================================================================

/// Serialize `value` directly into `env` without intermediate AST allocation.
///
/// # Errors
///
/// Returns [`Error::NonFiniteFloat`] for non-finite floats or an `Invalid*` /
/// `SerializationError` variant when target term construction fails.
#[inline]
pub fn to_term<T: Serialize>(env: Env<'_>, value: T) -> Result<Term<'_>, Error> {
    value.serialize(Serializer::from(env))
}

/// Direct call-scoped `serde::Serializer` over [`Env`].
#[derive(Clone, Copy)]
pub struct CoreSerializer<'a> {
    env: Env<'a>,
    non_finite_float_as_atom: bool,
}
pub use self::CoreSerializer as Serializer;

impl<'a> Serializer<'a> {
    /// Configure whether NaN / infinity serialize as `:nan` / `:inf` / `:neg_inf` atoms.
    #[must_use]
    pub const fn with_non_finite_float_as_atom(mut self, enabled: bool) -> Self {
        self.non_finite_float_as_atom = enabled;
        self
    }
}

impl<'a> From<Env<'a>> for Serializer<'a> {
    #[inline(always)]
    fn from(env: Env<'a>) -> Self {
        Self {
            env,
            non_finite_float_as_atom: false,
        }
    }
}

impl<'a> ser::Serializer for Serializer<'a> {
    type Ok = Term<'a>;
    type Error = Error;

    type SerializeSeq = SequenceSerializer<'a>;
    type SerializeTuple = SequenceSerializer<'a>;
    type SerializeTupleStruct = SequenceSerializer<'a>;
    type SerializeTupleVariant = SequenceSerializer<'a>;
    type SerializeMap = MapSerializer<'a>;
    type SerializeStruct = MapSerializer<'a>;
    type SerializeStructVariant = MapSerializer<'a>;

    #[inline]
    fn serialize_bool(self, v: bool) -> Result<Self::Ok, Self::Error> {
        Ok(v.encode(self.env))
    }

    #[inline]
    fn serialize_none(self) -> Result<Self::Ok, Self::Error> {
        Ok(atoms::nil().encode(self.env))
    }

    #[inline]
    fn serialize_some<T: ?Sized + Serialize>(self, value: &T) -> Result<Self::Ok, Self::Error> {
        value.serialize(self)
    }

    #[inline]
    fn serialize_i8(self, v: i8) -> Result<Self::Ok, Self::Error> {
        Ok(v.encode(self.env))
    }

    #[inline]
    fn serialize_i16(self, v: i16) -> Result<Self::Ok, Self::Error> {
        Ok(v.encode(self.env))
    }

    #[inline]
    fn serialize_i32(self, v: i32) -> Result<Self::Ok, Self::Error> {
        Ok(v.encode(self.env))
    }

    #[inline]
    fn serialize_i64(self, v: i64) -> Result<Self::Ok, Self::Error> {
        Ok(v.encode(self.env))
    }

    #[inline]
    fn serialize_i128(self, v: i128) -> Result<Self::Ok, Self::Error> {
        Ok(v.encode(self.env))
    }

    #[inline]
    fn serialize_u8(self, v: u8) -> Result<Self::Ok, Self::Error> {
        Ok(v.encode(self.env))
    }

    #[inline]
    fn serialize_u16(self, v: u16) -> Result<Self::Ok, Self::Error> {
        Ok(v.encode(self.env))
    }

    #[inline]
    fn serialize_u32(self, v: u32) -> Result<Self::Ok, Self::Error> {
        Ok(v.encode(self.env))
    }

    #[inline]
    fn serialize_u64(self, v: u64) -> Result<Self::Ok, Self::Error> {
        Ok(v.encode(self.env))
    }

    #[inline]
    fn serialize_u128(self, v: u128) -> Result<Self::Ok, Self::Error> {
        Ok(v.encode(self.env))
    }

    #[inline]
    fn serialize_f32(self, v: f32) -> Result<Self::Ok, Self::Error> {
        // Rustler encodes f32 directly, so a non-finite value becomes the
        // `enif_make_double` badarg term instead of a serializer error.
        Ok(v.encode(self.env))
    }

    #[inline]
    fn serialize_f64(self, v: f64) -> Result<Self::Ok, Self::Error> {
        if !v.is_finite() {
            if self.non_finite_float_as_atom {
                let a = if v.is_nan() {
                    atoms::nan()
                } else if v.is_sign_positive() {
                    atoms::inf()
                } else {
                    atoms::neg_inf()
                };
                return Ok(a.encode(self.env));
            }
            return Err(Error::NonFiniteFloat);
        }
        Ok(v.encode(self.env))
    }

    #[inline]
    fn serialize_char(self, v: char) -> Result<Self::Ok, Self::Error> {
        Ok([v as u32].as_slice().encode(self.env))
    }

    #[inline]
    fn serialize_str(self, v: &str) -> Result<Self::Ok, Self::Error> {
        Ok(v.encode(self.env))
    }

    #[inline]
    fn serialize_bytes(self, v: &[u8]) -> Result<Self::Ok, Self::Error> {
        Ok(Term {
            env: self.env,
            raw: self.env.0.bridge.alloc_bytes_raw(v),
        })
    }

    #[inline]
    fn serialize_unit(self) -> Result<Self::Ok, Self::Error> {
        Ok(atoms::nil().encode(self.env))
    }

    #[inline]
    fn serialize_unit_struct(self, _name: &'static str) -> Result<Self::Ok, Self::Error> {
        self.serialize_unit()
    }

    #[inline]
    fn serialize_unit_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
    ) -> Result<Self::Ok, Self::Error> {
        atoms::str_to_term(&self.env, variant).or(Err(Error::InvalidVariantName))
    }

    #[inline]
    fn serialize_newtype_struct<T: ?Sized + Serialize>(
        self,
        name: &'static str,
        value: &T,
    ) -> Result<Self::Ok, Self::Error> {
        let tag = atoms::str_to_term(&self.env, name).or(Err(Error::InvalidVariantName))?;
        let val = value.serialize(self)?;
        Ok(tuple::make_tuple(self.env, &[tag, val]))
    }

    #[inline]
    fn serialize_newtype_variant<T: ?Sized + Serialize>(
        self,
        name: &'static str,
        _variant_index: u32,
        variant: &'static str,
        value: &T,
    ) -> Result<Self::Ok, Self::Error> {
        match (name, variant) {
            ("Result", "Ok") => {
                let val = value.serialize(self)?;
                Ok(self.env.ok_tuple(val))
            }
            ("Result", "Err") => {
                let val = value.serialize(self)?;
                Ok(self.env.error_tuple(val))
            }
            _ => self.serialize_newtype_struct(variant, value),
        }
    }

    #[inline]
    fn serialize_seq(self, len: Option<usize>) -> Result<Self::SerializeSeq, Self::Error> {
        Ok(SequenceSerializer::new(self, len, None))
    }

    #[inline]
    fn serialize_tuple(self, len: usize) -> Result<Self::SerializeTuple, Self::Error> {
        Ok(SequenceSerializer::new(self, Some(len), None))
    }

    #[inline]
    fn serialize_tuple_struct(
        self,
        name: &'static str,
        len: usize,
    ) -> Result<Self::SerializeTupleStruct, Self::Error> {
        let tag = atoms::str_to_term(&self.env, name).or(Err(Error::InvalidVariantName))?;
        Ok(SequenceSerializer::new(self, Some(len + 1), Some(tag)))
    }

    #[inline]
    fn serialize_tuple_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
        len: usize,
    ) -> Result<Self::SerializeTupleVariant, Self::Error> {
        self.serialize_tuple_struct(variant, len)
    }

    #[inline]
    fn serialize_map(self, len: Option<usize>) -> Result<Self::SerializeMap, Self::Error> {
        Ok(MapSerializer::new(self, len, None))
    }

    #[inline]
    fn serialize_struct(
        self,
        name: &'static str,
        len: usize,
    ) -> Result<Self::SerializeStruct, Self::Error> {
        let struct_name = str_to_term_or_bin(&self.env, name).or(Err(Error::InvalidStructName))?;
        Ok(MapSerializer::new(self, Some(len), Some(struct_name)))
    }

    #[inline]
    fn serialize_struct_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
        len: usize,
    ) -> Result<Self::SerializeStructVariant, Self::Error> {
        self.serialize_struct(variant, len)
    }
}

/// Sequence / Tuple / Record serializer state.
pub struct CoreSequenceSerializer<'a> {
    ser: Serializer<'a>,
    items: Vec<Term<'a>>,
}
pub use self::CoreSequenceSerializer as SequenceSerializer;

impl<'a> SequenceSerializer<'a> {
    fn new(ser: Serializer<'a>, len: Option<usize>, tag: Option<Term<'a>>) -> Self {
        let mut items = len.map_or_else(Vec::new, Vec::with_capacity);
        if let Some(t) = tag {
            items.push(t);
        }
        Self { ser, items }
    }
}

impl<'a> ser::SerializeSeq for SequenceSerializer<'a> {
    type Ok = Term<'a>;
    type Error = Error;

    fn serialize_element<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), Error> {
        self.items.push(value.serialize(self.ser)?);
        Ok(())
    }

    fn end(self) -> Result<Term<'a>, Error> {
        Ok(self.items.encode(self.ser.env))
    }
}

impl<'a> ser::SerializeTuple for SequenceSerializer<'a> {
    type Ok = Term<'a>;
    type Error = Error;

    fn serialize_element<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), Error> {
        self.items.push(value.serialize(self.ser)?);
        Ok(())
    }

    fn end(self) -> Result<Term<'a>, Error> {
        Ok(tuple::make_tuple(self.ser.env, &self.items))
    }
}

impl<'a> ser::SerializeTupleStruct for SequenceSerializer<'a> {
    type Ok = Term<'a>;
    type Error = Error;

    fn serialize_field<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), Error> {
        ser::SerializeTuple::serialize_element(self, value)
    }

    fn end(self) -> Result<Term<'a>, Error> {
        ser::SerializeTuple::end(self)
    }
}

impl<'a> ser::SerializeTupleVariant for SequenceSerializer<'a> {
    type Ok = Term<'a>;
    type Error = Error;

    fn serialize_field<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), Error> {
        ser::SerializeTuple::serialize_element(self, value)
    }

    fn end(self) -> Result<Term<'a>, Error> {
        ser::SerializeTuple::end(self)
    }
}

#[inline]
fn visit_atom_str<'de, V: Visitor<'de>>(term: Term<'_>, visitor: V) -> Result<V::Value, Error> {
    let id = term.raw.as_atom().ok_or(Error::InvalidAtom)? as usize;
    term.env.0.atoms.with_read_slice(|slice| {
        let name = slice.get(id).ok_or(Error::InvalidAtom)?;
        visitor.visit_str(name.as_str())
    })
}

const INLINE_MAP_CAP: usize = 32;

// Intentionally stack-inline for maps/structs up to `INLINE_MAP_CAP` (32) entries
// so common Elixir structs and maps serialize with zero temporary heap `Vec`s.
#[allow(clippy::large_enum_variant)]
enum RawWordBuf {
    Inline {
        buf: [RawWord; INLINE_MAP_CAP],
        len: usize,
    },
    Heap(Vec<RawWord>),
}

impl RawWordBuf {
    #[inline]
    fn with_capacity(cap: usize) -> Self {
        if cap <= INLINE_MAP_CAP {
            Self::Inline {
                buf: [RawWord::NIL; INLINE_MAP_CAP],
                len: 0,
            }
        } else {
            Self::Heap(Vec::with_capacity(cap))
        }
    }

    #[inline]
    fn len(&self) -> usize {
        match self {
            Self::Inline { len, .. } => *len,
            Self::Heap(v) => v.len(),
        }
    }

    #[inline]
    fn push(&mut self, word: RawWord) {
        match self {
            Self::Inline { buf, len } if *len < INLINE_MAP_CAP => {
                buf[*len] = word;
                *len += 1;
            }
            Self::Inline { buf, len } => {
                let mut v = Vec::with_capacity(INLINE_MAP_CAP * 2);
                v.extend_from_slice(&buf[..*len]);
                v.push(word);
                *self = Self::Heap(v);
            }
            Self::Heap(v) => v.push(word),
        }
    }

    #[inline]
    fn as_slice(&self) -> &[RawWord] {
        match self {
            Self::Inline { buf, len } => &buf[..*len],
            Self::Heap(v) => v.as_slice(),
        }
    }
}

fn build_map_bulk<'a>(
    env: Env<'a>,
    keys: &RawWordBuf,
    vals: &RawWordBuf,
    err: Error,
) -> Result<Term<'a>, Error> {
    let ks = keys.as_slice();
    let vs = vals.as_slice();
    if ks.is_empty() {
        return Ok(Term::map_new(env));
    }
    if let Ok(raw) = env.0.bridge.map_from_arrays_raw(ks, vs) {
        return Ok(Term { env, raw });
    }
    // Fallback for maps containing duplicate keys (last-write-wins, matching `map_put`).
    let mut dedup_k = Vec::with_capacity(ks.len());
    let mut dedup_v = Vec::with_capacity(vs.len());
    for (&k, &v) in ks.iter().zip(vs.iter()) {
        if let Some(pos) = dedup_k
            .iter()
            .position(|&existing| env.0.bridge.eq_exact(existing, k))
        {
            dedup_v[pos] = v;
        } else {
            dedup_k.push(k);
            dedup_v.push(v);
        }
    }
    let raw = env
        .0
        .bridge
        .map_from_arrays_raw(&dedup_k, &dedup_v)
        .or(Err(err))?;
    Ok(Term { env, raw })
}

/// Map / Elixir Struct serializer state.
pub struct CoreMapSerializer<'a> {
    ser: Serializer<'a>,
    is_struct: bool,
    keys: RawWordBuf,
    vals: RawWordBuf,
}
pub use self::CoreMapSerializer as MapSerializer;

impl<'a> MapSerializer<'a> {
    fn new(ser: Serializer<'a>, len: Option<usize>, struct_name: Option<Term<'a>>) -> Self {
        let cap = len.unwrap_or(0) + usize::from(struct_name.is_some());
        let mut keys = RawWordBuf::with_capacity(cap);
        let mut vals = RawWordBuf::with_capacity(cap);
        let is_struct = if let Some(name) = struct_name {
            keys.push(atoms::__struct__().to_term(ser.env).raw);
            vals.push(name.raw);
            true
        } else {
            false
        };
        Self {
            ser,
            is_struct,
            keys,
            vals,
        }
    }

    fn finish_map(self) -> Result<Term<'a>, Error> {
        build_map_bulk(self.ser.env, &self.keys, &self.vals, Error::InvalidMap)
    }

    fn finish_struct(self) -> Result<Term<'a>, Error> {
        if !self.is_struct {
            return Err(Error::ExpectedStructName);
        }
        build_map_bulk(self.ser.env, &self.keys, &self.vals, Error::InvalidStruct)
    }
}

impl<'a> ser::SerializeMap for MapSerializer<'a> {
    type Ok = Term<'a>;
    type Error = Error;

    fn serialize_key<T: ?Sized + Serialize>(&mut self, key: &T) -> Result<(), Error> {
        if self.keys.len() != self.vals.len() {
            return Err(Error::InvalidMap);
        }
        self.keys.push(key.serialize(self.ser)?.raw);
        Ok(())
    }

    fn serialize_value<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), Error> {
        if self.keys.len() != self.vals.len() + 1 {
            return Err(Error::InvalidMap);
        }
        self.vals.push(value.serialize(self.ser)?.raw);
        Ok(())
    }

    fn end(self) -> Result<Term<'a>, Error> {
        self.finish_map()
    }
}

impl<'a> ser::SerializeStruct for MapSerializer<'a> {
    type Ok = Term<'a>;
    type Error = Error;

    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), Error> {
        let key_term = atoms::str_to_term(&self.ser.env, key).or(Err(Error::InvalidStructKey))?;
        self.keys.push(key_term.raw);
        self.vals.push(value.serialize(self.ser)?.raw);
        Ok(())
    }

    fn end(self) -> Result<Term<'a>, Error> {
        self.finish_struct()
    }
}

impl<'a> ser::SerializeStructVariant for MapSerializer<'a> {
    type Ok = Term<'a>;
    type Error = Error;

    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), Error> {
        ser::SerializeStruct::serialize_field(self, key, value)
    }

    fn end(self) -> Result<Term<'a>, Error> {
        ser::SerializeStruct::end(self)
    }
}

// ============================================================================
// Direct Zero-AST `Deserializer<'a>` (`visit_borrowed_str` / `visit_borrowed_bytes`)
// ============================================================================

/// Deserialize `term` into `T` directly from BEAM heap words without AST staging.
///
/// # Errors
///
/// Returns [`Error`] on shape mismatch or value range failure.
#[inline]
pub fn from_term<'de, 'a: 'de, T: Deserialize<'de>>(term: Term<'a>) -> Result<T, Error> {
    T::deserialize(Deserializer::from(term))
}

/// Direct call-scoped `serde::Deserializer` over [`Term`].
#[derive(Clone, Copy)]
pub struct CoreDeserializer<'a> {
    term: Term<'a>,
}
pub use self::CoreDeserializer as Deserializer;

impl<'a> From<Term<'a>> for Deserializer<'a> {
    #[inline(always)]
    fn from(term: Term<'a>) -> Self {
        Self { term }
    }
}

impl<'de, 'a: 'de> de::Deserializer<'de> for Deserializer<'a> {
    type Error = Error;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self.term.get_type() {
            TermType::Atom => {
                if is_nil(&self.term) {
                    visitor.visit_unit()
                } else if let Ok(b) = parse_bool(&self.term) {
                    visitor.visit_bool(b)
                } else {
                    visit_atom_str(self.term, visitor)
                }
            }
            TermType::Integer => {
                if let Ok(n) = parse_number::<u64>(&self.term) {
                    return visitor.visit_u64(n);
                }
                if let Ok(n) = parse_number::<i64>(&self.term) {
                    return visitor.visit_i64(n);
                }
                if let Ok(n) = parse_number::<u128>(&self.term) {
                    return visitor.visit_u128(n);
                }
                if let Ok(n) = parse_number::<i128>(&self.term) {
                    return visitor.visit_i128(n);
                }
                Err(Error::ExpectedNumber)
            }
            TermType::Float => visitor.visit_f64(parse_number::<f64>(&self.term)?),
            TermType::Binary => self.deserialize_str(visitor),
            TermType::List => self.deserialize_seq(visitor),
            TermType::Map => {
                let iter = MapIterator::new(self.term).ok_or(Error::ExpectedMap)?;
                let de = match validate_struct(&self.term, None) {
                    Ok(struct_name) => MapDeserializer::new(iter, Some(struct_name)),
                    Err(_) => MapDeserializer::new(iter, None),
                };
                visitor.visit_map(de)
            }
            TermType::Tuple => {
                let elems = validate_tuple(self.term, None)?;
                visitor.visit_seq(SequenceDeserializer::new(elems.into_iter()))
            }
            _ => Err(Error::TypeHintsRequired),
        }
    }

    #[inline]
    fn deserialize_unit<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        if is_nil(&self.term) {
            visitor.visit_unit()
        } else {
            Err(Error::ExpectedNil)
        }
    }

    #[inline]
    fn deserialize_bool<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_bool(parse_bool(&self.term)?)
    }

    #[inline]
    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        if is_nil(&self.term) {
            visitor.visit_none()
        } else {
            visitor.visit_some(self)
        }
    }

    #[inline]
    fn deserialize_i8<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_i8(parse_number(&self.term)?)
    }

    #[inline]
    fn deserialize_i16<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_i16(parse_number(&self.term)?)
    }

    #[inline]
    fn deserialize_i32<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_i32(parse_number(&self.term)?)
    }

    #[inline]
    fn deserialize_i64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_i64(parse_number(&self.term)?)
    }

    #[inline]
    fn deserialize_i128<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_i128(parse_number(&self.term)?)
    }

    #[inline]
    fn deserialize_u8<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_u8(parse_number(&self.term)?)
    }

    #[inline]
    fn deserialize_u16<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_u16(parse_number(&self.term)?)
    }

    #[inline(always)]
    fn deserialize_u32<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_u32(parse_number(&self.term)?)
    }

    #[inline(always)]
    fn deserialize_u64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_u64(parse_number(&self.term)?)
    }

    #[inline]
    fn deserialize_u128<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_u128(parse_number(&self.term)?)
    }

    #[inline]
    fn deserialize_f32<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_f32(parse_number(&self.term)?)
    }

    #[inline]
    fn deserialize_f64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_f64(parse_number(&self.term)?)
    }

    fn deserialize_char<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        if self.term.list_length().or(Err(Error::ExpectedChar))? != 1 {
            return Err(Error::ExpectedChar);
        }
        let (head, _) = self.term.list_get_cell().or(Err(Error::ExpectedChar))?;
        let cp = u32::decode(head).or(Err(Error::ExpectedChar))?;
        let ch = char::from_u32(cp).ok_or(Error::ExpectedChar)?;
        visitor.visit_char(ch)
    }

    #[inline]
    fn deserialize_str<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_borrowed_str(parse_str(self.term)?)
    }

    #[inline]
    fn deserialize_string<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        self.deserialize_str(visitor)
    }

    #[inline]
    fn deserialize_bytes<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_borrowed_bytes(parse_binary(self.term)?)
    }

    #[inline]
    fn deserialize_byte_buf<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        self.deserialize_bytes(visitor)
    }

    #[inline]
    fn deserialize_unit_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Error> {
        self.deserialize_unit(visitor)
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Error> {
        let elems = validate_tuple(self.term, Some(2))?;
        let (&tag, &inner) = (
            elems.first().ok_or(Error::InvalidTuple)?,
            elems.get(1).ok_or(Error::InvalidTuple)?,
        );
        let name_term =
            atoms::str_to_term(&self.term.get_env(), name).or(Err(Error::ExpectedStructName))?;
        if tag != name_term {
            return Err(Error::InvalidStructName);
        }
        visitor.visit_newtype_struct(Deserializer::from(inner))
    }

    fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        let iter = ListIterator::new(self.term).ok_or(Error::ExpectedList)?;
        visitor.visit_seq(SequenceDeserializer::new(iter))
    }

    fn deserialize_tuple<V: Visitor<'de>>(self, len: usize, visitor: V) -> Result<V::Value, Error> {
        let elems = validate_tuple(self.term, Some(len))?;
        visitor.visit_seq(SequenceDeserializer::new(elems.into_iter()))
    }

    fn deserialize_tuple_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        len: usize,
        visitor: V,
    ) -> Result<V::Value, Error> {
        let mut elems = validate_tuple(self.term, Some(len + 1))?;
        let &tag = elems.first().ok_or(Error::InvalidTuple)?;
        let name_term =
            atoms::str_to_term(&self.term.get_env(), name).or(Err(Error::ExpectedStructName))?;
        if tag != name_term {
            return Err(Error::InvalidStructName);
        }
        let rest = elems.split_off(1);
        visitor.visit_seq(SequenceDeserializer::new(rest.into_iter()))
    }

    fn deserialize_map<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        let iter = MapIterator::new(self.term).ok_or(Error::ExpectedMap)?;
        visitor.visit_map(MapDeserializer::new(iter, None))
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        _fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Error> {
        let struct_name = validate_struct(&self.term, Some(name))?;
        let iter = MapIterator::new(self.term).ok_or(Error::ExpectedStruct)?;
        visitor.visit_map(MapDeserializer::new(iter, Some(struct_name)))
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _name: &'static str,
        variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Error> {
        let variant = match self.term.get_type() {
            TermType::Atom | TermType::Binary | TermType::Integer | TermType::Float => {
                Some((EnumKind::Unit, self.term))
            }
            TermType::Tuple => {
                let elems = validate_tuple(self.term, None)?;
                match elems.as_slice() {
                    [tag, _] => Some((EnumKind::Newtype, *tag)),
                    [tag, _, ..] => Some((EnumKind::Tuple, *tag)),
                    _ => None,
                }
            }
            TermType::Map => {
                let struct_name = validate_struct(&self.term, None)?;
                Some((EnumKind::Struct, struct_name))
            }
            _ => None,
        };

        let (kind, tag_term) = variant.ok_or(Error::ExpectedEnum)?;
        let enum_de = EnumDeserializer::new(kind, tag_term, variants, self.term)?;
        visitor.visit_enum(enum_de)
    }

    fn deserialize_identifier<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self.term.get_type() {
            TermType::Atom => visit_atom_str(self.term, visitor),
            TermType::Binary => self.deserialize_str(visitor),
            TermType::Integer => self.deserialize_i64(visitor),
            _ => Err(Error::ExpectedAtom),
        }
    }

    #[inline]
    fn deserialize_ignored_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_unit()
    }
}

struct CoreSequenceDeserializer<'a, I: Iterator<Item = Term<'a>>> {
    iter: iter::Fuse<I>,
}
use self::CoreSequenceDeserializer as SequenceDeserializer;

impl<'a, I: Iterator<Item = Term<'a>>> SequenceDeserializer<'a, I> {
    fn new(iter: I) -> Self {
        Self { iter: iter.fuse() }
    }
}

impl<'de, 'a: 'de, I: Iterator<Item = Term<'a>>> SeqAccess<'de> for SequenceDeserializer<'a, I> {
    type Error = Error;

    fn next_element_seed<V: DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> Result<Option<V::Value>, Error> {
        self.iter
            .next()
            .map(|t| seed.deserialize(Deserializer::from(t)))
            .transpose()
    }
}

struct CoreMapDeserializer<'a, I: Iterator<Item = (Term<'a>, Term<'a>)>> {
    struct_name_term: Option<Term<'a>>,
    iter: iter::Fuse<I>,
    current_val: Option<Term<'a>>,
}
use self::CoreMapDeserializer as MapDeserializer;

impl<'a, I: Iterator<Item = (Term<'a>, Term<'a>)>> MapDeserializer<'a, I> {
    fn new(iter: I, struct_name_term: Option<Term<'a>>) -> Self {
        Self {
            struct_name_term,
            iter: iter.fuse(),
            current_val: None,
        }
    }
}

impl<'de, 'a: 'de, I: Iterator<Item = (Term<'a>, Term<'a>)>> MapAccess<'de>
    for MapDeserializer<'a, I>
{
    type Error = Error;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, Error> {
        if self.current_val.is_some() {
            return Err(Error::InvalidMap);
        }
        let next_pair = loop {
            let Some((k, v)) = self.iter.next() else {
                return Ok(None);
            };
            if self.struct_name_term.is_some() && atoms::__struct__() == k {
                continue;
            }
            break (k, v);
        };
        let (key, val) = next_pair;
        self.current_val = Some(val);
        if self.struct_name_term.is_some() {
            seed.deserialize(VariantNameDeserializer(key)).map(Some)
        } else {
            seed.deserialize(Deserializer::from(key)).map(Some)
        }
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> Result<V::Value, Error> {
        let val = self.current_val.take().ok_or(Error::ExpectedStructValue)?;
        seed.deserialize(Deserializer::from(val))
    }
}

enum EnumKind {
    Unit,
    Newtype,
    Tuple,
    Struct,
}

struct CoreEnumDeserializer<'a> {
    kind: EnumKind,
    variant_term: Term<'a>,
    variant_name: &'static str,
    full_term: Term<'a>,
}
use self::CoreEnumDeserializer as EnumDeserializer;

struct VariantMatchVisitor(&'static [&'static str]);

impl Visitor<'_> for VariantMatchVisitor {
    type Value = &'static str;

    fn expecting(&self, f: &mut Formatter<'_>) -> core::fmt::Result {
        f.write_str("enum variant identifier")
    }

    #[inline]
    fn visit_str<E: de::Error>(self, v: &str) -> Result<&'static str, E> {
        self.0
            .iter()
            .copied()
            .find(|&cand| cand == v)
            .ok_or_else(|| E::custom("unknown variant"))
    }
}

impl<'a> EnumDeserializer<'a> {
    fn new(
        kind: EnumKind,
        variant_term: Term<'a>,
        variants: &'static [&'static str],
        full_term: Term<'a>,
    ) -> Result<Self, Error> {
        let variant_name = VariantNameDeserializer(variant_term)
            .deserialize_str(VariantMatchVisitor(variants))
            .or(Err(Error::InvalidVariantName))?;
        Ok(Self {
            kind,
            variant_term,
            variant_name,
            full_term,
        })
    }
}

impl<'de, 'a: 'de> EnumAccess<'de> for EnumDeserializer<'a> {
    type Error = Error;
    type Variant = Self;

    fn variant_seed<V: DeserializeSeed<'de>>(
        self,
        seed: V,
    ) -> Result<(V::Value, Self::Variant), Error> {
        let val = seed.deserialize(VariantNameDeserializer(self.variant_term))?;
        Ok((val, self))
    }
}

impl<'de, 'a: 'de> VariantAccess<'de> for EnumDeserializer<'a> {
    type Error = Error;

    fn unit_variant(self) -> Result<(), Error> {
        match self.kind {
            EnumKind::Unit => Ok(()),
            _ => Err(Error::ExpectedUnitVariant),
        }
    }

    fn newtype_variant_seed<T: DeserializeSeed<'de>>(self, seed: T) -> Result<T::Value, Error> {
        match self.kind {
            EnumKind::Newtype => {
                let elems = validate_tuple(self.full_term, Some(2))?;
                let &inner = elems.get(1).ok_or(Error::InvalidTuple)?;
                seed.deserialize(Deserializer::from(inner))
            }
            _ => Err(Error::ExpectedNewtypeVariant),
        }
    }

    fn tuple_variant<V: Visitor<'de>>(self, len: usize, visitor: V) -> Result<V::Value, Error> {
        match self.kind {
            EnumKind::Tuple => {
                let mut elems = validate_tuple(self.full_term, Some(len + 1))?;
                let rest = elems.split_off(1);
                visitor.visit_seq(SequenceDeserializer::new(rest.into_iter()))
            }
            _ => Err(Error::ExpectedTupleVariant),
        }
    }

    fn struct_variant<V: Visitor<'de>>(
        self,
        _fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Error> {
        match self.kind {
            EnumKind::Struct => {
                validate_struct(&self.full_term, Some(self.variant_name))?;
                let iter = MapIterator::new(self.full_term).ok_or(Error::ExpectedStruct)?;
                visitor.visit_map(MapDeserializer::new(iter, Some(self.variant_term)))
            }
            _ => Err(Error::ExpectedStructVariant),
        }
    }
}

struct CoreVariantNameDeserializer<'a>(Term<'a>);
use self::CoreVariantNameDeserializer as VariantNameDeserializer;

impl<'de, 'a: 'de> de::Deserializer<'de> for VariantNameDeserializer<'a> {
    type Error = Error;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self.0.get_type() {
            TermType::Atom => {
                let id = self.0.raw.as_atom().ok_or(Error::InvalidVariantName)? as usize;
                self.0.env.0.atoms.with_read_slice(|slice| {
                    let s = slice.get(id).ok_or(Error::InvalidVariantName)?.as_str();
                    let mapped = match s {
                        "ok" => "Ok",
                        "error" => "Err",
                        other => other,
                    };
                    visitor.visit_str(mapped)
                })
            }
            TermType::Binary => visitor.visit_borrowed_str(parse_str(self.0)?),
            TermType::Integer | TermType::Float => visitor.visit_string(term_to_str(&self.0)?),
            _ => Err(Error::ExpectedStringable),
        }
    }

    forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf option unit unit_struct newtype_struct seq tuple
        tuple_struct map struct enum identifier ignored_any
    }
}

/// Non-generic `--emit=asm` verification probe for `core_rustler::serde::from_term::<u64>`
/// (`0` `panic_bounds_check`, `0` `sret` spills).
#[inline(never)]
pub fn core_rustler_serde_u64_probe(term: Term<'_>) -> Option<u64> {
    from_term::<u64>(term).ok()
}
