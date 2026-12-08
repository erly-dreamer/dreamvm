//! Eager typed render preparation; the companion's nested closures only read it.

use std::collections::HashSet;
use std::marker::PhantomData;

use crate::{
    Assigns, Field, ListVisitError, MapValueRef, Payload, ProjectionBudget, Value, ViewError,
};

/// The insertion context checked before prepared content is published.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContentContext {
    /// Ordinary HTML content, including complete SVG elements.
    Html,
    /// Content inside an SVG element, excluding integration points.
    Svg,
    /// Escaped scalar text only, such as SVG title and desc.
    TextOnly,
}

/// Compiled structural shape and typed slot projection.
pub struct Template<A: 'static> {
    /// Required outer insertion context, selected by the template macro.
    pub(crate) context: ContentContext,
    /// Static segments interleaved with assign slots and the stream ID, if any.
    pub(crate) statics: &'static [&'static str],
    /// Deterministic identity of the static shape and slot contexts.
    pub(crate) fingerprint: u64,
    /// True only for a checked single static element root.
    pub(crate) root: bool,
    pub(crate) stream_id_slot: Option<usize>,
    /// Slots with both owned-assign and scoped socket projection.
    pub(crate) slots: &'static [Slot<A>],
}

const fn const_str_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

impl<A: 'static> Template<A> {
    pub(crate) const fn require_stream_id(&self) -> usize {
        self.stream_id_slot
            .expect("a stream row root must declare id={@stream_dom_id}")
    }

    /// Construct a compiled template and check its slot layout at compile time.
    #[doc(hidden)]
    #[must_use]
    pub const fn __new(
        context: ContentContext,
        statics: &'static [&'static str],
        fingerprint: u64,
        root: bool,
        stream_id_slot: Option<usize>,
        slots: &'static [Slot<A>],
    ) -> Self {
        assert!(
            statics.len() == slots.len() + 1 + stream_id_slot.is_some() as usize,
            "template statics must surround every slot"
        );
        let mut i = 0;
        while i < slots.len() {
            if slots[i].stream.is_some() && !slots[i].in_stream_container {
                panic!(
                    "LiveStream slot must be placed inside an element with id and phx-update=\"stream\""
                );
            }
            if slots[i].stream.is_none() && slots[i].in_stream_container {
                panic!(
                    "only a LiveStream field may be placed inside a phx-update=\"stream\" container"
                );
            }
            let mut j = i + 1;
            while j < slots.len() {
                if slots[i].stream.is_some()
                    && slots[j].stream.is_some()
                    && const_str_eq(slots[i].field, slots[j].field)
                {
                    panic!(
                        "the same LiveStream field must not be placed more than once in a template"
                    );
                }
                j += 1;
            }
            i += 1;
        }
        Self {
            context,
            statics,
            fingerprint,
            root,
            stream_id_slot,
            slots,
        }
    }

    /// Compiled static HTML/SVG segments surrounding the slots.
    #[must_use]
    pub const fn statics(&self) -> &'static [&'static str] {
        self.statics
    }

    /// Deterministic identity of the static shape and slot contexts.
    #[must_use]
    pub const fn fingerprint(&self) -> u64 {
        self.fingerprint
    }

    /// True only for a checked single static element root.
    #[must_use]
    pub const fn root(&self) -> bool {
        self.root
    }

    /// Number of compiled dynamic slots.
    #[must_use]
    pub const fn slot_count(&self) -> usize {
        self.slots.len()
    }

    /// Compiled dynamic slots (internal macro/test inspection).
    #[doc(hidden)]
    #[must_use]
    pub const fn slots(&self) -> &'static [Slot<A>] {
        self.slots
    }

    /// Required outer insertion context.
    #[doc(hidden)]
    #[must_use]
    pub const fn context(&self) -> ContentContext {
        self.context
    }

    /// Eagerly prepare and serialize this compiled template (including nested [`Component`]s,
    /// `heex_svg!` subtrees, and [`KeyedRows`] comprehensions) into a complete escaped HTML/SVG
    /// string under `budget`.
    ///
    /// A [`LiveStream`] slot renders as empty content: its rows exist only in
    /// Phoenix's `@streams`, so the stream container is written without them.
    ///
    /// # Errors
    /// Returns [`ViewError::InvalidContext`], [`ViewError::LimitExceeded`], or [`ViewError::AllocationRefused`]
    /// if any slot or nested component exceeds `budget` or violates insertion context.
    pub fn render_html(&self, assigns: &A, budget: &ProjectionBudget) -> Result<String, ViewError> {
        let prepared = budget.with_ssr_static(true, || prepare(self, assigns, budget, true))?;
        let mut out = String::new();
        write_prepared_html(&prepared, &mut out, budget)?;
        Ok(out)
    }
}

