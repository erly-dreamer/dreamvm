//! Normalize decoded record definitions and values in their final storage.

use super::*;

#[derive(Clone, Copy)]
struct RecordRows {
    names: usize,
    order: usize,
    slot: usize,
}

impl YoungCursor<'_> {
    pub(super) fn begin_decoded_record_definition(
        &mut self,
        fields: usize,
    ) -> Result<CopyDestination, YoungAllocError> {
        let arity = fields
            .checked_add(5)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let order = self.alloc_tuple_with(fields, |cursor, index| {
            cursor.small(i64::try_from(index).map_err(|_| RegionSetTermBuildRejection::Capacity)?)
        })?;
        let zero = self.small(0)?;
        let word = self.alloc_tuple_with(arity, |_, index| {
            Ok(match index {
                0 => order,
                1 => zero,
                _ => ExecutionWord::nil(),
            })
        })?;
        Ok(CopyDestination::DecodedRecordDefinition {
            word,
            first: self.fresh_copy_index(word)? + 1,
        })
    }

    fn decoded_record_atom(
        &self,
        index: usize,
    ) -> Result<&'static erly_symbols::Atom, YoungAllocError> {
        let word = self.core().young.words[index]
            .decode_execution()
            .map_err(invalid)?;
        let DecodedExecutionWord::Atom(atom) = word.decode().map_err(invalid)? else {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
        };
        crate::atom_registry::resolve(atom)
            .map(|entry| entry.atom_index().atom())
            .ok_or(RegionSetTermBuildRejection::AtomIdentity.into())
    }

    fn record_order(&self, rows: RecordRows, index: usize) -> Result<i64, YoungAllocError> {
        let word = self.core().young.words[rows.order + index]
            .decode_execution()
            .map_err(invalid)?;
        let DecodedExecutionWord::Small(value) = word.decode().map_err(invalid)? else {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
        };
        Ok(value)
    }

    fn set_record_order(
        &mut self,
        rows: RecordRows,
        index: usize,
        value: i64,
    ) -> Result<(), YoungAllocError> {
        let word = self.small(value)?;
        self.core_mut().young.words[rows.order + index] = ObjectStorageWord::execution(word);
        Ok(())
    }

    fn record_row_key(
        &self,
        rows: RecordRows,
        index: usize,
    ) -> Result<(u32, i64), YoungAllocError> {
        let word = self.core().young.words[rows.names + index]
            .decode_execution()
            .map_err(invalid)?;
        let DecodedExecutionWord::Atom(atom) = word.decode().map_err(invalid)? else {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
        };
        Ok((atom, self.record_order(rows, index)?))
    }

    fn swap_record_rows(
        &mut self,
        rows: RecordRows,
        left: usize,
        right: usize,
    ) -> Result<(), YoungAllocError> {
        self.core_mut()
            .young
            .words
            .swap(rows.names + left, rows.names + right);
        self.core_mut()
            .young
            .words
            .swap(rows.order + left, rows.order + right);
        let ColdRecord::NativeRecord(record) = &mut self.core_mut().cold[rows.slot].record else {
            return Err(invalid(()));
        };
        record.children.slots.swap(left + 1, right + 1);
        Ok(())
    }

    fn sift_record_rows(
        &mut self,
        rows: RecordRows,
        mut root: usize,
        end: usize,
    ) -> Result<(), YoungAllocError> {
        loop {
            let mut child = root
                .checked_mul(2)
                .and_then(|index| index.checked_add(1))
                .ok_or(RegionSetTermBuildRejection::Capacity)?;
            if child >= end {
                return Ok(());
            }
            if child + 1 < end
                && self.record_row_key(rows, child)? < self.record_row_key(rows, child + 1)?
            {
                child += 1;
            }
            if self.record_row_key(rows, root)? >= self.record_row_key(rows, child)? {
                return Ok(());
            }
            self.swap_record_rows(rows, root, child)?;
            root = child;
        }
    }

    pub(super) fn finish_decoded_record(&mut self, slot: usize) -> Result<(), YoungAllocError> {
        let (definition, fields) = match &self.core().cold[slot].record {
            ColdRecord::NativeRecord(record) => (record.definition(), record.field_count()),
            _ => return Err(invalid(())),
        };
        if self
            .with_term_ref(definition, |term| term.tuple_arity())?
            .map_err(invalid)?
            != fields.checked_add(5)
        {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
        }
        let first = self.fresh_copy_index(definition)? + 1;
        let module = self.decoded_record_atom(first + 2)?;
        let name = self.decoded_record_atom(first + 3)?;
        let exported = match self.decoded_record_atom(first + 4)?.as_str() {
            "true" => true,
            "false" => false,
            _ => return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into()),
        };
        for index in 0..fields {
            self.decoded_record_atom(first + 5 + index)?;
        }
        let hash = crate::execution_word::native_record_definition_hash(
            module,
            name,
            exported,
            fields,
            (0..fields).map(|index| {
                self.decoded_record_atom(first + 5 + index)
                    .expect("definition atoms were validated before hashing")
            }),
        )
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let hash = self.small(i64::from(hash))?;
        self.core_mut().young.words[first + 1] = ObjectStorageWord::execution(hash);
        let order = self.core().young.words[first]
            .decode_execution()
            .map_err(invalid)?;
        if self
            .with_term_ref(order, |term| term.tuple_arity())?
            .map_err(invalid)?
            != Some(fields)
        {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
        }
        if fields == 0 {
            return Ok(());
        }
        let rows = RecordRows {
            names: first + 5,
            order: self.fresh_copy_index(order)? + 1,
            slot,
        };
        for index in 0..fields {
            if usize::try_from(self.record_order(rows, index)?).ok() != Some(index) {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
            }
        }
        // Heap-sort actual names, values and original ordinals together.
        // The ordinal tie-breaker matches canonical preparation for equal names.
        for root in (0..fields / 2).rev() {
            self.sift_record_rows(rows, root, fields)?;
        }
        for end in (1..fields).rev() {
            self.swap_record_rows(rows, 0, end)?;
            self.sift_record_rows(rows, 0, end)?;
        }
        // Invert physical -> declaration in place. Negative entries mark only
        // this unpublished permutation; the finished tuple maps declaration
        // ordinals to physical value slots, as the ordinary definition does.
        for start in 0..fields {
            let value = self.record_order(rows, start)?;
            if value < 0 {
                continue;
            }
            let mut previous = start;
            let mut next = usize::try_from(value).map_err(invalid)?;
            while next != start {
                let following = usize::try_from(self.record_order(rows, next)?).map_err(invalid)?;
                self.set_record_order(rows, next, -(previous as i64) - 1)?;
                previous = next;
                next = following;
            }
            self.set_record_order(rows, start, -(previous as i64) - 1)?;
        }
        for index in 0..fields {
            let value = self.record_order(rows, index)?;
            self.set_record_order(rows, index, -value - 1)?;
        }
        Ok(())
    }
}
