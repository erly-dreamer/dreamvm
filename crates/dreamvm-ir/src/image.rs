//! Portable atom and term images: the module-local identity and value
//! tables that travel with a lowered module.

use std::cell::RefCell;
use std::num::{NonZeroU32, NonZeroU64};
use std::sync::Arc;

use erly_symbols::Atom;
use rustc_hash::FxHashSet;

use crate::IrError;
/// Process-local identity of one portable module image.
///
/// Numeric atom loci have meaning only inside the image that minted them.
/// Carrying this private brand in every locus makes a same-ordinal crossover
/// reject before lookup instead of selecting another module's atom.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct PortableAtomImageId(NonZeroU64);

impl PortableAtomImageId {
    pub(crate) fn mint() -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};

        static NEXT: AtomicU64 = AtomicU64::new(1);
        let value = NEXT
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
                current.checked_add(1)
            })
            .expect("portable module atom image identity exhausted");
        Self(NonZeroU64::new(value).expect("portable image identities start at one"))
    }
}

/// Process-local identity of one portable module term image.
///
/// Term loci use the same private-brand rule as atom loci: an ordinal alone
/// never identifies an entry, because another module image may carry a
/// different value at that ordinal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct PortableTermImageId(NonZeroU32);

impl PortableTermImageId {
    pub(crate) fn mint() -> Self {
        use std::sync::atomic::{AtomicU32, Ordering};

        static NEXT: AtomicU32 = AtomicU32::new(1);
        let value = NEXT
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
                current.checked_add(1)
            })
            .expect("portable module term image identity exhausted");
        Self(NonZeroU32::new(value).expect("portable image identities start at one"))
    }
}

/// Opaque atom locus in one [`PortableModuleAtomImage`].
///
/// Executable IR stores this module-relative value instead of a VM-packed
/// [`dreamvm_term::AtomIndex`]. The canonical atom identity lives once in the
/// module image and activation resolves it independently in each destination
/// VM.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ModuleAtomIndex {
    image: PortableAtomImageId,
    ordinal: u32,
}

impl ModuleAtomIndex {
    pub(crate) const fn ordinal(self) -> u32 {
        self.ordinal
    }
}

/// Complete immutable canonical atom image for one [`crate::DreamModule`].
///
/// Entries are unique canonical identities in first-occurrence order. Equal
/// names reuse one locus, unlike term-image roots whose distinct source LitT
/// positions remain distinct even when their values compare equal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortableModuleAtomImage {
    id: PortableAtomImageId,
    atoms: Arc<[Atom]>,
}

impl PortableModuleAtomImage {
    /// Retain one exact ordered image, rejecting duplicate identities.
    ///
    /// # Errors
    ///
    /// Returns an error when the image is too large, its bookkeeping storage
    /// cannot be reserved, or one canonical identity occurs more than once.
    pub fn new(atoms: Vec<Atom>) -> Result<Self, IrError> {
        u32::try_from(atoms.len()).map_err(|_| IrError::ModuleAtomImageIndexOverflow)?;
        let mut seen = FxHashSet::default();
        seen.try_reserve(atoms.len())
            .map_err(|_| IrError::ModuleAtomImageStorage)?;
        for atom in &atoms {
            if !seen.insert(atom.clone()) {
                return Err(IrError::DuplicateModuleAtom(atom.as_str().to_owned()));
            }
        }
        Ok(Self {
            id: PortableAtomImageId::mint(),
            atoms: atoms.into(),
        })
    }

    /// Build an image while retaining the first occurrence of each identity.
    ///
    /// # Errors
    ///
    /// Returns an error when the image is too large or its bookkeeping
    /// storage cannot be reserved.
    pub fn deduplicated(atoms: impl IntoIterator<Item = Atom>) -> Result<Self, IrError> {
        let builder = PortableAtomImageBuilder::new();
        for atom in atoms {
            builder.intern(&atom)?;
        }
        Ok(builder.finish())
    }

