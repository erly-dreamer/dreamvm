//! A structural recorder for `serde::Serialize` values, and a comparison
//! that reports the first divergence by path.
//!
//! ## Why this exists
//!
//! The cache format is `bincode::config::legacy()`, which is positional: no
//! field name and no variant name reaches the wire. That makes a
//! *re-encoding* round trip blind to exactly the bug class the differential
//! suite is supposed to catch. If erly's mirror declares two same-typed
//! fields in the opposite order to Gleam's, erly reads Gleam's `start` into
//! its `end` slot and Gleam's `end` into its `start` slot, then re-encodes in
//! its own slot order -- reproducing the original bytes exactly. The same
//! holds for any permutation of enum variants with identical payloads:
//! decode index *i*, get erly's *i*-th variant, re-encode index *i*. Byte
//! equality is the identity function on those bugs.
//!
//! What breaks the symmetry is the one thing the wire does not carry: the
//! names. `serde`'s data model *does* carry them -- `serialize_field` takes a
//! `&'static str`, `serialize_*_variant` takes the variant name -- so
//! serializing both implementations' values into a name-carrying tree and
//! comparing those trees compares the mirror by name.
//!
//! [`Shape`] is that tree. It deliberately keeps:
//!
//! - struct field names **in declaration order** (a transposition changes the
//!   order of the name list, and the values attached to each name),
//! - enum variant names (a permutation changes which name a given wire index
//!   produces),
//! - integer width (`u16` and `u32` are different `serialize_*` calls).
//!
//! and deliberately drops struct and variant *type* names, because erly
//! renames types where Gleam's spelling is not expressible outside its own
//! crate (`EcoString` -> `String`, `LiteralFloatValue` -> `FloatValue`, and
//! the rest of the table in `erly_gleam_cache::types`).
//!
//! ## The one structural equivalence
//!
//! Gleam stores two fields as `im::HashMap`, whose `Serialize` emits a map;
//! erly mirrors them as `Vec<(K, V)>`, which emits a sequence of pairs.
//! `bincode` writes both as a length followed by the elements, so they are
//! byte-identical, and the mapping is documented in
//! `erly_gleam_cache::types`. [`diff`] therefore treats a map as equivalent
//! to a sequence of two-element tuples with the same contents, comparing both
//! sorted. Map-to-map comparison is also sorted, because Gleam's `HashMap`
//! iteration order is arbitrary where erly's `BTreeMap` is not.
//!
//! Sequence-to-sequence comparison is ordered, and falls back to a sorted
//! comparison only when the ordered one fails. That covers Gleam's `HashSet`
//! against erly's `BTreeSet` -- `serde` serialises both as a plain sequence,
//! so nothing in the data model distinguishes a set from a list, and the
//! `HashSet` side comes out in an arbitrary order. The fallback cannot mask a
//! real bug: both implementations decode the same bytes in the same order, so
//! the only source of an ordering difference is a hash container's iteration
//! order.

use std::fmt::{self, Display};

use serde::ser::{
    Serialize, SerializeMap, SerializeSeq, SerializeStruct, SerializeStructVariant, SerializeTuple,
    SerializeTupleStruct, SerializeTupleVariant, Serializer,
};

