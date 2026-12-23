// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::ops::{Deref, Index, IndexMut};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct EntityId(u64);

impl Default for EntityId {
    fn default() -> Self {
        Self::new()
    }
}

impl EntityId {
    #[allow(deprecated, reason = "fetch_update is the Rust 1.93-compatible API")]
    pub(crate) fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(
            NEXT.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
                value.checked_add(1)
            })
            .expect("transcript entity identity exhausted"),
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Change {
    Replace,
    Append,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Revision {
    pub(crate) id: EntityId,
    pub(crate) version: u64,
    pub(crate) replaced_at: u64,
    pub(crate) change: Change,
    pub(crate) source_base: usize,
}

impl Revision {
    fn new() -> Self {
        Self {
            id: EntityId::new(),
            version: 0,
            replaced_at: 0,
            change: Change::Replace,
            source_base: 0,
        }
    }

    fn touch(&mut self, change: Change) {
        self.version = self
            .version
            .checked_add(1)
            .expect("transcript revision exhausted");
        self.change = change;
        if change == Change::Replace {
            self.replaced_at = self.version;
        }
    }
}

/// Ordered transcript entities. Mutation keeps identity, removal never reuses it,
/// and serialization deliberately starts a new identity domain on replay.
#[derive(Clone, Debug)]
pub(crate) struct Entities<T> {
    values: Vec<T>,
    revisions: Vec<Revision>,
}

impl<T> Default for Entities<T> {
    fn default() -> Self {
        Self {
            values: Vec::new(),
            revisions: Vec::new(),
        }
    }
}

impl<T: PartialEq> PartialEq for Entities<T> {
    fn eq(&self, other: &Self) -> bool {
        self.values == other.values
    }
}

impl<T: PartialEq, const N: usize> PartialEq<[T; N]> for Entities<T> {
    fn eq(&self, other: &[T; N]) -> bool {
        self.values == other.as_slice()
    }
}

impl<T: PartialEq> PartialEq<Vec<T>> for Entities<T> {
    fn eq(&self, other: &Vec<T>) -> bool {
        &self.values == other
    }
}

impl<T> From<Vec<T>> for Entities<T> {
    fn from(values: Vec<T>) -> Self {
        let revisions = (0..values.len()).map(|_| Revision::new()).collect();
        Self { values, revisions }
    }
}

impl<T> Deref for Entities<T> {
    type Target = [T];

    fn deref(&self) -> &[T] {
        &self.values
    }
}

impl<T, I: std::slice::SliceIndex<[T]>> Index<I> for Entities<T> {
    type Output = I::Output;

    fn index(&self, index: I) -> &Self::Output {
        &self.values[index]
    }
}

impl<T> IndexMut<usize> for Entities<T> {
    fn index_mut(&mut self, index: usize) -> &mut T {
        self.revisions[index].touch(Change::Replace);
        &mut self.values[index]
    }
}

impl<T> Entities<T> {
    #[cfg(test)]
    pub(crate) fn as_slice(&self) -> &[T] {
        &self.values
    }

    pub(crate) fn revision(&self, index: usize) -> Option<Revision> {
        self.revisions.get(index).copied()
    }

    pub(crate) fn push(&mut self, value: T) {
        self.push_with_id(value, EntityId::new());
    }

    pub(crate) fn push_with_id(&mut self, value: T, id: EntityId) {
        self.values.push(value);
        self.revisions.push(Revision {
            id,
            version: 0,
            replaced_at: 0,
            change: Change::Replace,
            source_base: 0,
        });
    }

    pub(crate) fn insert(&mut self, index: usize, value: T) {
        self.values.insert(index, value);
        self.revisions.insert(index, Revision::new());
    }

    pub(crate) fn clear(&mut self) {
        self.values.clear();
        self.revisions.clear();
    }

    #[cfg(test)]
    pub(crate) fn pop(&mut self) -> Option<T> {
        self.revisions.pop()?;
        self.values.pop()
    }

    #[cfg(test)]
    pub(crate) fn swap(&mut self, left: usize, right: usize) {
        self.values.swap(left, right);
        self.revisions.swap(left, right);
    }

    pub(crate) fn get_mut(&mut self, index: usize) -> Option<&mut T> {
        self.revisions.get_mut(index)?.touch(Change::Replace);
        self.values.get_mut(index)
    }

    pub(crate) fn last_mut(&mut self) -> Option<&mut T> {
        self.get_mut(self.len().checked_sub(1)?)
    }

    pub(crate) fn append_to_last(&mut self) -> Option<&mut T> {
        self.revisions.last_mut()?.touch(Change::Append);
        self.values.last_mut()
    }

    pub(crate) fn trim_head_bytes(&mut self, index: usize, bytes: usize) {
        self.revisions[index].source_base = self.revisions[index]
            .source_base
            .checked_add(bytes)
            .expect("transcript source offset exhausted");
    }

    pub(crate) fn iter_mut(&mut self) -> std::slice::IterMut<'_, T> {
        for revision in &mut self.revisions {
            revision.touch(Change::Replace);
        }
        self.values.iter_mut()
    }

    pub(crate) fn edit_matching(
        &mut self,
        matches: impl Fn(&T) -> bool,
        mut edit: impl FnMut(&mut T),
    ) -> Vec<usize> {
        let mut changed = Vec::new();
        for (index, value) in self.values.iter_mut().enumerate() {
            if matches(value) {
                self.revisions[index].touch(Change::Replace);
                edit(value);
                changed.push(index);
            }
        }
        changed
    }

    pub(crate) fn retain(&mut self, mut keep: impl FnMut(&T) -> bool) {
        let mut decisions = self.values.iter().map(&mut keep).collect::<Vec<_>>();
        let mut decisions_iter = decisions.iter();
        self.values
            .retain(|_| *decisions_iter.next().expect("one decision per entity"));
        let mut decisions_iter = decisions.drain(..);
        self.revisions
            .retain(|_| decisions_iter.next().expect("one decision per revision"));
    }

    #[cfg(test)]
    pub(crate) fn extend(&mut self, values: impl IntoIterator<Item = T>) {
        for value in values {
            self.push(value);
        }
    }
}

impl<T> FromIterator<T> for Entities<T> {
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
        Vec::from_iter(iter).into()
    }
}

impl<T> IntoIterator for Entities<T> {
    type Item = T;
    type IntoIter = std::vec::IntoIter<T>;

    fn into_iter(self) -> Self::IntoIter {
        self.values.into_iter()
    }
}

impl<'a, T> IntoIterator for &'a Entities<T> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;

    fn into_iter(self) -> Self::IntoIter {
        self.values.iter()
    }
}

impl<'a, T> IntoIterator for &'a mut Entities<T> {
    type Item = &'a mut T;
    type IntoIter = std::slice::IterMut<'a, T>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

impl<T: Serialize> Serialize for Entities<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.values.serialize(serializer)
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Entities<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Vec::<T>::deserialize(deserializer).map(Self::from)
    }
}
