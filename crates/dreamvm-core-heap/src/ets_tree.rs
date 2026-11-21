//! The AVL tree shape of an `ordered_set` table (`erts/emulator/beam/erl_db_tree.c`).
//!
//! The table keeps its objects in key order in a vector; this topology arranges
//! those positions as OTP's AVL tree would after the same inserts and deletes.
//! A node's in-order rank is the index of its object, so the topology carries no
//! objects. It matters only when keys stop comparing as they did on insert, for
//! example once the local node is renamed and local pids order against remote
//! ones by the new name: OTP then answers from the tree's shape and from the
//! table's static stack, the path its last `next`, `prev`, `first` or `last`
//! left behind.

use core::cmp::Ordering;

#[derive(Clone, Copy)]
struct Node {
    left: Option<u32>,
    right: Option<u32>,
    /// Right height minus left height, `-1..=1`.
    balance: i8,
    /// Nodes in this subtree, for in-order ranks.
    size: u32,
}

/// Where a node hangs: the root, or a child of a node.
#[derive(Clone, Copy)]
enum Link {
    Root,
    Left(u32),
    Right(u32),
}

/// A path step: a node and its in-order rank.
pub(crate) type StackEntry = (u32, usize);

#[derive(Default)]
pub(crate) struct AvlShape {
    nodes: Vec<Node>,
    free: Vec<u32>,
    root: Option<u32>,
}

impl AvlShape {
    pub(crate) fn clear(&mut self) {
        self.nodes.clear();
        self.free.clear();
        self.root = None;
    }

    fn size(&self, n: Option<u32>) -> usize {
        n.map_or(0, |n| self.nodes[n as usize].size as usize)
    }

    fn node(&self, n: u32) -> Node {
        self.nodes[n as usize]
    }

    fn node_mut(&mut self, n: u32) -> &mut Node {
        &mut self.nodes[n as usize]
    }

    fn resize(&mut self, n: u32) {
        let Node { left, right, .. } = self.node(n);
        self.node_mut(n).size = (1 + self.size(left) + self.size(right)) as u32;
    }

    fn get(&self, link: Link) -> Option<u32> {
        match link {
            Link::Root => self.root,
            Link::Left(p) => self.node(p).left,
            Link::Right(p) => self.node(p).right,
        }
    }

    fn set(&mut self, link: Link, child: Option<u32>) {
        match link {
            Link::Root => self.root = child,
            Link::Left(p) => self.node_mut(p).left = child,
            Link::Right(p) => self.node_mut(p).right = child,
        }
    }

    /// The rank OTP's descent finds for a key, or the gap it would insert into.
    /// `cmp(rank)` orders the key against the object at `rank` (`cmp_key`).
    pub(crate) fn search(&self, mut cmp: impl FnMut(usize) -> Ordering) -> Result<usize, usize> {
        let mut cur = self.root;
        let mut base = 0;
        while let Some(n) = cur {
            let node = self.node(n);
            let rank = base + self.size(node.left);
            match cmp(rank) {
                Ordering::Less => cur = node.left,
                Ordering::Greater => {
                    base = rank + 1;
                    cur = node.right;
                }
                Ordering::Equal => return Ok(rank),
            }
        }
        Err(base)
    }

    /// The links from the root down to the gap or node at `rank`, each with the
    /// direction taken, and the link that holds it.
    fn descend(&self, rank: usize, to_gap: bool) -> (Vec<Link>, Link) {
        let mut path = Vec::new();
        let mut link = Link::Root;
        let mut base = 0;
        while let Some(n) = self.get(link) {
            let here = base + self.size(self.node(n).left);
            if !to_gap && rank == here {
                break;
            }
            path.push(link);
            link = if rank <= here && (to_gap || rank < here) {
                Link::Left(n)
            } else {
                base = here + 1;
                Link::Right(n)
            };
        }
        (path, link)
    }

    /// `db_put_tree_common`: a new leaf in the gap before `rank`, then OTP's
    /// rebalancing on the way back up.
    pub(crate) fn insert(&mut self, rank: usize) {
        let new = Node {
            left: None,
            right: None,
            balance: 0,
            size: 1,
        };
        let id = match self.free.pop() {
            Some(id) => {
                self.nodes[id as usize] = new;
                id
            }
            None => {
                self.nodes.push(new);
                u32::try_from(self.nodes.len() - 1).expect("an ETS table holds under 2^32 keys")
            }
        };
        let (path, link) = self.descend(rank, true);
        // The path's links hold the new node's ancestors.
        for &step in &path {
            let ancestor = self.get(step).expect("an insert path holds nodes");
            self.node_mut(ancestor).size += 1;
        }
        self.set(link, Some(id));
        for (i, &holder) in path.iter().enumerate().rev() {
            let p = self.get(holder).expect("an insert path holds nodes");
            let below = path.get(i + 1).copied().unwrap_or(link);
            if !self.grow(holder, p, matches!(below, Link::Left(_))) {
                break;
            }
        }
    }

