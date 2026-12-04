//! Public value types: [`CoverData`], [`CoverItem`], [`Bump`].

use std::path::{Path, PathBuf};

use erly_symbols::Atom;

/// A parsed `.coverdata` file.
///
/// Items appear in file order. A `FileDecl` precedes its module's
/// bumps within a single export pass; the format does **not** enforce
/// global uniqueness, so the same module may appear in multiple
/// `FileDecl` items when a file is the concatenation of several
/// exports or when a re-export of imported data round-trips through
/// `cover_server`. The parser preserves whatever ordering the file
/// carries; callers that want a flat `{module -> bumps}` view
/// aggregate themselves.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CoverData {
    /// File-system path the data was loaded from. `Some` when
    /// constructed via [`crate::cover::open`]; `None` for
    /// [`crate::cover::parse`]. Under the `serde` feature a
    /// deserialize restores whatever path was serialized.
    pub(crate) path: Option<PathBuf>,
    /// All items in file order.
    pub(crate) items: Vec<CoverItem>,
}

impl CoverData {
    /// Construct a [`CoverData`] from a pre-built item list.
    ///
    /// Used by caller-side composition: merging several coverage
    /// exports into one in-memory aggregate, building an enriched
    /// view for diff or analysis, and constructing fixtures in
    /// tests without round-tripping through the framing parser.
    ///
    /// The result carries no [`Path`]: it did not come from a file.
    /// Callers reading the path with [`CoverData::path`] must
    /// handle the `None` case.
    ///
    /// This is **not** a write path. The crate is read-only: there
    /// is no encoder back to the on-disk `.coverdata` framing, and
    /// the result of this constructor is not consumable by
    /// `cover:import/1`. The constructor exists to let downstream
    /// tooling carry an in-memory `CoverData` shape without
    /// inventing a parallel type.
    pub fn from_items(items: Vec<CoverItem>) -> CoverData {
        CoverData { path: None, items }
    }

    /// Path the data was loaded from, when [`crate::cover::open`] was used.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// All items in file order.
    pub fn items(&self) -> &[CoverItem] {
        &self.items
    }

    /// Iterate `(module, source_path)` pairs, one per `FileDecl` item,
    /// in file order. Other item kinds are skipped.
    pub fn modules(&self) -> impl Iterator<Item = (&Atom, &str)> + '_ {
        self.items.iter().filter_map(|item| match item {
            CoverItem::FileDecl {
                module,
                source_path,
            } => Some((module, source_path.as_str())),
            CoverItem::Bump(_) => None,
        })
    }

    /// Iterate every [`Bump`] in file order. `FileDecl` items are
    /// skipped.
    pub fn bumps(&self) -> impl Iterator<Item = &Bump> + '_ {
        self.items.iter().filter_map(|item| match item {
            CoverItem::Bump(b) => Some(b),
            CoverItem::FileDecl { .. } => None,
        })
    }

    /// Number of items in the file (`FileDecl` plus `Bump`).
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// `true` when the file contained no items (empty or zero-byte).
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

/// One framed item from a `.coverdata` file.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum CoverItem {
    /// `{file, Module, FilePath}`, declaring the source file path
    /// for the module whose bumps follow. Cover writes whatever
    /// string the BEAM file's `compile_info` carried; the parser
    /// preserves it verbatim and does not normalise.
    FileDecl {
        /// Module name as the source term carried it.
        module: Atom,
        /// Source file path as the source term carried it.
        source_path: String,
    },
    /// `{#bump{...}, Count}`, one bump-counter entry.
    Bump(Bump),
}

/// A single bump counter, mirroring `cover.erl`'s `#bump{}` record
/// in `lib/tools/src/cover.erl`.
///
/// `clause` and `line` use `u32`; `count` uses `u64` (long-running
/// workloads can plausibly exceed `u32::MAX`). `#bump{}` itself
/// declares its fields as unbounded `integer()`; values exceeding
/// the destination type's range surface as
/// [`crate::cover::CoverError::InvalidInteger`] rather than silently
/// truncating.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Bump {
    /// Module the bump belongs to.
    pub module: Atom,
    /// Function the bump belongs to.
    pub function: Atom,
    /// Function arity.
    pub arity: u32,
    /// Clause index within the function (1-based, matching the
    /// abstract form's clause ordering).
    pub clause: u32,
    /// Source line for the executable expression this bump counts.
    pub line: u32,
    /// Number of times this bump fired during the recorded workload.
    pub count: u64,
}
