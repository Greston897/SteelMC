use super::{
    Arc, ChunkGenerationTask, ChunkHolder, ChunkMap, ChunkPos, ChunkStatus, ChunkTicketLevel,
    FullNeighborhoodCounts, FullNeighborhoodError, FullNeighborhoodIndex, FullPublication,
    FxHashMap, GENERATION_THREAD_MULTIPLE, GenerationTaskPriority, Instant, LoadLevelChange,
    Ordering, PackedChunkPos, PostProcessGenerationError, ReadinessReconcileResult,
    RunningGenerationTaskPermit, TickableChunk, TickingChunkSnapshot, TickingReadiness,
    TickingReadinessCandidate, TickingReadinessChanger, instrument, is_block_ticking,
    is_entity_ticking, is_full,
};

/// Seed of the ticking-snapshot fingerprint; the standard FNV-1a 64-bit basis.
const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
/// FNV-1a 64-bit prime; every folded word is multiplied by it.
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// One published snapshot entry, as the fingerprint pass sees it.
///
/// It carries everything an entry contributes to the snapshot: its position (identity and
/// order), the two class bits, and the holder's identity. Two entries that agree on all of
/// those are interchangeable for every consumer, and the two that differ build different
/// slices.
struct TickingFingerprintEntry {
    pos: ChunkPos,
    class: u64,
    holder_identity: u64,
}

impl TickingFingerprintEntry {
    fn mix(self, fingerprint: u64) -> u64 {
        let packed = PackedChunkPos::from(self.pos).as_raw() as u64;
        [packed, self.class, self.holder_identity]
            .into_iter()
            .fold(fingerprint, |accumulated, word| {
                (accumulated ^ word).wrapping_mul(FNV_PRIME)
            })
    }
}

impl ChunkMap {
    /// The index classes of one map entry, or `None` when it does not block tick.
    ///
    /// This is the single place that decides snapshot membership, so the fingerprint pass
    /// and the building pass cannot disagree about which entries belong in the slice.
    fn ticking_class(holder: &ChunkHolder) -> Option<(bool, bool)> {
        let simulation_level = holder.simulation_level()?;
        let readiness = holder.ticking_readiness_snapshot();
        if !simulation_level.is_block_ticking() || !readiness.is_block_ticking() {
            return None;
        }
        let random = simulation_level.is_entity_ticking();
        Some((random, random && readiness.is_entity_ticking()))
    }

    /// Schedules a new generation task.
    #[inline]
    #[instrument(level = "trace", skip(self), fields(chunk = ?pos, target = ?target_status))]
    pub(crate) fn schedule_generation_task_b(
        self: &Arc<Self>,
        target_status: ChunkStatus,
        pos: ChunkPos,
    ) -> Arc<ChunkGenerationTask> {
        let task = Arc::new(ChunkGenerationTask::new(
            pos,
            target_status,
            Arc::clone(self),
            Arc::clone(&self.generation_pool),
            self.cancel_token.child_token(),
        ));
        let mut pending = self.pending_generation_tasks.lock();
        pending.push(Arc::clone(&task));
        self.has_pending_generation_tasks
            .store(true, Ordering::Release);
        drop(pending);
        task
    }