    /// One step of the insert rebalancing: `p`'s `grew_left` side grew by one.
    /// Answers whether `p`'s own height grew.
    fn grow(&mut self, holder: Link, p: u32, grew_left: bool) -> bool {
        let sign: i8 = if grew_left { -1 } else { 1 };
        let balance = self.node(p).balance;
        if balance == -sign {
            self.node_mut(p).balance = 0;
            return false;
        }
        if balance == 0 {
            self.node_mut(p).balance = sign;
            return true;
        }
        let p1 = self
            .child(p, grew_left)
            .expect("the heavy side has a child");
        let top = if self.node(p1).balance == sign {
            // Single LL (or RR) rotation.
            self.set_child(p, grew_left, self.child(p1, !grew_left));
            self.set_child(p1, !grew_left, Some(p));
            self.node_mut(p).balance = 0;
            self.resize(p);
            p1
        } else {
            // Double rotation.
            let p2 = self
                .child(p1, !grew_left)
                .expect("a double rotation has a grandchild");
            self.set_child(p1, !grew_left, self.child(p2, grew_left));
            self.set_child(p2, grew_left, Some(p1));
            self.set_child(p, grew_left, self.child(p2, !grew_left));
            self.set_child(p2, !grew_left, Some(p));
            let b2 = self.node(p2).balance;
            self.node_mut(p).balance = if b2 == sign { -sign } else { 0 };
            self.node_mut(p1).balance = if b2 == -sign { sign } else { 0 };
            self.resize(p);
            self.resize(p1);
            p2
        };
        self.node_mut(top).balance = 0;
        self.resize(top);
        self.set(holder, Some(top));
        false
    }

    fn child(&self, n: u32, left: bool) -> Option<u32> {
        let node = self.node(n);
        if left { node.left } else { node.right }
    }

    fn set_child(&mut self, n: u32, left: bool, child: Option<u32>) {
        let node = self.node_mut(n);
        if left {
            node.left = child;
        } else {
            node.right = child;
        }
    }

    /// `linkout_tree`: unlinks the node at `rank`, replacing a node with two
    /// children by its in-order predecessor (`delsub`), then rebalances.
    pub(crate) fn remove(&mut self, rank: usize) {
        let (path, link) = self.descend(rank, false);
        let q = self.get(link).expect("the removed rank is in the tree");
        // The path's links hold the removed node's ancestors.
        for &step in &path {
            let ancestor = self.get(step).expect("a remove path holds nodes");
            self.node_mut(ancestor).size -= 1;
        }
        let qn = self.node(q);
        // Each ancestor, with whether its left subtree is the one that lost a node.
        let mut shrunk: Vec<(Link, bool)> = path
            .iter()
            .enumerate()
            .map(|(i, &holder)| {
                let below = path.get(i + 1).copied().unwrap_or(link);
                (holder, matches!(below, Link::Left(_)))
            })
            .collect();
        let mut height_shrank = true;
        if qn.right.is_none() {
            self.set(link, qn.left);
        } else if qn.left.is_none() {
            self.set(link, qn.right);
        } else {
            height_shrank = self.delsub(link, q);
            shrunk.push((link, true));
        }
        self.free.push(q);
        while height_shrank && let Some((holder, left_shrank)) = shrunk.pop() {
            height_shrank = self.shrink(holder, left_shrank);
        }
    }

    /// `delsub`: moves the rightmost node of `q`'s left subtree into `q`'s place.
    /// Answers whether that left subtree's height shrank.
    fn delsub(&mut self, link: Link, q: u32) -> bool {
        let qn = self.node(q);
        let mut spine = Vec::new();
        let mut r = Link::Left(q);
        let mut m = qn.left.expect("delsub runs on a node with two children");
        while let Some(right) = self.node(m).right {
            spine.push(r);
            r = Link::Right(m);
            m = right;
        }
        // The spine's links hold the nodes between `q` and `m`, which lose `m`.
        for &step in &spine {
            let between = self.get(step).expect("a delsub spine holds nodes");
            self.node_mut(between).size -= 1;
        }
        self.set(r, self.node(m).left);
        // The spine's first link was `q`'s left one; it now hangs below `m`.
        let left = self.node(q).left;
        let mn = self.node_mut(m);
        mn.left = left;
        mn.right = qn.right;
        mn.balance = qn.balance;
        mn.size = qn.size - 1;
        self.set(link, Some(m));
        if let Some(first) = spine.first_mut() {
            *first = Link::Left(m);
        }
        let mut h = true;
        while h && let Some(holder) = spine.pop() {
            h = self.shrink(holder, false);
        }
        h
    }