fn write_prepared_html(
    prepared: &Prepared,
    out: &mut String,
    budget: &ProjectionBudget,
) -> Result<(), ViewError> {
    write_interleaved_html(prepared.statics, &prepared.dynamics, out, budget)
}

fn write_interleaved_html(
    statics: &[&str],
    dynamics: &[Dynamic],
    out: &mut String,
    budget: &ProjectionBudget,
) -> Result<(), ViewError> {
    if statics.len() != dynamics.len() + 1 {
        return Err(ViewError::InvalidContext);
    }
    for (idx, dyn_val) in dynamics.iter().enumerate() {
        append_checked_str(out, statics[idx])?;
        match &dyn_val.0 {
            DynamicValue::Unchanged | DynamicValue::Empty | DynamicValue::Stream(_) => {}
            DynamicValue::InlineAscii { buf, len } => {
                let s = core::str::from_utf8(&buf[..usize::from(*len)])
                    .map_err(|_| ViewError::ProjectionRefused)?;
                append_checked_str(out, s)?;
            }
            DynamicValue::Text(s) => {
                append_checked_str(out, s)?;
            }
            DynamicValue::Rendered(child) => {
                budget.nested(|| write_prepared_html(child, out, budget))?;
            }
            DynamicValue::Rows(rows) => {
                budget.nested(|| {
                    let row_static_bytes: usize = rows.statics.iter().map(|s| s.len()).sum();
                    for (_, _, row_dyns) in &rows.entries {
                        budget.bytes(row_static_bytes)?;
                        write_interleaved_html(rows.statics, row_dyns, out, budget)?;
                    }
                    Ok(())
                })?;
            }
            DynamicValue::StaticRows(rows) => {
                budget.nested(|| {
                    let row_static_bytes: usize = rows.statics.iter().map(|s| s.len()).sum();
                    for row_dyns in &rows.rows {
                        budget.bytes(row_static_bytes)?;
                        write_interleaved_html(rows.statics, row_dyns, out, budget)?;
                    }
                    Ok(())
                })?;
            }
        }
    }
    append_checked_str(out, statics[dynamics.len()])?;
    Ok(())
}

fn append_checked_str(out: &mut String, s: &str) -> Result<(), ViewError> {
    out.try_reserve(s.len())
        .map_err(|_| ViewError::AllocationRefused)?;
    out.push_str(s);
    Ok(())
}

/// One checked dynamic slot, constructed by `heex!` or `heex_svg!`.
pub struct Slot<A> {
    /// Its declared top-level assign dependency.
    pub field: &'static str,
    #[doc(hidden)]
    pub stream: Option<StreamSlot>,
    #[doc(hidden)]
    pub in_stream_container: bool,
    /// Prepare from already decoded typed component assigns.
    pub render: fn(&A, &ProjectionBudget) -> Result<Dynamic, ViewError>,
    /// Project only this field from the original socket.
    pub project: for<'a> fn(Payload<'a>, &ProjectionBudget) -> Result<Dynamic, ViewError>,
}

/// Opaque prepared output. Only contextual encoders can construct text,
/// so a callback cannot mark an arbitrary String as trusted HTML.
#[derive(Debug)]
pub struct Dynamic(pub(crate) DynamicValue);

impl Dynamic {
    /// Borrow encoded text or a complete encoded attribute for inspection.
    #[must_use]
    pub fn as_text(&self) -> Option<&str> {
        match &self.0 {
            DynamicValue::Text(text) => Some(text),
            DynamicValue::InlineAscii { buf, len } => {
                core::str::from_utf8(&buf[..usize::from(*len)]).ok()
            }
            _ => None,
        }
    }

    /// Consume encoded text for a scalar-only adapter; structural values are not strings.
    #[must_use]
    pub fn into_text(self) -> Option<String> {
        match self.0 {
            DynamicValue::Text(text) => Some(text),
            DynamicValue::InlineAscii { buf, len } => {
                core::str::from_utf8(&buf[..usize::from(len)])
                    .ok()
                    .map(str::to_owned)
            }
            _ => None,
        }
    }

    /// Whether this result explicitly clears optional content.
    #[must_use]
    pub fn is_empty_content(&self) -> bool {
        matches!(self.0, DynamicValue::Empty)
    }

    /// Whether actual tracked rendering can reuse the previous slot.
    #[must_use]
    pub fn is_unchanged(&self) -> bool {
        matches!(self.0, DynamicValue::Unchanged)
    }

