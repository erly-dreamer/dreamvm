//! Private AVL storage for ETS `ordered_set`.
//!
//! OTP keeps the physical AVL topology when an internal pid, port, or
//! reference changes its visible node identity. Searches then walk that old
//! topology with the identity's current comparison. A standard Rust
//! `BTreeMap` cannot model that safely: changing a key's `Ord` result while it
//! is stored violates the container's contract.
//!
//! This is deliberately not a general collection. It implements only the
//! operations used by [`crate::table`] and mirrors the relevant
//! `erl_db_tree.c` shape: current-comparator search, AVL mutation, and physical
//! in-order traversal without an implicit rebuild.

use std::cmp::Ordering;
use std::ops::Bound;
use std::sync::{Mutex, TryLockError};

use dreamvm_term::Term;

use crate::table::{OrderedKey, Stored, cmp_ordered_keys};

type Link = Option<Box<Node>>;

struct Node {
    key: OrderedKey,
    value: Vec<Stored>,
    left: Link,
    right: Link,
    height: i16,
    size: usize,
}

impl Node {
    fn new(key: OrderedKey, value: Vec<Stored>) -> Box<Self> {
        Box::new(Self {
            key,
            value,
            left: None,
            right: None,
            height: 1,
            size: 1,
        })
    }

    fn refresh(&mut self) {
        self.height = 1 + height(&self.left).max(height(&self.right));
        self.size = 1 + size(&self.left) + size(&self.right);
    }
}

/// One topology-preserving OTP-style ordered tree.
pub(crate) struct OrderedTree {
    root: Link,
    mutation_epoch: u64,
    traversal: Mutex<Option<TraversalCursor>>,
}

struct TraversalCursor {
    key: OrderedKey,
    physical_index: usize,
    mutation_epoch: u64,
}

pub(crate) struct OrderedRange<'a> {
    stack: Vec<&'a Node>,
    upper: Bound<&'a Term>,
}

impl<'a> OrderedRange<'a> {
    fn new(tree: &'a OrderedTree, bounds: (Bound<&'a Term>, Bound<&'a Term>)) -> Self {
        let mut range = Self {
            stack: Vec::with_capacity(height(&tree.root) as usize),
            upper: bounds.1,
        };
        let mut cursor = tree.root.as_deref();
        match bounds.0 {
            Bound::Unbounded => range.push_left(cursor),
            Bound::Included(lower) | Bound::Excluded(lower) => {
                let inclusive = matches!(bounds.0, Bound::Included(_));
                while let Some(node) = cursor {
                    match cmp_ordered_keys(node.key.as_term(), lower) {
                        Ordering::Less => cursor = node.right.as_deref(),
                        Ordering::Greater => {
                            range.stack.push(node);
                            cursor = node.left.as_deref();
                        }
                        Ordering::Equal if inclusive => {
                            range.stack.push(node);
                            break;
                        }
                        Ordering::Equal => {
                            range.push_left(node.right.as_deref());
                            break;
                        }
                    }
                }
            }
        }
        range
    }

    fn push_left(&mut self, mut cursor: Option<&'a Node>) {
        while let Some(node) = cursor {
            self.stack.push(node);
            cursor = node.left.as_deref();
        }
    }
}

impl<'a> Iterator for OrderedRange<'a> {
    type Item = (&'a OrderedKey, &'a Vec<Stored>);

    fn next(&mut self) -> Option<Self::Item> {
        let node = self.stack.pop()?;
        if !within_upper(&node.key, &self.upper) {
            self.stack.clear();
            return None;
        }
        self.push_left(node.right.as_deref());
        Some((&node.key, &node.value))
    }
}

impl OrderedTree {
    pub(crate) fn new() -> Self {
        Self {
            root: None,
            mutation_epoch: 0,
            traversal: Mutex::new(None),
        }
    }

    pub(crate) fn len(&self) -> usize {
        size(&self.root)
    }

    pub(crate) fn clear(&mut self) {
        // OTP delete-all frees and recreates DbTableTree even when it is empty,
        // so no static traversal stack survives.
        self.root = None;
        self.did_mutate();
    }