    /// Runs queued generation tasks.
    #[instrument(level = "trace", skip(self))]
    pub fn run_generation_tasks_b(&self) {
        if self.generation_refill_stopped.load(Ordering::Acquire)
            || !self.has_pending_generation_tasks.load(Ordering::Acquire)
        {
            return;
        }

        let mut pending = self.pending_generation_tasks.lock();
        if pending.is_empty() {
            self.has_pending_generation_tasks
                .store(false, Ordering::Release);
            return;
        }

        pending.retain(|task| !task.is_cancelled());
        if pending.is_empty() {
            self.has_pending_generation_tasks
                .store(false, Ordering::Release);
            return;
        }

        let running_tasks = self.running_generation_tasks.load(Ordering::Acquire);
        let max_running_tasks = self.max_running_generation_tasks();
        let available_slots = max_running_tasks.saturating_sub(running_tasks);
        if available_slots == 0 {
            tracing::trace!(
                pending = pending.len(),
                running_tasks,
                max_running_tasks,
                "Generation task cap reached"
            );
            return;
        }

        let task_count = pending.len().min(available_slots);
        if task_count < pending.len() {
            pending.sort_by_cached_key(|task| Self::generation_task_priority(task));
        }

        tracing::trace!(
            task_count,
            pending = pending.len(),
            running_tasks,
            max_running_tasks,
            "Running generation tasks"
        );
        let tasks = pending.drain(..task_count).collect::<Vec<_>>();
        self.has_pending_generation_tasks
            .store(!pending.is_empty(), Ordering::Release);
        self.running_generation_tasks
            .fetch_add(tasks.len(), Ordering::AcqRel);
        drop(pending); // Release lock before spawning

        for task in tasks {
            let permit = RunningGenerationTaskPermit {
                chunk_map: Arc::clone(&task.chunk_map),
                task: Arc::clone(&task),
            };
            self.task_tracker.spawn_on(
                async move {
                    let _permit = permit;
                    task.run().await;
                },
                self.chunk_runtime.handle(),
            );
        }
    }

    pub(super) fn max_running_generation_tasks(&self) -> usize {
        self.generation_pool.current_num_threads().max(1) * GENERATION_THREAD_MULTIPLE
    }

    pub(super) fn generation_task_priority(task: &ChunkGenerationTask) -> GenerationTaskPriority {
        let holder = task.center_holder();
        GenerationTaskPriority::for_levels(holder.load_level(), holder.simulation_level())
    }

    /// Updates scheduling for a chunk based on its new level.
    ///
    /// Returns the holder for every loaded level and `None` only when unloading, so every
    /// position granted a level owns a live holder before `ChunkGenerationTask::new` reads it.
    #[inline]
    pub(super) fn update_chunk_level(
        self: &Arc<Self>,
        pos: ChunkPos,
        new_level: Option<ChunkTicketLevel>,
    ) -> Option<Arc<ChunkHolder>> {
        // Recover from unloading if possible, else create new holder.
        let (chunk_holder, initialize_simulation) =
            if let Some(holder) = self.chunks.read_sync(&pos, |_, holder| Arc::clone(holder)) {
                (holder, false)
            } else {
                let level = new_level?;

                if let Some(entry) = self.unloading_chunks.remove_sync(&pos) {
                    let holder = entry.1;
                    holder.revive_from_unloading();
                    let _ = self.chunks.insert_sync(pos, Arc::clone(&holder));
                    (holder, true)
                } else {
                    let holder = Arc::new(ChunkHolder::new_with_full_publications(
                        pos,
                        level,
                        None,
                        self.world_gen_context.min_y(),
                        self.world_gen_context.height(),
                        Arc::downgrade(&self.full_publications),
                    ));
                    let _ = self.chunks.insert_sync(pos, Arc::clone(&holder));
                    (holder, true)
                }
            };

        let Some(level) = new_level else {
            self.begin_chunk_unload(pos, &chunk_holder);
            return None;
        };

        let old = chunk_holder.swap_load_level(level);
        if initialize_simulation {
            chunk_holder.set_simulation_level(self.scheduling.simulation_level(pos));
        }
        if old != Some(level) {
            chunk_holder.update_highest_allowed_status(Some(level));
        }
        if chunk_holder.try_chunk(ChunkStatus::Empty).is_some() {
            let world = self.world_gen_context.world();
            world.on_entity_chunk_loaded(pos);
            world.update_entity_chunk_visibility(pos, chunk_holder.entity_visibility());
        }
        if is_full(level)
            && !old.is_some_and(is_full)
            && chunk_holder.is_full_status_initialized()
            && chunk_holder.published_status() == Some(ChunkStatus::Full)
            && chunk_holder.try_chunk(ChunkStatus::Full).is_some()
        {
            self.full_publications.publish(&chunk_holder);
        }
        Some(chunk_holder)
    }