/// A `serde` value tree that keeps the names the wire format discards.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Shape {
    /// `serialize_bool`.
    Bool(bool),
    /// `serialize_i8` through `serialize_i128`, tagged with the width.
    Int {
        /// Width in bits.
        bits: u8,
        /// The value.
        value: i128,
    },
    /// `serialize_u8` through `serialize_u128`, tagged with the width.
    Uint {
        /// Width in bits.
        bits: u8,
        /// The value.
        value: u128,
    },
    /// `serialize_f32` / `serialize_f64`, as a bit pattern so the comparison
    /// is exact.
    Float {
        /// Width in bits.
        bits: u8,
        /// The IEEE-754 bit pattern.
        value: u64,
    },
    /// `serialize_char`.
    Char(char),
    /// `serialize_str`.
    Str(String),
    /// `serialize_bytes`.
    Bytes(Vec<u8>),
    /// `serialize_none`.
    None,
    /// `serialize_some`.
    Some(Box<Shape>),
    /// `serialize_unit` or `serialize_unit_struct`.
    Unit,
    /// `serialize_newtype_struct`; the wrapper's name is dropped.
    Newtype(Box<Shape>),
    /// `serialize_seq`.
    Seq(Vec<Shape>),
    /// `serialize_tuple` or `serialize_tuple_struct`.
    Tuple(Vec<Shape>),
    /// `serialize_map`.
    Map(Vec<(Shape, Shape)>),
    /// `serialize_struct`; field names in declaration order.
    Struct(Vec<(&'static str, Shape)>),
    /// `serialize_unit_variant`; the variant name, not its index.
    UnitVariant(&'static str),
    /// `serialize_newtype_variant`.
    NewtypeVariant(&'static str, Box<Shape>),
    /// `serialize_tuple_variant`.
    TupleVariant(&'static str, Vec<Shape>),
    /// `serialize_struct_variant`; field names in declaration order.
    StructVariant(&'static str, Vec<(&'static str, Shape)>),
}

impl Shape {
    /// A one-line description used in mismatch messages.
    fn summary(&self) -> String {
        match self {
            Shape::Bool(value) => format!("bool {value}"),
            Shape::Int { bits, value } => format!("i{bits} {value}"),
            Shape::Uint { bits, value } => format!("u{bits} {value}"),
            Shape::Float { bits, value } => format!("f{bits} bits {value:#x}"),
            Shape::Char(value) => format!("char {value:?}"),
            Shape::Str(value) => format!("str {value:?}"),
            Shape::Bytes(value) => format!("bytes of length {}", value.len()),
            Shape::None => "None".to_string(),
            Shape::Some(_) => "Some(..)".to_string(),
            Shape::Unit => "unit".to_string(),
            Shape::Newtype(_) => "newtype(..)".to_string(),
            Shape::Seq(items) => format!("seq of length {}", items.len()),
            Shape::Tuple(items) => format!("tuple of length {}", items.len()),
            Shape::Map(entries) => format!("map of length {}", entries.len()),
            Shape::Struct(fields) => format!("struct {{ {} }}", field_names(fields)),
            Shape::UnitVariant(variant) => format!("variant {variant}"),
            Shape::NewtypeVariant(variant, _) => format!("variant {variant}(..)"),
            Shape::TupleVariant(variant, items) => {
                format!("variant {variant} of {} fields", items.len())
            }
            Shape::StructVariant(variant, fields) => {
                format!("variant {variant} {{ {} }}", field_names(fields))
            }
        }
    }
}

fn field_names(fields: &[(&'static str, Shape)]) -> String {
    fields
        .iter()
        .map(|(name, _)| *name)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Record a value's shape.
///
/// # Panics
///
/// Only if the value's `Serialize` impl fails, which none in this crate or in
/// `gleam-core` can do -- both are derives or infallible hand-written impls.
pub fn shape_of<T: Serialize + ?Sized>(value: &T) -> Shape {
    value
        .serialize(ShapeSerializer)
        .unwrap_or_else(|e| panic!("recording a shape cannot fail: {e}"))
}

/// A divergence between two shapes, with the path that reaches it.
#[derive(Debug, Clone)]
pub struct Mismatch {
    /// Path from the root, e.g. `.values["map"].variant.ModuleFn.purity`.
    pub path: String,
    /// What the left-hand side had there.
    pub left: String,
    /// What the right-hand side had there.
    pub right: String,
}

impl Display for Mismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "at {}:\n  erly:  {}\n  gleam: {}",
            if self.path.is_empty() {
                "<root>"
            } else {
                &self.path
            },
            self.left,
            self.right
        )
    }
}

/// Compare two shapes, returning the first divergence.
///
/// `left` is erly's value and `right` is `gleam-core`'s, which is only used to
/// label the two sides of a [`Mismatch`].
#[must_use]
pub fn diff(left: &Shape, right: &Shape) -> Option<Mismatch> {
    walk(String::new(), left, right)
}

/// Assert that two values record the same shape.
///
/// # Panics
///
/// When the shapes diverge, naming the path and both sides.
pub fn assert_same_shape<L, R>(context: &str, erly: &L, gleam: &R)
where
    L: Serialize + ?Sized,
    R: Serialize + ?Sized,
{
    let left = shape_of(erly);
    let right = shape_of(gleam);
    if let Some(mismatch) = diff(&left, &right) {
        panic!("{context}: erly and gleam-core disagree {mismatch}");
    }
}

fn mismatch(path: &str, left: &Shape, right: &Shape) -> Option<Mismatch> {
    Some(Mismatch {
        path: path.to_string(),
        left: left.summary(),
        right: right.summary(),
    })
}

fn walk(path: String, left: &Shape, right: &Shape) -> Option<Mismatch> {
    match (left, right) {
        (Shape::Some(left), Shape::Some(right)) | (Shape::Newtype(left), Shape::Newtype(right)) => {
            walk(path, left, right)
        }

        (Shape::Seq(left), Shape::Seq(right)) => {
            let ordered = walk_positional(&path, left, right)?;
            // A `HashSet` on Gleam's side against a `BTreeSet` on erly's is
            // the same sequence in a different order; see the module docs.
            // Report the *ordered* mismatch when the sorted comparison fails
            // too, since its indices point at the values as they stand.
            let mut left_sorted = left.clone();
            let mut right_sorted = right.clone();
            left_sorted.sort();
            right_sorted.sort();
            walk_positional(&path, &left_sorted, &right_sorted)?;
            Some(ordered)
        }

        (Shape::Tuple(left), Shape::Tuple(right)) => walk_positional(&path, left, right),

        (Shape::Map(left), Shape::Map(right)) => {
            let mut left = left.clone();
            let mut right = right.clone();
            left.sort();
            right.sort();
            walk_entries(&path, &left, &right)
        }

        // The one documented structural equivalence: Gleam's `im::HashMap`
        // against erly's `Vec<(K, V)>`. `bincode` writes both as a length
        // followed by the pairs, so they are the same bytes; see the module
        // docs.
        (Shape::Map(map), Shape::Seq(seq)) | (Shape::Seq(seq), Shape::Map(map)) => {
            let mut as_entries: Vec<(Shape, Shape)> = Vec::with_capacity(seq.len());
            for item in seq {
                match item {
                    Shape::Tuple(pair) if pair.len() == 2 => {
                        as_entries.push((pair[0].clone(), pair[1].clone()));
                    }
                    _ => return mismatch(&path, left, right),
                }
            }
            let mut map = map.clone();
            map.sort();
            as_entries.sort();
            let (left_entries, right_entries) = match left {
                Shape::Map(_) => (map, as_entries),
                _ => (as_entries, map),
            };
            walk_entries(&path, &left_entries, &right_entries)
        }

        (Shape::Struct(left), Shape::Struct(right)) => walk_fields(&path, left, right),

        (Shape::NewtypeVariant(left_name, left), Shape::NewtypeVariant(right_name, right)) => {
            if left_name != right_name {
                return mismatch(
                    &path,
                    &Shape::UnitVariant(left_name),
                    &Shape::UnitVariant(right_name),
                );
            }
            walk(format!("{path}.{left_name}"), left, right)
        }

        (Shape::TupleVariant(left_name, left), Shape::TupleVariant(right_name, right)) => {
            if left_name != right_name {
                return mismatch(
                    &path,
                    &Shape::UnitVariant(left_name),
                    &Shape::UnitVariant(right_name),
                );
            }
            walk_positional(&format!("{path}.{left_name}"), left, right)
        }

        (Shape::StructVariant(left_name, left), Shape::StructVariant(right_name, right)) => {
            if left_name != right_name {
                return mismatch(
                    &path,
                    &Shape::UnitVariant(left_name),
                    &Shape::UnitVariant(right_name),
                );
            }
            walk_fields(&format!("{path}.{left_name}"), left, right)
        }

        _ if left == right => None,
        _ => mismatch(&path, left, right),
    }
}

fn walk_positional(path: &str, left: &[Shape], right: &[Shape]) -> Option<Mismatch> {
    if left.len() != right.len() {
        return mismatch(
            path,
            &Shape::Seq(left.to_vec()),
            &Shape::Seq(right.to_vec()),
        );
    }
    left.iter()
        .zip(right)
        .enumerate()
        .find_map(|(index, (left, right))| walk(format!("{path}[{index}]"), left, right))
}

fn walk_entries(path: &str, left: &[(Shape, Shape)], right: &[(Shape, Shape)]) -> Option<Mismatch> {
    if left.len() != right.len() {
        return mismatch(
            path,
            &Shape::Map(left.to_vec()),
            &Shape::Map(right.to_vec()),
        );
    }
    for ((left_key, left_value), (right_key, right_value)) in left.iter().zip(right) {
        let key = key_label(left_key);
        if let Some(found) = walk(format!("{path}[{key}].key"), left_key, right_key) {
            return Some(found);
        }
        if let Some(found) = walk(format!("{path}[{key}]"), left_value, right_value) {
            return Some(found);
        }
    }
    None
}

fn walk_fields(
    path: &str,
    left: &[(&'static str, Shape)],
    right: &[(&'static str, Shape)],
) -> Option<Mismatch> {
    let left_names: Vec<&str> = left.iter().map(|(name, _)| *name).collect();
    let right_names: Vec<&str> = right.iter().map(|(name, _)| *name).collect();
    if left_names != right_names {
        // Field *order* is the check, not just field membership: the wire is
        // positional, so a reordering is a decode bug even when the names all
        // match as a set.
        return Some(Mismatch {
            path: path.to_string(),
            left: format!("fields in order: {}", left_names.join(", ")),
            right: format!("fields in order: {}", right_names.join(", ")),
        });
    }
    left.iter()
        .zip(right)
        .find_map(|((name, left), (_, right))| walk(format!("{path}.{name}"), left, right))
}

fn key_label(key: &Shape) -> String {
    match key {
        Shape::Str(value) => format!("{value:?}"),
        other => other.summary(),
    }
}

// ---------------------------------------------------------------------------
// The recorder
// ---------------------------------------------------------------------------

/// The recorder's error type. No impl in this crate or in `gleam-core` can
/// produce one; it exists because `Serializer` requires an error type.
#[derive(Debug)]
pub struct ShapeError(String);

impl Display for ShapeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ShapeError {}

impl serde::ser::Error for ShapeError {
    fn custom<T: Display>(message: T) -> Self {
        ShapeError(message.to_string())
    }
}

type Result = std::result::Result<Shape, ShapeError>;

struct ShapeSerializer;

impl Serializer for ShapeSerializer {
    type Ok = Shape;
    type Error = ShapeError;
    type SerializeSeq = SeqRecorder;
    type SerializeTuple = SeqRecorder;
    type SerializeTupleStruct = SeqRecorder;
    type SerializeTupleVariant = TupleVariantRecorder;
    type SerializeMap = MapRecorder;
    type SerializeStruct = StructRecorder;
    type SerializeStructVariant = StructVariantRecorder;

    fn serialize_bool(self, value: bool) -> Result {
        Ok(Shape::Bool(value))
    }

    fn serialize_i8(self, value: i8) -> Result {
        Ok(Shape::Int {
            bits: 8,
            value: value.into(),
        })
    }

    fn serialize_i16(self, value: i16) -> Result {
        Ok(Shape::Int {
            bits: 16,
            value: value.into(),
        })
    }

    fn serialize_i32(self, value: i32) -> Result {
        Ok(Shape::Int {
            bits: 32,
            value: value.into(),
        })
    }

    fn serialize_i64(self, value: i64) -> Result {
        Ok(Shape::Int {
            bits: 64,
            value: value.into(),
        })
    }

    fn serialize_i128(self, value: i128) -> Result {
        Ok(Shape::Int { bits: 128, value })
    }

    fn serialize_u8(self, value: u8) -> Result {
        Ok(Shape::Uint {
            bits: 8,
            value: value.into(),
        })
    }

    fn serialize_u16(self, value: u16) -> Result {
        Ok(Shape::Uint {
            bits: 16,
            value: value.into(),
        })
    }

    fn serialize_u32(self, value: u32) -> Result {
        Ok(Shape::Uint {
            bits: 32,
            value: value.into(),
        })
    }

    fn serialize_u64(self, value: u64) -> Result {
        Ok(Shape::Uint {
            bits: 64,
            value: value.into(),
        })
    }

    fn serialize_u128(self, value: u128) -> Result {
        Ok(Shape::Uint { bits: 128, value })
    }

    fn serialize_f32(self, value: f32) -> Result {
        Ok(Shape::Float {
            bits: 32,
            value: value.to_bits().into(),
        })
    }

    fn serialize_f64(self, value: f64) -> Result {
        Ok(Shape::Float {
            bits: 64,
            value: value.to_bits(),
        })
    }

    fn serialize_char(self, value: char) -> Result {
        Ok(Shape::Char(value))
    }

    fn serialize_str(self, value: &str) -> Result {
        Ok(Shape::Str(value.to_string()))
    }

    fn serialize_bytes(self, value: &[u8]) -> Result {
        Ok(Shape::Bytes(value.to_vec()))
    }

    fn serialize_none(self) -> Result {
        Ok(Shape::None)
    }

    fn serialize_some<T: Serialize + ?Sized>(self, value: &T) -> Result {
        Ok(Shape::Some(Box::new(value.serialize(self)?)))
    }

    fn serialize_unit(self) -> Result {
        Ok(Shape::Unit)
    }

    fn serialize_unit_struct(self, _name: &'static str) -> Result {
        Ok(Shape::Unit)
    }

    fn serialize_unit_variant(
        self,
        _name: &'static str,
        _index: u32,
        variant: &'static str,
    ) -> Result {
        Ok(Shape::UnitVariant(variant))
    }

    fn serialize_newtype_struct<T: Serialize + ?Sized>(
        self,
        _name: &'static str,
        value: &T,
    ) -> Result {
        Ok(Shape::Newtype(Box::new(value.serialize(self)?)))
    }

    fn serialize_newtype_variant<T: Serialize + ?Sized>(
        self,
        _name: &'static str,
        _index: u32,
        variant: &'static str,
        value: &T,
    ) -> Result {
        Ok(Shape::NewtypeVariant(
            variant,
            Box::new(value.serialize(self)?),
        ))
    }

    fn serialize_seq(self, len: Option<usize>) -> std::result::Result<SeqRecorder, ShapeError> {
        Ok(SeqRecorder {
            items: Vec::with_capacity(len.unwrap_or(0).min(1024)),
        })
    }

    fn serialize_tuple(self, len: usize) -> std::result::Result<SeqRecorder, ShapeError> {
        Ok(SeqRecorder {
            items: Vec::with_capacity(len.min(1024)),
        })
    }

    fn serialize_tuple_struct(
        self,
        _name: &'static str,
        len: usize,
    ) -> std::result::Result<SeqRecorder, ShapeError> {
        Ok(SeqRecorder {
            items: Vec::with_capacity(len.min(1024)),
        })
    }

    fn serialize_tuple_variant(
        self,
        _name: &'static str,
        _index: u32,
        variant: &'static str,
        len: usize,
    ) -> std::result::Result<TupleVariantRecorder, ShapeError> {
        Ok(TupleVariantRecorder {
            variant,
            items: Vec::with_capacity(len.min(1024)),
        })
    }

    fn serialize_map(self, len: Option<usize>) -> std::result::Result<MapRecorder, ShapeError> {
        Ok(MapRecorder {
            entries: Vec::with_capacity(len.unwrap_or(0).min(1024)),
            key: None,
        })
    }

    fn serialize_struct(
        self,
        _name: &'static str,
        len: usize,
    ) -> std::result::Result<StructRecorder, ShapeError> {
        Ok(StructRecorder {
            fields: Vec::with_capacity(len.min(1024)),
        })
    }

    fn serialize_struct_variant(
        self,
        _name: &'static str,
        _index: u32,
        variant: &'static str,
        len: usize,
    ) -> std::result::Result<StructVariantRecorder, ShapeError> {
        Ok(StructVariantRecorder {
            variant,
            fields: Vec::with_capacity(len.min(1024)),
        })
    }
}

/// Collects `serialize_seq`, `serialize_tuple`, and `serialize_tuple_struct`.
pub struct SeqRecorder {
    items: Vec<Shape>,
}

impl SerializeSeq for SeqRecorder {
    type Ok = Shape;
    type Error = ShapeError;

    fn serialize_element<T: Serialize + ?Sized>(
        &mut self,
        value: &T,
    ) -> std::result::Result<(), ShapeError> {
        self.items.push(value.serialize(ShapeSerializer)?);
        Ok(())
    }

    fn end(self) -> Result {
        Ok(Shape::Seq(self.items))
    }
}

impl SerializeTuple for SeqRecorder {
    type Ok = Shape;
    type Error = ShapeError;

    fn serialize_element<T: Serialize + ?Sized>(
        &mut self,
        value: &T,
    ) -> std::result::Result<(), ShapeError> {
        self.items.push(value.serialize(ShapeSerializer)?);
        Ok(())
    }

    fn end(self) -> Result {
        Ok(Shape::Tuple(self.items))
    }
}

impl SerializeTupleStruct for SeqRecorder {
    type Ok = Shape;
    type Error = ShapeError;

    fn serialize_field<T: Serialize + ?Sized>(
        &mut self,
        value: &T,
    ) -> std::result::Result<(), ShapeError> {
        self.items.push(value.serialize(ShapeSerializer)?);
        Ok(())
    }

    fn end(self) -> Result {
        Ok(Shape::Tuple(self.items))
    }
}

/// Collects `serialize_tuple_variant`.
pub struct TupleVariantRecorder {
    variant: &'static str,
    items: Vec<Shape>,
}

impl SerializeTupleVariant for TupleVariantRecorder {
    type Ok = Shape;
    type Error = ShapeError;

    fn serialize_field<T: Serialize + ?Sized>(
        &mut self,
        value: &T,
    ) -> std::result::Result<(), ShapeError> {
        self.items.push(value.serialize(ShapeSerializer)?);
        Ok(())
    }

    fn end(self) -> Result {
        Ok(Shape::TupleVariant(self.variant, self.items))
    }
}

/// Collects `serialize_map`.
pub struct MapRecorder {
    entries: Vec<(Shape, Shape)>,
    key: Option<Shape>,
}

impl SerializeMap for MapRecorder {
    type Ok = Shape;
    type Error = ShapeError;

    fn serialize_key<T: Serialize + ?Sized>(
        &mut self,
        key: &T,
    ) -> std::result::Result<(), ShapeError> {
        self.key = Some(key.serialize(ShapeSerializer)?);
        Ok(())
    }

    fn serialize_value<T: Serialize + ?Sized>(
        &mut self,
        value: &T,
    ) -> std::result::Result<(), ShapeError> {
        let key = self
            .key
            .take()
            .ok_or_else(|| ShapeError("map value without a key".to_string()))?;
        self.entries.push((key, value.serialize(ShapeSerializer)?));
        Ok(())
    }

    fn end(self) -> Result {
        Ok(Shape::Map(self.entries))
    }
}

/// Collects `serialize_struct`.
pub struct StructRecorder {
    fields: Vec<(&'static str, Shape)>,
}

impl SerializeStruct for StructRecorder {
    type Ok = Shape;
    type Error = ShapeError;

    fn serialize_field<T: Serialize + ?Sized>(
        &mut self,
        name: &'static str,
        value: &T,
    ) -> std::result::Result<(), ShapeError> {
        self.fields.push((name, value.serialize(ShapeSerializer)?));
        Ok(())
    }

    fn end(self) -> Result {
        Ok(Shape::Struct(self.fields))
    }
}

/// Collects `serialize_struct_variant`.
pub struct StructVariantRecorder {
    variant: &'static str,
    fields: Vec<(&'static str, Shape)>,
}

impl SerializeStructVariant for StructVariantRecorder {
    type Ok = Shape;
    type Error = ShapeError;

    fn serialize_field<T: Serialize + ?Sized>(
        &mut self,
        name: &'static str,
        value: &T,
    ) -> std::result::Result<(), ShapeError> {
        self.fields.push((name, value.serialize(ShapeSerializer)?));
        Ok(())
    }

    fn end(self) -> Result {
        Ok(Shape::StructVariant(self.variant, self.fields))
    }
}