    pub(crate) fn text(value: String) -> Self {
        Self(DynamicValue::Text(value))
    }
    pub(crate) fn inline_ascii(bytes: &[u8]) -> Self {
        // Internal invariant: callers only pass fixed spellings or bounded
        // integer/float text, so an oversized slice is a bug and fails loudly
        // (the slice index panics) instead of silently truncating output.
        debug_assert!(bytes.len() <= 23);
        let mut buf = [0u8; 23];
        buf[..bytes.len()].copy_from_slice(bytes);
        Self(DynamicValue::InlineAscii {
            buf,
            len: bytes.len() as u8,
        })
    }
    pub(crate) fn empty() -> Self {
        Self(DynamicValue::Empty)
    }
    pub(crate) fn unchanged() -> Self {
        Self(DynamicValue::Unchanged)
    }
    fn rendered(value: Prepared) -> Self {
        Self(DynamicValue::Rendered(value))
    }
    fn rows(value: PreparedRows) -> Self {
        Self(DynamicValue::Rows(value))
    }
    fn static_rows(value: PreparedStaticRows) -> Self {
        Self(DynamicValue::StaticRows(value))
    }
}

/// Typed handle identifying a declared [`LiveStream`] field.
///
/// Generated by `#[derive(Assigns)]` for each `LiveStream<R>` field. Use
/// this key with `ViewEffects::stream`, `ViewReady::stream`, and their
/// siblings to bind stream operations to their declared field at compile time.
pub struct StreamKey<R> {
    name: &'static str,
    _row: PhantomData<fn() -> R>,
}

impl<R> Copy for StreamKey<R> {}

impl<R> Clone for StreamKey<R> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<R> StreamKey<R> {
    /// Create a stream key for the given field name.
    #[doc(hidden)]
    #[must_use]
    pub const fn new(name: &'static str) -> Self {
        Self {
            name,
            _row: PhantomData,
        }
    }

    /// The stream's field name as declared in the assigns struct.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        self.name
    }
}

impl<R> std::fmt::Debug for StreamKey<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("StreamKey").field(&self.name).finish()
    }
}

/// A Phoenix LiveView stream placed in a view template.
///
/// Declare one as an assigns field and place it as the only content of a
/// container with `phx-update="stream"` and an `id`. The field name is the
/// stream name, the `items` in Phoenix's `@streams.items`:
///
/// ```
/// use dreamvm_liveview::{Assigns, LiveStream, StreamRow, Template, heex};
///
/// #[derive(Assigns)]
/// struct Message {
///     body: String,
/// }
/// impl StreamRow for Message {
///     const TEMPLATE: &'static Template<Self> =
///         heex!(Message, "<li id={@stream_dom_id}>{@body}</li>");
/// }
///
/// #[derive(Assigns)]
/// struct Chat {
///     messages: LiveStream<Message>,
/// }
/// let template = heex!(Chat, r#"<ul id="messages" phx-update="stream">{@messages}</ul>"#);
/// ```
///
/// Rows are queued with [`ViewReady::stream`](crate::ViewReady::stream) and
/// its siblings, which render each row through `R`'s template once, when it is
/// queued. Phoenix keeps the queued rows only until they are sent, so neither
/// the socket nor the typed assigns retain them; the field itself holds no
/// data and is stored as `nil`. An unchanged stream costs nothing to
/// re-render.
///
/// A stream renders only from its LiveView's own template: inside a
/// [`Component`] or [`KeyedRows`] row it fails with
/// [`ViewError::InvalidContext`], and [`Template::render_html`] writes the
/// container empty.
pub struct LiveStream<R>(PhantomData<fn() -> R>);

impl<R> LiveStream<R> {
    /// The stream slot marker.
    #[must_use]
    pub const fn new() -> Self {
        Self(PhantomData)
    }
}

impl<R> Default for LiveStream<R> {
    fn default() -> Self {
        Self::new()
    }
}

impl<R> Clone for LiveStream<R> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<R> Copy for LiveStream<R> {}

impl<R> PartialEq for LiveStream<R> {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl<R> Eq for LiveStream<R> {}

impl<R> std::fmt::Debug for LiveStream<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LiveStream")
    }
}

impl<R> Field for LiveStream<R> {
    fn read(v: MapValueRef<'_>, b: &ProjectionBudget) -> Result<Self, ViewError> {
        b.nodes(1)?;
        if v.as_atom()?.is_some_and(|a| a.as_str() == "nil") {
            Ok(Self::new())
        } else {
            Err(ViewError::InvalidField)
        }
    }
    fn write(&self, b: &ProjectionBudget) -> Result<Value, ViewError> {
        b.nodes(1)?;
        Ok(Value::Nil)
    }
    fn missing() -> Result<Self, ViewError> {
        Ok(Self::new())
    }
}

