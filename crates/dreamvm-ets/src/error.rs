//! ETS error types.
//!
//! # OTP error model
//!
//! OTP's ETS raises `error:badarg` for most bad-argument conditions.
//! `ets:lookup_element/3` raises `error:badarg` when the element index is
//! out of bounds. Access violations raise `error:badarg` as well per OTP
//! 29.0.1 behaviour.
//!
//! OTP source: `erts/emulator/beam/erl_db.c` -- each BIF entry function
//! returns `DB_ERROR_*` codes that the top-level dispatcher maps to BEAM
//! exceptions (lines 3000-3050 in OTP 29.0.1). See `db_lock_take` and
//! `erts_db_process2tab`.

use dreamvm_error::Exception;
use dreamvm_term::Term;

/// EEP-54 `error_info` `cause` sub-key values for faulting `ets:*` BIFs.
///
/// OTP 29.0.1 attaches `#{cause => <Cause>, module => erl_stdlib_errors}` to
/// the top stacktrace frame of a faulting ETS BIF, where `<Cause>` is one of
/// the atoms below. The C source defines these as `EXI_*` macros aliasing
/// `am_*` atoms in `erts/emulator/beam/erl_db.c` (lines 53-62 in OTP 29.0.1):
///
/// ```c
/// #define EXI_TYPE     am_type        /* The type is wrong (or TRAP). */
/// #define EXI_ID       am_id          /* The table identifier is invalid. */
/// #define EXI_ACCESS   am_access      /* Insufficient access rights. */
/// #define EXI_TAB_TYPE am_table_type  /* Unsupported table type for op. */
/// #define EXI_BAD_KEY  am_badkey      /* No such key exists in the table. */
/// #define EXI_KEY_POS  am_keypos      /* The element to update is the key. */
/// #define EXI_POSITION am_position    /* The position is out of range. */
/// #define EXI_OWNER    am_owner       /* Receiver is already the owner. */
/// #define EXI_ALREADY_EXISTS am_already_exists /* The table id already exists. */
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
    /// OTP: returned as `error:badarg` by all BIFs when the table is
    /// not found (`erts_db_table_get` returns NULL in `erl_db.c`). Cause: `id`.
    NoSuchTable,

    /// The calling process does not have permission to access the table.
    ///
    /// OTP: `erl_db.c` -- access check returns `DB_ERROR_BADPARAM` when
    /// `is_tab_prot_lock_allowed` is false. Cause: `access`.
    AccessDenied,

    /// A generic bad-argument condition (e.g. malformed match-spec, bad option
    /// list, non-integer counter field).
    ///
    /// OTP: `DB_ERROR_BADPARAM` mapped to `error:badarg` with NO `cause`
    /// sub-key -- just `#{module => erl_stdlib_errors}`.
    BadArg,

    /// The key position (`keypos`) option is out of range, or an insert object
    /// is shorter than the table's keypos.
    ///
    /// OTP: `ets:new/2` with a bad `{keypos, _}` raises plain `badarg` with NO
    /// `cause`; an insert object shorter than keypos likewise has no cause.
    /// Source: `erl_db.c::ets_new_2`, `db_put_*`.
    BadKeyPos,

    /// A named table already exists with the given name.
    ///
    /// OTP: `ets:new/2` raises `error:badarg` when `named_table` is given and
    /// the name is already registered. Source: `erl_db.c::ets_new_2`.
    /// Cause: `already_exists`.
    AlreadyExists,

    /// The object supplied to insert/delete_object is not a tuple.
    ///
    /// OTP: objects must be tuples; `ets:insert/2` on a non-tuple raises badarg
    /// with NO `cause`. Source: `erl_db_hash.c::db_put_hash` and
    /// `erl_db_tree.c::db_put_tree`.
    NotATuple,

    /// `lookup_element/3`: the element position is out of range in the matched
    /// object (or `pos == 0`).
    ///
    /// OTP: raises `error:badarg` with NO `cause` -- just
    /// `#{module => erl_stdlib_errors}`. (A *missing key* is a distinct
    /// condition with cause `badkey`: see [`Self::BadKey`].)
    /// Source: `erl_db.c::ets_lookup_element_3`.
    ElementNotFound,

    /// No object matches the key for a key-required operation
    /// (`lookup_element/3`, `update_counter/3`).
    ///
    /// OTP: `error:badarg` with cause `badkey`. Source: `erl_db.c`
    /// (`EXI_BAD_KEY`, lines 1534 and the `do_update_counter` key-not-found
    /// path).
    BadKey,

    /// The operation is unsupported for this table type (e.g.
    /// `update_counter` on a `bag`/`duplicate_bag`).
    ///
    /// OTP: `error:badarg` with cause `table_type`. Source: `erl_db.c`
    /// (`EXI_TAB_TYPE`, line 1515 for `do_update_counter`).
    WrongTableType,

    /// The update position coincides with the key position.
    ///
    /// OTP: `error:badarg` with cause `keypos`. Source: `erl_db.c`
    /// (`EXI_KEY_POS`, the `position == keypos` check in `do_update_counter`
    /// and `do_update_element`).
    KeyPos,

    /// The update position is out of range (`< 1` or `> tuple arity`).
    ///
    /// OTP: `error:badarg` with cause `position`. Source: `erl_db.c`
    /// (`EXI_POSITION`, the bounds check in `do_update_counter` /
    /// `do_update_element`).
    BadPosition,

    /// `give_away/3` to the process that already owns the table.
    ///
    /// OTP: `error:badarg` with cause `owner`. Source: `erl_db.c`
    /// (`EXI_OWNER`, `ets_give_away_3` line 3121).
    Owner,

    /// `give_away/3` invoked by a process that does not own the table.
    ///
    /// OTP: `error:badarg` with cause `not_owner` -- distinct from the generic
    /// `access` cause other ops use for a protection violation. Source:
    /// `erl_db.c` (`EXI_NOT_OWNER`, `ets_give_away_3` line 3115).
    NotOwner,

    /// The VM-wide ETS table limit (`+e`) has been reached.
    ///
    /// OTP: `ets:new/2` raises `error:system_limit` when the table count
    /// exceeds `db_max_tabs`. Source: `erl_db.c::ets_new_2` checks
    /// `erts_no_of_ets_tables >= db_max_tabs`.
    SystemLimit,
}

impl EtsError {
    /// The EEP-54 `cause` sub-key for this error, or `None` when OTP emits no
    /// `cause` (just `#{module => erl_stdlib_errors}`).
    ///
    /// Each mapping is verified against the live OTP 29.0.1 oracle (see the
    /// differential tests in `tests/oracle.rs`); see [`EtsCause`] for the C
    /// source citations.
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
    /// Most ETS errors surface as `error:badarg`. `SystemLimit` surfaces as
    /// `error:system_limit`, matching OTP's `ets:new/2` behaviour when the
    /// table cap is hit (`erl_db.c::ets_new_2` -> `BIF_ERROR(EXC_SYSTEM_LIMIT)`).
    ///
    /// The exception carries the EEP-54 top-frame `error_info` map OTP attaches
    /// to a faulting ETS BIF: `#{cause => <Cause>, module => erl_stdlib_errors}`
    /// when [`Self::cause`] is `Some`, else `#{module => erl_stdlib_errors}`.
    /// The interpreter's BIF intercept honours this map verbatim (it does not
    /// re-stamp `module` when the BIF supplied its own `error_info`), so the
    /// full map must be built here.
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