    /// Insert or replace one key using its current ETS comparison.
    ///
    /// Replacement keeps the node's links and balance while replacing both
    /// the key representation and object, matching OTP's set insertion.
    pub(crate) fn insert(&mut self, key: OrderedKey, value: Vec<Stored>) -> Option<Vec<Stored>> {
        let (root, replaced) = insert(self.root.take(), key, value);
        self.root = root;
        self.did_mutate();
        replaced
    }

    /// Find a stored value by borrowing the caller's key.
    ///
    /// The query term is never retained; only [`Self::insert`] accepts an
    /// owned [`OrderedKey`]. This mirrors OTP's AVL lookup, which compares the
    /// process term directly with the key stored in the table object.
    pub(crate) fn get(&self, key: &Term) -> Option<&Vec<Stored>> {
        let mut cursor = self.root.as_deref();
        while let Some(node) = cursor {
            match cmp_ordered_keys(key, node.key.as_term()) {
                Ordering::Less => cursor = node.left.as_deref(),
                Ordering::Greater => cursor = node.right.as_deref(),
                Ordering::Equal => return Some(&node.value),
            }
        }
        None
    }

    pub(crate) fn get_mut(&mut self, key: &Term) -> Option<&mut Vec<Stored>> {
        // OTP resets DbTreeStack before every operation that may replace or
        // delete a retained term, including unsuccessful attempts.
        self.did_mutate();
        let mut cursor = self.root.as_deref_mut();
        while let Some(node) = cursor {
            match cmp_ordered_keys(key, node.key.as_term()) {
                Ordering::Less => cursor = node.left.as_deref_mut(),
                Ordering::Greater => cursor = node.right.as_deref_mut(),
                Ordering::Equal => return Some(&mut node.value),
            }
        }
        None
    }

    pub(crate) fn contains_key(&self, key: &Term) -> bool {
        self.get(key).is_some()
    }

    pub(crate) fn remove(&mut self, key: &Term) -> Option<Vec<Stored>> {
        // `erl_db_tree.c::linkout_tree` resets DbTreeStack before searching,
        // including the unsuccessful-delete path.
        let (root, removed) = remove(self.root.take(), key);
        self.root = root;
        self.did_mutate();
        removed
    }

    pub(crate) fn first_key(&self) -> Option<&OrderedKey> {
        self.first_entry().map(|(key, _)| key)
    }

    pub(crate) fn first_entry(&self) -> Option<(&OrderedKey, &Vec<Stored>)> {
        let mut cursor = self.root.as_deref()?;
        while let Some(left) = cursor.left.as_deref() {
            cursor = left;
        }
        self.seed_traversal(&cursor.key, 0);
        Some((&cursor.key, &cursor.value))
    }

    pub(crate) fn last_key(&self) -> Option<&OrderedKey> {
        self.last_entry().map(|(key, _)| key)
    }

    pub(crate) fn last_entry(&self) -> Option<(&OrderedKey, &Vec<Stored>)> {
        let mut cursor = self.root.as_deref()?;
        while let Some(right) = cursor.right.as_deref() {
            cursor = right;
        }
        self.seed_traversal(&cursor.key, self.len() - 1);
        Some((&cursor.key, &cursor.value))
    }

    /// Find the physical successor reached by OTP's current-comparator search.
    pub(crate) fn next_key(&self, key: &Term) -> Option<&OrderedKey> {
        self.next_key_with_hook(key, || {})
    }

    fn next_key_with_hook(
        &self,
        key: &Term,
        after_selection: impl FnOnce(),
    ) -> Option<&OrderedKey> {
        self.next_entry_with_hook(key, after_selection)
            .map(|(key, _)| key)
    }

    pub(crate) fn next_entry(&self, key: &Term) -> Option<(&OrderedKey, &Vec<Stored>)> {
        self.next_entry_with_hook(key, || {})
    }