impl<R: StreamRow> RenderField for LiveStream<R> {
    const STREAM_ROWS: Option<StreamRows> = Some({
        let template = R::TEMPLATE;
        StreamRows {
            context: template.context,
            statics: template.statics,
            fingerprint: template.fingerprint,
            id_slot: template.require_stream_id(),
        }
    });

    fn render(&self, _: &ProjectionBudget) -> Result<Dynamic, ViewError> {
        Err(ViewError::InvalidContext)
    }
}

/// A streamed row template's checked layout.
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct StreamRows {
    context: ContentContext,
    statics: &'static [&'static str],
    fingerprint: u64,
    id_slot: usize,
}

/// A [`LiveStream`] slot's insertion context and erased row template.
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct StreamSlot {
    context: ContentContext,
    rows: StreamRows,
}

impl StreamSlot {
    pub(crate) fn prepare(
        self,
        name: &'static str,
        b: &ProjectionBudget,
    ) -> Result<Dynamic, ViewError> {
        if self.context == ContentContext::TextOnly || self.rows.context != self.context {
            return Err(ViewError::InvalidContext);
        }
        b.nested(|| {
            metadata(self.rows.statics, b)?;
            b.nodes(1)?;
            b.bytes(name.len())?;
            Ok(Dynamic(DynamicValue::Stream(PreparedStream {
                name,
                statics: self.rows.statics,
                fingerprint: self.rows.fingerprint,
                id_slot: self.rows.id_slot,
            })))
        })
    }
}

/// Select a content slot's stream metadata from its field type.
#[doc(hidden)]
#[must_use]
pub const fn stream_slot<A, F: RenderField>(
    _selector: fn(&A) -> &F,
    context: ContentContext,
) -> Option<StreamSlot> {
    match F::STREAM_ROWS {
        Some(rows) => Some(StreamSlot { context, rows }),
        None => None,
    }
}

#[inline]
pub(crate) fn format_i64_ascii(n: i64) -> ([u8; 23], usize) {
    let mut buf = [0u8; 23];
    if n == 0 {
        buf[0] = b'0';
        return (buf, 1);
    }
    let neg = n < 0;
    let mut mag = n.unsigned_abs();
    let mut tmp = [0u8; 20];
    let mut idx = 20usize;
    while mag != 0 {
        idx -= 1;
        tmp[idx] = b'0' + (mag % 10) as u8;
        mag /= 10;
    }
    let digits = &tmp[idx..];
    let mut len = 0usize;
    if neg {
        buf[0] = b'-';
        len = 1;
    }
    buf[len..len + digits.len()].copy_from_slice(digits);
    len += digits.len();
    (buf, len)
}

#[inline]
pub(crate) fn format_u64_ascii(mut mag: u64) -> ([u8; 23], usize) {
    let mut buf = [0u8; 23];
    if mag == 0 {
        buf[0] = b'0';
        return (buf, 1);
    }
    let mut tmp = [0u8; 20];
    let mut idx = 20usize;
    while mag != 0 {
        idx -= 1;
        tmp[idx] = b'0' + (mag % 10) as u8;
        mag /= 10;
    }
    let digits = &tmp[idx..];
    buf[..digits.len()].copy_from_slice(digits);
    (buf, digits.len())
}

/// Bounded prepared dynamic; no variant permits unescaped user markup.
#[derive(Debug)]
pub(crate) enum DynamicValue {
    /// Reuse the previous slot, only under actual tracking.
    Unchanged,
    /// Clear a previous optional child.
    Empty,
    /// Stack-allocated ASCII text (`<= 23` bytes: integers, booleans, boolean attributes).
    InlineAscii { buf: [u8; 23], len: u8 },
    /// Escaped text or a completely encoded contextual attribute.
    Text(String),
    /// Stateless child, with every dynamic already prepared.
    Rendered(Prepared),
    /// Actual Phoenix keyed-comprehension input (connected diff-tracking path).
    Rows(PreparedRows),
    /// Static SSR comprehension input without diff-baseline key/snapshot clones.
    StaticRows(PreparedStaticRows),
    /// A stream whose pending rows Phoenix renders from `@streams`.
    Stream(PreparedStream),
}

/// Immutable static metadata and complete prepared dynamics.
#[derive(Debug)]
pub(crate) struct Prepared {
    /// Required insertion context, retained through custom field forwarding.
    pub context: ContentContext,
    /// Compiled static segments.
    pub statics: &'static [&'static str],
    /// Static template shape identity.
    pub fingerprint: u64,
    /// Checked single-root status.
    pub root: bool,
    /// Fully prepared dynamic values.
    pub dynamics: Vec<Dynamic>,
}

