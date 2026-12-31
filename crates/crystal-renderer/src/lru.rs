//! A byte-budgeted least-recently-used cache, shared by the glyph cache and
//! the icon mask cache.
//!
//! Entries live in a slot vector linked into a recency list, so a hit or an
//! eviction moves no data and allocates nothing. Each entry is charged its
//! payload plus [`Lru::ENTRY_OVERHEAD`], and the cache never holds more than
//! its budget.

use crate::FastHash;
use std::collections::HashMap;
use std::hash::Hash;

struct Node<K, V> {
    key: K,
    value: V,
    bytes: usize,
    prev: Option<usize>,
    next: Option<usize>,
}

/// A bounded LRU map from `K` to `V`, sized in bytes.
pub struct Lru<K, V> {
    nodes: Vec<Option<Node<K, V>>>,
    free: Vec<usize>,
    index: HashMap<K, usize, FastHash>,
    head: Option<usize>,
    tail: Option<usize>,
    bytes: usize,
    max_bytes: usize,
}

impl<K, V> std::fmt::Debug for Lru<K, V> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Lru")
            .field("entries", &self.index.len())
            .field("bytes", &self.bytes)
            .field("max_bytes", &self.max_bytes)
            .finish_non_exhaustive()
    }
}

impl<K: Clone + Eq + Hash, V> Lru<K, V> {
    /// Bytes charged to every entry on top of its payload: its slot and its
    /// index entry.
    pub const ENTRY_OVERHEAD: usize =
        std::mem::size_of::<Option<Node<K, V>>>() + std::mem::size_of::<(K, usize)>();

    /// An empty cache that holds at most `max_bytes`.
    pub fn new(max_bytes: usize) -> Self {
        Self {
            nodes: Vec::new(),
            free: Vec::new(),
            index: HashMap::default(),
            head: None,
            tail: None,
            bytes: 0,
            max_bytes,
        }
    }

    /// Bytes charged to the entries held now.
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    pub fn len(&self) -> usize {
        self.index.len()
    }

    pub fn is_empty(&self) -> bool {
        self.index.is_empty()
    }

    /// The byte budget.
    pub fn budget(&self) -> usize {
        self.max_bytes
    }

    /// Whether `key` is held, without marking it used.
    pub fn contains(&self, key: &K) -> bool {
        self.index.contains_key(key)
    }

    /// Changes the budget, evicting the least recently used entries until
    /// the cache fits. An emptied cache also frees its slot storage.
    pub fn set_budget(&mut self, max_bytes: usize) {
        self.max_bytes = max_bytes;
        while self.bytes > self.max_bytes {
            if !self.evict_lru() {
                break;
            }
        }
        if self.index.is_empty() {
            self.nodes.clear();
            self.free.clear();
        }
    }

    /// The value for `key`, marked most recently used.
    pub fn get(&mut self, key: &K) -> Option<&V> {
        let slot = *self.index.get(key)?;
        self.promote(slot);
        Some(&self.nodes[slot].as_ref()?.value)
    }

    /// Inserts `value`, charged `payload_bytes` plus the entry overhead,
    /// evicting the least recently used entries to make room. A key already
    /// held is only marked used. An entry larger than the whole budget is
    /// dropped.
    pub fn insert(&mut self, key: K, value: V, payload_bytes: usize) {
        if let Some(&slot) = self.index.get(&key) {
            self.promote(slot);
            return;
        }
        let entry_bytes = payload_bytes + Self::ENTRY_OVERHEAD;
        if entry_bytes > self.max_bytes {
            return;
        }
        while self.bytes + entry_bytes > self.max_bytes {
            if !self.evict_lru() {
                break;
            }
        }
        let old_head = self.head;
        let node = Node {
            key: key.clone(),
            value,
            bytes: entry_bytes,
            prev: None,
            next: old_head,
        };
        let slot = if let Some(free_slot) = self.free.pop() {
            self.nodes[free_slot] = Some(node);
            free_slot
        } else {
            let new_slot = self.nodes.len();
            self.nodes.push(Some(node));
            new_slot
        };
        if let Some(h) = old_head
            && let Some(head_node) = self.nodes[h].as_mut()
        {
            head_node.prev = Some(slot);
        }
        self.head = Some(slot);
        if self.tail.is_none() {
            self.tail = Some(slot);
        }
        self.index.insert(key, slot);
        self.bytes += entry_bytes;
    }

    fn promote(&mut self, slot: usize) {
        if self.head == Some(slot) {
            return;
        }
        let Some(node) = self.nodes[slot].as_ref() else {
            return;
        };
        let prev = node.prev;
        let next = node.next;

        if let Some(p) = prev
            && let Some(prev_node) = self.nodes[p].as_mut()
        {
            prev_node.next = next;
        }
        if let Some(n) = next
            && let Some(next_node) = self.nodes[n].as_mut()
        {
            next_node.prev = prev;
        } else {
            self.tail = prev;
        }

        let old_head = self.head;
        if let Some(node) = self.nodes[slot].as_mut() {
            node.prev = None;
            node.next = old_head;
        }
        if let Some(h) = old_head
            && let Some(head_node) = self.nodes[h].as_mut()
        {
            head_node.prev = Some(slot);
        }
        self.head = Some(slot);
        if self.tail.is_none() {
            self.tail = Some(slot);
        }
    }

    fn evict_lru(&mut self) -> bool {
        let Some(slot) = self.tail else {
            return false;
        };
        let Some(node) = self.nodes[slot].take() else {
            return false;
        };
        self.index.remove(&node.key);
        self.bytes = self.bytes.saturating_sub(node.bytes);
        self.free.push(slot);
        self.tail = node.prev;
        if let Some(p) = node.prev
            && let Some(prev_node) = self.nodes[p].as_mut()
        {
            prev_node.next = None;
        } else {
            self.head = None;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::Lru;

    #[test]
    fn evicts_least_recently_used_first() {
        type Cache = Lru<u32, [u8; 4]>;
        type UnitCache = Lru<u32, ()>;
        let mut cache = Cache::new(Cache::ENTRY_OVERHEAD * 2 + 8);
        cache.insert(1, [1; 4], 4);
        cache.insert(2, [2; 4], 4);
        assert_eq!(cache.get(&1), Some(&[1; 4]));
        cache.insert(3, [3; 4], 4);
        assert_eq!(cache.len(), 2);
        assert!(cache.contains(&1) && cache.contains(&3) && !cache.contains(&2));
        assert_eq!(cache.bytes(), 2 * (4 + Cache::ENTRY_OVERHEAD));

        // Larger than the budget: dropped, the rest kept.
        cache.insert(4, [4; 4], cache.budget());
        assert_eq!(cache.len(), 2);

        cache.set_budget(Cache::ENTRY_OVERHEAD + 4);
        assert_eq!(cache.len(), 1);
        assert!(cache.contains(&3));
        cache.set_budget(0);
        assert!(cache.is_empty());
        assert_eq!(cache.bytes(), 0);
        assert!(cache.nodes.is_empty() && cache.free.is_empty());

        // Freed slots are reused while keeping the list linked.
        let mut cache = UnitCache::new(UnitCache::ENTRY_OVERHEAD * 3);
        for key in 0..100 {
            cache.insert(key, (), 0);
        }
        assert_eq!(cache.len(), 3);
        assert!(cache.nodes.len() <= 3);
        assert!((97..100).all(|key| cache.contains(&key)));
    }
}
