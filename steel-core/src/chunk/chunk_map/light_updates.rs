use crate::world::region_scheduler::partition_non_overlapping_waves;

use super::{
    Arc, BlockPos, ChunkHolder, ChunkMap, ChunkPos, ChunkStatus, InFlightLightUpdates,
    LightCacheLayout, LightCacheSetupRadius, LightLayer, LightSectionEmptinessChange,
    LightSectionRange, LightUpdateState, LightWorkWindowGate, LightWorkset, Ordering,
    PendingChunkLightUpdates, PooledPackedLightQueues, SectionPos,
    propagate_block_light_changes_in_cache, propagate_sky_light_changes_in_cache,
};
use smallvec::SmallVec;

impl ChunkMap {
    /// Records a block change at the given position.
    /// This marks the chunk as having pending changes to broadcast.
    pub fn block_changed(&self, pos: BlockPos) {
        let chunk_pos = ChunkPos::new(
            SectionPos::block_to_section_coord(pos.0.x),
            SectionPos::block_to_section_coord(pos.0.z),
        );

        if let Some(holder) = self.lookup_active_holder(chunk_pos)
            && holder.block_changed(pos)
        {
            // First change for this chunk - add to broadcast list
            self.chunks_to_broadcast.lock().push(holder);
            self.has_chunks_to_broadcast.store(true, Ordering::Release);
        }
    }

    /// Marks client-visible chunk packet content as changed.
    pub fn packet_content_changed(&self, chunk_pos: ChunkPos) {
        if let Some(holder) = self.lookup_active_holder(chunk_pos) {
            holder.mark_packet_content_changed();
        }
    }

    /// Records a light-section change at the given position.
    pub fn light_changed(&self, layer: LightLayer, section_pos: SectionPos) {
        let chunk_pos = ChunkPos::new(section_pos.x(), section_pos.z());

        if let Some(holder) = self.lookup_active_holder(chunk_pos) {
            if holder.light_changed(layer, section_pos) {
                self.chunks_to_broadcast.lock().push(holder);
                self.has_chunks_to_broadcast.store(true, Ordering::Release);
            }
            return;
        }

        if let Some(holder) = self
            .unloading_chunks
            .read_sync(&chunk_pos, |_, h| Arc::clone(h))
        {
            holder.mark_light_section_dirty(section_pos);
        }
    }

    /// Queues a block or section light change for the next light propagation drain.
    pub fn queue_light_change(
        &self,
        pos: BlockPos,
        check_block: bool,
        empty_section_change: Option<LightSectionEmptinessChange>,
    ) {
        if !check_block && empty_section_change.is_none() {
            return;
        }

        let chunk_pos = ChunkPos::new(
            SectionPos::block_to_section_coord(pos.0.x),
            SectionPos::block_to_section_coord(pos.0.z),
        );

        let mut light_updates = self.light_updates.lock();
        if !self.light_update_center_is_available(chunk_pos) {
            return;
        }

        light_updates
            .pending
            .queue_change(chunk_pos, pos, check_block, empty_section_change);
        self.has_pending_light_updates
            .store(true, Ordering::Release);
    }

    fn requeue_blocked_light_updates(
        &self,
        blocked_tasks: Vec<(ChunkPos, PendingChunkLightUpdates)>,
    ) {
        let mut light_updates = self.light_updates.lock();
        light_updates.pending.prepend_drained(blocked_tasks);
        self.has_pending_light_updates
            .store(true, Ordering::Release);
    }

    /// Drains all queued light updates and runs scoped propagations, executing
    /// non-overlapping 5x5 light work windows in parallel across the encoding pool.
    pub fn propagate_queued_light_changes(&self) {
        if !self.has_pending_light_updates.load(Ordering::Acquire) {
            return;
        }
        let Some((tasks, in_flight_updates)) = self.drain_pending_light_updates() else {
            return;
        };

        let remaining: Vec<(ChunkPos, PendingChunkLightUpdates)> = tasks
            .into_iter()
            .filter(|(_, task)| !task.is_empty())
            .collect();
        if remaining.is_empty() {
            drop(in_flight_updates);
            return;
        }

        if remaining.len() == 1 {
            let Some((center, task)) = remaining.into_iter().next() else {
                drop(in_flight_updates);
                return;
            };
            if let Some(reservation) = self.light_work_window_gate.try_reserve_centered(center) {
                self.propagate_queued_light_change(center, task);
                drop(reservation);
            } else {
                self.requeue_blocked_light_updates(vec![(center, task)]);
            }
            drop(in_flight_updates);
            return;
        }

        // Partition dirty light centers into O(N) conflict-free 4-color region waves so
        // non-overlapping 5x5 light windows run in parallel without O(N^2) overlap scans.
        let planned_waves =
            partition_non_overlapping_waves(remaining, LightWorkWindowGate::CONFLICT_RADIUS);
        let mut blocked_tasks = SmallVec::<[(BlockPos, LightUpdate); 8]>::new();
        for planned_wave in planned_waves {
            let mut wave = SmallVec::<[(BlockPos, LightUpdate, LightWorkWindowGate::Reservation); 8]>::new();
            for (center, task) in planned_wave {
                if let Some(reservation) = self.light_work_window_gate.try_reserve_centered(center)
                {
                    wave.push((center, task, reservation));
                } else {
                    blocked_tasks.push((center, task));
                }
            }

            if wave.is_empty() {
                continue;
            }

            if wave.len() == 1 {
                if let Some((center, task, reservation)) = wave.into_iter().next() {
                    self.propagate_queued_light_change(center, task);
                    drop(reservation);
                }
            } else {
                self.chunk_encoding_pool.install(|| {
                    rayon::scope(|scope| {
                        for (center, task, reservation) in wave {
                            scope.spawn(move |_| {
                                self.propagate_queued_light_change(center, task);
                                drop(reservation);
                            });
                        }
                    });
                });
            }
        }

        if !blocked_tasks.is_empty() {
            self.requeue_blocked_light_updates(blocked_tasks);
        }
        drop(in_flight_updates);
    }

