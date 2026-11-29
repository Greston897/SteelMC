//! Slot storage for entity entries, so queries index a `Vec` instead of hashing each candidate.

use rustc_hash::FxHashMap;

use super::EntityEntry;

/// Index into [`EntityEntries`]. A slot is not reused while a query borrows it under the manager lock.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct EntitySlot(usize);

#[derive(Default)]
pub(super) struct EntityEntries {
    by_id: FxHashMap<i32, EntitySlot>,
    slots: Vec<Option<EntityEntry>>,
    free: Vec<EntitySlot>,
}

impl EntityEntries {
    pub(super) fn slot(&self, id: i32) -> Option<EntitySlot> {
        self.by_id.get(&id).copied()
    }

    pub(super) fn entry(&self, slot: EntitySlot) -> &EntityEntry {
        match &self.slots[slot.0] {
            Some(entry) => entry,
            None => unreachable!("spatial index refers to a vacant entity slot"),
        }
    }

    pub(super) fn entry_mut(&mut self, slot: EntitySlot) -> &mut EntityEntry {
        match &mut self.slots[slot.0] {
            Some(entry) => entry,
            None => unreachable!("spatial index refers to a vacant entity slot"),
        }
    }

    pub(super) fn get(&self, id: i32) -> Option<&EntityEntry> {
        self.slot(id).map(|slot| self.entry(slot))
    }

    pub(super) fn get_mut(&mut self, id: i32) -> Option<&mut EntityEntry> {
        let slot = self.slot(id)?;

        Some(self.entry_mut(slot))
    }

    pub(super) fn contains_key(&self, id: i32) -> bool {
        self.by_id.contains_key(&id)
    }

    pub(super) fn len(&self) -> usize {
        self.by_id.len()
    }

    pub(super) fn values(&self) -> impl Iterator<Item = &EntityEntry> {
        self.slots.iter().filter_map(Option::as_ref)
    }

    pub(super) fn insert(&mut self, id: i32, entry: EntityEntry) -> EntitySlot {
        let slot = if let Some(slot) = self.free.pop() {
            self.slots[slot.0] = Some(entry);
            slot
        } else {
            let slot = EntitySlot(self.slots.len());
            self.slots.push(Some(entry));
            slot
        };

        assert!(self.by_id.insert(id, slot).is_none(), "duplicate entity ID");

        slot
    }

    pub(super) fn remove(&mut self, id: i32) -> Option<(EntitySlot, EntityEntry)> {
        let slot = self.by_id.remove(&id)?;

        let Some(entry) = self.slots[slot.0].take() else {
            unreachable!("entity ID refers to a vacant entity slot");
        };

        self.free.push(slot);
        self.compact_if_sparse();

        Some((slot, entry))
    }

    fn compact_if_sparse(&mut self) {
        if self.by_id.is_empty() {
            self.slots.clear();
            self.free.clear();
            if self.slots.capacity() > 1024 {
                self.slots.shrink_to(256);
                self.free.shrink_to(256);
                self.by_id.shrink_to(256);
            }
            return;
        }

        if self.by_id.capacity() > 1024
            && self.by_id.len().saturating_mul(8) < self.by_id.capacity()
        {
            let target = self.by_id.len().saturating_mul(2).max(256);
            self.by_id.shrink_to(target);
        }

        if self.slots.len() > 1024
            && self.by_id.len().saturating_mul(8) < self.slots.len()
            && self.slots.last().is_some_and(Option::is_none)
        {
            while matches!(self.slots.last(), Some(None)) {
                self.slots.pop();
            }
            self.free.clear();
            for (index, slot) in self.slots.iter().enumerate() {
                if slot.is_none() {
                    self.free.push(EntitySlot(index));
                }
            }
            let target_slots = self.slots.len().saturating_mul(2).max(256);
            let target_free = self.free.len().saturating_mul(2).max(256);
            self.slots.shrink_to(target_slots);
            self.free.shrink_to(target_free);
        }
    }
}