    /// Tears an active holder down and moves it to `unloading_chunks` for deferred unload.
    fn begin_chunk_unload(&self, pos: ChunkPos, chunk_holder: &Arc<ChunkHolder>) {
        // A pending-readiness entry owns a save dependency (a strong `Arc` on the
        // holder), and `process_unloads` only finalizes holders with a strong count
        // of one. A holder that unloads while it was still waiting for a ticking
        // band must drop that entry here or it can never leave `unloading_chunks`.
        self.full_neighborhood.lock().clear_pending_readiness(pos);
        chunk_holder.begin_unloading();
        chunk_holder.cancel_generation_task();
        chunk_holder.clear_load_level();
        chunk_holder.set_simulation_level(None);
        chunk_holder.update_highest_allowed_status(None);
        // Wake any await_chunk futures so generation tasks holding refs to
        // this chunk can detect the status is disallowed and exit.
        chunk_holder.wake_all_watchers();

        // Clean up POI data for this chunk column
        let world = self.world_gen_context.world();
        world.on_entity_chunk_unload_start(pos);
        world.poi_storage.lock().remove_chunk(pos);

        if let Some(chunk) = chunk_holder.try_full_chunk() {
            chunk.suspend_block_entities(chunk_holder);
        }

        if let Some((_, holder)) = self.chunks.remove_sync(&pos) {
            self.encoded_chunk_cache.evict_chunk(pos);
            let _ = self.unloading_chunks.insert_sync(pos, holder);
        }
    }

    pub(super) fn prepare_ticking_readiness_demotions(
        &self,
        changes: &[LoadLevelChange],
    ) -> Result<bool, FullNeighborhoodError> {
        if changes.is_empty() {
            return Ok(false);
        }

        // One map lookup per changed position, and a holder is cloned only when
        // the change actually needs work. A view-distance ramp is mostly level
        // changes *inside* the Full band, which previously cloned every holder in
        // the batch only to compare its ticking band.
        let mut band_moves: Vec<(ChunkPos, TickingReadinessChanger)> = Vec::new();
        for change in changes {
            let removing = !change.new_level.is_some_and(is_full);
            let new_level = change.new_level;
            let Some(holder) = self
                .chunks
                .read_sync(&change.pos, |_, holder| Arc::clone(holder))
            else {
                continue;
            };
            // Only a change of ticking band can move a chunk's desired
            // readiness. Neighborhood counts are unaffected by a pure level
            // change, and `change_counts` marks every centre whose counts cross
            // a readiness threshold, so flagging all changed positions made one
            // ramp evaluate every level change instead of only real transitions.
            let band_changed = Self::desired_ticking_readiness(holder.load_level())
                != Self::desired_ticking_readiness(new_level);
            if !removing && !band_changed {
                continue;
            }
            band_moves.push((
                change.pos,
                TickingReadinessChanger {
                    band_changed,
                    removal: removing.then_some(holder),
                    new_level,
                },
            ));
        }

        let dirty = {
            let mut neighborhood = self.full_neighborhood.lock();
            for (pos, changer) in &band_moves {
                // A removal is a level change that leaves the Full band, which by
                // construction is also a ticking-band change: every Full level
                // ticks at least blocks.
                if changer.band_changed {
                    neighborhood.mark_dirty(*pos);
                }
                if let Some(holder) = &changer.removal {
                    neighborhood.remove_contributor_if_matches(*pos, holder)?;
                }
            }
            neighborhood.dirty_counts_snapshot()
        };

        // Only band-changing positions need their new level injected: for the
        // others the holder's current level already yields the same band.
        let overrides = band_moves
            .iter()
            .filter(|(_, changer)| changer.band_changed)
            .map(|(pos, changer)| (*pos, changer.new_level))
            .collect::<FxHashMap<_, _>>();
        let candidates = self.readiness_candidates(&dirty, Some(&overrides));
        let snapshot_changed = self.apply_readiness_demotions(&candidates);
        self.settle_pending_readiness(&candidates);
        Ok(snapshot_changed)
    }

