//! ETS error types.
//!
//! OTP's ETS raises `error:badarg` for most bad-argument conditions.
//! `ets:lookup_element/3` raises `error:badarg` when the element index is out
//! of bounds, and access violations raise `error:badarg`. Each `ets:*` BIF
//! returns an internal error code that the top-level dispatcher maps to the
//! BEAM exception shape; [`EtsError`] is the Rust boundary type for those
//! codes.

use dreamvm_error::Exception;
use dreamvm_term::Term;

/// EEP-54 `error_info` `cause` sub-key values for faulting `ets:*` BIFs.
///
/// OTP attaches `#{cause => <Cause>, module => erl_stdlib_errors}` to the top
/// stacktrace frame of a faulting ETS BIF, where `<Cause>` is one of the atoms
/// below:
///
/// ```text
/// type        The type is wrong (or the call traps).
/// id          The table identifier is invalid.
/// access     Insufficient access rights.
/// table_type Unsupported table type for the operation.
/// badkey     No such key exists in the table.
/// keypos     The element to update is the key.
/// position   The position is out of range.
/// owner      Receiver is already the owner.
/// already_exists  The table id already exists.
/// ```
///
/// Not every ETS error condition carries a cause: many generic `badarg` paths
/// (a malformed match-spec, a non-tuple insert, a bad option list, a position
/// out of range in `lookup_element/3`) emit `#{module => erl_stdlib_errors}`
/// with no `cause` key. Those are modelled by [`EtsError::cause`] returning
/// `None`; do not invent a cause OTP does not emit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EtsCause {
    /// `id` -- the table identifier is invalid / refers to no live table.
    Id,
    /// `access` -- insufficient access rights for the table.
    Access,
    /// `table_type` -- the operation is unsupported for this table type
    /// (e.g. `update_counter` on a `bag`).
    TableType,
    /// `badkey` -- no such key exists in the table (e.g. `update_counter` or
    /// `lookup_element/3` on an absent key).
    BadKey,
    /// `keypos` -- the position to update coincides with the key position.
    KeyPos,
    /// `position` -- the position is out of range (e.g. `update_element` with
    /// a position past the tuple arity).
    Position,
    /// `owner` -- the receiving process is already the table's owner
    /// (`give_away/3` to the current owner).
    Owner,
    /// `not_owner` -- the calling process is not the table's owner
    /// (`give_away/3` from a non-owner).
    NotOwner,
    /// `already_exists` -- a named table with that name already exists.
    AlreadyExists,
}

impl EtsCause {
    /// The OTP `cause` atom name for this condition.
    pub fn as_atom_str(self) -> &'static str {
        match self {
            Self::Id => "id",
            Self::Access => "access",
            Self::TableType => "table_type",
            Self::BadKey => "badkey",
            Self::KeyPos => "keypos",
            Self::Position => "position",
            Self::Owner => "owner",
            Self::NotOwner => "not_owner",
            Self::AlreadyExists => "already_exists",
        }
    }
}

/// Errors that ETS BIF implementations can return.
///
/// Callers (BIF shims) convert these to `dreamvm_error::Exception` via
/// [`EtsError::into_exception`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EtsError {
    /// The table identifier does not refer to a live table.
    ///
    /// Returned as `error:badarg` by all BIFs when the table is not found.
    /// Cause: `id`.
    NoSuchTable,

    /// The calling process does not have permission to access the table.
    ///
    /// Cause: `access`.
    AccessDenied,

    /// A generic bad-argument condition (e.g. malformed match-spec, bad option
    /// list, non-integer counter field).
    ///
    /// Maps to `error:badarg` with no `cause` sub-key, just
    /// `#{module => erl_stdlib_errors}`.
    BadArg,

    /// The key position (`keypos`) option is out of range, or an insert object
    /// is shorter than the table's keypos.
    ///
    /// `ets:new/2` with a bad `{keypos, _}` raises plain `badarg` with no
    /// cause; an insert object shorter than keypos likewise carries no cause.
    BadKeyPos,

    /// A named table already exists with the given name.
    ///
    /// `ets:new/2` raises `error:badarg` when `named_table` is given and the
    /// name is already registered. Cause: `already_exists`.
    AlreadyExists,

    /// The object supplied to insert/delete_object is not a tuple.
    ///
    /// Objects must be tuples; `ets:insert/2` on a non-tuple raises `badarg`
    /// with no cause.
    NotATuple,

    /// `lookup_element/3`: the element position is out of range in the matched
    /// object (or `pos == 0`).
    ///
    /// Raises `error:badarg` with no cause. A missing key is a distinct
    /// condition with cause `badkey` (see [`Self::BadKey`]).
    ElementNotFound,

    /// No object matches the key for a key-required operation
    /// (`lookup_element/3`, `update_counter/3`).
    ///
    /// `error:badarg` with cause `badkey`.
    BadKey,

    /// The operation is unsupported for this table type (e.g.
    /// `update_counter` on a `bag`/`duplicate_bag`).
    ///
    /// `error:badarg` with cause `table_type`.
    WrongTableType,

    /// The update position coincides with the key position.
    ///
    /// `error:badarg` with cause `keypos`.
    KeyPos,

    /// The update position is out of range (`< 1` or `> tuple arity`).
    ///
    /// `error:badarg` with cause `position`.
    BadPosition,

    /// `give_away/3` to the process that already owns the table.
    ///
    /// `error:badarg` with cause `owner`.
    Owner,

    /// `give_away/3` invoked by a process that does not own the table.
    ///
    /// `error:badarg` with cause `not_owner`, distinct from the generic
    /// `access` cause other operations use for a protection violation.
    NotOwner,

    /// An ETS-owned system resource limit has been reached.
    ///
    /// `ets:new/2` raises `error:system_limit` when the live table count reaches
    /// the configured limit. Match-spec compilation raises the same exception
    /// when recursive source crosses the native-stack safety bound.
    SystemLimit,
}