/// One bounded comprehension, sharing row statics once.
#[derive(Debug)]
pub(crate) struct PreparedRows {
    /// Required insertion context, including when the collection is empty.
    pub context: ContentContext,
    /// Row static segments.
    pub statics: &'static [&'static str],
    /// Row template identity.
    pub fingerprint: u64,
    /// Row keys, comparison snapshots and complete dynamics.
    pub entries: Vec<(RowKey, Value, Vec<Dynamic>)>,
}

/// One bounded static SSR comprehension without cloned keys or diff snapshots.
#[derive(Debug)]
pub(crate) struct PreparedStaticRows {
    /// Required insertion context, including when the collection is empty.
    pub context: ContentContext,
    /// Row static segments.
    pub statics: &'static [&'static str],
    /// Row template identity.
    pub fingerprint: u64,
    /// Prepared row dynamics in collection order.
    pub rows: Vec<Vec<Dynamic>>,
}

/// A [`LiveStream`] slot: Phoenix supplies the rows, Rust the row template.
#[derive(Debug)]
pub(crate) struct PreparedStream {
    /// Stream name, the atom key in Phoenix's `@streams`.
    pub name: &'static str,
    /// Row static segments.
    pub statics: &'static [&'static str],
    /// Row template identity, also carried by every queued row.
    pub fingerprint: u64,
    /// Position of the root ID among the prepared assign dynamics.
    pub id_slot: usize,
}

/// Assigns for a stream row with a single element root and `id={@stream_dom_id}`.
///
/// The adapter fills the root ID from the stream operation's DOM ID.
pub trait StreamRow: Assigns {
    /// The compiled template for each row in the stream.
    const TEMPLATE: &'static Template<Self>;
}

/// A stateless component's assign type selects its immutable compiled template.
pub trait ComponentAssigns: Assigns {
    /// The typed template for this component.
    fn template() -> &'static Template<Self>;
}

/// Typed stateless child assigns. The socket retains its ordinary term record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Component<A>(pub A);

impl<A> Component<A> {
    /// Wrap typed child assigns.
    pub fn new(assigns: A) -> Self {
        Self(assigns)
    }
}

impl<A: Assigns> Field for Component<A> {
    fn read(v: MapValueRef<'_>, b: &ProjectionBudget) -> Result<Self, ViewError> {
        A::read(v, b).map(Self)
    }
    fn write(&self, b: &ProjectionBudget) -> Result<Value, ViewError> {
        self.0.write(b)
    }
}

/// Stable typed row identity. Integer and textual keys remain distinct.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RowKey {
    /// Exact integer identity.
    Integer(i64),
    /// UTF-8 identity.
    Text(String),
}

impl From<i64> for RowKey {
    fn from(v: i64) -> Self {
        Self::Integer(v)
    }
}
impl From<String> for RowKey {
    fn from(v: String) -> Self {
        Self::Text(v)
    }
}
impl From<&str> for RowKey {
    fn from(v: &str) -> Self {
        Self::Text(v.into())
    }
}

impl Field for RowKey {
    fn read(v: MapValueRef<'_>, b: &ProjectionBudget) -> Result<Self, ViewError> {
        if let Some(n) = v.as_i64()? {
            b.nodes(1)?;
            Ok(Self::Integer(n))
        } else {
            String::read(v, b).map(Self::Text)
        }
    }
    fn write(&self, b: &ProjectionBudget) -> Result<Value, ViewError> {
        match self {
            Self::Integer(v) => v.write(b),
            Self::Text(v) => v.write(b),
        }
    }
}

/// Ordered checked row collection. Construct with `new` to reject duplicate keys.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyedRows<A> {
    rows: Vec<(RowKey, A)>,
}

impl<A> KeyedRows<A> {
    /// Validate row count and unique keys before exposing the collection.
    ///
    /// The constructor ceiling is the default [`crate::Limits::rows`] cap
    /// (1024); a scoped reader instead uses the lower of its phase cap and
    /// that default.
    ///
    /// # Errors
    /// Returns [`ViewError::DuplicateKey`] for repeated row identity, [`ViewError::LimitExceeded`]
    /// past that ceiling, or [`ViewError::AllocationRefused`].
    pub fn new(rows: Vec<(RowKey, A)>) -> Result<Self, ViewError> {
        if rows.len() > crate::Limits::default().rows {
            return Err(ViewError::LimitExceeded);
        }
        let mut seen = HashSet::new();
        seen.try_reserve(rows.len())
            .map_err(|_| ViewError::AllocationRefused)?;
        for (key, _) in &rows {
            if !seen.insert(key) {
                return Err(ViewError::DuplicateKey);
            }
        }
        Ok(Self { rows })
    }