    pub(super) async fn flush_queued_light_changes_for_save(&self) {
        loop {
            let Some(center) = self.next_pending_light_update_center() else {
                if !self.has_in_flight_light_updates() {
                    return;
                }
                self.wait_for_in_flight_light_updates().await;
                continue;
            };

            let light_work_window_reservation =
                self.light_work_window_gate.reserve_centered(center).await;

            let Some((task, in_flight_updates)) =
                self.drain_pending_light_update_for_center(center)
            else {
                drop(light_work_window_reservation);
                continue;
            };

            if task.is_empty() {
                drop(light_work_window_reservation);
                drop(in_flight_updates);
                continue;
            }

            self.propagate_queued_light_change(center, task);
            drop(light_work_window_reservation);
            drop(in_flight_updates);
        }
    }

    pub(super) fn drain_pending_light_updates(
        &self,
    ) -> Option<(
        Vec<(ChunkPos, PendingChunkLightUpdates)>,
        InFlightLightUpdates<'_>,
    )> {
        let mut light_updates = self.light_updates.lock();
        if light_updates.pending.is_empty() {
            self.has_pending_light_updates
                .store(false, Ordering::Release);
            return None;
        }
        let tasks = light_updates.pending.drain();
        self.has_pending_light_updates
            .store(false, Ordering::Release);
        let centers = tasks
            .iter()
            .map(|(chunk_pos, _)| *chunk_pos)
            .collect::<Vec<_>>();
        let in_flight = self.track_in_flight_light_updates(&mut light_updates, centers);
        Some((tasks, in_flight))
    }

    pub(super) fn next_pending_light_update_center(&self) -> Option<ChunkPos> {
        self.light_updates.lock().pending.next_center()
    }

    pub(super) fn next_pending_light_update_center_touching_chunk(
        &self,
        chunk_pos: ChunkPos,
    ) -> Option<ChunkPos> {
        self.light_updates
            .lock()
            .pending
            .next_center_touching_chunk(chunk_pos)
    }

    pub(super) fn drain_pending_light_update_for_center(
        &self,
        center: ChunkPos,
    ) -> Option<(PendingChunkLightUpdates, InFlightLightUpdates<'_>)> {
        let mut light_updates = self.light_updates.lock();
        let task = light_updates.pending.drain_center(center)?;
        if light_updates.pending.is_empty() {
            self.has_pending_light_updates
                .store(false, Ordering::Release);
        }
        let in_flight = self.track_in_flight_light_updates(&mut light_updates, vec![center]);
        Some((task, in_flight))
    }