impl From<crate::match_spec::MatchSpecCompileError> for EtsError {
    fn from(error: crate::match_spec::MatchSpecCompileError) -> Self {
        if error.is_system_limit() {
            Self::SystemLimit
        } else {
            Self::BadArg
        }
    }
}

impl EtsError {
    /// The EEP-54 `cause` sub-key for this error, or `None` when OTP emits no
    /// `cause` (just `#{module => erl_stdlib_errors}`).
    ///
    /// Each mapping is verified against the live OTP oracle in the
    /// differential test suite.
    pub fn cause(&self) -> Option<EtsCause> {
        match self {
            Self::NoSuchTable => Some(EtsCause::Id),
            Self::AccessDenied => Some(EtsCause::Access),
            Self::AlreadyExists => Some(EtsCause::AlreadyExists),
            Self::BadKey => Some(EtsCause::BadKey),
            Self::WrongTableType => Some(EtsCause::TableType),
            Self::KeyPos => Some(EtsCause::KeyPos),
            Self::BadPosition => Some(EtsCause::Position),
            Self::Owner => Some(EtsCause::Owner),
            Self::NotOwner => Some(EtsCause::NotOwner),
            // Generic badarg paths carry no cause.
            Self::BadArg
            | Self::BadKeyPos
            | Self::NotATuple
            | Self::ElementNotFound
            | Self::SystemLimit => None,
        }
    }

    /// Convert this error into a BEAM exception.
    ///
    /// Most ETS errors surface as `error:badarg`. [`Self::SystemLimit`] surfaces
    /// as `error:system_limit`, matching `ets:new/2` at the table cap and
    /// match-spec compilation at its native-stack safety bound.
    ///
    /// The exception carries the EEP-54 top-frame `error_info` map OTP attaches
    /// to a faulting ETS BIF: `#{cause => <Cause>, module => erl_stdlib_errors}`
    /// when [`Self::cause`] is `Some`, else `#{module => erl_stdlib_errors}`.
    /// The interpreter's BIF intercept honours this map verbatim, so the full
    /// map is built here rather than re-stamped upstream.
    pub fn into_exception(self) -> Exception {
        let base = match self {
            Self::SystemLimit => Exception::system_limit_no_interner(),
            _ => Exception::badarg_no_interner(),
        };
        base.with_top_frame_error_info(self.error_info_map())
    }

    /// Build the EEP-54 `error_info` map for this ETS error.
    ///
    /// `#{cause => <Cause>, module => erl_stdlib_errors}` when a cause applies,
    /// otherwise `#{module => erl_stdlib_errors}`.
    fn error_info_map(&self) -> Term {
        fn atom(s: &str) -> Term {
            Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("valid ASCII atom"))
        }
        let mut pairs = Vec::with_capacity(2);
        if let Some(cause) = self.cause() {
            pairs.push((atom("cause"), atom(cause.as_atom_str())));
        }
        pairs.push((atom("module"), atom("erl_stdlib_errors")));
        Term::map_from_pairs(pairs)
    }
}

impl std::fmt::Display for EtsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoSuchTable => write!(f, "no such ETS table"),
            Self::AccessDenied => write!(f, "ETS access denied"),
            Self::BadArg => write!(f, "bad argument"),
            Self::BadKeyPos => write!(f, "bad key position"),
            Self::AlreadyExists => write!(f, "named table already exists"),
            Self::NotATuple => write!(f, "ETS object is not a tuple"),
            Self::ElementNotFound => write!(f, "element index not found in object"),
            Self::BadKey => write!(f, "no such key in ETS table"),
            Self::WrongTableType => write!(f, "operation unsupported for table type"),
            Self::KeyPos => write!(f, "update position coincides with key position"),
            Self::BadPosition => write!(f, "update position out of range"),
            Self::Owner => write!(f, "process is already the table owner"),
            Self::NotOwner => write!(f, "process is not the table owner"),
            Self::SystemLimit => write!(f, "ETS table limit reached"),
        }
    }
}

impl std::error::Error for EtsError {}