    #[cfg(test)]
    pub(super) fn reconcile_ticking_readiness(
        &self,
        changed_positions: &[ChunkPos],
    ) -> Result<bool, FullNeighborhoodError> {
        self.reconcile_ticking_readiness_measured(changed_positions)
            .map(|result| result.snapshot_changed)
    }

    pub(super) fn reconcile_ticking_readiness_measured(
        &self,
        changed_positions: &[ChunkPos],
    ) -> Result<ReadinessReconcileResult, FullNeighborhoodError> {
        let publications = self.full_publications.drain();
        if publications.is_empty() && changed_positions.is_empty() {
            return Ok(ReadinessReconcileResult::default());
        }
        // MSPT имба: pre-резерв под все changed + publications — 0 realloc на горячем тике.
        let cap = changed_positions.len() + publications.len();
        let mut contributor_updates =
            FxHashMap::with_capacity_and_hasher(cap, rustc_hash::FxBuildHasher);
        let mut activation_holders =
            FxHashMap::with_capacity_and_hasher(publications.len(), rustc_hash::FxBuildHasher);

        for &pos in changed_positions {
            contributor_updates.insert(pos, self.current_full_contributor(pos));
        }
        for publication in publications {
            if let Some(holder) = self.validate_full_publication(&publication) {
                contributor_updates.insert(publication.pos, Some(Arc::clone(&holder)));
                activation_holders.insert(publication.pos, holder);
            }
        }

        let dirty = {
            let mut neighborhood = self.full_neighborhood.lock();
            // Readiness follows two things only: the position's own ticking band
            // (`prepare_ticking_readiness_demotions` marks exactly the positions
            // whose band changed, earlier in this same pass) and the neighborhood
            // counts (`change_counts` marks every centre that crosses a readiness
            // threshold, including a centre moved by its own contributor). So
            // reconciling the contributors is enough; a blanket mark of every
            // changed position only re-examined positions the same tick had already
            // covered, which is what made a 2209-chunk ramp spend 66 ms here.
            for (pos, holder) in &contributor_updates {
                neighborhood.reconcile_contributor(*pos, holder.as_ref())?;
            }
            neighborhood.take_dirty_counts()
        };

        let mut activation_holders = activation_holders.into_values().collect::<Vec<_>>();
        // Vanilla runs each Full-load callback from the main-executor task whose
        // ordering depends on asynchronous completion history. Steel deliberately
        // stabilizes this load-only cross-chunk tie by packed chunk position while
        // retaining each chunk's native block-entity map order.
        activation_holders.sort_unstable_by_key(|holder| PackedChunkPos::from(holder.get_pos()));
        self.activate_block_entities(&activation_holders);
        Ok(self.apply_final_readiness(dirty))
    }

