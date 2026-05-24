//! The `HeapResolver` implementation.
//!
//! Builds a global address map from a parsed `CrashDump`, then resolves
//! `TermValue::HeapPointer` references by walking the map. See
//! `docs/crates/rizer-crashdump-resolver.md` for the full design.

use std::collections::{HashMap, HashSet};

use rizer_crashdump::{CrashDump, HeapEntry, MapData, TermValue};
use rizer_symbols::Pid;

use crate::{ResolveOptions, ResolvedTerm};

/// Which entity owns a heap address.
///
/// Returned by [`HeapResolver::owner_of`]. The three variants distinguish
/// the three distinct cases: a specific process owns the entry, the entry
/// lives in the shared literal area, or the address is not registered in the
/// resolver at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OwnerOf<'a> {
    /// A specific process owns this heap entry.
    Process(&'a Pid),
    /// The entry lives in the literal area (shared across the whole node,
    /// no single owning process).
    Literal,
    /// The address is not registered in this resolver (no heap entry was
    /// indexed at this address during construction).
    NotRegistered,
}

/// One entry in the global address map: the heap entry at that address and,
/// optionally, the pid of the process that owns it.
///
/// `None` owner means the entry lives in the literal area (shared across the
/// whole node, no single owning process).
struct AddressEntry<'cd> {
    entry: &'cd HeapEntry,
    owner: Option<&'cd Pid>,
}

/// A read-only resolver over a parsed `CrashDump<'a>`.
///
/// Builds a global `addr -> HeapEntry` map at construction, then resolves
/// `TermValue::HeapPointer` references by chasing through that map. The
/// borrowed design (borrowing from `CrashDump` rather than cloning entries)
/// keeps construction cost proportional to the number of heap entries without
/// duplicating allocation.
///
/// See `docs/crates/rizer-crashdump-resolver.md` for the design rationale,
/// cycle/sharing semantics, and sub-binary chain semantics.
///
/// # Lifetimes
///
/// - `'cd`: lifetime of the `CrashDump` this resolver borrows from.
/// - `'a`: lifetime of the source byte slice the `CrashDump` itself borrows.
pub struct HeapResolver<'cd, 'a> {
    /// Global address map: every (addr, HeapEntry) across all process heaps
    /// and the literal area. Entries borrow from the `CrashDump`; no clones.
    addr_map: HashMap<u64, AddressEntry<'cd>>,
    /// Binary map: every `BinaryData` keyed by its address.
    binary_map: HashMap<u64, &'cd [u8]>,
    /// Resolution options (depth limit, sharing semantics).
    options: ResolveOptions,
    /// Phantom to bind the `'a` lifetime from `CrashDump<'a>`.
    _marker: std::marker::PhantomData<&'cd CrashDump<'a>>,
}

impl<'cd, 'a> HeapResolver<'cd, 'a> {
    /// Build the global heap-state map from a crashdump that has had its
    /// term sections materialised (`load_all_terms` or per-section `parse_*`
    /// calls).
    ///
    /// Heaps still empty at construction time are simply not in the map;
    /// addresses referencing them resolve to `Unresolved`.
    pub fn new(cd: &'cd CrashDump<'a>) -> Self {
        Self::with_options(cd, ResolveOptions::default())
    }

    /// Build with explicit depth / sharing options.
    pub fn with_options(cd: &'cd CrashDump<'a>, options: ResolveOptions) -> Self {
        let mut addr_map = HashMap::new();
        let mut binary_map = HashMap::new();

        // Process heaps: each entry is owned by a specific pid.
        for heap in &cd.proc_heaps {
            let owner = &heap.pid;
            for (addr, entry) in &heap.entries {
                addr_map.insert(
                    *addr,
                    AddressEntry {
                        entry,
                        owner: Some(owner),
                    },
                );
            }
        }

        // Literal area: entries are shared, no owning pid.
        if let Some(lit) = &cd.literals {
            for (addr, entry) in &lit.entries {
                addr_map.insert(*addr, AddressEntry { entry, owner: None });
            }
        }

        // Binary sections: keyed by address, value is the decoded byte slice.
        for bin in &cd.binaries {
            binary_map.insert(bin.address, bin.data.as_slice());
        }

        HeapResolver {
            addr_map,
            binary_map,
            options,
            _marker: std::marker::PhantomData,
        }
    }

