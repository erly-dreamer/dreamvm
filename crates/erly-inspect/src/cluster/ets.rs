//! `ets` submodule: ETS table introspection verbs.
//!
//! Wraps:
//! - `ets:all/0` (list all ETS tables)
//! - `ets:info/1` (full info proplist for a table)
//! - `erly_companion:ets_first_keys/2` (first N keys from a table;
//!   requires the companion module to be available on the peer)
//!
//! Note: `ets:info/2` takes a single key. To avoid N round trips for N keys,
//! this submodule calls `ets:info/1` (returns the full proplist) and
//! filters client-side to the keys the caller requested. This keeps the
//! wire interface at one round trip per `info` call regardless of how many
//! keys are requested.
//!
//! Reference: `lib/stdlib/src/ets.erl::all/0`, `ets:info/1`,
//! `ets:first/1`, `ets:next/2`.

use crate::deps::erly_rpc::{PendingId, Rpc};
use erly_etf::Term;
use erly_symbols::{Atom, Pid, Ref};

use crate::cluster::{
    ReplyParser,
    error::{ClusterError, ReplyParseError, TermDescription, describe_term},
    parsers::{
        expect_atom, expect_bool, expect_integer, expect_list, expect_nonneg_integer, expect_pid,
        expect_tuple,
    },
};

use crate::deps::erly_erldist::DistMessage;

// ---------------------------------------------------------------------------
// EtsTableId
// ---------------------------------------------------------------------------

/// The identifier of an ETS table.
///
/// Used both as the return value of `ets:all/0` and as the argument
/// shape accepted by `ets:info/1`. In OTP 23+, the reference variant
/// is a `reference()`; the name variant is the registered atom name
/// for named tables.
/// Reference: `lib/stdlib/src/ets.erl::all/0`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EtsTableId {
    /// A table identified by reference (unnamed or internally-named tables).
    Reference(Ref),
    /// A table identified by atom name (named tables).
    Name(Atom),
}

impl EtsTableId {
    /// Convert to the ETF term shape OTP expects.
    pub(crate) fn to_term(&self) -> Term {
        match self {
            Self::Reference(r) => Term::Reference(r.clone()),
            Self::Name(a) => Term::Atom(a.clone()),
        }
    }
}

// ---------------------------------------------------------------------------
// EtsInfoKeys / EtsInfo
// ---------------------------------------------------------------------------

/// The set of ETS table info keys to query.
///
/// Construct with [`EtsInfoKeys::default_set`], [`EtsInfoKeys::all`],
/// or wrap an existing `Vec<EtsInfoKey>` directly. Selection is local:
/// the verb sends only the table identifier to `ets:info/1` and projects
/// the full reply into [`EtsInfo`]'s named fields, so key order does not
/// affect the result (it only decides which field is type-checked first
/// when several requested fields are malformed). Duplicates are not
/// deduplicated: a repeated key re-applies its assignment to the same
/// field.
#[derive(Debug, Clone)]
pub struct EtsInfoKeys(pub Vec<EtsInfoKey>);

impl EtsInfoKeys {
    /// The full v0.1-supported set, in a stable order.
    pub const DEFAULT: &'static [EtsInfoKey] = EtsInfoKey::ALL;

    /// Build an `EtsInfoKeys` from the default subset.
    pub fn default_set() -> Self {
        Self(Self::DEFAULT.to_vec())
    }

    /// Build an `EtsInfoKeys` containing every v0.1-supported key.
    pub fn all() -> Self {
        Self(EtsInfoKey::ALL.to_vec())
    }
}

/// A single ETS info key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EtsInfoKey {
    /// Table name atom.
    Name,
    /// Table type: `set | ordered_set | bag | duplicate_bag`.
    Type,
    /// Number of objects.
    Size,
    /// Memory usage in words.
    Memory,
    /// Owner pid.
    Owner,
    /// Protection level: `public | protected | private`.
    Protection,
    /// Key position (1-based).
    Keypos,
    /// Heir pid or `none`.
    Heir,
    /// Read concurrency flag.
    ReadConcurrency,
    /// Write concurrency flag or `auto`.
    WriteConcurrency,
    /// Whether the table is compressed.
    Compressed,
    /// The table identifier (`tid()`): a reference at this OTP pin, including
    /// for named tables. The decoder also accepts an atom name defensively;
    /// [`EtsTableId`] models both shapes.
    Id,
    /// Whether the table was created with the `named_table` option.
    NamedTable,
    /// The node that owns the table (always the local node for local tables).
    Node,
    /// Whether decentralized counters are enabled for `size` and `memory`.
    DecentralizedCounters,
}

