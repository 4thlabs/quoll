//! The keys of a table, in the order they were last read: each one stored once, as an `Arc`, with its hash.
//!
//! The hash is computed by the caller, out of every lock, and stored. No method calls the user's code but
//! [`Keys::find`], whose `Eq` runs before it changes anything. A table that grows rehashes the stored hashes, and a
//! key found again by its worker is the same `Arc`: neither runs the user's `Hash` nor `Eq`.

use std::sync::Arc;

use hashbrown::HashTable;

/// Where a key is stored, until it is removed.
pub(crate) type At = usize;

/// No key: the end of the order.
const NONE: At = usize::MAX;

pub(crate) struct Keys<K, T> {
    index: HashTable<At>,
    slots: Vec<Option<Box<Slot<K, T>>>>,
    free: Vec<At>,
    /// The key read last, and the key read first.
    newest: At,
    oldest: At,
}

struct Slot<K, T> {
    hash: u64,
    key: Arc<K>,
    value: T,
    newer: At,
    older: At,
}

impl<K, T> Keys<K, T> {
    pub(crate) fn new() -> Self {
        Self {
            index: HashTable::new(),
            slots: Vec::new(),
            free: Vec::new(),
            newest: NONE,
            oldest: NONE,
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.index.len()
    }

    /// The key equal to `key`, by the user's `Eq`: the one user code that runs in a table, and it changes nothing.
    pub(crate) fn find(&self, hash: u64, key: &K) -> Option<At>
    where
        K: Eq,
    {
        let slots = &self.slots;

        self.index
            .find(hash, |&at| {
                slots[at]
                    .as_ref()
                    .is_some_and(|slot| slot.hash == hash && *slot.key == *key)
            })
            .copied()
    }

    /// The key stored as `key`, the same `Arc`: what a worker finds its key by, with no user code.
    pub(crate) fn find_same(&self, hash: u64, key: &Arc<K>) -> Option<At> {
        let slots = &self.slots;

        self.index
            .find(hash, |&at| {
                slots[at]
                    .as_ref()
                    .is_some_and(|slot| Arc::ptr_eq(&slot.key, key))
            })
            .copied()
    }

    /// Stores a key that [`find`](Self::find) did not find, as the key read last.
    pub(crate) fn insert(&mut self, hash: u64, key: Arc<K>, value: T) -> At {
        let slot = Some(Box::new(Slot {
            hash,
            key,
            value,
            newer: NONE,
            older: NONE,
        }));
        let at = match self.free.pop() {
            Some(at) => {
                self.slots[at] = slot;
                at
            }
            None => {
                self.slots.push(slot);
                self.slots.len() - 1
            }
        };
        let slots = &self.slots;

        self.index.insert_unique(hash, at, |&at| {
            slots[at].as_ref().map_or(0, |slot| slot.hash)
        });
        self.link_newest(at);
        at
    }

    /// Makes `at` the key read last.
    pub(crate) fn touch(&mut self, at: At) {
        self.unlink(at);
        self.link_newest(at);
    }

    /// Takes `at` out, with its value, for the caller to drop out of the lock.
    pub(crate) fn remove(&mut self, at: At) -> (Arc<K>, T) {
        let hash = self.slot(at).hash;

        if let Ok(found) = self.index.find_entry(hash, |&other| other == at) {
            found.remove();
        }

        self.unlink(at);
        self.free.push(at);

        let slot = *self.slots[at].take().expect("a stored key");

        (slot.key, slot.value)
    }

    pub(crate) fn get(&self, at: At) -> &T {
        &self.slot(at).value
    }

    pub(crate) fn get_mut(&mut self, at: At) -> &mut T {
        &mut self.slot_mut(at).value
    }

    pub(crate) fn key(&self, at: At) -> (u64, &Arc<K>) {
        let slot = self.slot(at);

        (slot.hash, &slot.key)
    }

    /// The keys, from the one read first to the one read last.
    pub(crate) fn oldest_first(&self) -> impl Iterator<Item = At> + '_ {
        let first = (self.oldest != NONE).then_some(self.oldest);

        std::iter::successors(first, |&at| {
            let newer = self.slot(at).newer;

            (newer != NONE).then_some(newer)
        })
    }