    /// Empty collection, which clears any previously rendered rows.
    #[must_use]
    pub fn empty() -> Self {
        Self { rows: Vec::new() }
    }

    /// Borrow rows in their supplied order.
    #[must_use]
    pub fn rows(&self) -> &[(RowKey, A)] {
        &self.rows
    }
}

impl<A: Assigns> Field for KeyedRows<A> {
    fn read(v: MapValueRef<'_>, b: &ProjectionBudget) -> Result<Self, ViewError> {
        b.nested(|| {
            let max_rows = b.row_limit().min(crate::Limits::default().rows);
            let mut rows = Vec::new();
            v.try_for_each_list(max_rows, |_, row| {
                b.nodes(1)?; // list cell, independent of logical container depth
                b.nested(|| {
                    if row.tuple_arity()? != Some(2) {
                        return Err(ViewError::InvalidField);
                    }
                    let key = row
                        .with_tuple_element(0, |v| RowKey::read(v, b))?
                        .ok_or(ViewError::InvalidField)??;
                    let fields = row
                        .with_tuple_element(1, |v| A::read(v, b))?
                        .ok_or(ViewError::InvalidField)??;
                    rows.try_reserve(1)
                        .map_err(|_| ViewError::AllocationRefused)?;
                    rows.push((key, fields));
                    Ok(())
                })
            })
            .map_err(|error| match error {
                ListVisitError::Visitor(e) => e,
                ListVisitError::Limit => ViewError::LimitExceeded,
                ListVisitError::Projection => ViewError::ProjectionRefused,
                ListVisitError::NotProperList => ViewError::InvalidField,
            })?;
            Self::new(rows)
        })
    }

    fn write(&self, b: &ProjectionBudget) -> Result<Value, ViewError> {
        b.nested(|| {
            if self.rows.len() > b.row_limit() {
                return Err(ViewError::LimitExceeded);
            }
            let mut values = Vec::new();
            values
                .try_reserve(self.rows.len())
                .map_err(|_| ViewError::AllocationRefused)?;
            for (key, row) in &self.rows {
                b.nodes(1)?;
                values.push(b.nested(|| Ok(Value::Tuple(vec![key.write(b)?, row.write(b)?])))?);
            }
            Ok(Value::List(values))
        })
    }
}

/// Renderable text or structural field. Templates choose this typed boundary.
pub trait RenderField: Field {
    /// Row template when this field is a [`LiveStream`].
    #[doc(hidden)]
    const STREAM_ROWS: Option<StreamRows> = None;

    /// Prepare dynamic output with the existing ledger, without authorizing insertion.
    /// Use [`render_content`] to check the parent's insertion context.
    ///
    /// # Errors
    /// Returns the typed field, projection or admission failure before publishing any prepared tree.
    fn render(&self, budget: &ProjectionBudget) -> Result<Dynamic, ViewError>;
}

impl RenderField for String {
    fn render(&self, b: &ProjectionBudget) -> Result<Dynamic, ViewError> {
        crate::html::escape_bounded(self, b).map(Dynamic::text)
    }
}

fn render_signed_i64(n: i64, b: &ProjectionBudget) -> Result<Dynamic, ViewError> {
    let (buf, len) = format_i64_ascii(n);
    b.nodes(1)?;
    if len > b.limits.binary_bytes {
        return Err(ViewError::LimitExceeded);
    }
    b.bytes(len)?;
    Ok(Dynamic(DynamicValue::InlineAscii {
        buf,
        len: len as u8,
    }))
}

fn render_unsigned_u64(n: u64, b: &ProjectionBudget) -> Result<Dynamic, ViewError> {
    let (buf, len) = format_u64_ascii(n);
    b.nodes(1)?;
    if len > b.limits.binary_bytes {
        return Err(ViewError::LimitExceeded);
    }
    b.bytes(len)?;
    Ok(Dynamic(DynamicValue::InlineAscii {
        buf,
        len: len as u8,
    }))
}

macro_rules! impl_signed_render_field {
    ($($ty:ty),* $(,)?) => {
        $(
            impl RenderField for $ty {
                fn render(&self, b: &ProjectionBudget) -> Result<Dynamic, ViewError> {
                    let n = i64::try_from(*self).map_err(|_| ViewError::InvalidField)?;
                    render_signed_i64(n, b)
                }
            }
        )*
    };
}

macro_rules! impl_unsigned_render_field {
    ($($ty:ty),* $(,)?) => {
        $(
            impl RenderField for $ty {
                fn render(&self, b: &ProjectionBudget) -> Result<Dynamic, ViewError> {
                    let n = u64::try_from(*self).map_err(|_| ViewError::InvalidField)?;
                    render_unsigned_u64(n, b)
                }
            }
        )*
    };
}

