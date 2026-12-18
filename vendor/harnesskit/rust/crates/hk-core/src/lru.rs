//! A bounded least-recently-used cache.
//!
//! Bounded by entry count and by total weight (for example bytes). Lookups and inserts are
//! O(log n). Values are cloned out, so store `Arc`s for anything large.

use serde::Serialize;
use std::collections::{BTreeMap, HashMap};
use std::hash::Hash;

/// Hit and miss counters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct CacheStats {
    /// Lookups that found a value.
    pub hits: u64,
    /// Lookups that did not.
    pub misses: u64,
    /// Entries now held.
    pub entries: usize,
    /// Total weight now held.
    pub weight: usize,
}

/// The cache.
#[derive(Debug)]
pub struct Lru<K, V> {
    map: HashMap<K, (V, u64, usize)>,
    order: BTreeMap<u64, K>,
    tick: u64,
    max_entries: usize,
    max_weight: usize,
    weight: usize,
    hits: u64,
    misses: u64,
}

impl<K: Hash + Eq + Clone, V: Clone> Lru<K, V> {
    /// A cache holding at most `max_entries` entries of total weight at most `max_weight`.
    pub fn new(max_entries: usize, max_weight: usize) -> Lru<K, V> {
        Lru {
            map: HashMap::new(),
            order: BTreeMap::new(),
            tick: 0,
            max_entries: max_entries.max(1),
            max_weight: max_weight.max(1),
            weight: 0,
            hits: 0,
            misses: 0,
        }
    }

    /// The value for `key`, marking it most recently used.
    pub fn get(&mut self, key: &K) -> Option<V> {
        self.tick += 1;
        let tick = self.tick;
        match self.map.get_mut(key) {
            Some(entry) => {
                self.order.remove(&entry.1);
                entry.1 = tick;
                self.order.insert(tick, key.clone());
                self.hits += 1;
                Some(entry.0.clone())
            }
            None => {
                self.misses += 1;
                None
            }
        }
    }

    /// Insert `value` with `weight`, evicting least recently used entries to stay in bounds. A
    /// value heavier than the whole cache is not stored.
    pub fn insert(&mut self, key: K, value: V, weight: usize) {
        self.remove(&key);
        if weight > self.max_weight {
            return;
        }
        self.tick += 1;
        self.order.insert(self.tick, key.clone());
        self.map.insert(key, (value, self.tick, weight));
        self.weight += weight;
        while self.map.len() > self.max_entries || self.weight > self.max_weight {
            let Some((_, k)) = self.order.pop_first() else {
                break;
            };
            if let Some((_, _, w)) = self.map.remove(&k) {
                self.weight -= w;
            }
        }
    }

    /// Remove `key`.
    pub fn remove(&mut self, key: &K) {
        if let Some((_, t, w)) = self.map.remove(key) {
            self.order.remove(&t);
            self.weight -= w;
        }
    }

    /// Drop every entry (counters are kept).
    pub fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
        self.weight = 0;
    }

    /// Counters and size.
    pub fn stats(&self) -> CacheStats {
        CacheStats {
            hits: self.hits,
            misses: self.misses,
            entries: self.map.len(),
            weight: self.weight,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evicts_least_recently_used_by_count_and_weight() {
        let mut c: Lru<&str, u32> = Lru::new(2, 100);
        c.insert("a", 1, 1);
        c.insert("b", 2, 1);
        assert_eq!(c.get(&"a"), Some(1));
        c.insert("c", 3, 1);
        assert_eq!(c.get(&"b"), None, "b was least recently used");
        assert_eq!(c.get(&"a"), Some(1));
        let mut w: Lru<u32, u32> = Lru::new(10, 10);
        w.insert(1, 1, 6);
        w.insert(2, 2, 6);
        assert_eq!(w.get(&1), None);
        assert_eq!(w.stats().weight, 6);
        w.insert(3, 3, 50);
        assert_eq!(w.get(&3), None, "heavier than the cache");
        w.insert(2, 9, 2);
        assert_eq!(w.get(&2), Some(9));
        assert_eq!(w.stats().weight, 2);
        w.clear();
        assert_eq!(w.stats().entries, 0);
        assert!(w.stats().hits >= 1 && w.stats().misses >= 2);
    }
}