    fn next_entry_with_hook(
        &self,
        key: &Term,
        after_selection: impl FnOnce(),
    ) -> Option<(&OrderedKey, &Vec<Stored>)> {
        match self.traversal.try_lock() {
            Ok(mut traversal) => {
                let located = match self.reusable_cursor_index(key, &traversal) {
                    Some(index) => self
                        .nth_entry_with_value(index + 1)
                        .map(|(key, value)| (key, value, index + 1)),
                    None => self.search_next_entry(key),
                };
                after_selection();
                self.finish_entry_traversal(&mut traversal, located)
            }
            Err(TryLockError::WouldBlock) => {
                let located = self.search_next_entry(key);
                after_selection();
                located.map(|(key, value, _)| (key, value))
            }
            Err(TryLockError::Poisoned(_)) => {
                panic!("ordered-tree traversal cursor poisoned")
            }
        }
    }

    /// Find the physical predecessor reached by OTP's current-comparator search.
    pub(crate) fn prev_key(&self, key: &Term) -> Option<&OrderedKey> {
        self.prev_key_with_hook(key, || {})
    }

    fn prev_key_with_hook(
        &self,
        key: &Term,
        after_selection: impl FnOnce(),
    ) -> Option<&OrderedKey> {
        self.prev_entry_with_hook(key, after_selection)
            .map(|(key, _)| key)
    }

    pub(crate) fn prev_entry(&self, key: &Term) -> Option<(&OrderedKey, &Vec<Stored>)> {
        self.prev_entry_with_hook(key, || {})
    }

    fn prev_entry_with_hook(
        &self,
        key: &Term,
        after_selection: impl FnOnce(),
    ) -> Option<(&OrderedKey, &Vec<Stored>)> {
        match self.traversal.try_lock() {
            Ok(mut traversal) => {
                let located = match self.reusable_cursor_index(key, &traversal) {
                    Some(index) => index.checked_sub(1).and_then(|index| {
                        self.nth_entry_with_value(index)
                            .map(|(key, value)| (key, value, index))
                    }),
                    None => self.search_prev_entry(key),
                };
                after_selection();
                self.finish_entry_traversal(&mut traversal, located)
            }
            Err(TryLockError::WouldBlock) => {
                let located = self.search_prev_entry(key);
                after_selection();
                located.map(|(key, value, _)| (key, value))
            }
            Err(TryLockError::Poisoned(_)) => {
                panic!("ordered-tree traversal cursor poisoned")
            }
        }
    }

    /// Borrow every entry in the retained physical in-order traversal.
    pub(crate) fn entries(&self) -> Vec<(&OrderedKey, &Vec<Stored>)> {
        let mut entries = Vec::with_capacity(self.len());
        collect_entries(self.root.as_deref(), &mut entries);
        entries
    }

    pub(crate) fn iter(&self) -> impl DoubleEndedIterator<Item = (&OrderedKey, &Vec<Stored>)> {
        self.entries().into_iter()
    }

    #[cfg(test)]
    pub(crate) fn keys(&self) -> impl DoubleEndedIterator<Item = &OrderedKey> {
        self.iter().map(|(key, _)| key)
    }

