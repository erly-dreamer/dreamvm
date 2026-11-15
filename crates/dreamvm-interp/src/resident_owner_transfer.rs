use super::*;
use dreamvm_gc::ProcessTermScope;
use dreamvm_term::{RegionSetSemanticWorkspaceTransferRejection as Refusal, SchedulerTermLease};

pub(crate) trait Custody: Sized {
    type Flight: Send;
    type Forward;
    type Inverse;
    fn prepare(
        &self,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<(Self::Forward, Self::Inverse), Refusal>;
    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<Self::Inverse, Refusal>;
    fn validate_restore(
        source: &Self::Flight,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<(), Refusal>;
    fn withdraw(self, storage: Self::Forward) -> Self::Flight;
    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self;
}

pub(crate) type Flight<T> = <T as Custody>::Flight;
pub(crate) type Forward<T> = <T as Custody>::Forward;
pub(crate) type Inverse<T> = <T as Custody>::Inverse;

impl<T: Custody> Custody for Option<T> {
    type Flight = Option<T::Flight>;
    type Forward = Option<T::Forward>;
    type Inverse = Option<T::Inverse>;
    fn prepare(
        &self,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<(Self::Forward, Self::Inverse), Refusal> {
        match self {
            None => Ok((None, None)),
            Some(source) => source
                .prepare(scope, lease)
                .map(|(forward, inverse)| (Some(forward), Some(inverse))),
        }
    }
    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<Self::Inverse, Refusal> {
        source
            .as_ref()
            .map(|source| T::prepare_restore(source, scope, lease))
            .transpose()
    }
    fn validate_restore(
        source: &Self::Flight,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<(), Refusal> {
        if let Some(source) = source {
            T::validate_restore(source, scope, lease)?;
        }
        Ok(())
    }
    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        match (self, storage) {
            (Some(source), Some(storage)) => Some(source.withdraw(storage)),
            (None, None) => None,
            _ => panic!("custody storage must match its unchanged source"),
        }
    }
    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        match (source, storage) {
            (Some(source), Some(storage)) => Some(T::restore(source, storage)),
            (None, None) => None,
            _ => panic!("inverse custody storage must match its unchanged source"),
        }
    }
}

pub(crate) struct SequenceStorage<T, S> {
    values: Vec<T>,
    children: Vec<S>,
}
fn empty_sequence<T, S>(
    capacity: usize,
    children: usize,
) -> Result<SequenceStorage<T, S>, Refusal> {
    let mut values = Vec::new();
    let mut storage = Vec::new();
    values
        .try_reserve_exact(capacity)
        .map_err(|_| Refusal::Allocation)?;
    storage
        .try_reserve_exact(children)
        .map_err(|_| Refusal::Allocation)?;
    Ok(SequenceStorage {
        values,
        children: storage,
    })
}
impl<T: Custody> Custody for Vec<T> {
    type Flight = Vec<T::Flight>;
    type Forward = SequenceStorage<T::Flight, T::Forward>;
    type Inverse = SequenceStorage<T, T::Inverse>;
    fn prepare(
        &self,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<(Self::Forward, Self::Inverse), Refusal> {
        let mut forward = empty_sequence(self.capacity(), self.len())?;
        let mut inverse = empty_sequence(self.capacity(), self.len())?;
        for child in self {
            let (fwd, inv) = child.prepare(scope, lease)?;
            forward.children.push(fwd);
            inverse.children.push(inv);
        }
        Ok((forward, inverse))
    }
    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<Self::Inverse, Refusal> {
        let mut inverse = empty_sequence(source.capacity(), source.len())?;
        for child in source {
            inverse
                .children
                .push(T::prepare_restore(child, scope, lease)?);
        }
        Ok(inverse)
    }
    fn validate_restore(
        source: &Self::Flight,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<(), Refusal> {
        for child in source {
            T::validate_restore(child, scope, lease)?;
        }
        Ok(())
    }
    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let SequenceStorage {
            mut values,
            children,
        } = storage;
        assert!(values.is_empty());
        assert!(values.capacity() >= self.len());
        assert_eq!(self.len(), children.len());
        for (source, storage) in self.into_iter().zip(children) {
            values.push(source.withdraw(storage));
        }
        values
    }
    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let SequenceStorage {
            mut values,
            children,
        } = storage;
        assert!(values.is_empty());
        assert!(values.capacity() >= source.len());
        assert_eq!(source.len(), children.len());
        for (source, storage) in source.into_iter().zip(children) {
            values.push(T::restore(source, storage));
        }
        values
    }
}

// Fixed singleton holders retain their original boxed layout. Exact capacity
// is admitted before withdrawal so reconstructing the box cannot shrink/realloc.
impl<T: Custody, const N: usize> Custody for Box<[T; N]> {
    type Flight = Box<[T::Flight; N]>;
    type Forward = SequenceStorage<T::Flight, T::Forward>;
    type Inverse = SequenceStorage<T, T::Inverse>;
    fn prepare(
        &self,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<(Self::Forward, Self::Inverse), Refusal> {
        let mut forward = empty_sequence(N, N)?;
        let mut inverse = empty_sequence(N, N)?;
        if forward.values.capacity() != N || inverse.values.capacity() != N {
            return Err(Refusal::Allocation);
        }
        for child in self.iter() {
            let (fwd, inv) = child.prepare(scope, lease)?;
            forward.children.push(fwd);
            inverse.children.push(inv);
        }
        Ok((forward, inverse))
    }
    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<Self::Inverse, Refusal> {
        let mut inverse = empty_sequence(N, N)?;
        if inverse.values.capacity() != N {
            return Err(Refusal::Allocation);
        }
        for child in source.iter() {
            inverse
                .children
                .push(T::prepare_restore(child, scope, lease)?);
        }
        Ok(inverse)
    }
    fn validate_restore(
        source: &Self::Flight,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<(), Refusal> {
        for child in source.iter() {
            T::validate_restore(child, scope, lease)?;
        }
        Ok(())
    }
    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let original: Box<[T]> = self;
        let values = <Vec<T> as Custody>::withdraw(original.into_vec(), storage);
        assert_eq!(values.capacity(), N);
        values
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| unreachable!("exact singleton holder count"))
    }
    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let original: Box<[T::Flight]> = source;
        let values = <Vec<T> as Custody>::restore(original.into_vec(), storage);
        assert_eq!(values.capacity(), N);
        values
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| unreachable!("exact singleton holder count"))
    }
}