impl EtsInfoKey {
    /// All v0.1-supported keys.
    pub const ALL: &'static [EtsInfoKey] = &[
        EtsInfoKey::Name,
        EtsInfoKey::Type,
        EtsInfoKey::Size,
        EtsInfoKey::Memory,
        EtsInfoKey::Owner,
        EtsInfoKey::Protection,
        EtsInfoKey::Keypos,
        EtsInfoKey::Heir,
        EtsInfoKey::ReadConcurrency,
        EtsInfoKey::WriteConcurrency,
        EtsInfoKey::Compressed,
        EtsInfoKey::Id,
        EtsInfoKey::NamedTable,
        EtsInfoKey::Node,
        EtsInfoKey::DecentralizedCounters,
    ];

    /// The atom name OTP expects for this key.
    pub fn atom_name(self) -> &'static str {
        match self {
            Self::Name => "name",
            Self::Type => "type",
            Self::Size => "size",
            Self::Memory => "memory",
            Self::Owner => "owner",
            Self::Protection => "protection",
            Self::Keypos => "keypos",
            Self::Heir => "heir",
            Self::ReadConcurrency => "read_concurrency",
            Self::WriteConcurrency => "write_concurrency",
            Self::Compressed => "compressed",
            Self::Id => "id",
            Self::NamedTable => "named_table",
            Self::Node => "node",
            Self::DecentralizedCounters => "decentralized_counters",
        }
    }
}

/// ETS table type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EtsType {
    /// Unique keys, unordered.
    Set,
    /// Unique keys, ordered.
    OrderedSet,
    /// Multiple objects per key.
    Bag,
    /// Multiple identical objects per key allowed.
    DuplicateBag,
}

/// ETS table protection level.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EtsProtection {
    /// Any process can read and write.
    Public,
    /// Any process can read; only the owner can write.
    Protected,
    /// Only the owner can read and write.
    Private,
}

/// Write concurrency setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EtsWriteConcurrency {
    /// Write concurrency disabled.
    False,
    /// Write concurrency enabled.
    True,
    /// Write concurrency adaptive.
    Auto,
    /// Debug-only explicit lock granularity, reported by OTP as
    /// `{debug_hash_fixed_number_of_locks, N}` for hash tables created with
    /// that `write_concurrency` option.
    DebugFixedLocks(u64),
}

/// Typed output of `ets:info/1` filtered to the requested keys.
///
/// Every field is `Option<T>` because the caller may not request all keys,
/// and some fields may not be present for all table types.
#[derive(Debug, Clone, Default)]
pub struct EtsInfo {
    /// Table name.
    pub name: Option<Atom>,
    /// Table type.
    pub table_type: Option<EtsType>,
    /// Number of objects.
    pub size: Option<u64>,
    /// Memory usage in words.
    pub memory: Option<u64>,
    /// Owner pid.
    pub owner: Option<Pid>,
    /// Protection level.
    pub protection: Option<EtsProtection>,
    /// Key position.
    pub keypos: Option<u64>,
    /// Heir pid. `None` when the peer reports `none`, or when `heir` was
    /// not requested (or is absent from the reply).
    pub heir: Option<Pid>,
    /// Read concurrency flag.
    pub read_concurrency: Option<bool>,
    /// Write concurrency setting.
    pub write_concurrency: Option<EtsWriteConcurrency>,
    /// Compression flag.
    pub compressed: Option<bool>,
    /// Table identifier (`id` key): a reference at this OTP pin; an atom
    /// name is accepted defensively. [`EtsTableId`] models both shapes.
    pub id: Option<EtsTableId>,
    /// Whether the table was created with `named_table`.
    pub named_table: Option<bool>,
    /// The owning node (always the local node for local tables).
    pub node: Option<Atom>,
    /// Whether decentralized counters are enabled.
    pub decentralized_counters: Option<bool>,
}