impl_signed_render_field!(i8, i16, i32, i64, isize);
impl_unsigned_render_field!(u8, u16, u32, u64, usize);

impl RenderField for f64 {
    fn render(&self, b: &ProjectionBudget) -> Result<Dynamic, ViewError> {
        if !self.is_finite() {
            return Err(ViewError::InvalidField);
        }
        let text = self.to_string();
        b.nodes(1)?;
        if text.len() > b.limits.binary_bytes {
            return Err(ViewError::LimitExceeded);
        }
        b.bytes(text.len())?;
        if text.len() <= 23 {
            Ok(Dynamic::inline_ascii(text.as_bytes()))
        } else {
            Ok(Dynamic::text(text))
        }
    }
}

impl RenderField for bool {
    fn render(&self, b: &ProjectionBudget) -> Result<Dynamic, ViewError> {
        let s: &[u8] = if *self { b"true" } else { b"false" };
        b.nodes(1)?;
        if s.len() > b.limits.binary_bytes {
            return Err(ViewError::LimitExceeded);
        }
        b.bytes(s.len())?;
        Ok(Dynamic::inline_ascii(s))
    }
}
impl<A: ComponentAssigns> RenderField for Component<A> {
    fn render(&self, b: &ProjectionBudget) -> Result<Dynamic, ViewError> {
        prepare(A::template(), &self.0, b, false).map(Dynamic::rendered)
    }
}
impl<T: RenderField> RenderField for Option<T> {
    fn render(&self, b: &ProjectionBudget) -> Result<Dynamic, ViewError> {
        match self {
            Some(v) => v.render(b),
            None => {
                b.nodes(1)?;
                Ok(Dynamic::empty())
            }
        }
    }
}
impl<A: ComponentAssigns> RenderField for KeyedRows<A> {
    fn render(&self, b: &ProjectionBudget) -> Result<Dynamic, ViewError> {
        b.nested(|| {
            if self.rows.len() > b.row_limit() {
                return Err(ViewError::LimitExceeded);
            }
            let template = A::template();
            if template.statics.len() != template.slots.len() + 1 {
                return Err(ViewError::InvalidContext);
            }
            metadata(template.statics, b)?;
            if b.is_ssr_static() {
                let mut rows = Vec::new();
                rows.try_reserve(self.rows.len())
                    .map_err(|_| ViewError::AllocationRefused)?;
                for (key, row) in &self.rows {
                    b.nodes(5)?;
                    if let RowKey::Text(text) = key {
                        if text.len() > b.limits.binary_bytes {
                            return Err(ViewError::LimitExceeded);
                        }
                        b.bytes(text.len())?;
                    }
                    let dynamics = prepare_dynamics(template, row, b, false)?;
                    rows.push(dynamics);
                }
                return Ok(Dynamic::static_rows(PreparedStaticRows {
                    context: template.context,
                    statics: template.statics,
                    fingerprint: template.fingerprint,
                    rows,
                }));
            }
            let mut entries = Vec::new();
            entries
                .try_reserve(self.rows.len())
                .map_err(|_| ViewError::AllocationRefused)?;
            for (key, row) in &self.rows {
                b.nodes(5)?;
                if let RowKey::Text(text) = key {
                    if text.len() > b.limits.binary_bytes {
                        return Err(ViewError::LimitExceeded);
                    }
                    b.bytes(text.len())?;
                }
                let snapshot = row.write(b)?;
                let dynamics = prepare_dynamics(template, row, b, false)?;
                entries.push((key.clone(), snapshot, dynamics));
            }
            Ok(Dynamic::rows(PreparedRows {
                context: template.context,
                statics: template.statics,
                fingerprint: template.fingerprint,
                entries,
            }))
        })
    }
}

pub(crate) fn metadata(statics: &[&str], b: &ProjectionBudget) -> Result<(), ViewError> {
    b.nodes(statics.len() + 4)?;
    for text in statics {
        if text.len() > b.limits.binary_bytes {
            return Err(ViewError::LimitExceeded);
        }
        b.bytes(text.len())?;
    }
    Ok(())
}

fn prepare<A>(
    template: &Template<A>,
    a: &A,
    b: &ProjectionBudget,
    view_root: bool,
) -> Result<Prepared, ViewError> {
    if template.statics.len() != template.slots.len() + 1 {
        return Err(ViewError::InvalidContext);
    }
    b.nested(|| {
        metadata(template.statics, b)?;
        Ok(Prepared {
            context: template.context,
            statics: template.statics,
            fingerprint: template.fingerprint,
            root: template.root,
            dynamics: prepare_dynamics(template, a, b, view_root)?,
        })
    })
}