    pub(crate) fn range<'a>(
        &'a self,
        bounds: (Bound<&'a Term>, Bound<&'a Term>),
    ) -> OrderedRange<'a> {
        OrderedRange::new(self, bounds)
    }

    pub(crate) fn nth_value(&self, index: usize) -> Option<&Vec<Stored>> {
        let mut cursor = self.root.as_deref();
        let mut remaining = index;
        while let Some(node) = cursor {
            let left_size = size(&node.left);
            match remaining.cmp(&left_size) {
                Ordering::Less => cursor = node.left.as_deref(),
                Ordering::Equal => return Some(&node.value),
                Ordering::Greater => {
                    remaining -= left_size + 1;
                    cursor = node.right.as_deref();
                }
            }
        }
        None
    }

    pub(crate) fn for_each_value_mut(&mut self, mut f: impl FnMut(&mut Vec<Stored>)) {
        self.did_mutate();
        visit_values_mut(self.root.as_deref_mut(), &mut f);
    }

    pub(crate) fn retain(&mut self, mut f: impl FnMut(&OrderedKey, &mut Vec<Stored>) -> bool) {
        self.root = retain(self.root.take(), &mut f);
        self.did_mutate();
    }

    #[cfg(test)]
    pub(crate) fn assert_shape_invariants(&self) {
        assert_shape(self.root.as_deref());
    }

    fn did_mutate(&mut self) {
        self.mutation_epoch = self.mutation_epoch.wrapping_add(1);
        *self
            .traversal
            .get_mut()
            .expect("ordered-tree traversal cursor poisoned") = None;
    }

    fn seed_traversal(&self, key: &OrderedKey, physical_index: usize) {
        match self.traversal.try_lock() {
            Ok(mut traversal) => {
                *traversal = Some(TraversalCursor {
                    key: key.clone(),
                    physical_index,
                    mutation_epoch: self.mutation_epoch,
                });
            }
            Err(TryLockError::WouldBlock) => {}
            Err(TryLockError::Poisoned(_)) => {
                panic!("ordered-tree traversal cursor poisoned")
            }
        }
    }

    fn reusable_cursor_index(
        &self,
        key: &Term,
        traversal: &Option<TraversalCursor>,
    ) -> Option<usize> {
        traversal.as_ref().and_then(|cursor| {
            (cursor.mutation_epoch == self.mutation_epoch
                && cmp_ordered_keys(key, cursor.key.as_term()) == Ordering::Equal)
                .then_some(cursor.physical_index)
        })
    }

    fn finish_entry_traversal<'a>(
        &self,
        traversal: &mut Option<TraversalCursor>,
        located: Option<(&'a OrderedKey, &'a Vec<Stored>, usize)>,
    ) -> Option<(&'a OrderedKey, &'a Vec<Stored>)> {
        match located {
            Some((key, value, index)) => {
                *traversal = Some(TraversalCursor {
                    key: key.clone(),
                    physical_index: index,
                    mutation_epoch: self.mutation_epoch,
                });
                Some((key, value))
            }
            None => {
                *traversal = None;
                None
            }
        }
    }

    fn nth_entry_with_value(&self, index: usize) -> Option<(&OrderedKey, &Vec<Stored>)> {
        let mut cursor = self.root.as_deref();
        let mut remaining = index;
        while let Some(node) = cursor {
            let left_size = size(&node.left);
            match remaining.cmp(&left_size) {
                Ordering::Less => cursor = node.left.as_deref(),
                Ordering::Equal => return Some((&node.key, &node.value)),
                Ordering::Greater => {
                    remaining -= left_size + 1;
                    cursor = node.right.as_deref();
                }
            }
        }
        None
    }

    fn search_next_entry(&self, key: &Term) -> Option<(&OrderedKey, &Vec<Stored>, usize)> {
        let mut cursor = self.root.as_deref();
        let mut base = 0;
        let mut successor = None;
        while let Some(node) = cursor {
            let index = base + size(&node.left);
            match cmp_ordered_keys(key, node.key.as_term()) {
                Ordering::Less => {
                    successor = Some((&node.key, &node.value, index));
                    cursor = node.left.as_deref();
                }
                Ordering::Greater => {
                    base = index + 1;
                    cursor = node.right.as_deref();
                }
                Ordering::Equal => {
                    return self
                        .nth_entry_with_value(index + 1)
                        .map(|(key, value)| (key, value, index + 1))
                        .or(successor);
                }
            }
        }
        successor
    }

    fn search_prev_entry(&self, key: &Term) -> Option<(&OrderedKey, &Vec<Stored>, usize)> {
        let mut cursor = self.root.as_deref();
        let mut base = 0;
        let mut predecessor = None;
        while let Some(node) = cursor {
            let index = base + size(&node.left);
            match cmp_ordered_keys(key, node.key.as_term()) {
                Ordering::Less => cursor = node.left.as_deref(),
                Ordering::Greater => {
                    predecessor = Some((&node.key, &node.value, index));
                    base = index + 1;
                    cursor = node.right.as_deref();
                }
                Ordering::Equal => {
                    return index
                        .checked_sub(1)
                        .and_then(|index| {
                            self.nth_entry_with_value(index)
                                .map(|(key, value)| (key, value, index))
                        })
                        .or(predecessor);
                }
            }
        }
        predecessor
    }
}

fn height(link: &Link) -> i16 {
    link.as_ref().map_or(0, |node| node.height)
}

fn size(link: &Link) -> usize {
    link.as_ref().map_or(0, |node| node.size)
}