impl<T: Custody> Custody for crate::resident::ets::ReservedRetirementBox<T> {
    type Flight = crate::resident::ets::ReservedRetirementBox<T::Flight>;
    type Forward = crate::resident::ets::ReservedRetirementBox<T::Flight>;
    type Inverse = crate::resident::ets::ReservedRetirementBox<T>;
    fn prepare(
        &self,
        _scope: &mut ProcessTermScope<'_>,
        _lease: &SchedulerTermLease,
    ) -> Result<(Self::Forward, Self::Inverse), Refusal> {
        let forward = crate::resident::ets::ReservedRetirementBox::try_reserve()
            .map_err(|_| Refusal::Allocation)?;
        let inverse = crate::resident::ets::ReservedRetirementBox::try_reserve()
            .map_err(|_| Refusal::Allocation)?;
        Ok((forward, inverse))
    }
    fn prepare_restore(
        _source: &Self::Flight,
        _scope: &mut ProcessTermScope<'_>,
        _lease: &SchedulerTermLease,
    ) -> Result<Self::Inverse, Refusal> {
        crate::resident::ets::ReservedRetirementBox::try_reserve().map_err(|_| Refusal::Allocation)
    }
    fn validate_restore(
        _source: &Self::Flight,
        _scope: &mut ProcessTermScope<'_>,
        _lease: &SchedulerTermLease,
    ) -> Result<(), Refusal> {
        Ok(())
    }
    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        drop(self);
        storage
    }
    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        drop(source);
        storage
    }
}