    /// `tree_balance_left` (`left_shrank`) or `tree_balance_right`: the node at
    /// `holder` lost height on one side. Answers whether its own height shrank.
    fn shrink(&mut self, holder: Link, left_shrank: bool) -> bool {
        let p = self.get(holder).expect("a rebalanced link holds a node");
        let sign: i8 = if left_shrank { 1 } else { -1 };
        let balance = self.node(p).balance;
        if balance == -sign {
            self.node_mut(p).balance = 0;
            return true;
        }
        if balance == 0 {
            self.node_mut(p).balance = sign;
            return false;
        }
        let heavy_left = !left_shrank;
        let p1 = self
            .child(p, heavy_left)
            .expect("the heavy side has a child");
        let b1 = self.node(p1).balance;
        let mut h = true;
        let top = if b1 == 0 || b1 == sign {
            self.set_child(p, heavy_left, self.child(p1, !heavy_left));
            self.set_child(p1, !heavy_left, Some(p));
            if b1 == 0 {
                self.node_mut(p).balance = sign;
                self.node_mut(p1).balance = -sign;
                h = false;
            } else {
                self.node_mut(p).balance = 0;
                self.node_mut(p1).balance = 0;
            }
            self.resize(p);
            p1
        } else {
            let p2 = self
                .child(p1, !heavy_left)
                .expect("a double rotation has a grandchild");
            let b2 = self.node(p2).balance;
            self.set_child(p1, !heavy_left, self.child(p2, heavy_left));
            self.set_child(p2, heavy_left, Some(p1));
            self.set_child(p, heavy_left, self.child(p2, !heavy_left));
            self.set_child(p2, !heavy_left, Some(p));
            self.node_mut(p).balance = if b2 == sign { -sign } else { 0 };
            self.node_mut(p1).balance = if b2 == -sign { sign } else { 0 };
            self.node_mut(p2).balance = 0;
            self.resize(p);
            self.resize(p1);
            p2
        };
        self.resize(top);
        self.set(holder, Some(top));
        h
    }

    fn rank_of_child(&self, (n, rank): StackEntry, left: bool) -> Option<StackEntry> {
        let c = self.child(n, left)?;
        let cn = self.node(c);
        Some(if left {
            (c, rank - 1 - self.size(cn.right))
        } else {
            (c, rank + 1 + self.size(cn.left))
        })
    }

    /// `db_first_tree` (`leftmost`) or `db_last_tree`: the rank at the end, with
    /// `stack` left on the path to it.
    pub(crate) fn spine(&self, leftmost: bool, stack: &mut Vec<StackEntry>) -> Option<usize> {
        stack.clear();
        let root = self.root?;
        let mut at = (root, self.size(self.node(root).left));
        stack.push(at);
        while let Some(next) = self.rank_of_child(at, leftmost) {
            at = next;
            stack.push(at);
        }
        Some(at.1)
    }

    /// `find_next` (`forward`) or `find_prev`: the neighbour of `key` in tree
    /// order, continuing from `stack` while its top still holds `key`.
    /// `cmp(rank)` orders the key against the object at `rank`.
    pub(crate) fn neighbour(
        &self,
        stack: &mut Vec<StackEntry>,
        forward: bool,
        mut cmp: impl FnMut(usize) -> Ordering,
    ) -> Option<usize> {
        if let Some(&(_, rank)) = stack.last()
            && cmp(rank) != Ordering::Equal
        {
            stack.clear();
        }
        // Toward the neighbour: right (`forward`) or left.
        let toward = if forward {
            Ordering::Greater
        } else {
            Ordering::Less
        };
        if stack.is_empty() {
            let root = self.root?;
            let mut at = (root, self.size(self.node(root).left));
            loop {
                stack.push(at);
                let c = cmp(at.1);
                if c == Ordering::Equal {
                    break;
                }
                match self.rank_of_child(at, c == Ordering::Less) {
                    Some(next) => at = next,
                    // Past the end away from the neighbour: this node is it.
                    None if c != toward => return Some(at.1),
                    None => break,
                }
            }
        }
        self.step(stack, forward)
    }

    /// The tail of `find_next` (`forward`) or `find_prev`: the neighbour of the
    /// node on top of `stack` in tree order, leaving `stack` on its path (empty
    /// past the end).
    pub(crate) fn step(&self, stack: &mut Vec<StackEntry>, forward: bool) -> Option<usize> {
        let top = *stack.last()?;
        if let Some(mut at) = self.rank_of_child(top, !forward) {
            stack.push(at);
            while let Some(next) = self.rank_of_child(at, forward) {
                at = next;
                stack.push(at);
            }
            return Some(at.1);
        }
        loop {
            let (popped, _) = stack.pop()?;
            let &(n, rank) = stack.last()?;
            if self.child(n, !forward) != Some(popped) {
                return Some(rank);
            }
        }
    }