fn insert(node: Link, key: OrderedKey, value: Vec<Stored>) -> (Link, Option<Vec<Stored>>) {
    let Some(mut node) = node else {
        return (Some(Node::new(key, value)), None);
    };
    let replaced = match key.cmp(&node.key) {
        Ordering::Less => {
            let (left, replaced) = insert(node.left.take(), key, value);
            node.left = left;
            replaced
        }
        Ordering::Greater => {
            let (right, replaced) = insert(node.right.take(), key, value);
            node.right = right;
            replaced
        }
        Ordering::Equal => {
            node.key = key;
            let replaced = std::mem::replace(&mut node.value, value);
            return (Some(node), Some(replaced));
        }
    };
    (Some(balance(node)), replaced)
}

fn remove(node: Link, key: &Term) -> (Link, Option<Vec<Stored>>) {
    let Some(mut node) = node else {
        return (None, None);
    };
    let removed = match cmp_ordered_keys(key, node.key.as_term()) {
        Ordering::Less => {
            let (left, removed) = remove(node.left.take(), key);
            node.left = left;
            removed
        }
        Ordering::Greater => {
            let (right, removed) = remove(node.right.take(), key);
            node.right = right;
            removed
        }
        Ordering::Equal => {
            let removed = node.value;
            return (join(node.left.take(), node.right.take()), Some(removed));
        }
    };
    (Some(balance(node)), removed)
}

fn join(left: Link, right: Link) -> Link {
    match (left, right) {
        (None, right) => right,
        (left, None) => left,
        (Some(mut left), Some(right)) if left.height > right.height + 1 => {
            left.right = join(left.right.take(), Some(right));
            Some(balance(left))
        }
        (Some(left), Some(mut right)) if right.height > left.height + 1 => {
            right.left = join(Some(left), right.left.take());
            Some(balance(right))
        }
        (Some(left), Some(right)) => {
            let (right, mut successor) = take_min(right);
            successor.left = Some(left);
            successor.right = right;
            Some(balance(successor))
        }
    }
}

fn take_min(mut node: Box<Node>) -> (Link, Box<Node>) {
    let Some(left) = node.left.take() else {
        let right = node.right.take();
        node.refresh();
        return (right, node);
    };
    let (new_left, minimum) = take_min(left);
    node.left = new_left;
    (Some(balance(node)), minimum)
}

fn balance(mut node: Box<Node>) -> Box<Node> {
    node.refresh();
    let factor = height(&node.left) - height(&node.right);
    if factor > 1 {
        let left = node
            .left
            .as_ref()
            .expect("left-heavy AVL node has a left child");
        if height(&left.left) < height(&left.right) {
            node.left = node.left.take().map(rotate_left);
        }
        return rotate_right(node);
    }
    if factor < -1 {
        let right = node
            .right
            .as_ref()
            .expect("right-heavy AVL node has a right child");
        if height(&right.right) < height(&right.left) {
            node.right = node.right.take().map(rotate_right);
        }
        return rotate_left(node);
    }
    node
}

fn rotate_left(mut root: Box<Node>) -> Box<Node> {
    let mut pivot = root
        .right
        .take()
        .expect("left rotation requires a right child");
    root.right = pivot.left.take();
    root.refresh();
    pivot.left = Some(root);
    pivot.refresh();
    pivot
}

fn rotate_right(mut root: Box<Node>) -> Box<Node> {
    let mut pivot = root
        .left
        .take()
        .expect("right rotation requires a left child");
    root.left = pivot.right.take();
    root.refresh();
    pivot.right = Some(root);
    pivot.refresh();
    pivot
}

fn collect_entries<'a>(
    node: Option<&'a Node>,
    entries: &mut Vec<(&'a OrderedKey, &'a Vec<Stored>)>,
) {
    let Some(node) = node else {
        return;
    };
    collect_entries(node.left.as_deref(), entries);
    entries.push((&node.key, &node.value));
    collect_entries(node.right.as_deref(), entries);
}

fn visit_values_mut(node: Option<&mut Node>, f: &mut impl FnMut(&mut Vec<Stored>)) {
    let Some(node) = node else {
        return;
    };
    visit_values_mut(node.left.as_deref_mut(), f);
    f(&mut node.value);
    visit_values_mut(node.right.as_deref_mut(), f);
}