    /// Number of canonical atoms retained by this module.
    #[must_use]
    pub fn len(&self) -> usize {
        self.atoms.len()
    }

    /// Whether the module carries no canonical atoms.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.atoms.is_empty()
    }

    /// Resolve a locus minted by this exact image.
    #[must_use]
    pub fn get(&self, index: ModuleAtomIndex) -> Option<&Atom> {
        if index.image != self.id {
            return None;
        }
        self.atoms.get(index.ordinal as usize)
    }

    /// Project one exact-image locus through an equally dense activated image.
    ///
    /// This is the only runtime projection of the private ordinal. It rejects
    /// a foreign locus or a value image whose extent differs from this atom
    /// image before indexing, so callers cannot accidentally pair coordinates
    /// and values from different module generations.
    #[doc(hidden)]
    #[must_use]
    pub fn project_dense<'values, T>(
        &self,
        index: ModuleAtomIndex,
        values: &'values [T],
    ) -> Option<&'values T> {
        if values.len() != self.atoms.len() || index.image != self.id {
            return None;
        }
        values.get(index.ordinal as usize)
    }

    /// Find the locus for one canonical identity in this image.
    #[must_use]
    pub fn locus_of(&self, atom: &Atom) -> Option<ModuleAtomIndex> {
        let ordinal = self.atoms.iter().position(|candidate| candidate == atom)?;
        Some(ModuleAtomIndex {
            image: self.id,
            ordinal: u32::try_from(ordinal).ok()?,
        })
    }

    /// Iterate canonical identities in image order.
    pub fn iter(&self) -> std::slice::Iter<'_, Atom> {
        self.atoms.iter()
    }

    pub(crate) fn shared_atoms(&self) -> Arc<[Atom]> {
        Arc::clone(&self.atoms)
    }

    /// Iterate every qualified locus in image order.
    pub fn indices(&self) -> impl ExactSizeIterator<Item = ModuleAtomIndex> + '_ {
        (0..self.atoms.len()).map(|ordinal| ModuleAtomIndex {
            image: self.id,
            ordinal: ordinal as u32,
        })
    }

    pub(crate) fn locus_at(&self, ordinal: u32) -> Option<ModuleAtomIndex> {
        ((ordinal as usize) < self.atoms.len()).then_some(ModuleAtomIndex {
            image: self.id,
            ordinal,
        })
    }
}

pub(crate) struct PortableAtomImageBuilder {
    id: PortableAtomImageId,
    atoms: RefCell<Vec<Atom>>,
    loci: RefCell<rustc_hash::FxHashMap<Atom, ModuleAtomIndex>>,
}

impl PortableAtomImageBuilder {
    pub(crate) fn new() -> Self {
        Self {
            id: PortableAtomImageId::mint(),
            atoms: RefCell::new(Vec::new()),
            loci: RefCell::new(rustc_hash::FxHashMap::default()),
        }
    }

    pub(crate) fn intern(&self, atom: &Atom) -> Result<ModuleAtomIndex, IrError> {
        if let Some(index) = self.loci.borrow().get(atom) {
            return Ok(*index);
        }
        let mut atoms = self.atoms.borrow_mut();
        let mut loci = self.loci.borrow_mut();
        let ordinal =
            u32::try_from(atoms.len()).map_err(|_| IrError::ModuleAtomImageIndexOverflow)?;
        let index = ModuleAtomIndex {
            image: self.id,
            ordinal,
        };
        atoms
            .try_reserve(1)
            .map_err(|_| IrError::ModuleAtomImageStorage)?;
        loci.try_reserve(1)
            .map_err(|_| IrError::ModuleAtomImageStorage)?;
        atoms.push(atom.clone());
        loci.insert(atom.clone(), index);
        Ok(index)
    }

