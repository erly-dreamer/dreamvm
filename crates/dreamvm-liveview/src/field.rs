//! Bounded typed values projected from the original socket terms.

use crate::{MapValueRef, ProjectionBudget, ViewError};
use dreamvm_native::prelude::atom;

/// Owned, bounded callback output. Raw HTML is never a value variant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    /// Exact signed integer.
    Integer(i64),
    /// UTF-8 bytes.
    Text(String),
    /// Canonical true/false atom.
    Bool(bool),
    /// Compile-time protocol tag, never a user-supplied atom name.
    Atom(&'static str),
    /// Elixir nil, distinct from an empty proper list.
    Nil,
    /// Compile-time atom-keyed record fields.
    Record(Vec<(&'static str, Value)>),
    /// Finite protocol tuple.
    Tuple(Vec<Value>),
    /// Bounded proper list.
    List(Vec<Value>),
}

impl From<i64> for Value {
    fn from(v: i64) -> Self {
        Self::Integer(v)
    }
}
impl From<String> for Value {
    fn from(v: String) -> Self {
        Self::Text(v)
    }
}
impl From<&str> for Value {
    fn from(v: &str) -> Self {
        Self::Text(v.into())
    }
}
impl From<bool> for Value {
    fn from(v: bool) -> Self {
        Self::Bool(v)
    }
}

/// One scoped typed field. Nested readers and writers share their phase ledger.
pub trait Field: Sized {
    /// Project from the original immutable source without retaining its loan.
    ///
    /// # Errors
    /// Returns [`ViewError::InvalidField`] for incompatible shape, [`ViewError::LimitExceeded`] for admission refusal,
    /// [`ViewError::AllocationRefused`] for reservation failure, or [`ViewError::ProjectionRefused`] for invalid source.
    fn read(value: MapValueRef<'_>, budget: &ProjectionBudget) -> Result<Self, ViewError>;

    /// Validate and encode a callback-owned field before publishing it.
    ///
    /// # Errors
    /// Returns a field or admission error before output publication; implementations must charge the shared budget before allocating encoded copies.
    fn write(&self, budget: &ProjectionBudget) -> Result<Value, ViewError>;

    /// Missing record fields are invalid, except for optional fields.
    ///
    /// # Errors
    /// Returns [`ViewError::InvalidField`] unless the field explicitly supports absence.
    fn missing() -> Result<Self, ViewError> {
        Err(ViewError::InvalidField)
    }
}

impl Field for i64 {
    fn read(v: MapValueRef<'_>, b: &ProjectionBudget) -> Result<Self, ViewError> {
        b.nodes(1)?;
        v.as_i64()?.ok_or(ViewError::InvalidField)
    }
    fn write(&self, b: &ProjectionBudget) -> Result<Value, ViewError> {
        b.nodes(1)?;
        Ok(Value::Integer(*self))
    }
}

impl Field for String {
    fn read(v: MapValueRef<'_>, b: &ProjectionBudget) -> Result<Self, ViewError> {
        b.nodes(1)?;
        v.with_binary_bytes_bounded(b.limits.binary_bytes.min(b.remaining_bytes()), |bytes| {
            b.bytes(bytes.len())?;
            let text = std::str::from_utf8(bytes).map_err(|_| ViewError::InvalidField)?;
            let mut result = String::new();
            result
                .try_reserve(text.len())
                .map_err(|_| ViewError::AllocationRefused)?;
            result.push_str(text);
            Ok(result)
        })?
        .ok_or(ViewError::InvalidField)?
    }
    fn write(&self, b: &ProjectionBudget) -> Result<Value, ViewError> {
        b.nodes(1)?;
        if self.len() > b.limits.binary_bytes {
            return Err(ViewError::LimitExceeded);
        }
        b.bytes(self.len())?;
        Ok(Value::Text(self.clone()))
    }
}

impl Field for bool {
    fn read(v: MapValueRef<'_>, b: &ProjectionBudget) -> Result<Self, ViewError> {
        b.nodes(1)?;
        match v.as_atom()?.as_ref().map(|a| a.as_str()) {
            Some("true") => Ok(true),
            Some("false") => Ok(false),
            _ => Err(ViewError::InvalidField),
        }
    }
    fn write(&self, b: &ProjectionBudget) -> Result<Value, ViewError> {
        b.nodes(1)?;
        Ok(Value::Bool(*self))
    }
}

impl<T: Field> Field for Option<T> {
    fn read(v: MapValueRef<'_>, b: &ProjectionBudget) -> Result<Self, ViewError> {
        if v.as_atom()?.is_some_and(|a| a.as_str() == "nil") {
            b.nodes(1)?;
            Ok(None)
        } else {
            T::read(v, b).map(Some)
        }
    }
    fn write(&self, b: &ProjectionBudget) -> Result<Value, ViewError> {
        match self {
            Some(v) => v.write(b),
            None => {
                b.nodes(1)?;
                Ok(Value::Nil)
            }
        }
    }
    fn missing() -> Result<Self, ViewError> {
        Ok(None)
    }
}

/// Read a declared atom-keyed child, admitting its actual lookup cohort.
///
/// # Errors
/// Returns the selected field error, a typed work limit, or a source projection failure.
pub fn read_atom_field<T: Field>(
    v: &MapValueRef<'_>,
    key: &'static str,
    b: &ProjectionBudget,
) -> Result<T, ViewError> {
    b.nodes(1)?;
    v.with_atom_map_value_budgeted(&atom(key), &b.lookups, |v| T::read(v, b))?
        .unwrap_or_else(T::missing)
}

/// Read a declared nested field using its exact atom or binary schema name.
///
/// Mixed key spellings for different fields are accepted. Both spellings of the
/// same field are ambiguous, even for equal values or optional nil. Each lookup
/// shares the phase's candidate ledger; at most one value is decoded. Only the
/// compile-time schema name is used for atom lookup, never an input key.
///
/// # Errors
/// Returns [`ViewError::InvalidField`] for duplicate aliases, the selected field/missing error,
/// or the existing lookup/admission error, which can precede alias classification.
pub fn read_named_field<T: Field>(
    v: &MapValueRef<'_>,
    key: &'static str,
    b: &ProjectionBudget,
) -> Result<T, ViewError> {
    b.nodes(1)?;
    let native = v
        .with_atom_map_value_budgeted(&atom(key), &b.lookups, |v| T::read(v, b))?
        .transpose()?;
    let browser = v
        .with_binary_map_value_budgeted(key.as_bytes(), &b.lookups, |v| {
            if native.is_some() {
                Err(ViewError::InvalidField)
            } else {
                T::read(v, b)
            }
        })?
        .transpose()?;
    native.or(browser).map_or_else(T::missing, Ok)
}

/// Encode one declared record key and value, including key metadata admission.
///
/// # Errors
/// Returns a metadata admission failure or the field writer error.
pub fn write_named_field<T: Field>(
    key: &'static str,
    v: &T,
    b: &ProjectionBudget,
) -> Result<(&'static str, Value), ViewError> {
    b.nodes(1)?;
    b.bytes(key.len())?;
    Ok((key, v.write(b)?))
}

/// Read an atom or the first atom element of a tagged tuple.
///
/// # Errors
/// Returns [`ViewError::UnknownEvent`] for an unrecognized tag shape, or a typed admission/source failure.
pub fn enum_tag(v: &MapValueRef<'_>, b: &ProjectionBudget) -> Result<String, ViewError> {
    b.nodes(1)?;
    if let Some(tag) = v.as_atom()? {
        b.bytes(tag.as_str().len())?;
        return Ok(tag.as_str().into());
    }
    if v.tuple_arity()?.is_none_or(|n| n == 0) {
        return Err(ViewError::UnknownEvent);
    }
    v.with_tuple_element(0, |tag| {
        let tag = tag.as_atom()?.ok_or(ViewError::UnknownEvent)?;
        b.bytes(tag.as_str().len())?;
        Ok(tag.as_str().into())
    })?
    .ok_or(ViewError::InvalidField)?
}

/// Validate a recognized named variant, including an empty record variant.
///
/// # Errors
/// Returns [`ViewError::InvalidField`] unless the recognized variant is exactly a tag/record pair.
pub fn enum_record(v: &MapValueRef<'_>, _b: &ProjectionBudget) -> Result<(), ViewError> {
    if v.tuple_arity()? != Some(2) {
        return Err(ViewError::InvalidField);
    }
    let is_record = v
        .with_tuple_element(1, |record| record.is_map())?
        .ok_or(ViewError::InvalidField)??;
    if is_record {
        Ok(())
    } else {
        Err(ViewError::InvalidField)
    }
}

/// Read a declared field from the record in `{tag, record}`.
///
/// # Errors
/// Returns a tuple/source failure, missing-field error, or the selected field error.
pub fn enum_field<T: Field>(
    v: &MapValueRef<'_>,
    key: &'static str,
    b: &ProjectionBudget,
) -> Result<T, ViewError> {
    v.with_tuple_element(1, |record| read_atom_field(&record, key, b))?
        .ok_or(ViewError::InvalidField)?
}
