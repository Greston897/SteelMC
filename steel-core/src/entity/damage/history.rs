use smallvec::SmallVec;
use std::collections::VecDeque;
use std::mem;
use std::sync::{Arc, Weak};

use rustc_hash::FxHashMap;
use steel_utils::locks::SyncMutex;

use crate::entity::{EntityBase, EntityGeneration};
use crate::level_data::GameTime;

use super::DamageSource;

mod binding;
mod source;

pub(crate) use binding::DamageHistoryBinding;
use binding::DamageHistoryVictim;
pub use source::RecentDamageSource;
use source::WeakDamageSource;

/// Maximum retained age from vanilla `LivingEntity.getLastDamageSource`.
const MAX_DAMAGE_SOURCE_AGE_TICKS: i64 = 40;

struct DamageRecord {
    victim_lifetime: Weak<DamageHistoryVictim>,
    // Gameplay membership can end while damage sources still retain the entity.
    owner: Weak<()>,
    source: WeakDamageSource,
    retained: Option<DamageSource>,
    timestamp: i64,
    clock: Arc<GameTime>,
}

impl DamageRecord {
    fn is_expired(&self) -> bool {
        self.victim_lifetime.strong_count() == 0
            || self.clock.ticks().wrapping_sub(self.timestamp) > MAX_DAMAGE_SOURCE_AGE_TICKS
    }
}

/// Server-owned equivalent of vanilla's per-entity `lastDamageSource` fields.
///
/// Entities and worlds link back weakly. Records retain the victim's clock,
/// which has no world back-reference, to avoid cycles through the victim or world.
/// Only gameplay-owned victims retain strong sources. Removal downgrades their
/// own record; an ownership sweep also covers disconnects and manager teardown.
#[derive(Default)]
pub struct DamageHistory {
    records: SyncMutex<FxHashMap<EntityGeneration, DamageRecord>>,
    /// Records ordered by the tick they expire, so `expire` only touches what
    /// actually aged out instead of scanning every retained record each tick.
    ///
    /// A record whose timestamp is rewritten (a newer hit on the same victim) is
    /// left in place and skipped by the timestamp check when the stale entry is
    /// reached, so the queue can hold a few stale entries but stays ordered.
    ///
    /// Victims that die or disconnect are still covered: the ownership pass runs
    /// whenever the drain found nothing, which is exactly the case where a
    /// vanished entity could otherwise leak until its timestamp comes up.
    expiry: SyncMutex<VecDeque<(i64, EntityGeneration)>>,
}

impl DamageHistory {
    pub(crate) fn record(
        self: &Arc<Self>,
        victim: &EntityBase,
        source: &DamageSource,
        clock: &Arc<GameTime>,
    ) {
        let generation = victim.generation();
        victim
            .damage_history()
            .record(self, generation, source, clock);
        self.schedule_expiry(clock.ticks(), generation);
    }

    pub(crate) fn last_damage_source(
        &self,
        victim: EntityGeneration,
    ) -> Option<RecentDamageSource> {
        let (source, expired) = {
            let mut records = self.records.lock();
            if records.get(&victim).is_some_and(DamageRecord::is_expired) {
                (None, records.remove(&victim))
            } else {
                (
                    records.get(&victim).map(|record| record.source.resolve()),
                    None,
                )
            }
        };
        drop(expired);
        source
    }

    pub(crate) fn clear_victim(&self, victim: EntityGeneration) {
        let removed = self.records.lock().remove(&victim);
        drop(removed);
    }

    /// Queues the tick at which `victim`'s record expires.
    fn schedule_expiry(&self, timestamp: i64, victim: EntityGeneration) {
        // Sorted insert keeps the queue ordered by expiry; the queue only holds
        // records that changed within the last `MAX_DAMAGE_SOURCE_AGE_TICKS`
        // ticks, so it stays tiny.
        let expires = timestamp.wrapping_add(MAX_DAMAGE_SOURCE_AGE_TICKS);
        let mut expiry = self.expiry.lock();
        let position = expiry.partition_point(|(existing, _)| *existing <= expires);
        expiry.insert(position, (expires, victim));
    }

    /// Releases expired records and strong sources with no gameplay owner.
    /// Runs while frozen too; expiry still uses the unchanged gameplay clock.
    ///
    /// Two passes, both bounded by what actually changed:
    ///
    /// 1. The expiry queue is drained: records only exist for
    ///    [`MAX_DAMAGE_SOURCE_AGE_TICKS`] ticks after a hit, and the queue is
    ///    ordered by expiry, so the steady state costs one peek per tick instead
    ///    of a scan over every retained record.
    /// 2. The ownership pass then reclaims records whose victim lifetime ended
    ///    (an entity that dropped between hits) or whose gameplay owner vanished
    ///    (a disconnect, an unloaded chunk). It must run every tick to stay
    ///    vanilla-exact — vanilla releases `lastDamageSource` with the entity —
    ///    but it only sees records the queue has not already removed, which is
    ///    the small set of hits from the last two seconds.
    pub(crate) fn expire(&self) {
        // Entity destructors can re-enter history; release the mutex before dropping sources.
        let (expired, released) = {
            let mut records = self.records.lock();
            let mut released = SmallVec::<[DamageSource; 8]>::new();
            let mut expired = SmallVec::<[DamageRecord; 8]>::new();

            {
                let mut expiry = self.expiry.lock();
                // A queue entry whose record disappeared (cleared, or re-queued by
                // a newer hit) is stale; skip it without touching the record.
                while let Some((expires, victim)) = expiry.front().copied() {
                    let Some(record) = records.get(&victim) else {
                        expiry.pop_front();
                        continue;
                    };
                    // A newer hit rewrote the record's timestamp and queued a
                    // later expiry; this entry is the leftover of the old hit.
                    if record.timestamp.wrapping_add(MAX_DAMAGE_SOURCE_AGE_TICKS) != expires {
                        expiry.pop_front();
                        continue;
                    }
                    // The record is still readable on its expiry tick, so the
                    // entry has to stay queued until the tick after.
                    if record.clock.ticks() <= expires {
                        break;
                    }
                    expiry.pop_front();
                    if let Some(record) = records.remove(&victim) {
                        expired.push(record);
                    }
                }
            }

            expired.extend(
                records
                    .extract_if(|_, record| {
                        if record.victim_lifetime.strong_count() == 0 {
                            return true;
                        }
                        if record.owner.strong_count() == 0
                            && let Some(source) = record.retained.take()
                        {
                            released.push(source);
                        }
                        false
                    })
                    .map(|(_, record)| record),
            );
            (expired, released)
        };
        drop((expired, released));
    }

    /// Releases history ownership after gameplay work has stopped.
    pub(crate) fn clear(&self) {
        let records = mem::take(&mut *self.records.lock());
        let expiry = mem::take(&mut *self.expiry.lock());
        drop((records, expiry));
    }
}

#[cfg(test)]
mod tests;