    pub(crate) fn resolve(&self, index: ModuleAtomIndex) -> Atom {
        assert_eq!(index.image, self.id, "foreign lowering atom locus");
        self.atoms.borrow()[index.ordinal as usize].clone()
    }

    pub(crate) fn finish(self) -> PortableModuleAtomImage {
        PortableModuleAtomImage {
            id: self.id,
            atoms: self.atoms.into_inner().into(),
        }
    }
}

/// One portable module value selected by executable IR.
///
/// Process-independent scalar values remain inline. Every boxed value names
/// one entry in [`PortableModuleTermImage`] by the private complete-image
/// [`ModuleTermIndex`] namespace. The image begins with the source `LitT` table
/// and appends boxed inline operands and module metadata in deterministic
/// lowering order, so an instruction never owns a `Term` or detached heap.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ModuleValue {
    /// A signed immediate that activation proves fits the resident small
    /// integer representation.
    Small(i64),
    /// Exact atom entry in this module generation's portable atom image.
    Atom(ModuleAtomIndex),
    /// The empty list.
    Nil,
    /// Exact entry in this module generation's portable term image.
    Image(ModuleTermIndex),
}

/// Opaque locus in one [`PortableModuleTermImage`].
///
/// This is deliberately distinct from erly's source [`dreamvm_loader::LiteralIndex`]:
/// LitT occurrences retain that provenance only while lowering validates the
/// source image. The complete DREAM image also contains non-LitT roots, so its
/// runtime-facing loci belong to this private module-relative namespace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ModuleTermIndex {
    pub(crate) image: PortableTermImageId,
    pub(crate) ordinal: u32,
}

impl ModuleTermIndex {
    pub(crate) fn from_ordinal(
        image: PortableTermImageId,
        ordinal: usize,
    ) -> Result<Self, IrError> {
        u32::try_from(ordinal)
            .map(|ordinal| Self { image, ordinal })
            .map_err(|_| IrError::ModuleTermImageIndexOverflow)
    }

    pub(crate) const fn ordinal(self) -> u32 {
        self.ordinal
    }
}

impl ModuleValue {
    /// Return the inline small integer, when this value is one.
    #[must_use]
    pub const fn as_small(&self) -> Option<i64> {
        match self {
            Self::Small(value) => Some(*value),
            Self::Atom(_) | Self::Nil | Self::Image(_) => None,
        }
    }
}

/// One zero-environment local fun retained before VM activation.
///
/// This is the only image family that is not an ETF value. Its canonical
/// atoms and module-relative declaration scalars are portable; activation
/// joins them to the exact installed module generation.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PortableLocalFun {
    /// Canonical module identity.
    pub module: erly_symbols::Atom,
    /// Canonical function identity selected by the validated FunT projection.
    pub function: erly_symbols::Atom,
    /// Callable arity after excluding captured variables.
    pub arity: u32,
    /// Validated function entry label.
    pub fun_label: u32,
    /// Modern FunT identity index.
    pub index: u32,
    /// Signed legacy table index.
    pub old_index: i32,
    /// Legacy uniqueness word.
    pub old_uniq: u32,
    /// Exact module digest for a raw module generation.
    pub new_uniq: Option<[u8; 16]>,
}

/// One appended portable value retained by a module generation before VM
/// activation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PortableModuleTerm {
    /// Canonical ETF graph from LitT, Attr, CInf, a record default, or a boxed
    /// inline operand.
    Etf(erly_etf::Term),
    /// Validated zero-environment local fun literal.
    LocalFun(PortableLocalFun),
}

