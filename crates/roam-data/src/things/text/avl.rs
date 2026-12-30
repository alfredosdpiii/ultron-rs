//! Persistent AVL map with monoidal subtree summaries (`Clone` is O(1), edits are O(log n) with COW).

use std::borrow::Borrow;
use std::cmp::Ordering;
use std::sync::Arc;

/// Associative summary aggregated over values in an [`AvlMap`].
pub trait Summary<V>: Clone + Default {
    fn of(val: &V) -> Self;
    fn combine(left: &Self, val: &V, right: &Self) -> Self;
}

/// Trivial empty summary for plain ordered maps.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UnitSummary;

impl<V> Summary<V> for UnitSummary {
    fn of(_val: &V) -> Self {
        Self
    }

    fn combine(_left: &Self, _val: &V, _right: &Self) -> Self {
        Self
    }
}

#[derive(Clone, Debug)]
struct Node<K, V, S> {
    key: K,
    val: V,
    left: Option<Arc<Node<K, V, S>>>,
    right: Option<Arc<Node<K, V, S>>>,
    height: u8,
    summary: S,
}

impl<K: Clone + Ord, V: Clone, S: Summary<V>> Node<K, V, S> {
    #[inline]
    fn height_of(n: Option<&Arc<Self>>) -> u8 {
        n.map_or(0, |x| x.height)
    }

    #[inline]
    fn summary_of(n: Option<&Arc<Self>>) -> S {
        n.map_or_else(S::default, |x| x.summary.clone())
    }

    fn make(key: K, val: V, left: Option<Arc<Self>>, right: Option<Arc<Self>>) -> Arc<Self> {
        let height = Self::height_of(left.as_ref())
            .max(Self::height_of(right.as_ref()))
            .saturating_add(1);
        let summary = S::combine(
            &Self::summary_of(left.as_ref()),
            &val,
            &Self::summary_of(right.as_ref()),
        );
        Arc::new(Self {
            key,
            val,
            left,
            right,
            height,
            summary,
        })
    }

    #[inline]
    fn refresh(&mut self) {
        self.height = Self::height_of(self.left.as_ref())
            .max(Self::height_of(self.right.as_ref()))
            .saturating_add(1);
        self.summary = S::combine(
            &Self::summary_of(self.left.as_ref()),
            &self.val,
            &Self::summary_of(self.right.as_ref()),
        );
    }

    #[inline]
    fn balance_factor(&self) -> i16 {
        i16::from(Self::height_of(self.left.as_ref())) - i16::from(Self::height_of(self.right.as_ref()))
    }

    fn rotate_right_mut(slot: &mut Arc<Self>) {
        let Some(mut left_arc) = Arc::make_mut(slot).left.take() else {
            return;
        };
        let lr = Arc::make_mut(&mut left_arc).right.take();
        {
            let p = Arc::make_mut(slot);
            p.left = lr;
            p.refresh();
        }
        let old_root = std::mem::replace(slot, left_arc);
        let new_root = Arc::make_mut(slot);
        new_root.right = Some(old_root);
        new_root.refresh();
    }

    fn rotate_left_mut(slot: &mut Arc<Self>) {
        let Some(mut right_arc) = Arc::make_mut(slot).right.take() else {
            return;
        };
        let rl = Arc::make_mut(&mut right_arc).left.take();
        {
            let p = Arc::make_mut(slot);
            p.right = rl;
            p.refresh();
        }
        let old_root = std::mem::replace(slot, right_arc);
        let new_root = Arc::make_mut(slot);
        new_root.left = Some(old_root);
        new_root.refresh();
    }

    fn rebalance_mut(slot: &mut Arc<Self>) {
        Arc::make_mut(slot).refresh();
        let bf = slot.balance_factor();
        if bf > 1 {
            if slot.left.as_ref().is_some_and(|l| l.balance_factor() < 0)
                && let Some(left_slot) = Arc::make_mut(slot).left.as_mut()
            {
                Self::rotate_left_mut(left_slot);
            }
            Self::rotate_right_mut(slot);
        } else if bf < -1 {
            if slot.right.as_ref().is_some_and(|r| r.balance_factor() > 0)
                && let Some(right_slot) = Arc::make_mut(slot).right.as_mut()
            {
                Self::rotate_right_mut(right_slot);
            }
            Self::rotate_left_mut(slot);
        }
    }

    fn insert_mut(slot: &mut Option<Arc<Self>>, key: K, val: V) {
        let Some(arc) = slot else {
            *slot = Some(Self::make(key, val, None, None));
            return;
        };
        match key.cmp(&arc.key) {
            Ordering::Less => Self::insert_mut(&mut Arc::make_mut(arc).left, key, val),
            Ordering::Greater => Self::insert_mut(&mut Arc::make_mut(arc).right, key, val),
            Ordering::Equal => {
                let node = Arc::make_mut(arc);
                node.key = key;
                node.val = val;
                node.refresh();
                return;
            }
        }
        Self::rebalance_mut(arc);
    }