/// Fixation state of an ETS table.
///
/// Returned by `ets:info(Table, safe_fixed_monotonic_time)`. A fixed table
/// defers reclamation of objects deleted during traversal until every
/// fixation is released; a table left fixed is a known memory-growth symptom
/// (OTP's `ets` docs flag tables "fixed for too long"). The
/// `safe_fixed_monotonic_time` form is the time-warp-safe one OTP recommends.
/// The legacy `safe_fixed` (wall-clock `erlang:timestamp/0`) form is not
/// modelled by this crate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EtsFixation {
    /// The table is not fixed by any process.
    NotFixed,
    /// The table is fixed by one or more processes.
    Fixed {
        /// `erlang:monotonic_time/0` (native units) at the moment the table
        /// last changed from unfixed to fixed. May be negative.
        since_monotonic_time: i64,
        /// One `(pid, refcount)` entry per process currently fixing the
        /// table; `refcount` is how many times that process has fixed it.
        holders: Vec<(Pid, u64)>,
    },
}

// ---------------------------------------------------------------------------
// Public verb functions
// ---------------------------------------------------------------------------

/// Build a request for `ets:all/0`.
///
/// Reply is a list of table identifiers (references or atom names).
/// Reference: `lib/stdlib/src/ets.erl::all/0`.
pub fn all(
    rpc: &mut Rpc,
) -> Result<(PendingId, DistMessage, ReplyParser<Vec<EtsTableId>>), ClusterError> {
    let ets = Atom::known("ets");
    let all_f = Atom::known("all");
    let (id, msg) = rpc.call(ets, all_f, Term::Nil);
    let parser = ReplyParser::new(parse_all);
    Ok((id, msg, parser))
}

fn parse_all(t: Term) -> Result<Vec<EtsTableId>, ReplyParseError> {
    if let Some(err) = crate::cluster::parsers::badrpc_error(&t, "ets:all/0") {
        return Err(err);
    }
    let items = expect_list(&t, "ets:all reply")?;
    let mut ids = Vec::with_capacity(items.len());
    for item in items {
        let id = match item {
            Term::Reference(r) => EtsTableId::Reference(r.clone()),
            Term::Atom(a) => EtsTableId::Name(a.clone()),
            other => {
                return Err(ReplyParseError::UnexpectedShape {
                    context: "ets:all item",
                    got: describe_term(other),
                });
            }
        };
        ids.push(id);
    }
    Ok(ids)
}

/// Build a request for `ets:info/1` (full proplist), filtered to `keys`.
///
/// `ets:info/1` returns the full info proplist in one round trip. We filter
/// client-side to the keys the caller requested, which avoids the N-round-
/// trips alternative of calling `ets:info/2` per key. The peer always
/// computes the full proplist -- including the size and memory counter
/// snapshots -- regardless of how few keys are selected; the projection
/// narrows only the returned struct.
///
/// If the table does not exist, OTP returns the atom `undefined`, which
/// surfaces as `Ok(None)`. A present table returns `Ok(Some(info))`.
///
/// Reference: `lib/stdlib/src/ets.erl::info/1`.
pub fn info(
    rpc: &mut Rpc,
    table: EtsTableId,
    keys: EtsInfoKeys,
) -> Result<(PendingId, DistMessage, ReplyParser<Option<EtsInfo>>), ClusterError> {
    let ets = Atom::known("ets");
    let info_f = Atom::known("info");
    let args = Term::List {
        elements: vec![table.to_term()],
        tail: Box::new(Term::Nil),
    };
    let (id, msg) = rpc.call(ets, info_f, args);
    let parser = ReplyParser::new(move |t| parse_info(t, &keys.0));
    Ok((id, msg, parser))
}