    /// Rebuilds every gameplay ticking view from one optimized SCC traversal.
    ///
    /// This runs only after lifecycle/readiness changes, never as fixed per-tick
    /// bookkeeping. The published snapshot owns holders but never component guards,
    /// so callbacks cannot retain section or chunk-component locks.
    pub(crate) fn rebuild_ticking_chunk_snapshot(&self) -> usize {
        // Size the buffers by the number of loaded chunks instead of a fixed guess.
        // At a big view distance most chunks are loaded and many of them tick, so a
        // fixed 512-element start grew by repeated reallocation and copied the whole
        // `TickableChunk` array (24 bytes each) several times per rebuild. Rebuilds
        // happen on readiness changes, which cluster during chunk streaming, so this
        // was showing up as the largest single chunk-map cost at view distance 23.
        //
        // `len()` is only a hint: the loop below can push fewer, and the extra
        // capacity is released when the vectors are converted into boxed slices.
        let expected = self.chunks.len();

        // The slack is part of the fingerprint: the random-tick loop walks the whole boxed
        // slice rather than a used prefix, so a rebuild that only differs in capacity still
        // has to be published. The map length stands in for that capacity here, which keeps
        // the check exact for any number of rebuilds.
        let slack = expected.wrapping_sub(self.ticking_chunks.load().block.len());
        let mut fingerprint = FNV_OFFSET_BASIS ^ (slack as u64);

        // What the published snapshot contains, and everything derived from it, depends on
        // exactly three things per entry: whether it block ticks at all, its position and
        // which of the two index classes it lands in. Mixing those three in walk order gives
        // a fingerprint of the slice the pass below would build, and the scheduler's ranks
        // are a function of that same sequence. An unchanged fingerprint therefore proves
        // that both the publication and the reconciliation would reproduce what is already
        // there, without cloning a holder or allocating.
        //
        // Movements that leave an entry's class alone do not shift the fingerprint, which is
        // the case this exists for: a view-distance ramp changes readiness constantly while
        // the ticking set stays as it is.
        self.chunks.iter_sync(|pos, holder| {
            if let Some((random, entity)) = Self::ticking_class(holder) {
                // The holder's identity matters as well: a chunk can be replaced in the
                // map at the same position, and the published slice would then keep
                // reading the stale holder if the position alone decided the fingerprint.
                let entry = TickingFingerprintEntry {
                    pos: *pos,
                    class: u64::from(random) | (u64::from(entity) << 1),
                    holder_identity: Arc::as_ptr(holder) as usize as u64,
                };
                fingerprint = entry.mix(fingerprint);
            }
            true
        });
        if fingerprint == self.ticking_snapshot_fingerprint.load(Ordering::Acquire) {
            return self.ticking_chunks.load().block.len();
        }

        let mut block = Vec::with_capacity(expected);
        // Class bits per entry, kept beside `block` so the published fingerprint is a
        // single pass over what was actually built instead of a search per entry.
        let mut classes = Vec::with_capacity(expected);
        let mut random_chunk_indices = Vec::with_capacity(expected);
        let mut entity_indices = Vec::with_capacity(expected);
        self.chunks.iter_sync(|pos, holder| {
            let Some((random, entity)) = Self::ticking_class(holder) else {
                return true;
            };
            let Some(full) = holder.try_full_chunk() else {
                return true;
            };
            let randomly_ticking_sections =
                Arc::clone(full.common().sections.random_tick_sections());
            let index = block.len();
            classes.push(u64::from(random) | (u64::from(entity) << 1));
            block.push(TickableChunk {
                pos: *pos,
                holder: Arc::clone(holder),
                randomly_ticking_sections,
            });
            if random {
                random_chunk_indices.push(index);
                if entity {
                    entity_indices.push(index);
                }
            }
            true
        });

        let ticking_chunk_count = block.len();

        // Reconciliation rewrites every chunk's active rank in the scheduler and its two
        // deadline indexes. It is a function of the positions and their order alone, so it
        // is skipped whenever that sequence is the one already reconciled. The snapshot
        // fingerprint intentionally is not used here: it also covers entry membership and
        // capacities, which reconciliation does not depend on.
        let active_fingerprint = block.iter().fold(
            FNV_OFFSET_BASIS ^ (block.len() as u64),
            |accumulated, chunk| {
                (accumulated ^ PackedChunkPos::from(chunk.pos).as_raw() as u64)
                    .wrapping_mul(FNV_PRIME)
            },
        );
        if active_fingerprint != self.active_scheduled_tick_fingerprint.load(Ordering::Acquire) {
            if let Err(error) = self
                .world_gen_context
                .world()
                .reconcile_active_scheduled_tick_chunks(block.iter().map(|chunk| chunk.pos))
            {
                panic!(
                    "Full chunk scheduled-tick ownership invariant failed during ticking snapshot rebuild: {error:?}"
                );
            }
            self.active_scheduled_tick_fingerprint
                .store(active_fingerprint, Ordering::Release);
        }

        // The published fingerprint is taken over the slice as it was actually built
        // rather than over the pre-pass, so a holder that changed between the two passes
        // cannot leave the fingerprint describing a snapshot that was never published.
        let block = block.into_boxed_slice();
        let fingerprint = block
            .iter()
            .zip(classes)
            .fold(
                FNV_OFFSET_BASIS ^ (expected.wrapping_sub(block.len()) as u64),
                |accumulated, (chunk, class)| {
                    TickingFingerprintEntry {
                        pos: chunk.pos,
                        class,
                        holder_identity: Arc::as_ptr(&chunk.holder) as usize as u64,
                    }
                    .mix(accumulated)
                },
            );
        self.ticking_snapshot_fingerprint
            .store(fingerprint, Ordering::Release);
        self.ticking_chunks.store(Arc::new(TickingChunkSnapshot {
            block,
            random_chunk_indices: random_chunk_indices.into_boxed_slice(),
            entity_indices: entity_indices.into_boxed_slice(),
        }));
        ticking_chunk_count
    }