    /// Takes every key out, for the caller to drop one by one.
    pub(crate) fn drain(&mut self) -> impl Iterator<Item = (Arc<K>, T)> + '_ {
        self.index.clear();
        self.free.clear();
        self.newest = NONE;
        self.oldest = NONE;
        self.slots.drain(..).flatten().map(|slot| {
            let slot = *slot;

            (slot.key, slot.value)
        })
    }

    fn slot(&self, at: At) -> &Slot<K, T> {
        self.slots[at].as_ref().expect("a stored key")
    }

    fn slot_mut(&mut self, at: At) -> &mut Slot<K, T> {
        self.slots[at].as_mut().expect("a stored key")
    }

    fn unlink(&mut self, at: At) {
        let Slot { newer, older, .. } = *self.slot(at);

        match newer {
            NONE => self.newest = older,
            newer => self.slot_mut(newer).older = older,
        }
        match older {
            NONE => self.oldest = newer,
            older => self.slot_mut(older).newer = newer,
        }
    }

    fn link_newest(&mut self, at: At) {
        let newest = self.newest;
        let slot = self.slot_mut(at);

        slot.newer = NONE;
        slot.older = newest;
        match newest {
            NONE => self.oldest = at,
            newest => self.slot_mut(newest).newer = at,
        }
        self.newest = at;
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, VecDeque};

    use super::*;

    /// A key with no `Hash` at all: the map can only read the hashes it is given.
    #[derive(Debug, PartialEq, Eq)]
    struct Unhashed(u32);

    fn keys(ids: &[u32]) -> Keys<Unhashed, u32> {
        let mut keys = Keys::new();

        for &id in ids {
            keys.insert(u64::from(id % 4), Arc::new(Unhashed(id)), id * 10);
        }

        keys
    }

    fn order(keys: &Keys<Unhashed, u32>) -> Vec<u32> {
        keys.oldest_first().map(|at| *keys.get(at) / 10).collect()
    }

    fn at(keys: &Keys<Unhashed, u32>, id: u32) -> Option<At> {
        keys.find(u64::from(id % 4), &Unhashed(id))
    }

    #[test]
    fn a_touched_key_is_the_one_read_last() {
        let mut keys = keys(&[1, 2, 3]);

        keys.touch(at(&keys, 1).unwrap());
        assert_eq!(order(&keys), [2, 3, 1]);
        keys.touch(at(&keys, 1).unwrap());
        assert_eq!(order(&keys), [2, 3, 1], "already the last");
        keys.touch(at(&keys, 3).unwrap());
        assert_eq!(order(&keys), [2, 1, 3]);
    }

    #[test]
    fn a_key_removed_in_the_middle_leaves_its_room_to_the_next() {
        let mut keys = keys(&[1, 2, 3]);
        let (key, value) = keys.remove(at(&keys, 2).unwrap());

        assert_eq!((key.0, value), (2, 20));
        assert_eq!(order(&keys), [1, 3]);
        assert_eq!(at(&keys, 2), None);

        let four = keys.insert(0, Arc::new(Unhashed(4)), 40);

        assert_eq!(keys.slots.len(), 3, "the room of 2 is taken again");
        assert_eq!(order(&keys), [1, 3, 4]);
        assert_eq!(at(&keys, 4), Some(four));
        assert_eq!(keys.len(), 3);
    }

    #[test]
    fn a_drained_map_is_empty_and_takes_new_keys() {
        let mut keys = keys(&[1, 2, 3]);
        let mut drained: Vec<u32> = keys.drain().map(|(key, _)| key.0).collect();

        drained.sort_unstable();
        assert_eq!(drained, [1, 2, 3]);
        assert_eq!(keys.len(), 0);
        assert!(order(&keys).is_empty());
        keys.insert(1, Arc::new(Unhashed(5)), 50);
        assert_eq!(order(&keys), [5]);
    }

    #[test]
    fn a_map_that_grows_finds_each_key_by_its_stored_hash() {
        let ids: Vec<u32> = (0..1000).collect();
        let keys = keys(&ids);

        assert_eq!(keys.len(), 1000);

        for id in ids {
            let found = at(&keys, id).expect("found");

            assert_eq!(*keys.get(found), id * 10);
            assert_eq!(keys.key(found).0, u64::from(id % 4));
        }
    }

    #[test]
    fn a_worker_finds_its_key_as_the_same_arc() {
        let mut keys = Keys::new();
        let stored = Arc::new(Unhashed(1));
        let at = keys.insert(7, Arc::clone(&stored), 10);

        assert_eq!(keys.find_same(7, &stored), Some(at));
        assert_eq!(
            keys.find_same(7, &Arc::new(Unhashed(1))),
            None,
            "an equal key"
        );
        assert_eq!(keys.find(7, &Unhashed(1)), Some(at));
    }

    /// A map checked against a `HashMap` and a `VecDeque` of the keys, oldest first, over a seeded run of reads,
    /// writes, touches, removals and evictions.
    #[test]
    fn a_map_does_what_a_map_and_a_queue_do() {
        let mut keys = Keys::new();
        let mut values: HashMap<u32, u32> = HashMap::new();
        let mut queue: VecDeque<u32> = VecDeque::new();
        // xorshift64, seeded: the same run each time.
        let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
        let mut next = move |below: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            u32::try_from(seed % below).expect("below a u32")
        };
        let steps = if cfg!(miri) { 400 } else { 20_000 };

        for step in 0..steps {
            let id = next(64);
            let hash = u64::from(id % 8);
            let found = keys.find(hash, &Unhashed(id));
            let reorder = |queue: &mut VecDeque<u32>| {
                queue.retain(|&other| other != id);
                queue.push_back(id);
            };

            assert_eq!(found.is_some(), values.contains_key(&id), "step {step}");

            match (next(5), found) {
                // A read.
                (0, Some(at)) => {
                    keys.touch(at);
                    reorder(&mut queue);
                    assert_eq!(*keys.get(at), values[&id]);
                }
                // A write.
                (1, Some(at)) => {
                    *keys.get_mut(at) = step;
                    values.insert(id, step);
                }
                (0 | 1, None) => {
                    keys.insert(hash, Arc::new(Unhashed(id)), step);
                    values.insert(id, step);
                    queue.push_back(id);
                }
                (2, Some(at)) => {
                    keys.touch(at);
                    reorder(&mut queue);
                }
                (3, Some(at)) => {
                    let (key, value) = keys.remove(at);

                    assert_eq!((key.0, Some(value)), (id, values.remove(&id)));
                    queue.retain(|&other| other != id);
                }
                // An eviction of the oldest key.
                (4, _) => {
                    let oldest = keys.oldest_first().next();

                    assert_eq!(oldest.map(|at| keys.key(at).1.0), queue.front().copied());

                    if let Some(at) = oldest {
                        let (key, _) = keys.remove(at);

                        values.remove(&key.0);
                        queue.pop_front();
                    }
                }
                _ => {}
            }

            assert_eq!(keys.len(), values.len());

            let order: Vec<u32> = keys.oldest_first().map(|at| keys.key(at).1.0).collect();

            assert_eq!(order, Vec::from(queue.clone()), "step {step}");
        }

        let mut drained: Vec<(u32, u32)> =
            keys.drain().map(|(key, value)| (key.0, value)).collect();
        let mut expected: Vec<(u32, u32)> = values.into_iter().collect();

        drained.sort_unstable();
        expected.sort_unstable();
        assert_eq!(drained, expected);
    }
}