fn parse_info(t: Term, keys: &[EtsInfoKey]) -> Result<Option<EtsInfo>, ReplyParseError> {
    if let Some(err) = crate::cluster::parsers::badrpc_error(&t, "ets:info/1") {
        return Err(err);
    }
    // Table not found.
    if let Term::Atom(ref a) = t
        && a.as_str() == "undefined"
    {
        return Ok(None);
    }

    let items = expect_list(&t, "ets:info reply")?;
    // Build a map from key-atom -> value: one pass over the reply, then a
    // hash lookup per requested key. The first
    // occurrence wins: OTP's own property lookup selects the first matching
    // entry (`lib/stdlib/src/proplists.erl:133-151`), and `ets:info/1`
    // emits each field once, so a repeated key is malformed input and the
    // first-seen value is the one OTP semantics would return -- instead of
    // a silent last-value overwrite that could hide an earlier
    // wrong-typed value from validation.
    let mut prop: std::collections::HashMap<&str, &Term> =
        std::collections::HashMap::with_capacity(items.len());
    for item in items {
        let elems = expect_tuple(item, 2, "ets:info proplist entry")?;
        let key = match &elems[0] {
            Term::Atom(atom) => atom.as_str(),
            other => {
                return Err(ReplyParseError::UnexpectedShape {
                    context: "ets:info key",
                    got: describe_term(other),
                });
            }
        };
        prop.entry(key).or_insert(&elems[1]);
    }

    let mut info = EtsInfo::default();
    for key in keys {
        let Some(value) = prop.get(key.atom_name()) else {
            continue;
        };
        apply_ets_info_key(&mut info, *key, value)?;
    }
    Ok(Some(info))
}

fn apply_ets_info_key(
    info: &mut EtsInfo,
    key: EtsInfoKey,
    value: &Term,
) -> Result<(), ReplyParseError> {
    match key {
        EtsInfoKey::Name => {
            info.name = Some(expect_atom(value, "ets:info name")?);
        }
        EtsInfoKey::Type => {
            let a = expect_atom(value, "ets:info type")?;
            info.table_type = Some(match a.as_str() {
                "set" => EtsType::Set,
                "ordered_set" => EtsType::OrderedSet,
                "bag" => EtsType::Bag,
                "duplicate_bag" => EtsType::DuplicateBag,
                other => {
                    return Err(ReplyParseError::UnexpectedShape {
                        context: "ets:info type",
                        got: TermDescription::Atom(other.to_owned()),
                    });
                }
            });
        }
        EtsInfoKey::Size => {
            info.size = Some(expect_nonneg_integer(value, "ets:info size")?);
        }
        EtsInfoKey::Memory => {
            info.memory = Some(expect_nonneg_integer(value, "ets:info memory")?);
        }
        EtsInfoKey::Owner => {
            info.owner = Some(expect_pid(value, "ets:info owner")?);
        }
        EtsInfoKey::Protection => {
            let a = expect_atom(value, "ets:info protection")?;
            info.protection = Some(match a.as_str() {
                "public" => EtsProtection::Public,
                "protected" => EtsProtection::Protected,
                "private" => EtsProtection::Private,
                other => {
                    return Err(ReplyParseError::UnexpectedShape {
                        context: "ets:info protection",
                        got: TermDescription::Atom(other.to_owned()),
                    });
                }
            });
        }
        EtsInfoKey::Keypos => {
            let keypos = expect_nonneg_integer(value, "ets:info keypos")?;
            if keypos == 0 {
                return Err(ReplyParseError::UnexpectedShape {
                    context: "ets:info keypos",
                    got: TermDescription::Integer,
                });
            }
            info.keypos = Some(keypos);
        }
        EtsInfoKey::Heir => match value {
            Term::Atom(a) if a.as_str() == "none" => {
                info.heir = None;
            }
            Term::Pid(_) => {
                info.heir = Some(expect_pid(value, "ets:info heir")?);
            }
            other => {
                return Err(ReplyParseError::UnexpectedShape {
                    context: "ets:info heir",
                    got: describe_term(other),
                });
            }
        },
        EtsInfoKey::ReadConcurrency => {
            info.read_concurrency = Some(expect_bool(value, "ets:info read_concurrency")?);
        }
        EtsInfoKey::WriteConcurrency => {
            info.write_concurrency = Some(match value {
                Term::Atom(a) if a.as_str() == "false" => EtsWriteConcurrency::False,
                Term::Atom(a) if a.as_str() == "true" => EtsWriteConcurrency::True,
                Term::Atom(a) if a.as_str() == "auto" => EtsWriteConcurrency::Auto,
                Term::Tuple(elems)
                    if elems.len() == 2
                        && matches!(&elems[0], Term::Atom(a)
                            if a.as_str() == "debug_hash_fixed_number_of_locks") =>
                {
                    EtsWriteConcurrency::DebugFixedLocks(expect_nonneg_integer(
                        &elems[1],
                        "ets:info write_concurrency lock count",
                    )?)
                }
                other => {
                    return Err(ReplyParseError::UnexpectedShape {
                        context: "ets:info write_concurrency",
                        got: describe_term(other),
                    });
                }
            });
        }
        EtsInfoKey::Compressed => {
            info.compressed = Some(expect_bool(value, "ets:info compressed")?);
        }
        EtsInfoKey::Id => {
            // `id` is a `tid()`. In OTP 23+ this is always an internal reference,
            // even for named tables -- the Name variant can appear in ets:all/0
            // output and as a call argument, but the info/1 `id` key returns
            // the reference-typed internal identifier. The parser accepts both
            // shapes defensively.
            let id = match value {
                Term::Reference(r) => EtsTableId::Reference(r.clone()),
                Term::Atom(a) => EtsTableId::Name(a.clone()),
                other => {
                    return Err(ReplyParseError::UnexpectedShape {
                        context: "ets:info id",
                        got: describe_term(other),
                    });
                }
            };
            info.id = Some(id);
        }
        EtsInfoKey::NamedTable => {
            info.named_table = Some(expect_bool(value, "ets:info named_table")?);
        }
        EtsInfoKey::Node => {
            info.node = Some(expect_atom(value, "ets:info node")?);
        }
        EtsInfoKey::DecentralizedCounters => {
            info.decentralized_counters =
                Some(expect_bool(value, "ets:info decentralized_counters")?);
        }
    }
    Ok(())
}