fn retain(node: Link, f: &mut impl FnMut(&OrderedKey, &mut Vec<Stored>) -> bool) -> Link {
    let mut node = node?;
    let left = retain(node.left.take(), f);
    let right = retain(node.right.take(), f);
    if f(&node.key, &mut node.value) {
        join_with_node(left, node, right)
    } else {
        join(left, right)
    }
}

/// Join two balanced subtrees around their retained physical middle node.
///
/// Bulk retention can collapse one subtree by many levels at once. A single
/// ordinary deletion rotation is therefore insufficient; descend through the
/// taller side until the middle node can be attached with an AVL-safe height
/// difference, then rebalance on the way out.
fn join_with_node(left: Link, mut middle: Box<Node>, right: Link) -> Link {
    match (left, right) {
        (Some(mut left), right) if left.height > height(&right) + 1 => {
            left.right = join_with_node(left.right.take(), middle, right);
            Some(balance(left))
        }
        (left, Some(mut right)) if right.height > height(&left) + 1 => {
            right.left = join_with_node(left, middle, right.left.take());
            Some(balance(right))
        }
        (left, right) => {
            middle.left = left;
            middle.right = right;
            middle.refresh();
            Some(middle)
        }
    }
}

fn within_upper(key: &OrderedKey, upper: &Bound<&Term>) -> bool {
    match upper {
        Bound::Included(upper) => cmp_ordered_keys(key.as_term(), upper) != Ordering::Greater,
        Bound::Excluded(upper) => cmp_ordered_keys(key.as_term(), upper) == Ordering::Less,
        Bound::Unbounded => true,
    }
}