    pub(super) fn ticking_snapshot_membership(
        readiness: TickingReadiness,
        simulation_level: Option<ChunkTicketLevel>,
    ) -> (bool, bool, bool) {
        let block = simulation_level.is_some_and(ChunkTicketLevel::is_block_ticking)
            && readiness != TickingReadiness::Unready;
        let random = block && simulation_level.is_some_and(ChunkTicketLevel::is_entity_ticking);
        let entity = random && readiness == TickingReadiness::EntityTicking;
        (block, random, entity)
    }

    // Readiness bookkeeping scans candidates once. Keep these lookups uncached so the
    // four-entry gameplay cache remains focused on repeated callback locality.
    pub(super) fn current_full_contributor(&self, pos: ChunkPos) -> Option<Arc<ChunkHolder>> {
        let holder = self
            .chunks
            .read_sync(&pos, |_, holder| Arc::clone(holder))?;
        if !holder.load_level().is_some_and(is_full)
            || !holder.is_full_status_initialized()
            || holder.published_status() != Some(ChunkStatus::Full)
            || holder.try_chunk(ChunkStatus::Full).is_none()
        {
            return None;
        }
        Some(holder)
    }

    pub(super) fn validate_full_publication(
        &self,
        publication: &FullPublication,
    ) -> Option<Arc<ChunkHolder>> {
        let published_holder = publication.holder.upgrade()?;
        let active_holder = self
            .chunks
            .read_sync(&publication.pos, |_, holder| Arc::clone(holder))?;
        if !Arc::ptr_eq(&published_holder, &active_holder)
            || !active_holder.load_level().is_some_and(is_full)
            || !active_holder.is_full_status_initialized()
            || active_holder.published_status() != Some(ChunkStatus::Full)
            || active_holder.try_chunk(ChunkStatus::Full).is_none()
        {
            return None;
        }
        Some(active_holder)
    }

    pub(super) fn readiness_candidates(
        &self,
        dirty: &[(ChunkPos, FullNeighborhoodCounts)],
        new_levels: Option<&FxHashMap<ChunkPos, Option<ChunkTicketLevel>>>,
    ) -> Vec<TickingReadinessCandidate> {
        dirty
            .iter()
            .filter_map(|(pos, counts)| {
                let holder = self.chunks.read_sync(pos, |_, holder| Arc::clone(holder))?;
                let load_level = match new_levels.and_then(|levels| levels.get(pos)) {
                    Some(level) => *level,
                    None => holder.load_level(),
                };
                let desired = Self::desired_ticking_readiness(load_level);
                let target = Self::target_ticking_readiness(&holder, load_level, *counts);
                Some(TickingReadinessCandidate {
                    pos: *pos,
                    holder,
                    desired,
                    target,
                })
            })
            .collect()
    }

