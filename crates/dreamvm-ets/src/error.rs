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

/// Errors that ETS BIF implementations can return.
///
/// Callers (BIF shims) convert these to `dreamvm_error::Exception` via
/// [`EtsError::into_exception`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EtsError {
    /// The table identifier does not refer to a live table.
    ///
    /// OTP: returned as `error:badarg` by all BIFs when the table is
    /// not found (`erts_db_table_get` returns NULL in `erl_db.c`).
    NoSuchTable,

    /// The calling process does not have permission to access the table.
    ///
    /// OTP: `erl_db.c` -- access check returns `DB_ERROR_BADPARAM` when
    /// `is_tab_prot_lock_allowed` is false.
    AccessDenied,

    /// A generic bad-argument condition (e.g. wrong type, out-of-range index).
    ///
    /// OTP: `DB_ERROR_BADPARAM` mapped to `error:badarg`.
    BadArg,

    /// The key position (`keypos`) option is out of range.
    ///
    /// OTP: `erl_db.c` -- `DB_ERROR_BADPARAM` when keypos < 1 or >= tuple arity.
    BadKeyPos,

    /// A named table already exists with the given name.
    ///
    /// OTP: `ets:new/2` raises `error:badarg` when `named_table` is given and
    /// the name is already registered. Source: `erl_db.c::ets_new_2`.
    AlreadyExists,

    /// The object supplied to insert/delete_object is not a tuple.
    ///
    /// OTP: objects must be tuples; `ets:insert/2` on a non-tuple raises badarg.
    /// Source: `erl_db_hash.c::db_put_hash` and `erl_db_tree.c::db_put_tree`.
    NotATuple,

    /// `lookup_element` or `lookup_element/4`: the element index does not
    /// exist in the matched object (or no object matches the key).
    ///
    /// OTP: `ets:lookup_element/3` raises `error:badarg` when `Pos > tuple_size(Obj)`.
    /// Source: `erl_db.c::ets_lookup_element_3`.
    ElementNotFound,

    /// The VM-wide ETS table limit (`+e`) has been reached.
    ///
    /// OTP: `ets:new/2` raises `error:system_limit` when the table count
    /// exceeds `db_max_tabs`. Source: `erl_db.c::ets_new_2` checks
    /// `erts_no_of_ets_tables >= db_max_tabs`.
    SystemLimit,
}

impl EtsError {
    /// Convert this error into a BEAM exception.
    ///
    /// Most ETS errors surface as `error:badarg`. `SystemLimit` surfaces as
    /// `error:system_limit`, matching OTP's `ets:new/2` behaviour when the
    /// table cap is hit (`erl_db.c::ets_new_2` -> `BIF_ERROR(EXC_SYSTEM_LIMIT)`).
    pub fn into_exception(self) -> Exception {
        match self {
            Self::SystemLimit => Exception::system_limit_no_interner(),
            _ => Exception::badarg_no_interner(),
        }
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
            Self::SystemLimit => write!(f, "ETS table limit reached"),
        }
    }
}

impl std::error::Error for EtsError {}