/// Borrowed portable image entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortableModuleTermRef<'a> {
    /// Canonical ETF graph.
    Etf(&'a erly_etf::Term),
    /// Validated zero-environment local fun literal.
    LocalFun(&'a PortableLocalFun),
}

/// Complete immutable portable term image for one [`crate::DreamModule`].
///
/// The first entries preserve source LitT order exactly. Later entries are
/// boxed non-LitT constants appended by the single lowering pass. Occurrences
/// retain only [`ModuleTermIndex`], so equal values at distinct source
/// indices remain distinct roots and no runtime owner exists before
/// activation.
#[derive(Debug, PartialEq, Eq)]
pub struct PortableModuleTermImage {
    id: PortableTermImageId,
    pub(crate) source_literals: dreamvm_loader::PortableModuleLiteralImage,
    pub(crate) appended: Vec<PortableModuleTerm>,
}

impl PortableModuleTermImage {
    pub(crate) fn empty() -> Self {
        Self::from_parts(
            dreamvm_loader::PortableModuleLiteralImage::new(Vec::new()),
            Vec::new(),
        )
    }

    pub(crate) fn from_parts(
        source_literals: dreamvm_loader::PortableModuleLiteralImage,
        appended: Vec<PortableModuleTerm>,
    ) -> Self {
        Self::from_parts_with_id(PortableTermImageId::mint(), source_literals, appended)
    }

    pub(crate) fn from_parts_with_id(
        id: PortableTermImageId,
        source_literals: dreamvm_loader::PortableModuleLiteralImage,
        appended: Vec<PortableModuleTerm>,
    ) -> Self {
        Self {
            id,
            source_literals,
            appended,
        }
    }

    /// Number of stable portable entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.source_literals.len() + self.appended.len()
    }

    /// Whether the image has no entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.source_literals.is_empty() && self.appended.is_empty()
    }

    /// Borrow one exact portable entry.
    #[must_use]
    pub fn get(&self, index: ModuleTermIndex) -> Option<PortableModuleTermRef<'_>> {
        if index.image != self.id {
            return None;
        }
        let ordinal = index.ordinal as usize;
        if ordinal < self.source_literals.len() {
            return self
                .source_literals
                .get(dreamvm_loader::LiteralIndex::new(index.ordinal))
                .map(PortableModuleTermRef::Etf);
        }
        match self
            .appended
            .get(ordinal.checked_sub(self.source_literals.len())?)?
        {
            PortableModuleTerm::Etf(value) => Some(PortableModuleTermRef::Etf(value)),
            PortableModuleTerm::LocalFun(value) => Some(PortableModuleTermRef::LocalFun(value)),
        }
    }

    /// Project one exact-image locus through an equally dense activated image.
    ///
    /// The private ordinal never leaves this image authority. A foreign locus
    /// or mismatched value extent fails before indexing.
    #[doc(hidden)]
    #[must_use]
    pub fn project_dense<'values, T>(
        &self,
        index: ModuleTermIndex,
        values: &'values [T],
    ) -> Option<&'values T> {
        if values.len() != self.len() || index.image != self.id {
            return None;
        }
        values.get(index.ordinal as usize)
    }

    /// Iterate entries in their stable image order.
    pub fn iter(&self) -> impl Iterator<Item = PortableModuleTermRef<'_>> {
        self.source_literals
            .iter()
            .map(PortableModuleTermRef::Etf)
            .chain(self.appended.iter().map(|entry| match entry {
                PortableModuleTerm::Etf(value) => PortableModuleTermRef::Etf(value),
                PortableModuleTerm::LocalFun(value) => PortableModuleTermRef::LocalFun(value),
            }))
    }

    /// Iterate the exact typed loci in stable image order.
    ///
    /// The returned values remain qualified only by the image that produced
    /// them. Runtime activation pairs this iterator with the complete
    /// VM-qualified literal cohort instead of projecting a raw ordinal.
    ///
    /// # Panics
    ///
    /// Panics only if a constructed image exceeds the locus domain. Image
    /// construction rejects that state before publication.
    pub fn indices(&self) -> impl ExactSizeIterator<Item = ModuleTermIndex> + '_ {
        (0..self.len()).map(|ordinal| {
            ModuleTermIndex::from_ordinal(self.id, ordinal)
                .expect("a constructed portable image has only representable loci")
        })
    }
}