/// Build a request for `ets:info(Table, fixed)`.
///
/// Reply is `true | false` (whether the table is currently fixed by any
/// process, including the temporary fixations that `select`/`match`
/// traversals take), or `undefined` if the table does not exist. The parser
/// maps `undefined` to `Ok(None)` so a missing table is distinguishable from
/// an unfixed one.
///
/// Unlike [`info`], which calls `ets:info/1` (one round trip for the standard
/// proplist) and filters client-side, `fixed` queries the two-arg
/// `ets:info/2`: `fixed` is not part of the `ets:info/1` proplist.
///
/// Reference: `lib/stdlib/src/ets.erl` `info/2`, `Item=fixed`.
pub fn fixed(
    rpc: &mut Rpc,
    table: EtsTableId,
) -> Result<(PendingId, DistMessage, ReplyParser<Option<bool>>), ClusterError> {
    let (id, msg) = info_2_call(rpc, &table, "fixed");
    Ok((id, msg, ReplyParser::new(parse_fixed)))
}

/// Build a request for `ets:info(Table, safe_fixed_monotonic_time)`.
///
/// Reply is `{FixationTime, [{Pid, RefCount}]}` when the table is fixed, the
/// atom `false` when it is not, or `undefined` if the table does not exist.
/// The parser maps `undefined` to `Ok(None)`, `false` to
/// `Some(EtsFixation::NotFixed)`, and the tuple to `Some(EtsFixation::Fixed)`.
/// `FixationTime` is an `erlang:monotonic_time/0` value (native units; may be
/// negative).
///
/// Like [`fixed`], this uses the two-arg `ets:info/2`; the fixation keys are
/// not part of the `ets:info/1` proplist.
///
/// Reference: `lib/stdlib/src/ets.erl` `info/2`,
/// `Item=safe_fixed_monotonic_time`.
pub fn fixation(
    rpc: &mut Rpc,
    table: EtsTableId,
) -> Result<(PendingId, DistMessage, ReplyParser<Option<EtsFixation>>), ClusterError> {
    let (id, msg) = info_2_call(rpc, &table, "safe_fixed_monotonic_time");
    Ok((id, msg, ReplyParser::new(parse_fixation)))
}