macro_rules! cold_custody_box {
    ($(#[$meta:meta])* $vis:vis struct $Name:ident($inner_vis:vis $Inner:ty $(,)?);) => {
        $(#[$meta])*
        $vis struct $Name($inner_vis Box<[$Inner; 1]>);

        #[allow(dead_code)]
        impl $Name {
            #[inline]
            pub(crate) fn new_boxed(inner: $Inner) -> Self {
                Self(Box::new([inner]))
            }

            #[inline]
            #[allow(clippy::result_large_err)]
            pub(crate) fn try_new_boxed(inner: $Inner) -> Result<Self, $Inner> {
                let mut storage = Vec::new();
                if storage.try_reserve_exact(1).is_err() || storage.capacity() != 1 {
                    return Err(inner);
                }
                storage.push(inner);
                Ok(Self(
                    storage
                        .into_boxed_slice()
                        .try_into()
                        .unwrap_or_else(|_| unreachable!("exact singleton cold box")),
                ))
            }

            #[inline]
            pub(crate) fn into_inner(self) -> $Inner {
                let slice: Box<[$Inner]> = self.0;
                slice
                    .into_vec()
                    .pop()
                    .unwrap_or_else(|| unreachable!("singleton cold box"))
            }
        }

        impl core::ops::Deref for $Name {
            type Target = $Inner;
            #[inline]
            fn deref(&self) -> &Self::Target {
                &self.0[0]
            }
        }

        impl core::ops::DerefMut for $Name {
            #[inline]
            fn deref_mut(&mut self) -> &mut Self::Target {
                &mut self.0[0]
            }
        }

        impl $crate::resident_owner_transfer::Custody for $Name {
            type Flight = <Box<[$Inner; 1]> as $crate::resident_owner_transfer::Custody>::Flight;
            type Forward = <Box<[$Inner; 1]> as $crate::resident_owner_transfer::Custody>::Forward;
            type Inverse = <Box<[$Inner; 1]> as $crate::resident_owner_transfer::Custody>::Inverse;

            fn prepare(
                &self,
                scope: &mut dreamvm_gc::ProcessTermScope<'_>,
                lease: &dreamvm_term::SchedulerTermLease,
            ) -> Result<(Self::Forward, Self::Inverse), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
                <Box<[$Inner; 1]> as $crate::resident_owner_transfer::Custody>::prepare(&self.0, scope, lease)
            }

            fn prepare_restore(
                source: &Self::Flight,
                scope: &mut dreamvm_gc::ProcessTermScope<'_>,
                lease: &dreamvm_term::SchedulerTermLease,
            ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
                <Box<[$Inner; 1]> as $crate::resident_owner_transfer::Custody>::prepare_restore(source, scope, lease)
            }

            fn validate_restore(
                source: &Self::Flight,
                scope: &mut dreamvm_gc::ProcessTermScope<'_>,
                lease: &dreamvm_term::SchedulerTermLease,
            ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
                <Box<[$Inner; 1]> as $crate::resident_owner_transfer::Custody>::validate_restore(source, scope, lease)
            }

            fn withdraw(self, storage: Self::Forward) -> Self::Flight {
                <Box<[$Inner; 1]> as $crate::resident_owner_transfer::Custody>::withdraw(self.0, storage)
            }

            fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
                Self(<Box<[$Inner; 1]> as $crate::resident_owner_transfer::Custody>::restore(source, storage))
            }
        }
    };
}
pub(crate) use cold_custody_box;