    fn upsert_with_mut(
        slot: &mut Option<Arc<Self>>,
        key: K,
        default_val: impl FnOnce() -> V,
        update: impl FnOnce(&mut V),
    ) {
        let Some(arc) = slot else {
            let mut val = default_val();
            update(&mut val);
            *slot = Some(Self::make(key, val, None, None));
            return;
        };
        match key.cmp(&arc.key) {
            Ordering::Less => Self::upsert_with_mut(&mut Arc::make_mut(arc).left, key, default_val, update),
            Ordering::Greater => Self::upsert_with_mut(&mut Arc::make_mut(arc).right, key, default_val, update),
            Ordering::Equal => {
                let node = Arc::make_mut(arc);
                update(&mut node.val);
                node.refresh();
                return;
            }
        }
        Self::rebalance_mut(arc);
    }

    fn pop_min_mut(slot: &mut Option<Arc<Self>>) -> Option<(K, V)> {
        let arc = slot.as_mut()?;
        if arc.left.is_none() {
            let right = arc.right.clone();
            let pair = (arc.key.clone(), arc.val.clone());
            *slot = right;
            return Some(pair);
        }
        let pair = Self::pop_min_mut(&mut Arc::make_mut(arc).left);
        Self::rebalance_mut(arc);
        pair
    }

    fn remove_mut(slot: &mut Option<Arc<Self>>, key: &K) -> bool {
        let Some(arc) = slot.as_mut() else {
            return false;
        };
        let removed = match key.cmp(&arc.key) {
            Ordering::Less => {
                if arc.left.is_none() {
                    return false;
                }
                Self::remove_mut(&mut Arc::make_mut(arc).left, key)
            }
            Ordering::Greater => {
                if arc.right.is_none() {
                    return false;
                }
                Self::remove_mut(&mut Arc::make_mut(arc).right, key)
            }
            Ordering::Equal => match (arc.left.is_some(), arc.right.is_some()) {
                (false, _) => {
                    *slot = arc.right.clone();
                    return true;
                }
                (_, false) => {
                    *slot = arc.left.clone();
                    return true;
                }
                (true, true) => {
                    let node = Arc::make_mut(arc);
                    if let Some((sk, sv)) = Self::pop_min_mut(&mut node.right) {
                        node.key = sk;
                        node.val = sv;
                    }
                    true
                }
            },
        };
        if removed {
            Self::rebalance_mut(arc);
        }
        removed
    }

    fn get<'a, Q>(&'a self, key: &Q) -> Option<&'a V>
    where
        K: Borrow<Q>,
        Q: ?Sized + Ord,
    {
        let mut cur = self;
        loop {
            match key.cmp(cur.key.borrow()) {
                Ordering::Less => cur = cur.left.as_deref()?,
                Ordering::Greater => cur = cur.right.as_deref()?,
                Ordering::Equal => return Some(&cur.val),
            }
        }
    }

    fn floor<'a>(&'a self, key: &K) -> Option<(&'a K, &'a V)> {
        let mut cur = Some(self);
        let mut best = None;
        while let Some(node) = cur {
            match key.cmp(&node.key) {
                Ordering::Less => cur = node.left.as_deref(),
                Ordering::Equal => return Some((&node.key, &node.val)),
                Ordering::Greater => {
                    best = Some((&node.key, &node.val));
                    cur = node.right.as_deref();
                }
            }
        }
        best
    }

    fn strict_prev<'a>(&'a self, key: &K) -> Option<(&'a K, &'a V)> {
        let mut cur = Some(self);
        let mut best = None;
        while let Some(node) = cur {
            if *key <= node.key {
                cur = node.left.as_deref();
            } else {
                best = Some((&node.key, &node.val));
                cur = node.right.as_deref();
            }
        }
        best
    }

    fn strict_next<'a>(&'a self, key: &K) -> Option<(&'a K, &'a V)> {
        let mut cur = Some(self);
        let mut best = None;
        while let Some(node) = cur {
            if *key >= node.key {
                cur = node.right.as_deref();
            } else {
                best = Some((&node.key, &node.val));
                cur = node.left.as_deref();
            }
        }
        best
    }

    fn min_entry(&self) -> (&K, &V) {
        let mut cur = self;
        while let Some(l) = &cur.left {
            cur = l;
        }
        (&cur.key, &cur.val)
    }

    fn max_entry(&self) -> (&K, &V) {
        let mut cur = self;
        while let Some(r) = &cur.right {
            cur = r;
        }
        (&cur.key, &cur.val)
    }

    fn collect_in_order(&self, out: &mut Vec<(K, V)>) {
        if let Some(l) = &self.left {
            l.collect_in_order(out);
        }
        out.push((self.key.clone(), self.val.clone()));
        if let Some(r) = &self.right {
            r.collect_in_order(out);
        }
    }

    fn collect_range(&self, lo: &K, hi: &K, out: &mut Vec<(K, V)>) {
        if self.key > *lo
            && let Some(l) = &self.left
        {
            l.collect_range(lo, hi, out);
        }
        if self.key >= *lo && self.key <= *hi {
            out.push((self.key.clone(), self.val.clone()));
        }
        if self.key < *hi
            && let Some(r) = &self.right
        {
            r.collect_range(lo, hi, out);
        }
    }

    fn count_range(&self, lo: &K, hi: &K) -> usize {
        let mut total = usize::from(self.key >= *lo && self.key <= *hi);
        if self.key > *lo
            && let Some(l) = &self.left
        {
            total += l.count_range(lo, hi);
        }
        if self.key < *hi
            && let Some(r) = &self.right
        {
            total += r.count_range(lo, hi);
        }
        total
    }

    fn prefix_sum(&self, key: &K, extract: &impl Fn(&S) -> u64, val_weight: &impl Fn(&V) -> u64) -> Option<u64> {
        let mut cur = self;
        let mut acc = 0u64;
        loop {
            match key.cmp(&cur.key) {
                Ordering::Less => cur = cur.left.as_deref()?,
                Ordering::Equal => {
                    if let Some(l) = &cur.left {
                        acc += extract(&l.summary);
                    }
                    return Some(acc);
                }
                Ordering::Greater => {
                    if let Some(l) = &cur.left {
                        acc += extract(&l.summary);
                    }
                    acc += val_weight(&cur.val);
                    cur = cur.right.as_deref()?;
                }
            }
        }
    }

    fn find_by_weight<'a>(
        &'a self,
        mut target: u64,
        extract: &impl Fn(&S) -> u64,
        val_weight: &impl Fn(&V) -> u64,
    ) -> Option<(&'a K, &'a V, u64)> {
        let mut cur = self;
        loop {
            let left_w = cur.left.as_ref().map_or(0, |l| extract(&l.summary));
            if target < left_w {
                cur = cur.left.as_deref()?;
                continue;
            }
            let rem = target - left_w;
            let own_w = val_weight(&cur.val);
            if rem < own_w {
                return Some((&cur.key, &cur.val, rem));
            }
            target = rem - own_w;
            cur = cur.right.as_deref()?;
        }
    }
}