    const fn desired_ticking_readiness(level: Option<ChunkTicketLevel>) -> TickingReadiness {
        if is_entity_ticking(level) {
            TickingReadiness::EntityTicking
        } else if is_block_ticking(level) {
            TickingReadiness::BlockTicking
        } else {
            TickingReadiness::Unready
        }
    }

    pub(super) fn target_ticking_readiness(
        holder: &ChunkHolder,
        level: Option<ChunkTicketLevel>,
        counts: FullNeighborhoodCounts,
    ) -> TickingReadiness {
        if !holder.is_full_status_initialized()
            || holder.published_status() != Some(ChunkStatus::Full)
            || holder.try_chunk(ChunkStatus::Full).is_none()
        {
            return TickingReadiness::Unready;
        }
        if is_entity_ticking(level) && counts.entity_ticking_ready() {
            TickingReadiness::EntityTicking
        } else if is_block_ticking(level) && counts.block_ticking_ready() {
            TickingReadiness::BlockTicking
        } else {
            TickingReadiness::Unready
        }
    }

    pub(super) fn apply_readiness_demotions(
        &self,
        candidates: &[TickingReadinessCandidate],
    ) -> bool {
        let world = self.world_gen_context.world();
        let mut snapshot_changed = false;
        for candidate in candidates {
            let current = candidate.holder.ticking_readiness_snapshot().readiness();
            if current <= candidate.target {
                continue;
            }
            let Some(previous) = candidate
                .holder
                .transition_ticking_readiness(candidate.target)
            else {
                continue;
            };
            let simulation_level = candidate.holder.simulation_level();
            snapshot_changed |= Self::ticking_snapshot_membership(previous, simulation_level)
                != Self::ticking_snapshot_membership(candidate.target, simulation_level);
            world.update_entity_chunk_visibility(
                candidate.pos,
                candidate.holder.entity_visibility(),
            );
        }
        snapshot_changed
    }

    pub(super) fn apply_final_readiness(
        &self,
        dirty: Vec<(ChunkPos, FullNeighborhoodCounts)>,
    ) -> ReadinessReconcileResult {
        if dirty.is_empty() {
            return ReadinessReconcileResult::default();
        }

        let candidates = self.readiness_candidates(&dirty, None);
        let mut result = ReadinessReconcileResult {
            snapshot_changed: self.apply_readiness_demotions(&candidates),
            candidate_count: candidates.len(),
            ..ReadinessReconcileResult::default()
        };
        // Pins the save dependency before any post-processing runs, so a holder
        // that is about to be prepared for ticking cannot be evicted mid-way.
        self.settle_pending_readiness(&candidates);

        let world = self.world_gen_context.world();
        for candidate in &candidates {
            let current = candidate.holder.ticking_readiness_snapshot().readiness();
            if current >= candidate.target {
                continue;
            }

            if current == TickingReadiness::Unready {
                let start = Instant::now();
                let post_process_result = candidate.holder.post_process_generation();
                result.post_process_generation += start.elapsed();
                let post_process_position_count = match post_process_result {
                    Ok(count) => count,
                    Err(error) => {
                        Self::log_postprocessing_failure(candidate, error);
                        continue;
                    }
                };
                result.post_process_chunk_count += 1;
                result.post_process_position_count += post_process_position_count;
            }

            if current == TickingReadiness::Unready
                && let Err(error) = world.unpack_scheduled_ticks(candidate.pos)
            {
                panic!(
                    "Full chunk scheduled-tick ownership invariant failed during readiness activation: {error:?}"
                );
            }

            let Some(previous) = candidate
                .holder
                .transition_ticking_readiness(candidate.target)
            else {
                continue;
            };
            let simulation_level = candidate.holder.simulation_level();
            result.snapshot_changed |=
                Self::ticking_snapshot_membership(previous, simulation_level)
                    != Self::ticking_snapshot_membership(candidate.target, simulation_level);
            world.update_entity_chunk_visibility(
                candidate.pos,
                candidate.holder.entity_visibility(),
            );
        }

        self.settle_pending_readiness(&candidates);
        result
    }