macro_rules! cold_plain_box {
    ($(#[$meta:meta])* $vis:vis struct $Name:ident($inner_vis:vis $Inner:ty $(,)?);) => {
        $(#[$meta])*
        $vis struct $Name($inner_vis Box<[$Inner; 1]>);

        #[allow(dead_code)]
        impl $Name {
            #[inline]
            pub(crate) fn new_boxed(inner: $Inner) -> Self {
                Self(Box::new([inner]))
            }

            #[inline]
            #[allow(clippy::result_large_err)]
            pub(crate) fn try_new_boxed(inner: $Inner) -> Result<Self, $Inner> {
                let mut storage = Vec::new();
                if storage.try_reserve_exact(1).is_err() || storage.capacity() != 1 {
                    return Err(inner);
                }
                storage.push(inner);
                Ok(Self(
                    storage
                        .into_boxed_slice()
                        .try_into()
                        .unwrap_or_else(|_| unreachable!("exact singleton cold box")),
                ))
            }

            #[inline]
            pub(crate) fn into_inner(self) -> $Inner {
                let slice: Box<[$Inner]> = self.0;
                slice
                    .into_vec()
                    .pop()
                    .unwrap_or_else(|| unreachable!("singleton cold box"))
            }
        }

        impl core::ops::Deref for $Name {
            type Target = $Inner;
            #[inline]
            fn deref(&self) -> &Self::Target {
                &self.0[0]
            }
        }

        impl core::ops::DerefMut for $Name {
            #[inline]
            fn deref_mut(&mut self) -> &mut Self::Target {
                &mut self.0[0]
            }
        }
    };
}
pub(crate) use cold_plain_box;

pub(crate) struct ColdVec<T>(pub(crate) Option<Box<[Vec<T>; 1]>>);

impl<T> ColdVec<T> {
    pub(crate) const fn new() -> Self {
        Self(None)
    }

    #[inline]
    pub(crate) fn clear(&mut self) {
        if let Some(inner) = self.0.as_mut() {
            inner[0].clear();
        }
    }

    #[inline]
    pub(crate) fn pop(&mut self) -> Option<T> {
        self.0.as_mut().and_then(|inner| inner[0].pop())
    }

    pub(crate) fn try_reserve(
        &mut self,
        additional: usize,
    ) -> Result<(), std::collections::TryReserveError> {
        if self.0.is_none() {
            let mut slot = Vec::new();
            slot.try_reserve_exact(1)?;
            slot.push(Vec::new());
            self.0 = Some(
                slot.into_boxed_slice()
                    .try_into()
                    .unwrap_or_else(|_| unreachable!("singleton ColdVec box")),
            );
        }
        self.0.as_mut().expect("ColdVec box initialized")[0].try_reserve(additional)
    }

    pub(crate) fn push(&mut self, value: T) {
        self.0.get_or_insert_with(|| Box::new([Vec::new()]))[0].push(value);
    }
}

impl<T> core::ops::Deref for ColdVec<T> {
    type Target = [T];

    #[inline]
    fn deref(&self) -> &[T] {
        match self.0.as_ref() {
            Some(inner) => inner[0].as_slice(),
            None => &[],
        }
    }
}

impl<T> core::ops::DerefMut for ColdVec<T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut [T] {
        match self.0.as_mut() {
            Some(inner) => inner[0].as_mut_slice(),
            None => &mut [],
        }
    }
}

impl<'a, T> IntoIterator for &'a ColdVec<T> {
    type Item = &'a T;
    type IntoIter = core::slice::Iter<'a, T>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        (**self).iter()
    }
}

impl<'a, T> IntoIterator for &'a mut ColdVec<T> {
    type Item = &'a mut T;
    type IntoIter = core::slice::IterMut<'a, T>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        (**self).iter_mut()
    }
}

impl<T: Custody> Custody for ColdVec<T> {
    type Flight = ColdVec<T::Flight>;
    type Forward = <Option<Box<[Vec<T>; 1]>> as Custody>::Forward;
    type Inverse = <Option<Box<[Vec<T>; 1]>> as Custody>::Inverse;