/// Issue `ets:info(Table, Item)`: the keyed two-arg form.
fn info_2_call(rpc: &mut Rpc, table: &EtsTableId, item: &str) -> (PendingId, DistMessage) {
    let ets = Atom::known("ets");
    let info_f = Atom::known("info");
    let args = Term::List {
        elements: vec![table.to_term(), Term::Atom(Atom::known(item))],
        tail: Box::new(Term::Nil),
    };
    rpc.call(ets, info_f, args)
}

/// `ets:info/2` returns the atom `undefined` when the table does not exist.
fn is_undefined(t: &Term) -> bool {
    matches!(t, Term::Atom(a) if a.as_str() == "undefined")
}

fn parse_fixed(t: Term) -> Result<Option<bool>, ReplyParseError> {
    if let Some(err) = crate::cluster::parsers::badrpc_error(&t, "ets:info/2 fixed") {
        return Err(err);
    }
    if is_undefined(&t) {
        return Ok(None);
    }
    Ok(Some(expect_bool(&t, "ets:info fixed")?))
}

fn parse_fixation(t: Term) -> Result<Option<EtsFixation>, ReplyParseError> {
    if let Some(err) =
        crate::cluster::parsers::badrpc_error(&t, "ets:info/2 safe_fixed_monotonic_time")
    {
        return Err(err);
    }
    if is_undefined(&t) {
        return Ok(None);
    }
    // `false` -- the table is not fixed at all.
    if let Term::Atom(ref a) = t
        && a.as_str() == "false"
    {
        return Ok(Some(EtsFixation::NotFixed));
    }
    // `{FixationTime, [{Pid, RefCount}]}`.
    let elems = expect_tuple(&t, 2, "ets:info safe_fixed_monotonic_time")?;
    let since_monotonic_time = expect_integer(&elems[0], "ets:info fixation time")?;
    let holder_terms = expect_list(&elems[1], "ets:info fixation holders")?;
    let mut holders = Vec::with_capacity(holder_terms.len());
    for h in holder_terms {
        let pair = expect_tuple(h, 2, "ets:info fixation holder")?;
        let pid = expect_pid(&pair[0], "ets:info fixation holder pid")?;
        let refcount = expect_nonneg_integer(&pair[1], "ets:info fixation holder refcount")?;
        if refcount == 0 {
            // OTP removes a holder from the fixation tree when its counter
            // reaches zero (explicit release or process-exit cleanup,
            // `erts/emulator/beam/erl_db.c`), so a zero-bearing holder in a
            // successful reply contradicts the custody invariant. An empty
            // holder list stays valid: a fixed table can legitimately have
            // none (temporary internal fixation).
            return Err(ReplyParseError::UnexpectedShape {
                context: "ets:info fixation holder refcount",
                got: TermDescription::Integer,
            });
        }
        holders.push((pid, refcount));
    }
    Ok(Some(EtsFixation::Fixed {
        since_monotonic_time,
        holders,
    }))
}

/// Build a request for `erly_companion:ets_first_keys/2`.
///
/// Returns `{ok, Keys}` from the companion, where `Keys` is a list of up to
/// `max` keys collected in traversal order (`ets:first/1` + `ets:next/2`).
/// Keys are returned as raw `Term` values since ETS keys are arbitrary terms.
/// The traversal never accumulates OTP's `$end_of_table` sentinel (the
/// reserved `ets:first`/`ets:next` terminator), so that atom cannot appear
/// in the returned list.
///
/// # Companion requirement
///
/// The call invokes the `erly_companion:ets_first_keys/2` export on the
/// peer, so that module must be available there; on a peer without it the
/// remote call fails with `{badrpc, {'EXIT', {undef, ...}}}`. The
/// [`Session::ets_first_keys`](crate::cluster::Session::ets_first_keys)
/// ergonomics layer probes with `code:which/1` first and surfaces
/// [`ClusterError::CompanionRequired`] when the peer's code server replies
/// `non_existing`.
///
/// Reference: the `erly_companion:ets_first_keys/2` function provided by
/// the `erly-beam` companion module.
pub fn first_keys(
    rpc: &mut Rpc,
    table: EtsTableId,
    max: usize,
) -> Result<(PendingId, DistMessage, ReplyParser<Vec<Term>>), ClusterError> {
    let module = Atom::known("erly_companion");
    let func = Atom::known("ets_first_keys");

    // OTP integers are arbitrary precision; usize fits in u64 on 64-bit.
    // Encode as SmallInteger if it fits (0..=255), Integer if it fits i32,
    // otherwise BigInt. Standard Erlang term_to_binary shapes.
    let max_term = usize_to_term(max);

    let args = Term::List {
        elements: vec![table.to_term(), max_term],
        tail: Box::new(Term::Nil),
    };
    let (id, msg) = rpc.call(module, func, args);
    let parser = ReplyParser::new(parse_first_keys);
    Ok((id, msg, parser))
}