    /// `find_prev_from_pb_key` (`below`) or `find_next_from_pb_key`: the last
    /// node ordered before a partly bound key, or the first after it, with
    /// `stack` left on its path (empty when there is none). `cmp(rank)` orders
    /// the partly bound key against the object at `rank` (`cmp_partly_bound`).
    pub(crate) fn partly_bound_neighbour(
        &self,
        stack: &mut Vec<StackEntry>,
        below: bool,
        mut cmp: impl FnMut(usize) -> Ordering,
    ) -> Option<usize> {
        stack.clear();
        // The node is on the wanted side when it orders before (`below`) or
        // after the key; the search then looks past it, away from the key.
        let wanted = if below {
            Ordering::Greater
        } else {
            Ordering::Less
        };
        let mut candidate = 0;
        let root = self.root?;
        let mut at = (root, self.size(self.node(root).left));
        loop {
            stack.push(at);
            if cmp(at.1) == wanted {
                match self.rank_of_child(at, !below) {
                    Some(next) => {
                        candidate = stack.len();
                        at = next;
                    }
                    None => return Some(at.1),
                }
            } else {
                match self.rank_of_child(at, below) {
                    Some(next) => at = next,
                    None => {
                        stack.truncate(candidate);
                        return stack.last().map(|&(_, rank)| rank);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(shape: &AvlShape, n: Option<u32>) -> (usize, i32) {
        let Some(n) = n else { return (0, 0) };
        let node = shape.node(n);
        let (ls, lh) = check(shape, node.left);
        let (rs, rh) = check(shape, node.right);
        assert_eq!(node.size as usize, 1 + ls + rs);
        assert_eq!(i32::from(node.balance), rh - lh);
        (1 + ls + rs, 1 + lh.max(rh))
    }

    #[test]
    fn inserts_and_removes_keep_avl_shape_and_ranks() {
        let mut shape = AvlShape::default();
        let mut keys: Vec<u32> = Vec::new();
        let mut x = 7u32;
        for _ in 0..300 {
            x = x.wrapping_mul(1_103_515_245).wrapping_add(12345) % 1000;
            match shape.search(|r| x.cmp(&keys[r])) {
                Ok(r) => {
                    keys.remove(r);
                    shape.remove(r);
                }
                Err(gap) => {
                    keys.insert(gap, x);
                    shape.insert(gap);
                }
            }
            assert_eq!(check(&shape, shape.root).0, keys.len());
        }
        for (rank, key) in keys.iter().enumerate() {
            assert_eq!(shape.search(|r| key.cmp(&keys[r])), Ok(rank));
        }
        let mut stack = Vec::new();
        for rank in 0..keys.len() {
            let next = shape.neighbour(&mut stack, true, |r| keys[rank].cmp(&keys[r]));
            assert_eq!(next, (rank + 1 < keys.len()).then_some(rank + 1));
        }
        stack.clear();
        for rank in 0..keys.len() {
            let prev = shape.neighbour(&mut stack, false, |r| keys[rank].cmp(&keys[r]));
            assert_eq!(prev, rank.checked_sub(1));
        }
        // A partly bound search for a value between keys stops beside it, and
        // stepping from there walks on from the neighbour it found.
        for x in (0..1000).step_by(7) {
            let below = keys.partition_point(|&k| k < x);
            let above = keys.partition_point(|&k| k <= x);
            let found = shape.partly_bound_neighbour(&mut stack, true, |r| x.cmp(&keys[r]));
            assert_eq!(found, below.checked_sub(1));
            if found.is_some() {
                let next = shape.step(&mut stack, true);
                assert_eq!(next, (below < keys.len()).then_some(below));
            }
            let found = shape.partly_bound_neighbour(&mut stack, false, |r| x.cmp(&keys[r]));
            assert_eq!(found, (above < keys.len()).then_some(above));
        }
    }

    #[test]
    fn a_stale_order_continues_from_the_static_stack_as_otp_does() {
        // Root `p` (rank 1) with `e` (rank 0) on its left, then the keys swap order.
        let mut shape = AvlShape::default();
        shape.insert(0);
        shape.insert(0);
        let swapped = |key: usize, rank: usize| key.cmp(&rank).reverse();
        let mut stack = Vec::new();
        assert_eq!(
            shape.neighbour(&mut stack, false, |r| swapped(1, r)),
            Some(0)
        );
        assert_eq!(shape.neighbour(&mut stack, false, |r| swapped(0, r)), None);
        stack.clear();
        // Without the stack, the descent for `e` lands right of `p`.
        assert_eq!(
            shape.neighbour(&mut stack, false, |r| swapped(0, r)),
            Some(1)
        );
    }
}