    pub(super) fn track_in_flight_light_updates(
        &self,
        light_updates: &mut LightUpdateState,
        centers: Vec<ChunkPos>,
    ) -> InFlightLightUpdates<'_> {
        light_updates.track_in_flight(&centers);
        InFlightLightUpdates {
            centers,
            light_updates: &self.light_updates,
            progress_notify: &self.light_updates_progress_notify,
        }
    }

    pub(super) fn has_in_flight_light_updates(&self) -> bool {
        self.light_updates.lock().has_in_flight_updates()
    }

    pub(super) fn has_in_flight_light_update_touching_chunk(&self, chunk_pos: ChunkPos) -> bool {
        self.light_updates
            .lock()
            .has_in_flight_update_touching_chunk(chunk_pos)
    }

    pub(super) async fn wait_for_in_flight_light_updates(&self) {
        loop {
            if !self.has_in_flight_light_updates() {
                return;
            }

            let progress = self.light_updates_progress_notify.notified();
            if !self.has_in_flight_light_updates() {
                return;
            }
            progress.await;
        }
    }

    pub(super) async fn wait_for_in_flight_light_update_touching_chunk(&self, chunk_pos: ChunkPos) {
        loop {
            if !self.has_in_flight_light_update_touching_chunk(chunk_pos) {
                return;
            }

            let progress = self.light_updates_progress_notify.notified();
            if !self.has_in_flight_light_update_touching_chunk(chunk_pos) {
                return;
            }
            progress.await;
        }
    }

    pub(super) async fn flush_queued_light_changes_touching_chunk_for_save(
        &self,
        chunk_pos: ChunkPos,
    ) {
        loop {
            let Some(center) = self.next_pending_light_update_center_touching_chunk(chunk_pos)
            else {
                if !self.has_in_flight_light_update_touching_chunk(chunk_pos) {
                    return;
                }
                self.wait_for_in_flight_light_update_touching_chunk(chunk_pos)
                    .await;
                continue;
            };

            let light_work_window_reservation =
                self.light_work_window_gate.reserve_centered(center).await;

            let Some((task, in_flight_updates)) =
                self.drain_pending_light_update_for_center(center)
            else {
                drop(light_work_window_reservation);
                continue;
            };

            if task.is_empty() {
                drop(light_work_window_reservation);
                drop(in_flight_updates);
                continue;
            }

            self.propagate_queued_light_change(center, task);
            drop(light_work_window_reservation);
            drop(in_flight_updates);
        }
    }

    #[cfg(test)]
    pub(super) fn has_pending_light_updates(&self) -> bool {
        !self.light_updates.lock().is_idle()
    }

    #[cfg(test)]
    pub(super) fn light_update_touches_chunk(&self, chunk_pos: ChunkPos) -> bool {
        self.light_updates.lock().touches_chunk(chunk_pos)
    }

    pub(super) fn light_update_center_is_available(&self, center: ChunkPos) -> bool {
        self.chunks
            .read_sync(&center, |_, holder| {
                holder.try_chunk(ChunkStatus::Light).is_some()
            })
            .or_else(|| {
                self.unloading_chunks.read_sync(&center, |_, holder| {
                    holder.try_chunk(ChunkStatus::Light).is_some()
                })
            })
            .unwrap_or(false)
    }

    pub(super) fn light_update_holder(&self, chunk_pos: ChunkPos) -> Option<Arc<ChunkHolder>> {
        self.chunks
            .read_sync(&chunk_pos, |_, holder| Arc::clone(holder))
            .or_else(|| {
                self.unloading_chunks
                    .read_sync(&chunk_pos, |_, holder| Arc::clone(holder))
            })
    }

    pub(super) fn propagate_queued_light_change(
        &self,
        center: ChunkPos,
        task: PendingChunkLightUpdates,
    ) {
        let Some(workset) = self.light_workset_for_change(center) else {
            log::warn!("Failed to set up light workset for queued light update at {center:?}");
            return;
        };

        let empty_sections = task.empty_section_changes();
        let positions = task.changed_positions.into_iter().collect::<Vec<_>>();
        let has_skylight = self.world_gen_context.world().dimension_type.has_skylight;

        let (sky_result, block_result) = workset.with_chunk_read_cache(|chunk_cache| {
            let layout = chunk_cache.layout();
            // ScalableLux drops queued dynamic changes once the center chunk leaves the light cache.
            let Some(center_slot) = layout.cached_chunk(layout.center_chunk()) else {
                return (None, None);
            };
            if chunk_cache.chunk(center_slot).is_none() {
                return (None, None);
            }

            chunk_cache.with_section_read_cache(|section_cache| {
                let mut queues = PooledPackedLightQueues::take();
                let sky_result = has_skylight.then(|| {
                    propagate_sky_light_changes_in_cache(
                        chunk_cache,
                        section_cache,
                        &mut queues,
                        &positions,
                        &empty_sections,
                    )
                });
                let block_result = propagate_block_light_changes_in_cache(
                    chunk_cache,
                    section_cache,
                    &mut queues,
                    &positions,
                    &empty_sections,
                );
                (sky_result, Some(block_result))
            })
        });

        if let Some(sky_result) = sky_result {
            match sky_result {
                Ok(result) => {
                    for section_pos in result.updated_sections {
                        self.light_changed(LightLayer::Sky, section_pos);
                    }
                }
                Err(error) => {
                    log::warn!(
                        "Failed to propagate queued sky-light change for {center:?}: {error:?}"
                    );
                }
            }
        }

        let Some(block_result) = block_result else {
            return;
        };
        let Ok(result) = block_result else {
            log::warn!("Failed to propagate queued block-light change for {center:?}");
            return;
        };

        for section_pos in result.updated_sections {
            self.light_changed(LightLayer::Block, section_pos);
        }
    }

    pub(super) fn light_workset_for_change(&self, center: ChunkPos) -> Option<LightWorkset> {
        let Ok(range) = LightSectionRange::from_world_height(
            self.world_gen_context.min_y(),
            self.world_gen_context.height(),
        ) else {
            return None;
        };

        let layout = LightCacheLayout::new(center, range);
        LightWorkset::setup(
            layout,
            LightCacheSetupRadius::Full,
            true,
            |chunk_pos| {
                let holder = self.light_update_holder(chunk_pos)?;
                holder.try_chunk(ChunkStatus::Light)?;
                Some(holder)
            },
            |_| true,
        )
        .ok()
    }
}