fn parse_first_keys(mut t: Term) -> Result<Vec<Term>, ReplyParseError> {
    if let Some(err) = crate::cluster::parsers::badrpc_error(&t, "erly_companion:ets_first_keys/2")
    {
        return Err(err);
    }
    // Expected reply: `{ok, Keys}` where Keys is a proper list (or nil).
    match &mut t {
        Term::Tuple(elems) if elems.len() == 2 => {
            let mut elems = std::mem::take(elems).into_iter();
            let tag = elems.next().expect("tuple arity checked");
            let mut payload = elems.next().expect("tuple arity checked");
            match &tag {
                Term::Atom(a) if a.as_str() == "ok" => {
                    // The keys list must be complete before the element
                    // vector moves: a non-Nil tail is an improper (partial)
                    // projection, which the declared reply shape excludes.
                    // `Nil` (the decoded empty list) and an empty proper
                    // list both yield an empty key set.
                    let keys = match &mut payload {
                        Term::Nil => vec![],
                        Term::List { elements, tail } if matches!(**tail, Term::Nil) => {
                            std::mem::take(elements)
                        }
                        other => {
                            return Err(ReplyParseError::UnexpectedShape {
                                context: "erly_companion:ets_first_keys keys list",
                                got: describe_term(other),
                            });
                        }
                    };
                    Ok(keys)
                }
                Term::Atom(a) if a.as_str() == "error" => {
                    // `{error, Reason}`: the companion reported a failure.
                    // Use RemoteError so callers can distinguish a documented
                    // remote failure from a malformed wire shape.
                    Err(ReplyParseError::RemoteError {
                        context: "erly_companion:ets_first_keys",
                        reason: describe_term(&payload),
                    })
                }
                other => Err(ReplyParseError::UnexpectedShape {
                    context: "erly_companion:ets_first_keys reply tag",
                    got: describe_term(other),
                }),
            }
        }
        other => Err(ReplyParseError::UnexpectedShape {
            context: "erly_companion:ets_first_keys reply",
            got: describe_term(other),
        }),
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Encode a `usize` as the appropriate ETF integer term.
fn usize_to_term(n: usize) -> Term {
    if n <= 255 {
        Term::SmallInteger(n as u8)
    } else if n <= i32::MAX as usize {
        Term::Integer(n as i32)
    } else {
        // For very large values (> i32::MAX), encode as BigInt. In practice
        // callers are expected to supply reasonable max counts.
        use erly_etf::{BigInt, Sign};
        let mut digits: Vec<u8> = (n as u64).to_le_bytes().to_vec();
        while digits.len() > 1 && digits.last() == Some(&0) {
            digits.pop();
        }
        Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pid(n: u32) -> Pid {
        Pid::new(Atom::from_utf8(b"target@127.0.0.1").unwrap(), n, 0, 1)
    }

    fn atom_ok() -> Term {
        Term::Atom(Atom::known("ok"))
    }

    fn proper(elems: Vec<Term>) -> Term {
        Term::List {
            elements: elems,
            tail: Box::new(Term::Nil),
        }
    }

    // ---- parse_info: repeated-key policy ----

    /// OTP's property lookup selects the first matching entry, and
    /// `ets:info/1` emits each field once; a repeated requested property
    /// must not silently overwrite the first value.
    #[test]
    fn parse_info_repeated_key_takes_first_value() {
        let proplist = proper(vec![
            Term::Tuple(vec![Term::Atom(Atom::known("size")), Term::Integer(10)]),
            Term::Tuple(vec![Term::Atom(Atom::known("size")), Term::Integer(99)]),
            Term::Tuple(vec![
                Term::Atom(Atom::known("name")),
                Term::Atom(Atom::known("t")),
            ]),
        ]);
        let info = parse_info(proplist, &[EtsInfoKey::Size, EtsInfoKey::Name])
            .expect("parse info")
            .expect("table present");
        assert_eq!(info.size, Some(10), "first occurrence must win");
        assert_eq!(info.name, Some(Atom::known("t")));
    }

    // ---- parse_first_keys: proper-list requirement ----

    /// The keys list must be complete before the element vector moves: an
    /// improper tail is a partial projection the reply shape excludes.
    #[test]
    fn parse_first_keys_rejects_improper_keys_list() {
        let reply = Term::Tuple(vec![
            atom_ok(),
            Term::List {
                elements: vec![Term::Integer(1)],
                tail: Box::new(Term::Integer(2)),
            },
        ]);
        assert!(
            parse_first_keys(reply).is_err(),
            "improper list must not parse"
        );
    }

    /// Both empty-list representations yield an empty key set.
    #[test]
    fn parse_first_keys_accepts_both_empty_list_shapes() {
        let decoded = Term::Tuple(vec![atom_ok(), Term::Nil]);
        assert_eq!(
            parse_first_keys(decoded).expect("nil keys"),
            Vec::<Term>::new()
        );

        let constructed = Term::Tuple(vec![
            atom_ok(),
            Term::List {
                elements: vec![],
                tail: Box::new(Term::Nil),
            },
        ]);
        assert_eq!(
            parse_first_keys(constructed).expect("constructed empty keys"),
            Vec::<Term>::new()
        );
    }

    // ---- parse_fixation: holder custody invariant ----

    /// OTP removes a holder when its counter reaches zero, so a
    /// zero-bearing holder contradicts the custody invariant; an empty
    /// holder list stays valid (temporary internal fixation).
    #[test]
    fn parse_fixation_rejects_zero_refcount_holder() {
        let reply = Term::Tuple(vec![
            Term::Integer(1000),
            proper(vec![Term::Tuple(vec![Term::Pid(pid(1)), Term::Integer(0)])]),
        ]);
        let result = parse_fixation(reply);
        assert!(
            matches!(
                result,
                Err(ReplyParseError::UnexpectedShape {
                    context: "ets:info fixation holder refcount",
                    ..
                })
            ),
            "{result:?}"
        );
    }

    #[test]
    fn parse_fixation_accepts_positive_refcount_and_empty_holders() {
        let with_holder = Term::Tuple(vec![
            Term::Integer(1000),
            proper(vec![Term::Tuple(vec![Term::Pid(pid(1)), Term::Integer(1)])]),
        ]);
        match parse_fixation(with_holder).expect("positive holder parses") {
            Some(EtsFixation::Fixed { holders, .. }) => {
                assert_eq!(holders, vec![(pid(1), 1)]);
            }
            other => panic!("expected Fixed, got {other:?}"),
        }

        let empty_holders = Term::Tuple(vec![Term::Integer(1000), proper(vec![])]);
        match parse_fixation(empty_holders).expect("empty holder list parses") {
            Some(EtsFixation::Fixed { holders, .. }) => assert!(holders.is_empty()),
            other => panic!("expected Fixed, got {other:?}"),
        }
    }

    #[test]
    fn parse_info_reads_owner_pid() {
        let proplist = proper(vec![Term::Tuple(vec![
            Term::Atom(Atom::known("owner")),
            Term::Pid(pid(2)),
        ])]);
        let info = parse_info(proplist, &[EtsInfoKey::Owner])
            .expect("parse info")
            .expect("table present");
        assert_eq!(info.owner, Some(pid(2)));
    }
}