    fn prepare(
        &self,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<(Self::Forward, Self::Inverse), Refusal> {
        <Option<Box<[Vec<T>; 1]>> as Custody>::prepare(&self.0, scope, lease)
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<Self::Inverse, Refusal> {
        <Option<Box<[Vec<T>; 1]>> as Custody>::prepare_restore(&source.0, scope, lease)
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<(), Refusal> {
        <Option<Box<[Vec<T>; 1]>> as Custody>::validate_restore(&source.0, scope, lease)
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        ColdVec(<Option<Box<[Vec<T>; 1]>> as Custody>::withdraw(
            self.0, storage,
        ))
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        ColdVec(<Option<Box<[Vec<T>; 1]>> as Custody>::restore(
            source.0, storage,
        ))
    }
}

impl Custody for dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspace {
    type Flight = dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspaceTransfer;
    type Forward = dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspaceOwnerTransferStorage;
    type Inverse = dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspaceOwnerRestoreStorage;
    fn prepare(
        &self,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<(Self::Forward, Self::Inverse), Refusal> {
        let forward =
            scope.prepare_map_update_semantic_workspace_owner_transfer_storage(lease, self)?;
        let inverse =
            scope.prepare_map_update_semantic_workspace_owner_rollback_storage(lease, self)?;
        Ok((forward, inverse))
    }
    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<Self::Inverse, Refusal> {
        scope.prepare_map_update_semantic_workspace_owner_restore_storage(lease, source)
    }
    fn validate_restore(
        source: &Self::Flight,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<(), Refusal> {
        scope.validate_map_update_semantic_workspace_owner_restore(lease, source)
    }
    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        self.into_prepared_owner_transfer(storage)
    }
    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        source.into_prepared_owner_restore(storage)
    }
}

impl Custody for dreamvm_term::PreparedGetMapElementsSelectionBatch {
    type Flight = dreamvm_term::PreparedGetMapElementsSelectionBatchTransfer;
    type Forward = dreamvm_term::PreparedGetMapElementsSelectionBatchOwnerTransferStorage;
    type Inverse = dreamvm_term::PreparedGetMapElementsSelectionBatchOwnerRestoreStorage;
    fn prepare(
        &self,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<(Self::Forward, Self::Inverse), Refusal> {
        let forward =
            scope.prepare_get_map_elements_selection_owner_transfer_storage(lease, self)?;
        let inverse =
            scope.prepare_get_map_elements_selection_owner_rollback_storage(lease, self)?;
        Ok((forward, inverse))
    }
    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<Self::Inverse, Refusal> {
        scope.prepare_get_map_elements_selection_owner_restore_storage(lease, source)
    }
    fn validate_restore(
        source: &Self::Flight,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<(), Refusal> {
        scope.validate_get_map_elements_selection_owner_restore(lease, source)
    }
    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        self.into_prepared_owner_transfer(storage)
    }
    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        source.into_prepared_owner_restore(storage)
    }
}

impl Custody for dreamvm_term::RegionSetPortableHashSession {
    type Flight = dreamvm_term::RegionSetPortableHashSessionTransfer;
    type Forward = dreamvm_term::RegionSetPortableHashSessionOwnerTransferStorage;
    type Inverse = dreamvm_term::RegionSetPortableHashSessionOwnerRestoreStorage;
    fn prepare(
        &self,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<(Self::Forward, Self::Inverse), Refusal> {
        let forward = scope.prepare_portable_hash_session_owner_transfer_storage(lease, self)?;
        let inverse = scope.prepare_portable_hash_session_owner_rollback_storage(lease, self)?;
        Ok((forward, inverse))
    }
    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<Self::Inverse, Refusal> {
        scope.prepare_portable_hash_session_owner_restore_storage(lease, source)
    }
    fn validate_restore(
        source: &Self::Flight,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<(), Refusal> {
        scope.validate_portable_hash_session_owner_restore(lease, source)
    }
    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        self.into_prepared_owner_transfer(storage)
    }
    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        source.into_prepared_owner_restore(storage)
    }
}

impl Custody for dreamvm_gc::ProcessOwnedTermCohortDetachSession {
    type Flight = dreamvm_gc::ProcessOwnedTermCohortDetachSessionTransfer;
    type Forward = dreamvm_gc::ProcessOwnedTermCohortDetachSessionOwnerTransferStorage;
    type Inverse = dreamvm_gc::ProcessOwnedTermCohortDetachSessionOwnerRestoreStorage;
    fn prepare(
        &self,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<(Self::Forward, Self::Inverse), Refusal> {
        let forward = self.prepare_owner_transfer_storage(scope, lease)?;
        let inverse = self.prepare_owner_rollback_storage(scope, lease)?;
        Ok((forward, inverse))
    }
    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<Self::Inverse, Refusal> {
        source.prepare_owner_restore_storage(scope, lease)
    }
    fn validate_restore(
        source: &Self::Flight,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<(), Refusal> {
        source.validate_owner_restore(scope, lease)
    }
    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        self.into_prepared_owner_transfer(storage)
    }
    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        source.into_prepared_owner_restore(storage)
    }
}

impl Custody for dreamvm_process::ResidentSendSourceDetachSession {
    type Flight = dreamvm_process::ResidentSendSourceDetachSessionTransfer;
    type Forward = dreamvm_process::ResidentSendSourceDetachSessionOwnerTransferStorage;
    type Inverse = dreamvm_process::ResidentSendSourceDetachSessionOwnerRestoreStorage;
    fn prepare(
        &self,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<(Self::Forward, Self::Inverse), Refusal> {
        let forward = self.prepare_owner_transfer_storage(scope, lease)?;
        let inverse = self.prepare_owner_rollback_storage(scope, lease)?;
        Ok((forward, inverse))
    }
    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<Self::Inverse, Refusal> {
        source.prepare_owner_restore_storage(scope, lease)
    }
    fn validate_restore(
        source: &Self::Flight,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<(), Refusal> {
        source.validate_owner_restore(scope, lease)
    }
    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        self.into_prepared_owner_transfer(storage)
    }
    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        source.into_prepared_owner_restore(storage)
    }
}

impl Custody for dreamvm_gc::ProcessSelectedOwnedSendPreparation {
    type Flight = dreamvm_gc::ProcessSelectedOwnedSendPreparationTransfer;
    type Forward = dreamvm_term::RegionSetFragmentDetachSessionOwnerTransferStorage;
    type Inverse = dreamvm_term::RegionSetFragmentDetachSessionOwnerRestoreStorage;
    fn prepare(
        &self,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<(Self::Forward, Self::Inverse), Refusal> {
        let forward = self.prepare_owner_transfer_storage(scope, lease)?;
        let inverse = self.prepare_owner_rollback_storage(scope, lease)?;
        Ok((forward, inverse))
    }
    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<Self::Inverse, Refusal> {
        source.prepare_owner_restore_storage(scope, lease)
    }
    fn validate_restore(
        source: &Self::Flight,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<(), Refusal> {
        source.validate_owner_restore(scope, lease)
    }
    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        self.into_prepared_owner_transfer(storage)
    }
    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        source.into_prepared_owner_restore(storage)
    }
}

impl Custody for dreamvm_term::PreparedTermBuildPlan {
    type Flight = dreamvm_term::PreparedTermBuildPlanTransfer;
    type Forward = ();
    type Inverse = ();
    fn prepare(
        &self,
        _: &mut ProcessTermScope<'_>,
        _: &SchedulerTermLease,
    ) -> Result<((), ()), Refusal> {
        Ok(((), ()))
    }
    fn prepare_restore(
        _: &Self::Flight,
        _: &mut ProcessTermScope<'_>,
        _: &SchedulerTermLease,
    ) -> Result<(), Refusal> {
        Ok(())
    }
    fn validate_restore(
        _: &Self::Flight,
        _: &mut ProcessTermScope<'_>,
        _: &SchedulerTermLease,
    ) -> Result<(), Refusal> {
        Ok(())
    }
    fn withdraw(self, _: ()) -> Self::Flight {
        self.into_transfer()
    }
    fn restore(source: Self::Flight, _: ()) -> Self {
        source.restore()
    }
}

impl Custody for dreamvm_term::SelectedTermBuildSession {
    type Flight = dreamvm_term::SelectedTermBuildSessionTransfer;
    type Forward = ();
    type Inverse = ();
    fn prepare(
        &self,
        _: &mut ProcessTermScope<'_>,
        _: &SchedulerTermLease,
    ) -> Result<((), ()), Refusal> {
        Ok(((), ()))
    }
    fn prepare_restore(
        _: &Self::Flight,
        _: &mut ProcessTermScope<'_>,
        _: &SchedulerTermLease,
    ) -> Result<(), Refusal> {
        Ok(())
    }
    fn validate_restore(
        _: &Self::Flight,
        _: &mut ProcessTermScope<'_>,
        _: &SchedulerTermLease,
    ) -> Result<(), Refusal> {
        Ok(())
    }
    fn withdraw(self, _: ()) -> Self::Flight {
        self.into_transfer()
    }
    fn restore(source: Self::Flight, _: ()) -> Self {
        source.restore()
    }
}

impl Custody for selected_call_trace::SourceRequest {
    type Flight = selected_call_trace::SourceRequestTransfer;
    type Forward = ();
    type Inverse = ();
    fn prepare(
        &self,
        _: &mut ProcessTermScope<'_>,
        _: &SchedulerTermLease,
    ) -> Result<((), ()), Refusal> {
        Ok(((), ()))
    }
    fn prepare_restore(
        _: &Self::Flight,
        _: &mut ProcessTermScope<'_>,
        _: &SchedulerTermLease,
    ) -> Result<(), Refusal> {
        Ok(())
    }
    fn validate_restore(
        _: &Self::Flight,
        _: &mut ProcessTermScope<'_>,
        _: &SchedulerTermLease,
    ) -> Result<(), Refusal> {
        Ok(())
    }
    fn withdraw(self, _: ()) -> Self::Flight {
        self.into_transfer()
    }
    fn restore(source: Self::Flight, _: ()) -> Self {
        source.restore()
    }
}

impl Custody for (Vec<OwnedTerm>, PreparedTermBuildPlan) {
    type Flight = (Vec<OwnedTerm>, Flight<PreparedTermBuildPlan>);
    type Forward = Forward<PreparedTermBuildPlan>;
    type Inverse = Inverse<PreparedTermBuildPlan>;
    fn prepare(
        &self,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<(Self::Forward, Self::Inverse), Refusal> {
        self.1.prepare(scope, lease)
    }
    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<Self::Inverse, Refusal> {
        <PreparedTermBuildPlan as Custody>::prepare_restore(&source.1, scope, lease)
    }
    fn validate_restore(
        source: &Self::Flight,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<(), Refusal> {
        <PreparedTermBuildPlan as Custody>::validate_restore(&source.1, scope, lease)
    }
    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        (self.0, self.1.withdraw(storage))
    }
    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        (
            source.0,
            <PreparedTermBuildPlan as Custody>::restore(source.1, storage),
        )
    }
}

impl Custody
    for (
        ResidentEtsDetachSource,
        dreamvm_gc::ProcessOwnedTermCohortDetachSession,
    )
{
    type Flight = (
        ResidentEtsDetachSource,
        Flight<dreamvm_gc::ProcessOwnedTermCohortDetachSession>,
    );
    type Forward = Forward<dreamvm_gc::ProcessOwnedTermCohortDetachSession>;
    type Inverse = Inverse<dreamvm_gc::ProcessOwnedTermCohortDetachSession>;
    fn prepare(
        &self,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<(Self::Forward, Self::Inverse), Refusal> {
        self.1.prepare(scope, lease)
    }
    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<Self::Inverse, Refusal> {
        <dreamvm_gc::ProcessOwnedTermCohortDetachSession as Custody>::prepare_restore(
            &source.1, scope, lease,
        )
    }
    fn validate_restore(
        source: &Self::Flight,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<(), Refusal> {
        <dreamvm_gc::ProcessOwnedTermCohortDetachSession as Custody>::validate_restore(
            &source.1, scope, lease,
        )
    }
    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        (self.0, self.1.withdraw(storage))
    }
    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        (
            source.0,
            <dreamvm_gc::ProcessOwnedTermCohortDetachSession as Custody>::restore(
                source.1, storage,
            ),
        )
    }
}

impl Custody for dreamvm_error::YieldingBifStart {
    type Flight = dreamvm_error::YieldingBifStartTransfer;
    type Forward = ();
    type Inverse = ();
    fn prepare(
        &self,
        _: &mut ProcessTermScope<'_>,
        _: &SchedulerTermLease,
    ) -> Result<((), ()), Refusal> {
        Ok(((), ()))
    }
    fn prepare_restore(
        _: &Self::Flight,
        _: &mut ProcessTermScope<'_>,
        _: &SchedulerTermLease,
    ) -> Result<(), Refusal> {
        Ok(())
    }
    fn validate_restore(
        _: &Self::Flight,
        _: &mut ProcessTermScope<'_>,
        _: &SchedulerTermLease,
    ) -> Result<(), Refusal> {
        Ok(())
    }
    fn withdraw(self, _: ()) -> Self::Flight {
        self.into_transfer()
    }
    fn restore(source: Self::Flight, _: ()) -> Self {
        source.restore()
    }
}

// Pin qualification uses the original weak receipt and complete holder preflight.
impl Custody for dreamvm_term::RegionSetPinnedTerm {
    type Flight = dreamvm_term::RegionSetPinnedTermTransfer;
    type Forward = dreamvm_term::RegionSetPinnedTermOwnerTransferStorage;
    type Inverse = dreamvm_term::RegionSetPinnedTermOwnerRestoreStorage;
    fn prepare(
        &self,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<(Self::Forward, Self::Inverse), Refusal> {
        scope
            .prepare_pinned_term_owner_transfer_storage(lease, self)
            .map_err(Refusal::Pin)
    }
    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<Self::Inverse, Refusal> {
        scope
            .prepare_pinned_term_owner_restore_storage(lease, source)
            .map_err(Refusal::Pin)
    }
    fn validate_restore(
        source: &Self::Flight,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<(), Refusal> {
        scope
            .validate_pinned_term_owner_restore(lease, source)
            .map_err(Refusal::Pin)
    }
    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        self.into_prepared_owner_transfer(storage)
    }
    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        source.into_prepared_owner_restore(storage)
    }
}

impl Custody for dreamvm_gc::PreparedProcessRegionTermTailBuild {
    type Flight = dreamvm_gc::PreparedProcessRegionTermTailBuildTransfer;
    type Forward = ();
    type Inverse = ();
    fn prepare(
        &self,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<((), ()), Refusal> {
        self.validate_owner_transfer(scope, lease)?;
        Ok(((), ()))
    }
    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<(), Refusal> {
        source.validate_owner_restore(scope, lease)
    }
    fn validate_restore(
        source: &Self::Flight,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<(), Refusal> {
        source.validate_owner_restore(scope, lease)
    }
    fn withdraw(self, (): ()) -> Self::Flight {
        self.into_owner_transfer()
    }
    fn restore(source: Self::Flight, (): ()) -> Self {
        source.restore()
    }
}
pub(crate) mod custody;