pub(crate) fn prepare_dynamics<A>(
    template: &Template<A>,
    a: &A,
    b: &ProjectionBudget,
    view_root: bool,
) -> Result<Vec<Dynamic>, ViewError> {
    b.nodes(template.slots.len())?;
    let mut result = Vec::new();
    result
        .try_reserve(template.slots.len())
        .map_err(|_| ViewError::AllocationRefused)?;
    for slot in template.slots {
        result.push(match (view_root, slot.stream) {
            (true, Some(stream)) => {
                if stream.context == ContentContext::TextOnly
                    || stream.rows.context != stream.context
                {
                    return Err(ViewError::InvalidContext);
                }
                b.nodes(1)?;
                Dynamic::empty()
            }
            _ => (slot.render)(a, b)?,
        });
    }
    Ok(result)
}

/// Prepare a field for ordinary HTML content.
///
/// Charge already prepared dynamics again for publication in another phase.
pub(crate) fn admit_dynamics(dynamics: &[Dynamic], b: &ProjectionBudget) -> Result<(), ViewError> {
    for dynamic in dynamics {
        b.nodes(1)?;
        match &dynamic.0 {
            DynamicValue::Unchanged | DynamicValue::Empty => b.nodes(1)?,
            DynamicValue::InlineAscii { len, .. } => {
                b.nodes(1)?;
                b.bytes(usize::from(*len))?;
            }
            DynamicValue::Text(text) => {
                b.nodes(1)?;
                crate::dispatch::admit_text(text, b)?;
            }
            DynamicValue::Rendered(child) => b.nested(|| {
                metadata(child.statics, b)?;
                admit_dynamics(&child.dynamics, b)
            })?,
            DynamicValue::Rows(rows) => b.nested(|| {
                metadata(rows.statics, b)?;
                for (key, snapshot, dynamics) in &rows.entries {
                    b.nodes(5)?;
                    if let RowKey::Text(text) = key {
                        crate::dispatch::admit_text(text, b)?;
                    }
                    crate::dispatch::admit_value(snapshot, b)?;
                    admit_dynamics(dynamics, b)?;
                }
                Ok(())
            })?,
            DynamicValue::StaticRows(rows) => b.nested(|| {
                metadata(rows.statics, b)?;
                for dynamics in &rows.rows {
                    b.nodes(5)?;
                    admit_dynamics(dynamics, b)?;
                }
                Ok(())
            })?,
            DynamicValue::Stream(stream) => b.nested(|| {
                metadata(stream.statics, b)?;
                b.nodes(1)?;
                b.bytes(stream.name.len())
            })?,
        }
    }
    Ok(())
}

/// # Errors
/// Returns [`ViewError::InvalidContext`] for SVG fragments, or the field's render/admission error.
#[doc(hidden)]
pub fn render_text<T: RenderField>(value: &T, b: &ProjectionBudget) -> Result<Dynamic, ViewError> {
    render_content(value, ContentContext::Html, b)
}

/// Prepare and validate content for its compiled insertion context.
///
/// Escaped scalar text and absent options are valid in every context. Structural
/// children must match Html or Svg; TextOnly rejects even empty structural rows.
/// The check inspects opaque prepared metadata, including custom RenderField
/// forwarding. Direct `RenderField::render` prepares a value without authorizing
/// its insertion.
///
/// # Errors
/// Returns [`ViewError::InvalidContext`] on structural mismatch, or the field's render/admission error.
#[doc(hidden)]
pub fn render_content<T: RenderField>(
    value: &T,
    context: ContentContext,
    b: &ProjectionBudget,
) -> Result<Dynamic, ViewError> {
    let dynamic = value.render(b)?;
    let actual = match &dynamic.0 {
        DynamicValue::Rendered(prepared) => Some(prepared.context),
        DynamicValue::Rows(prepared) => Some(prepared.context),
        DynamicValue::StaticRows(prepared) => Some(prepared.context),
        _ => None,
    };
    if actual.is_some_and(|actual| context == ContentContext::TextOnly || actual != context) {
        Err(ViewError::InvalidContext)
    } else {
        Ok(dynamic)
    }
}

/// Infer a field's type from the compiler-checked selector, then project only it.
///
/// # Errors
/// Returns a missing/incompatible field, source failure, or shared projection/render admission error.
#[doc(hidden)]
pub fn project_slot<A, F: Field>(
    payload: Payload<'_>,
    key: &'static str,
    _selector: fn(&A) -> &F,
    render: fn(&F, &ProjectionBudget) -> Result<Dynamic, ViewError>,
    b: &ProjectionBudget,
) -> Result<Dynamic, ViewError> {
    let field = payload.assign_with_budget::<F>(key, b)?;
    render(&field, b)
}