/// Persistent balanced ordered map with monoidal subtree summary.
#[derive(Debug)]
pub struct AvlMap<K, V, S = UnitSummary> {
    root: Option<Arc<Node<K, V, S>>>,
}

impl<K, V, S> Clone for AvlMap<K, V, S> {
    fn clone(&self) -> Self {
        Self {
            root: self.root.clone(),
        }
    }
}

impl<K, V, S> Default for AvlMap<K, V, S> {
    fn default() -> Self {
        Self { root: None }
    }
}

impl<K: Clone + Ord, V: Clone, S: Summary<V>> AvlMap<K, V, S> {
    pub fn is_empty(&self) -> bool {
        self.root.is_none()
    }

    pub fn summary(&self) -> S {
        self.root.as_ref().map_or_else(S::default, |n| n.summary.clone())
    }

    pub fn insert_mut(&mut self, key: K, val: V) {
        Node::insert_mut(&mut self.root, key, val);
    }

    pub fn upsert_with_mut(&mut self, key: K, default_val: impl FnOnce() -> V, update: impl FnOnce(&mut V)) {
        Node::upsert_with_mut(&mut self.root, key, default_val, update);
    }

    pub fn remove_mut(&mut self, key: &K) -> bool {
        Node::remove_mut(&mut self.root, key)
    }

    pub fn get<Q>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
        Q: ?Sized + Ord,
    {
        self.root.as_ref()?.get(key)
    }

    pub fn floor(&self, key: &K) -> Option<(&K, &V)> {
        self.root.as_ref()?.floor(key)
    }

    pub fn strict_prev(&self, key: &K) -> Option<(&K, &V)> {
        self.root.as_ref()?.strict_prev(key)
    }

    pub fn strict_next(&self, key: &K) -> Option<(&K, &V)> {
        self.root.as_ref()?.strict_next(key)
    }

    pub fn min_entry(&self) -> Option<(&K, &V)> {
        self.root.as_ref().map(|r| r.min_entry())
    }

    pub fn max_entry(&self) -> Option<(&K, &V)> {
        self.root.as_ref().map(|r| r.max_entry())
    }

    pub fn to_vec(&self) -> Vec<(K, V)> {
        let mut out = Vec::new();
        if let Some(r) = &self.root {
            r.collect_in_order(&mut out);
        }
        out
    }

    pub fn range_vec(&self, lo: &K, hi: &K) -> Vec<(K, V)> {
        let mut out = Vec::new();
        if let Some(r) = &self.root {
            r.collect_range(lo, hi, &mut out);
        }
        out
    }

    pub fn count_range(&self, lo: &K, hi: &K) -> usize {
        self.root.as_ref().map_or(0, |r| r.count_range(lo, hi))
    }

    pub fn prefix_sum(&self, key: &K, extract: impl Fn(&S) -> u64, val_weight: impl Fn(&V) -> u64) -> Option<u64> {
        self.root.as_ref()?.prefix_sum(key, &extract, &val_weight)
    }

    pub fn find_by_weight(
        &self,
        target: u64,
        extract: impl Fn(&S) -> u64,
        val_weight: impl Fn(&V) -> u64,
    ) -> Option<(&K, &V, u64)> {
        self.root.as_ref()?.find_by_weight(target, &extract, &val_weight)
    }
}