    /// Resolve a `TermValue` produced by `rizer-crashdump`, recursively
    /// chasing every embedded `HeapPointer`.
    ///
    /// A fresh visited set is created for this call; two adjacent calls on
    /// the same resolver are fully independent.
    pub fn resolve(&self, term: &TermValue) -> ResolvedTerm {
        let mut visited = HashSet::new();
        self.resolve_term(term, &mut visited, 0)
    }

    /// Resolve a pointer at a given address.
    ///
    /// Returns `ResolvedTerm::Unresolved { addr }` when no entry is registered
    /// at that address; cycles, depth cuts, and dangling sub-addresses surface
    /// as other typed `ResolvedTerm` variants. Never returns `None`.
    pub fn resolve_at(&self, addr: u64) -> ResolvedTerm {
        let mut visited = HashSet::new();
        self.resolve_addr(addr, &mut visited, 0)
    }

    /// Look up which entity owns the heap entry at this address.
    ///
    /// Returns [`OwnerOf::Process`] when a specific process owns the entry,
    /// [`OwnerOf::Literal`] when the entry lives in the shared literal area,
    /// and [`OwnerOf::NotRegistered`] when the address is not registered.
    pub fn owner_of(&self, addr: u64) -> OwnerOf<'_> {
        match self.addr_map.get(&addr) {
            Some(entry) => match entry.owner {
                Some(pid) => OwnerOf::Process(pid),
                None => OwnerOf::Literal,
            },
            None => OwnerOf::NotRegistered,
        }
    }

    /// Iterate every (address, owner) the resolver knows about.
    ///
    /// Useful for index-building consumers (e.g. "for every heap address in
    /// the dump, what process holds it?").
    pub fn iter_addresses(&self) -> impl Iterator<Item = (u64, Option<&rizer_symbols::Pid>)> {
        self.addr_map
            .iter()
            .map(|(addr, entry)| (*addr, entry.owner))
    }

    // ------------------------------------------------------------------
    // Internal helpers
    // ------------------------------------------------------------------

    /// Resolve a `TermValue`, recursing into pointer and structural forms.
    fn resolve_term(
        &self,
        term: &TermValue,
        visited: &mut HashSet<u64>,
        depth: usize,
    ) -> ResolvedTerm {
        match term {
            TermValue::Atom(s) => ResolvedTerm::Atom(s.clone()),
            TermValue::SmallInt(i) => ResolvedTerm::SmallInt(*i),
            TermValue::BigInt(s) => ResolvedTerm::BigInt(s.clone()),
            TermValue::Float(s) => ResolvedTerm::Float(s.clone()),
            TermValue::Nil => ResolvedTerm::Nil,
            TermValue::Pid { node, id, serial } => ResolvedTerm::Pid {
                node: *node,
                id: *id,
                serial: *serial,
            },
            TermValue::Port { node, id } => ResolvedTerm::Port {
                node: *node,
                id: *id,
            },
            TermValue::Binary(b) => ResolvedTerm::Binary(b.clone()),
            TermValue::ExternalFormat(b) => ResolvedTerm::ExternalFormat(b.clone()),
            TermValue::InfoString(s) => ResolvedTerm::InfoString(s.clone()),
            TermValue::Cons(head, tail) => {
                let rh = self.resolve_term(head, visited, depth);
                let rt = self.resolve_term(tail, visited, depth);
                ResolvedTerm::Cons(Box::new(rh), Box::new(rt))
            }
            TermValue::Tuple(elems) => {
                let relems: Vec<_> = elems
                    .iter()
                    .map(|e| self.resolve_term(e, visited, depth))
                    .collect();
                ResolvedTerm::Tuple(relems)
            }
            TermValue::Map(pairs) => {
                let rpairs: Vec<_> = pairs
                    .iter()
                    .map(|(k, v)| {
                        (
                            self.resolve_term(k, visited, depth),
                            self.resolve_term(v, visited, depth),
                        )
                    })
                    .collect();
                ResolvedTerm::Map(rpairs)
            }
            TermValue::HeapPointer(addr) => self.resolve_addr(*addr, visited, depth),
        }
    }

    /// Resolve a heap address, handling cycle detection and depth bounding.
    fn resolve_addr(&self, addr: u64, visited: &mut HashSet<u64>, depth: usize) -> ResolvedTerm {
        if depth >= self.options.max_depth {
            return ResolvedTerm::DepthCut { addr };
        }

        if visited.contains(&addr) {
            return ResolvedTerm::Cycle { addr };
        }

        let entry = match self.addr_map.get(&addr) {
            Some(e) => e.entry,
            None => return ResolvedTerm::Unresolved { addr },
        };

        // Mark as visited before recursing to detect cycles.
        visited.insert(addr);

        let result = self.resolve_entry(entry, addr, visited, depth + 1);

        // Post-order pop under follow_shared = true so a literal referenced
        // twice in a tuple materialises twice rather than collapsing to Cycle.
        if self.options.follow_shared {
            visited.remove(&addr);
        }

        result
    }

    /// Resolve a `HeapEntry` to a `ResolvedTerm`.
    fn resolve_entry(
        &self,
        entry: &HeapEntry,
        _addr: u64,
        visited: &mut HashSet<u64>,
        depth: usize,
    ) -> ResolvedTerm {
        match entry {
            HeapEntry::Cons(head, tail) => {
                let rh = self.resolve_term(head, visited, depth);
                let rt = self.resolve_term(tail, visited, depth);
                ResolvedTerm::Cons(Box::new(rh), Box::new(rt))
            }
            HeapEntry::Tuple(elems) => {
                let relems: Vec<_> = elems
                    .iter()
                    .map(|e| self.resolve_term(e, visited, depth))
                    .collect();
                ResolvedTerm::Tuple(relems)
            }
            HeapEntry::Float(s) => ResolvedTerm::Float(s.clone()),
            HeapEntry::BigInt(s) => ResolvedTerm::BigInt(s.clone()),
            HeapEntry::HeapBinary(bytes) => ResolvedTerm::Binary(bytes.clone()),
            HeapEntry::RefcBinary { ptr, offset, size } => {
                self.resolve_refc_binary(*ptr, *offset, *size)
            }
            HeapEntry::SubBinary { ptr, offset, size } => {
                self.resolve_sub_binary(*ptr, *offset, *size, depth, 0)
            }
            HeapEntry::Map(map_data) => self.resolve_map(map_data, visited, depth),
            HeapEntry::ExternalPid { node, id, serial } => ResolvedTerm::Pid {
                node: *node,
                id: *id,
                serial: *serial,
            },
            HeapEntry::ExternalPort { node, id } => ResolvedTerm::Port {
                node: *node,
                id: *id,
            },
            HeapEntry::ExternalFormat(bytes) => ResolvedTerm::ExternalFormat(bytes.clone()),
        }
    }

    /// Resolve a `RefcBinary` by looking up its binary data blob.
    fn resolve_refc_binary(&self, ptr: u64, offset: u64, size: u64) -> ResolvedTerm {
        match self.binary_map.get(&ptr) {
            Some(data) => {
                let start = offset as usize;
                let end = start + size as usize;
                if end <= data.len() {
                    ResolvedTerm::Binary(data[start..end].to_vec())
                } else {
                    // The binary section is present but the cited slice
                    // extends past its byte span. Surface this as
                    // `Truncated` so consumers can distinguish "bytes were
                    // truncated" from "the address was never registered"
                    // (which would surface as `Unresolved`).
                    ResolvedTerm::Truncated {
                        addr: ptr,
                        offset,
                        size,
                    }
                }
            }
            None => ResolvedTerm::Unresolved { addr: ptr },
        }
    }

    /// Follow a sub-binary chain, accumulating offsets, bounded by max_depth.
    ///
    /// `chain_depth` tracks how many sub-binary hops we have taken so we can
    /// bound the chain independently from the structural depth counter.
    fn resolve_sub_binary(
        &self,
        ptr: u64,
        offset: u64,
        size: u64,
        depth: usize,
        chain_depth: usize,
    ) -> ResolvedTerm {
        if depth >= self.options.max_depth || chain_depth >= self.options.max_depth {
            return ResolvedTerm::DepthCut { addr: ptr };
        }

        // ptr may point to a HeapEntry (SubBinary or RefcBinary) or a binary
        // data blob directly (HeapBinary in the heap entries).
        match self.addr_map.get(&ptr) {
            Some(entry) => match entry.entry {
                HeapEntry::HeapBinary(bytes) => {
                    let start = offset as usize;
                    let end = start + size as usize;
                    if end <= bytes.len() {
                        ResolvedTerm::Binary(bytes[start..end].to_vec())
                    } else {
                        ResolvedTerm::Truncated {
                            addr: ptr,
                            offset,
                            size,
                        }
                    }
                }
                HeapEntry::RefcBinary {
                    ptr: inner_ptr,
                    offset: inner_offset,
                    size: _inner_size,
                } => {
                    // Accumulate offset: this sub-binary's offset is relative
                    // to the refc binary's own offset.
                    let combined_offset = inner_offset + offset;
                    self.resolve_refc_binary(*inner_ptr, combined_offset, size)
                }
                HeapEntry::SubBinary {
                    ptr: inner_ptr,
                    offset: inner_offset,
                    size: _inner_size,
                } => {
                    // Chain through another sub-binary, accumulating offset.
                    let combined_offset = inner_offset + offset;
                    self.resolve_sub_binary(
                        *inner_ptr,
                        combined_offset,
                        size,
                        depth + 1,
                        chain_depth + 1,
                    )
                }
                // Anything else at this address is unexpected; treat as unresolved.
                _ => ResolvedTerm::Unresolved { addr: ptr },
            },
            None => {
                // No heap entry at ptr -- check if it is a raw binary data blob.
                match self.binary_map.get(&ptr) {
                    Some(data) => {
                        let start = offset as usize;
                        let end = start + size as usize;
                        if end <= data.len() {
                            ResolvedTerm::Binary(data[start..end].to_vec())
                        } else {
                            ResolvedTerm::Truncated {
                                addr: ptr,
                                offset,
                                size,
                            }
                        }
                    }
                    None => ResolvedTerm::Unresolved { addr: ptr },
                }
            }
        }
    }

    /// Resolve a `MapData` to a flat `ResolvedTerm::Map`.
    fn resolve_map(
        &self,
        map_data: &MapData,
        visited: &mut HashSet<u64>,
        depth: usize,
    ) -> ResolvedTerm {
        match map_data {
            MapData::Flat { keys, values, .. } => {
                // keys is a TermValue. OTP always emits it as a heap pointer
                // (H<addr>) pointing to a tuple of the actual keys;
                // occasionally it may be an inline tuple. After resolution,
                // extract the individual keys from the resolved tuple, then
                // pair with values.
                //
                // If the key term resolved to something other than a tuple
                // (Unresolved, DepthCut, or any other shape), OTP's
                // `crashdump_viewer.erl::parse_heap_term/4` guards on
                // `is_tuple(Keys)` (lines 2934-2946) and surfaces the
                // non-tuple value verbatim instead of constructing a map.
                // Mirror that: produce `IncompleteMap` instead of
                // fabricating a one-element map keyed on the degenerate
                // value -- the latter coerces a truncation marker into a
                // "this is the layout" claim and loses the truncation
                // signal.
                let resolved_key_term = self.resolve_term(keys, visited, depth);
                let resolved_values: Vec<_> = values
                    .iter()
                    .map(|v| self.resolve_term(v, visited, depth))
                    .collect();
                match resolved_key_term {
                    ResolvedTerm::Tuple(elems) if elems.len() == resolved_values.len() => {
                        let pairs: Vec<_> = elems.into_iter().zip(resolved_values).collect();
                        ResolvedTerm::Map(pairs)
                    }
                    // Keys resolved to a tuple but its element count diverges
                    // from the value count. Silently zipping would truncate to
                    // the shorter side and lose data without any signal to the
                    // consumer. Surface IncompleteMap instead, carrying both
                    // the partial key tuple and the full values vec so the
                    // consumer retains all available information.
                    ResolvedTerm::Tuple(elems) => ResolvedTerm::IncompleteMap {
                        keys: Box::new(ResolvedTerm::Tuple(elems)),
                        values: resolved_values,
                    },
                    other => ResolvedTerm::IncompleteMap {
                        keys: Box::new(other),
                        values: resolved_values,
                    },
                }
            }
            MapData::HashHead { elements, .. } | MapData::HashNode { elements, .. } => {
                // Hash-map trie nodes: elements are heap pointers to sub-nodes
                // or to key-value pairs. v0.1 resolves each element and
                // surfaces them as `ResolvedTerm::HashMapNode { elements }`
                // so consumers can distinguish a hash-map node from a tuple.
                // Faithful trie reconstruction (the bitmap-driven walk in
                // crashdump_viewer.erl::expand_term/3) is deferred -- see
                // the scope doc Deferred section.
                let elements: Vec<_> = elements
                    .iter()
                    .map(|e| self.resolve_term(e, visited, depth))
                    .collect();
                ResolvedTerm::HashMapNode { elements }
            }
        }
    }
}