#[cfg(test)]
fn assert_shape(node: Option<&Node>) -> (i16, usize) {
    let Some(node) = node else {
        return (0, 0);
    };
    let (left_height, left_size) = assert_shape(node.left.as_deref());
    let (right_height, right_size) = assert_shape(node.right.as_deref());
    assert!(
        (left_height - right_height).abs() <= 1,
        "AVL balance violated: left={left_height}, right={right_height}"
    );
    let height = 1 + left_height.max(right_height);
    let size = 1 + left_size + right_size;
    assert_eq!(node.height, height, "cached AVL height drifted");
    assert_eq!(node.size, size, "cached AVL size drifted");
    (height, size)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_term::{OffHeapTerm, ReprView, Term};

    fn key(value: i64) -> OrderedKey {
        OrderedKey(OffHeapTerm::detach(&Term::int(value)))
    }

    fn stored(value: i64) -> Vec<Stored> {
        vec![Stored::detach(&Term::int(value))]
    }

    fn int_key(key: &OrderedKey) -> i64 {
        match key.0.as_term().view() {
            ReprView::Int(value) => value,
            other => panic!("expected integer key, got {other:?}"),
        }
    }

    #[test]
    fn successor_and_predecessor_hold_the_cursor_lock_through_publication() {
        let mut tree = OrderedTree::new();
        for value in 0..3 {
            tree.insert(key(value), stored(value));
        }

        assert_eq!(tree.first_key().map(int_key), Some(0));
        let next = tree.next_key_with_hook(&Term::int(0), || {
            assert!(matches!(
                tree.traversal.try_lock(),
                Err(TryLockError::WouldBlock)
            ));
        });
        assert_eq!(next.map(int_key), Some(1));

        assert_eq!(tree.last_key().map(int_key), Some(2));
        let previous = tree.prev_key_with_hook(&Term::int(2), || {
            assert!(matches!(
                tree.traversal.try_lock(),
                Err(TryLockError::WouldBlock)
            ));
        });
        assert_eq!(previous.map(int_key), Some(1));
    }

    #[test]
    fn busy_static_cursor_uses_uncached_traversal_without_waiting() {
        let mut tree = OrderedTree::new();
        for value in 0..3 {
            tree.insert(key(value), stored(value));
        }

        assert_eq!(tree.first_key().map(int_key), Some(0));
        let first_cursor = tree
            .traversal
            .lock()
            .expect("ordered-tree traversal cursor");
        assert_eq!(tree.last_key().map(int_key), Some(2));
        assert_eq!(tree.next_key(&Term::int(0)).map(int_key), Some(1));
        assert_eq!(
            first_cursor.as_ref().map(|cursor| cursor.physical_index),
            Some(0),
            "a dynamic traversal must not replace the occupied static cursor"
        );
        drop(first_cursor);

        assert_eq!(tree.last_key().map(int_key), Some(2));
        let last_cursor = tree
            .traversal
            .lock()
            .expect("ordered-tree traversal cursor");
        assert_eq!(tree.first_key().map(int_key), Some(0));
        assert_eq!(tree.prev_key(&Term::int(2)).map(int_key), Some(1));
        assert_eq!(
            last_cursor.as_ref().map(|cursor| cursor.physical_index),
            Some(2),
            "a dynamic traversal must leave the reusable cursor unchanged"
        );
    }

    #[test]
    fn avl_shape_and_order_survive_bulk_retain_and_removal() {
        let mut tree = OrderedTree::new();
        // A deterministic permutation exercises both rotation directions.
        for step in 0..257i64 {
            let value = (step * 73) % 257;
            assert!(tree.insert(key(value), stored(value)).is_none());
            tree.assert_shape_invariants();
        }
        let ordered: Vec<_> = tree.keys().map(int_key).collect();
        assert_eq!(ordered, (0..257).collect::<Vec<_>>());

        tree.retain(|key, _| int_key(key) % 3 != 0);
        tree.assert_shape_invariants();
        let retained: Vec<_> = tree.keys().map(int_key).collect();
        assert_eq!(
            retained,
            (0..257).filter(|value| value % 3 != 0).collect::<Vec<_>>()
        );

        for value in (0..257).filter(|value| value % 3 == 1) {
            let _ = tree.remove(&Term::int(value));
            tree.assert_shape_invariants();
        }
        let remaining: Vec<_> = tree.keys().map(int_key).collect();
        assert_eq!(
            remaining,
            (0..257).filter(|value| value % 3 == 2).collect::<Vec<_>>()
        );
    }

    #[test]
    fn range_streams_exact_bound_shapes_in_physical_order() {
        let mut tree = OrderedTree::new();
        for value in [5, 2, 8, 1, 3, 7, 9, 0, 4, 6] {
            tree.insert(key(value), stored(value));
        }

        let all: Vec<_> = tree
            .range((Bound::Unbounded, Bound::Unbounded))
            .map(|(key, _)| int_key(key))
            .collect();
        assert_eq!(all, (0..10).collect::<Vec<_>>());

        let lower = Term::int(3);
        let upper = Term::int(7);
        let included_excluded: Vec<_> = tree
            .range((Bound::Included(&lower), Bound::Excluded(&upper)))
            .map(|(key, _)| int_key(key))
            .collect();
        assert_eq!(included_excluded, vec![3, 4, 5, 6]);

        let excluded_included: Vec<_> = tree
            .range((Bound::Excluded(&lower), Bound::Included(&upper)))
            .map(|(key, _)| int_key(key))
            .collect();
        assert_eq!(excluded_included, vec![4, 5, 6, 7]);

        let above = Term::int(20);
        assert_eq!(
            tree.range((Bound::Included(&above), Bound::Unbounded))
                .count(),
            0
        );
    }

    #[test]
    fn large_range_keeps_only_a_height_bounded_traversal_stack() {
        let mut tree = OrderedTree::new();
        for step in 0..4096i64 {
            let value = (step * 2053) % 4096;
            tree.insert(key(value), stored(value));
        }
        tree.assert_shape_invariants();

        let lower = Term::int(513);
        let upper = Term::int(3582);
        let mut range = tree.range((Bound::Included(&lower), Bound::Included(&upper)));
        let height = height(&tree.root) as usize;
        let mut maximum_stack = range.stack.len();
        let mut keys = Vec::new();
        while let Some((key, _)) = range.next() {
            keys.push(int_key(key));
            maximum_stack = maximum_stack.max(range.stack.len());
        }

        assert_eq!(keys, (513..=3582).collect::<Vec<_>>());
        assert!(
            maximum_stack <= height,
            "range stack {maximum_stack} exceeded AVL height {height}"
        );
    }
}