    /// Registers (or drops) the save-pinning pending-readiness entry per candidate.
    ///
    /// `FullNeighborhoodIndex` keeps a `save_dependency` on every chunk that is
    /// still waiting for a ticking band, so this runs before and after the
    /// transitions in an activation pass. Both calls share this helper, which does
    /// no hash lookup in the common case: a candidate whose confirmed readiness
    /// already reached its desired one and which has no pending entry falls
    /// straight through.
    pub(super) fn settle_pending_readiness(&self, candidates: &[TickingReadinessCandidate]) {
        if candidates.is_empty() {
            return;
        }
        let mut neighborhood = self.full_neighborhood.lock();
        for candidate in candidates {
            let confirmed = candidate.holder.ticking_readiness_snapshot().readiness();
            if confirmed < candidate.desired {
                neighborhood.ensure_pending_readiness(candidate.pos, &candidate.holder);
            } else if neighborhood.has_pending_readiness(candidate.pos) {
                neighborhood.clear_pending_readiness(candidate.pos);
            }
        }
    }

    pub(super) fn log_postprocessing_failure(
        candidate: &TickingReadinessCandidate,
        error: PostProcessGenerationError,
    ) {
        tracing::error!(
            chunk = ?candidate.pos,
            ?error,
            desired = ?candidate.desired,
            target = ?candidate.target,
            load_level = ?candidate.holder.load_level(),
            "Failed to prepare Full chunk for ticking readiness"
        );
    }

    pub(super) fn clear_all_ticking_readiness(&self) {
        let world = self.world_gen_context.world();
        self.chunks.iter_sync(|pos, holder| {
            if holder
                .transition_ticking_readiness(TickingReadiness::Unready)
                .is_some()
            {
                world.update_entity_chunk_visibility(*pos, holder.entity_visibility());
            }
            true
        });
    }

    pub(super) fn rebuild_ticking_readiness(
        &self,
    ) -> Result<ReadinessReconcileResult, FullNeighborhoodError> {
        self.full_publications.drain();
        let mut active = Vec::with_capacity(512);
        self.chunks.iter_sync(|pos, holder| {
            active.push((*pos, Arc::clone(holder)));
            true
        });

        let mut rebuilt = FullNeighborhoodIndex::default();
        for (pos, holder) in &active {
            rebuilt.mark_dirty(*pos);
            let contributor = if holder.load_level().is_some_and(is_full)
                && holder.is_full_status_initialized()
                && holder.published_status() == Some(ChunkStatus::Full)
                && holder.try_chunk(ChunkStatus::Full).is_some()
            {
                Some(holder)
            } else {
                None
            };
            rebuilt.reconcile_contributor(*pos, contributor)?;
        }
        let dirty = rebuilt.take_dirty_counts();
        *self.full_neighborhood.lock() = rebuilt;
        let mut activation_holders = active.iter().map(|(_, holder)| holder).collect::<Vec<_>>();
        activation_holders.sort_unstable_by_key(|holder| PackedChunkPos::from(holder.get_pos()));
        self.activate_block_entities(activation_holders);
        Ok(self.apply_final_readiness(dirty))
    }

    pub(super) fn recover_ticking_readiness_index(
        &self,
        error: FullNeighborhoodError,
    ) -> ReadinessReconcileResult {
        tracing::error!(
            ?error,
            "Full-neighborhood index invariant failed; rebuilding from active chunks"
        );
        self.clear_all_ticking_readiness();
        *self.full_neighborhood.lock() = FullNeighborhoodIndex::default();
        match self.rebuild_ticking_readiness() {
            Ok(result) => result,
            Err(rebuild_error) => {
                tracing::error!(
                    ?rebuild_error,
                    "Failed to rebuild Full-neighborhood index; ticking readiness remains revoked"
                );
                self.clear_all_ticking_readiness();
                *self.full_neighborhood.lock() = FullNeighborhoodIndex::default();
                ReadinessReconcileResult::default()
            }
        }
    }
}
