use super::mspt_profiler::MsptCategory;
use super::tick_overload::TickOverloadGuard;
use super::world_tick_workers::{WorldTickWorkerError, WorldTickWorkers};
use super::{
    Arc, CCommandSuggestions, CHUNK_SENDING_TPS, COMMAND_DATA_AUTOSAVE_INTERVAL,
    COMMAND_REQUESTS_PER_TICK, COMMAND_RESUMPTIONS_PER_TICK, CancellationToken, ChunkPos,
    ChunkSender, CommandExecutionContext, CommandExecutionOwner, CommandRequest,
    CommandResultCallback, CommandSender, CommandSource, Duration, EncodedChunk,
    ExecutionCommandSource, ExecutionStop, GameTickTaskGuard, GlobalPlayerData, Instant, JoinSet,
    MenuRemovalStatus, NetworkConnection, PendingCommandExecutionQueue, PersistentPlayerData,
    Player, SEND_PLAYER_INFO_INTERVAL, SLOW_CHUNK_TICK_THRESHOLD, Server, StringReader,
    SuggestionError, Suggestions, TAB_LIST_UPDATE_INTERVAL, TabListTickStats, ThreadPool, World,
    command_suggestions_packet, sleep, spawn_blocking,
};
use crate::command::BackgroundCommandResult;
use crate::entity::Entity;
use crate::player::chunk_sender::{EncodedChunkCacheKey, PreparedBatch};
use crate::server::schedule::ScheduleMode::Append;
use rustc_hash::{FxBuildHasher, FxHashMap};

use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::sync::atomic::Ordering::Relaxed;
use steel_registry::vanilla_custom_stats;
use steel_registry::vanilla_game_rules::COMMAND_BLOCK_OUTPUT;
use steel_utils::threading::{pool_sizes_for_available, resolve_pool_threads};
use steel_utils::translations;
use text_components::TextComponent;
use tokio::sync::oneshot::Sender;

impl Server {
    pub(super) fn advance_server_tick(&self) -> (u64, bool) {
        let (tick_count, runs_normally) = {
            let mut tick_manager = self.tick_rate_manager.write();
            tick_manager.tick();
            let runs_normally = tick_manager.runs_normally();
            tick_manager.increment_tick_count();
            (tick_manager.tick_count, runs_normally)
        };
        self.server_tick_changed.notify_waiters();
        (tick_count, runs_normally)
    }

    /// Runs gameplay packets, game ticks, and chunk sending.
    pub async fn run(self: Arc<Self>, cancel_token: CancellationToken) {
        self.packet_processor.open_after_tick();
        let pools = pool_sizes_for_available(self.config.cores);
        let packet_worker_count = resolve_pool_threads(
            self.config.packet_workers,
            pools.packet_workers,
            self.config.cores,
        );
        let mut packet_handles = Vec::with_capacity(packet_worker_count);
        for worker_id in 0..packet_worker_count {
            let s = Arc::clone(&self);
            let t = cancel_token.clone();
            packet_handles.push(tokio::spawn(async move {
                if let Err(error) = spawn_blocking(move || s.packet_processor.run(&s)).await {
                    log::error!("Gameplay packet worker {worker_id} failed: {error}");
                    t.cancel();
                }
            }));
        }
        let packet_supervisor_cancel = cancel_token.clone();
        let packet_workers = async move {
            for handle in packet_handles {
                if let Err(error) = handle.await {
                    log::error!("Gameplay packet supervisor failed: {error}");
                    packet_supervisor_cancel.cancel();
                }
            }
        };
        let game_handle = {
            let s = Arc::clone(&self);
            let t = cancel_token.clone();
            let task_guard = GameTickTaskGuard::new(Arc::clone(&self), cancel_token.clone());
            tokio::spawn(async move {
                let _task_guard = task_guard;
                s.run_game_tick(t).await;
            })
        };
        let chunk_send_handle = {
            let s = Arc::clone(&self);
            let t = cancel_token.clone();
            tokio::spawn(async move { s.run_chunk_sending_tick(t).await })
        };
        let ((), game_result, chunk_send_result) =
            tokio::join!(packet_workers, game_handle, chunk_send_handle);
        for (task, result) in [
            ("Game tick", game_result),
            ("Chunk sending tick", chunk_send_result),
        ] {
            if let Err(error) = result {
                log::error!("{task} task failed: {error}");
            }
        }
    }

    /// Saves everything and tears the worlds down, in the order shutdown requires.
    ///
    /// # Panics
    ///
    /// Panics if a player's menus cannot be removed, which means packets are still being
    /// processed. Callers must stop packet processing before calling this; the standalone
    /// server does so by closing its task tracker and awaiting the drain.
    pub async fn save_and_shutdown(&self) {
        if let Err(error) = self.flush_known_players().await {
            log::error!("Failed to flush known player cache during shutdown: {error}");
        }

        let players = self.get_players();
        for player in &players {
            // Claim the removal first so a later tick cannot run the ordinary disconnect
            // path for the same player and award the leave-game stat twice.
            let _ = self.reserve_player_disconnect(player);
            if self.config.misc.shutdown_message.is_empty() {
                player.disconnect(translations::MULTIPLAYER_DISCONNECT_SERVER_SHUTDOWN.msg());
            } else {
                let message = self.config.misc.shutdown_message.clone();
                player.disconnect(TextComponent::plain(message));
            }
            assert_eq!(
                player.remove_all_menus(),
                MenuRemovalStatus::Complete,
                "shutdown menu removal must run after packet processing stops"
            );
        }

        for world in self.worlds.values() {
            world.chunk_map.stop_generation_refill_loop();
            world.chunk_map.task_tracker.close();
            world.chunk_map.task_tracker.wait().await;
        }

        let mut players_to_save = Vec::with_capacity(players.len());
        for player in players {
            let domain = player.get_world().domain().to_owned();
            player.award_custom_stat(&vanilla_custom_stats::LEAVE_GAME);
            let data = PersistentPlayerData::from_player(&player);
            player.store_ender_pearls_with_player();
            players_to_save.push((player, domain, data));
        }

        self.damage_history.clear();
        log::info!("Saving world data...");
        let command_data = self.save_command_data().await;
        let mut total_saved = match command_data.chunks {
            Ok(saved) => {
                log::info!("Saved {saved} chunks");
                saved
            }
            Err(error) => {
                log::error!("Failed to save world chunks: {error}");
                0
            }
        };
        match command_data.scoreboards {
            Ok(saved) => log::info!("Saved {saved} domain scoreboards"),
            Err(error) => log::error!("Failed to save domain scoreboards: {error}"),
        }
        match command_data.storage {
            Ok(saved) => log::info!("Saved {saved} domain command storages"),
            Err(error) => log::error!("Failed to save domain command storage: {error}"),
        }
        // The chunks already ran through `save_command_data` above. `cleanup`
        // repeats the per-world saved-data sets (idempotent) and finds no dirty
        // chunks left, so its count is only a fallback for the error path.
        for world in self.worlds.values() {
            world.cleanup(&mut total_saved).await;
        }
        log::info!("Saved {total_saved} chunks");

        log::info!("Saving player data...");
        let mut saved = 0;
        for (player, domain, data) in players_to_save {
            let uuid = player.gameprofile.id();
            match self
                .player_data_storage
                .save_domain_data(&domain, uuid, &data)
                .await
            {
                Ok(()) => {
                    saved += 1;
                }
                Err(e) => {
                    log::error!("Failed to save player {uuid} domain data during shutdown: {e}");
                }
            }
            if let Err(e) = self
                .player_data_storage
                .save_global(
                    uuid,
                    &GlobalPlayerData {
                        last_active_domain: domain,
                    },
                )
                .await
            {
                log::error!("Failed to save player {uuid} global data during shutdown: {e}");
            }
        }
        log::info!("Saved {saved} players");
    }

    /// The main game tick loop (20 TPS, governed by tick rate manager).
    #[expect(
        clippy::too_many_lines,
        reason = "the ordered tick phases and their shutdown joins remain easier to audit together"
    )]
    async fn run_game_tick(self: Arc<Self>, cancel_token: CancellationToken) {
        let world_tick_workers = match WorldTickWorkers::spawn(self.worlds.values()) {
            Ok(workers) => workers,
            Err(error) => {
                log::error!("Failed to start world tick workers: {error}");
                cancel_token.cancel();
                return;
            }
        };
        let mut next_tick_time = Instant::now();
        let mut overload_guard = TickOverloadGuard::new();
        let mut next_command_data_autosave = Instant::now() + COMMAND_DATA_AUTOSAVE_INTERVAL;
        let mut player_info_ticks = 0_u64;
        let mut pending_command_executions = PendingCommandExecutionQueue::<CommandSource>::new();
        let mut player_disconnect_saves = JoinSet::new();
        let mut command_data_autosaves = JoinSet::new();

        loop {
            if cancel_token.is_cancelled() {
                break;
            }

            // Set when any dimension leaves the idle fast path. Declared before
            // the pacing block because that block can `continue` to the next
            // tick before world work happens.
            let mut tick_simulated = false;
            let (nanoseconds_per_tick, should_sprint_this_tick) = {
                let mut tick_manager = self.tick_rate_manager.write();
                let nanoseconds_per_tick = tick_manager.nanoseconds_per_tick;
                let (should_sprint, sprint_report) = tick_manager.check_should_sprint_this_tick();
                drop(tick_manager);

                if let Some(report) = sprint_report {
                    self.broadcast_sprint_report(&report);
                    self.broadcast_ticking_state();
                }

                (nanoseconds_per_tick, should_sprint)
            };

            let behind_duration = if should_sprint_this_tick {
                next_tick_time = Instant::now();
                overload_guard.restart_report_gap(next_tick_time);
                Duration::ZERO
            } else {
                let now = Instant::now();
                let behind = if now < next_tick_time {
                    tokio::select! {
                        () = cancel_token.cancelled() => break,
                        () = sleep(next_tick_time - now) => {}
                    }
                    Duration::ZERO
                } else {
                    // Server is behind schedule: combine lag with this tick's
                    // execution time when updating overload state below so a
                    // single late tick is counted once rather than twice.
                    now.saturating_duration_since(next_tick_time)
                };
                next_tick_time += Duration::from_nanos(nanoseconds_per_tick);
                behind
            };

            if cancel_token.is_cancelled() {
                break;
            }

            let tick_start = Instant::now();
            let prof_enabled = self.mspt_profiler.is_enabled();

            let t0 = prof_enabled.then(Instant::now);
            self.packet_processor.close_for_tick().await;
            if let Some(start) = t0 {
                self.mspt_profiler.record_span(
                    MsptCategory::Server,
                    "server",
                    "server.packet_drain",
                    start.elapsed(),
                    1,
                    "steel-core/src/server/packet_processor.rs (PacketProcessor::close_for_tick)",
                    "Slow inbound packets are blocking tick start; inspect packet:* entries.",
                );
            }

            let t0 = prof_enabled.then(Instant::now);
            self.start_player_disconnect_saves(&mut player_disconnect_saves);
            if let Some(start) = t0 {
                self.mspt_profiler.record_span(
                    MsptCategory::Server,
                    "server",
                    "server.disconnect_saves",
                    start.elapsed(),
                    1,
                    "steel-core/src/server/player_lifecycle.rs",
                    "Keep disconnect save spawning non-blocking.",
                );
            }

            let (tick_count, runs_normally) = self.advance_server_tick();

            let t0 = prof_enabled.then(Instant::now);
            self.tick_pending_command_executions(&mut pending_command_executions);
            for function in self.function_packs.tick_functions(runs_normally) {
                // Avoid `format!` overhead in hot tick: pre-allocate exact capacity.
                let mut command =
                    String::with_capacity(9 + function.namespace.len() + 1 + function.path.len());
                command.push_str("function ");
                command.push_str(&function.namespace);
                command.push(':');
                command.push_str(&function.path);
                if let Err(error) = self.submit_command(CommandSender::Console, command) {
                    log::error!("Could not queue datapack function {function}: {error:?}");
                }
            }
            self.tick_scheduled_commands();
            self.tick_command_requests(&mut pending_command_executions);
            if let Some(start) = t0 {
                self.mspt_profiler.record_span(
                    MsptCategory::Server,
                    "server",
                    "server.commands_and_functions",
                    start.elapsed(),
                    1,
                    "steel-core/src/server/run_loop.rs (command & datapack tick)",
                    "Check heavy datapack tick functions or command selector scans.",
                );
            }

            let t0 = prof_enabled.then(Instant::now);
            let simulated = match self
                .tick_worlds_game(&world_tick_workers, tick_count, runs_normally)
                .await
            {
                Ok(simulated) => simulated,
                Err(error) => {
                    log::error!("World game tick failed: {error}");
                    cancel_token.cancel();
                    break;
                }
            };
            if let Some(start) = t0 {
                self.mspt_profiler.record_span(
                    MsptCategory::Server,
                    "server",
                    "server.worlds_tick_total",
                    start.elapsed(),
                    1,
                    "steel-core/src/server/run_loop.rs (Server::tick_worlds_game)",
                    "Aggregate across all dimensions; inspect world.*/chunk.*/entity:* breakdown.",
                );
            }
            tick_simulated |= simulated;

            player_info_ticks += 1;
            if player_info_ticks > SEND_PLAYER_INFO_INTERVAL {
                let _span = tracing::trace_span!("broadcast_latency").entered();
                let t0 = prof_enabled.then(Instant::now);
                self.broadcast_player_latency_updates();
                if let Some(start) = t0 {
                    self.mspt_profiler.record_span(
                        MsptCategory::Server,
                        "server",
                        "server.latency_broadcast",
                        start.elapsed(),
                        1,
                        "steel-core/src/server/broadcasting.rs",
                        "Batch player latency updates.",
                    );
                }
                player_info_ticks = 0;
            }

            let t0 = prof_enabled.then(Instant::now);
            self.tick_jobs(tick_count, runs_normally);
            self.process_player_joins();

            if self.has_pending_world_changes() {
                let server = Arc::clone(&self);
                let _ =
                    spawn_blocking(move || server.process_world_changes(tick_count, runs_normally))
                        .await;
            }

            self.process_domain_switches();

            self.tick_command_data_autosave(
                &mut next_command_data_autosave,
                &mut command_data_autosaves,
            );
            if let Some(start) = t0 {
                self.mspt_profiler.record_span(
                    MsptCategory::Server,
                    "server",
                    "server.jobs_joins_switches_autosave",
                    start.elapsed(),
                    1,
                    "steel-core/src/server/run_loop.rs (post-world tick)",
                    "Check player join/world-change lock contention or autosave spikes.",
                );
            }

            let tick_end = Instant::now();
            let tick_duration = tick_end.saturating_duration_since(tick_start);
            let tick_duration_nanos = tick_duration.as_nanos() as u64;
            // `tick_simulated` is true only when a dimension skipped the idle
            // fast path. That keeps idle ticks from being averaged into the
            // steady-state MSPT that the report shows next to every live tick.
            self.mspt_profiler
                .record_tick_total_measured(tick_duration, Some(tick_simulated));
            // Track overload state without skipping ticks; subsystems defer
            // non-critical work when the server is overloaded.
            // Lightest + critical always runs (player packets, movement, saves
            // are outside this guard). Tier=Deferred work is deferred on any
            // overload tick, Tier=Important after 3 consecutive overloads.
            overload_guard.tick(tick_end, tick_duration.max(behind_duration));
            self.is_overloaded
                .store(overload_guard.is_overloaded(), Ordering::Relaxed);
            self.overload_tick_count
                .store(overload_guard.overload_tick_count(), Ordering::Relaxed);
            // When the server recovers, drain deferred queue in priority order
            // (lightest + important first) with a per-tick budget to avoid an
            // MSPT spike. Heavy work can be offloaded to background pool.
            if !overload_guard.is_overloaded() {
                let drained = overload_guard.process_deferred();
                if !drained.is_empty() {
                    // Deferred work is generic (scoreboard, custom); for now we just
                    // account for it. Subsystems that use `defer()` will have their
                    // work re-queued and actually executed on drain in the future.
                    tracing::debug!(
                        count = drained.len(),
                        "Drained deferred work while catching up"
                    );
                }
            } else if overload_guard.should_offload_to_background() {
                let heavy = overload_guard.drain_heavy_for_background();
                if !heavy.is_empty() {
                    // Heavy deferred work (chunk maintenance, spawning) is stateless
                    // and will be retried next tick when the server recovers, so
                    // we keep it in the queue instead of dropping. Background
                    // offload is reserved for truly background-safe work (lighting)
                    // which will be dispatched via `spawn_blocking` when available.
                    let count = heavy.len();
                    // Re-queue heavy for next tick - do not drop, keep for retry.
                    // For now we just log and re-queue lightest heavy for background if needed.
                    tracing::debug!(
                        count,
                        "Deferring heavy work to next tick (background offload ready)"
                    );
                    for work in heavy {
                        overload_guard.defer(work);
                    }
                }
            }
            let tab_list_tick_stats =
                self.record_tick_and_capture_tab_stats(tick_count, tick_duration_nanos, tick_end);

            // Vanilla `MinecraftServer.tickServer` -> `sampleDebug`: a client
            // that opened the debug chart asked for tick samples through
            // `SDebugSubscriptionRequest`, and without this packet the chart
            // stayed empty forever.
            self.send_debug_samples(tick_duration_nanos);

            if let Some(tick_stats) = tab_list_tick_stats {
                self.broadcast_tab_list(tick_stats);
                self.broadcast_tps_bar(tick_stats);
            }

            if should_sprint_this_tick {
                let mut tick_manager = self.tick_rate_manager.write();
                tick_manager.end_tick_work();
            }

            self.packet_processor.open_after_tick();
            if should_sprint_this_tick || Instant::now() >= next_tick_time {
                self.packet_processor.wait_for_overload_progress().await;
            }
        }

        self.jobs.cancel_all();
        pending_command_executions.cancel_all();
        self.command_requests.clear();
        self.packet_processor.stop();
        self.start_player_disconnect_saves(&mut player_disconnect_saves);
        self.pending_player_disconnects.clear();
        while let Some(result) = player_disconnect_saves.join_next().await {
            if let Err(error) = result {
                log::error!("Player disconnect save task failed during shutdown: {error}");
            }
        }
        while let Some(result) = command_data_autosaves.join_next().await {
            if let Err(error) = result {
                log::error!("Command data autosave task failed during shutdown: {error}");
            }
        }
    }

    fn record_tick_and_capture_tab_stats(
        &self,
        tick_count: u64,
        tick_duration_nanos: u64,
        recorded_at: Instant,
    ) -> Option<TabListTickStats> {
        let mut tick_manager = self.tick_rate_manager.write();
        tick_manager.record_tick_time_at(tick_duration_nanos, recorded_at);
        tick_count
            .is_multiple_of(TAB_LIST_UPDATE_INTERVAL)
            .then(|| TabListTickStats::capture(&tick_manager))
    }

    async fn autosave_command_data(&self) {
        tracing::debug!("Autosave started");
        let results = self.save_command_data().await;
        // Vanilla `MinecraftServer.tickServer` autosaves through
        // `saveEverything`, which includes the loaded chunks.
        match results.chunks {
            Ok(saved) => tracing::debug!(saved, "Chunk autosave completed"),
            Err(error) => tracing::error!(%error, "Chunk autosave failed"),
        }
        match results.scoreboards {
            Ok(saved) => tracing::debug!(saved, "Domain scoreboard autosave completed"),
            Err(error) => tracing::error!(%error, "Domain scoreboard autosave failed"),
        }
        match results.storage {
            Ok(saved) => tracing::debug!(saved, "Domain command-storage autosave completed"),
            Err(error) => tracing::error!(%error, "Domain command-storage autosave failed"),
        }
    }

    fn tick_command_data_autosave(
        self: &Arc<Self>,
        next_autosave: &mut Instant,
        saves: &mut JoinSet<()>,
    ) {
        while let Some(result) = saves.try_join_next() {
            if let Err(error) = result {
                log::error!("Command data autosave task failed: {error}");
            }
        }
        if Instant::now() < *next_autosave {
            return;
        }
        // Vanilla `MinecraftServer.saveEverything` returns early while `/save-off`
        // has disabled automatic saving; the cadence keeps ticking either way.
        if !self.is_auto_save_enabled() {
            *next_autosave = Instant::now() + COMMAND_DATA_AUTOSAVE_INTERVAL;
            return;
        }
        if saves.is_empty() {
            let server = Arc::clone(self);
            saves.spawn(async move {
                server.autosave_command_data().await;
            });
        } else {
            tracing::warn!("Skipping command data autosave while the previous save runs");
        }
        *next_autosave = Instant::now() + COMMAND_DATA_AUTOSAVE_INTERVAL;
    }

    fn tick_pending_command_executions(
        &self,
        pending: &mut PendingCommandExecutionQueue<CommandSource>,
    ) {
        let stats = pending.tick(COMMAND_RESUMPTIONS_PER_TICK, |owner| owner.is_current(self));
        if stats.polled == COMMAND_RESUMPTIONS_PER_TICK && stats.pending > 0 {
            tracing::debug!(
                polled = stats.polled,
                finished = stats.finished,
                pending = stats.pending,
                "Command resumption tick reached per-tick processing limit"
            );
        }
    }

    /// Runs the commands whose scheduled tick has arrived.
    ///
    /// Each command is submitted through the ordinary request queue, so a
    /// scheduled function runs with console permissions and cannot starve the
    /// tick loop — the queue caps how many run per tick.
    pub(super) fn tick_scheduled_commands(self: &Arc<Self>) {
        let tick = self.schedule_game_time();
        let due = self.schedules.due(tick);
        if due.is_empty() {
            return;
        }

        for scheduled in due {
            if self
                .submit_command(CommandSender::Console, scheduled.command.clone())
                .is_err()
            {
                // The queue is full: keep the schedule rather than dropping it,
                // so the command runs on a later tick instead of vanishing.
                tracing::warn!(
                    command = %scheduled.command,
                    "Command queue full while running a scheduled command; requeueing"
                );
                self.schedules.schedule(
                    scheduled.key,
                    scheduled.command,
                    scheduled.due_tick,
                    Append,
                );
            }
        }
    }

    pub(crate) fn tick_command_requests(
        self: &Arc<Self>,
        pending: &mut PendingCommandExecutionQueue<CommandSource>,
    ) {
        let mut handled = 0;
        for _ in 0..COMMAND_REQUESTS_PER_TICK {
            let Some(request) = self
                .command_requests
                .pop_front_runnable(|owner| !pending.blocks(owner.key()))
            else {
                break;
            };
            handled += 1;

            match request {
                CommandRequest::Execute { owner, command } => {
                    if !owner.is_current(self) {
                        continue;
                    }
                    self.execute_command_request(pending, owner, &command);
                }
                CommandRequest::Background {
                    owner,
                    command,
                    reply,
                } => {
                    if !owner.is_current(self) {
                        continue;
                    }
                    self.execute_background_command(owner, &command, reply);
                }
                CommandRequest::Suggestions {
                    owner,
                    transaction_id,
                    input,
                } => {
                    if !owner.is_current(self) {
                        continue;
                    }
                    let Some(player) = owner.sender().get_player() else {
                        tracing::error!("command suggestion request has a non-player owner");
                        continue;
                    };
                    self.send_command_suggestions(player, transaction_id, &input);
                }
            }
        }

        if handled == COMMAND_REQUESTS_PER_TICK {
            tracing::debug!(handled, "Command request tick reached its processing limit");
        }
    }

    fn execute_command_request(
        self: &Arc<Self>,
        pending: &mut PendingCommandExecutionQueue<CommandSource>,
        owner: CommandExecutionOwner,
        command: &str,
    ) {
        let source = CommandSource::new(owner.sender().clone(), Arc::clone(self));
        let command = command.strip_prefix('/').unwrap_or(command);
        let chain = {
            let dispatcher = self.command_dispatcher.read();
            let parse = dispatcher.parse(command, source.clone());
            dispatcher.context_chain(parse)
        };
        let chain = match chain {
            Ok(chain) => chain,
            Err(error) => {
                source.handle_error(&error, false);
                return;
            }
        };

        let mut execution = CommandExecutionContext::for_source(&source);
        execution.queue_initial_command(chain, source, CommandResultCallback::empty());
        if execution.run() == ExecutionStop::Suspended && !pending.push_suspended(owner, execution)
        {
            tracing::error!("suspended command execution could not be retained");
        }
    }

    /// Runs one command block command off the tick-owned queue.
    ///
    /// The execution is an ordinary dispatcher run with the block as its source:
    /// it holds console-level permissions, never chats, and reports the last
    /// line the command produced. A suspended execution is cancelled instead of
    /// being parked, because a command block must not keep a queue alive across
    /// ticks.
    fn execute_background_command(
        self: &Arc<Self>,
        owner: CommandExecutionOwner,
        command: &str,
        reply: Sender<BackgroundCommandResult>,
    ) {
        let Some(output) = owner.sender().get_command_block_output().cloned() else {
            // A background request always carries a command block sender; a
            // mismatch means the request was built wrong, so drop it loudly.
            tracing::error!("background command execution without a command block sender");
            return;
        };
        let block_world = Arc::clone(output.world());
        let source = CommandSource::new(owner.sender().clone(), Arc::clone(self))
            .with_world(block_world)
            .unwrap_or_else(|_| CommandSource::new(owner.sender().clone(), Arc::clone(self)));
        let command = command.strip_prefix('/').unwrap_or(command);
        let parsed = {
            let dispatcher = self.command_dispatcher.read();
            let parse = dispatcher.parse(command, source.clone());
            dispatcher.context_chain(parse)
        };
        let chain = match parsed {
            Ok(chain) => chain,
            Err(error) => {
                let failure = error.message_component().to_string();
                let _ = reply.send(BackgroundCommandResult {
                    success: false,
                    output: Some(failure),
                    output_allowed: true,
                });
                return;
            }
        };

        let output_allowed = source.world().get_game_rule(&COMMAND_BLOCK_OUTPUT);
        let success_flag = Arc::new(AtomicBool::new(false));
        let callback = CommandResultCallback::new({
            let success_flag = Arc::clone(&success_flag);
            move |command_success, _result| {
                success_flag.store(command_success, Relaxed);
            }
        });
        let source = source.with_callback(callback.clone());
        let mut execution = CommandExecutionContext::for_source(&source);
        execution.queue_initial_command(chain, source, callback);
        let stopped = execution.run();
        if stopped == ExecutionStop::Suspended {
            execution.cancel();
        }
        let _ = reply.send(BackgroundCommandResult {
            success: success_flag.load(Relaxed),
            output: output.take(),
            output_allowed,
        });
    }

    fn send_command_suggestions(
        self: &Arc<Self>,
        player: &Arc<Player>,
        transaction_id: i32,
        input: &str,
    ) {
        let suggestions =
            self.build_command_suggestions(CommandSender::Player(Arc::clone(player)), input);
        match suggestions {
            Ok(suggestions) => {
                player.send_packet(command_suggestions_packet(transaction_id, &suggestions));
            }
            Err(error) => {
                tracing::warn!(%error, "failed to build command suggestions");
                player.send_packet(CCommandSuggestions::new(transaction_id, 0, 0, Vec::new()));
            }
        }
    }

    pub(super) fn build_command_suggestions(
        self: &Arc<Self>,
        sender: CommandSender,
        input: &str,
    ) -> Result<Suggestions, SuggestionError> {
        let source = CommandSource::new(sender, Arc::clone(self));
        let mut reader = StringReader::new(input);
        if reader.peek() == Some('/') {
            reader.skip();
        }
        let dispatcher = self.command_dispatcher.read();
        let parse = dispatcher.parse_reader(reader, source);
        dispatcher.completion_suggestions(&parse)
    }

    /// Chunk sending tick loop — encodes and sends chunks to players independently.
    async fn run_chunk_sending_tick(self: Arc<Self>, cancel_token: CancellationToken) {
        let nanos_per_tick = 1_000_000_000 / CHUNK_SENDING_TPS;
        let mut next_tick_time = Instant::now();

        loop {
            if cancel_token.is_cancelled() {
                break;
            }

            let now = Instant::now();
            if now < next_tick_time {
                tokio::select! {
                    () = cancel_token.cancelled() => break,
                    () = sleep(next_tick_time - now) => {}
                }
            }
            next_tick_time += Duration::from_nanos(nanos_per_tick);

            if cancel_token.is_cancelled() {
                break;
            }

            if !self.has_chunk_sending_work() {
                continue;
            }

            let server = Arc::clone(&self);
            let _ = spawn_blocking(move || {
                server.tick_chunk_sending();
            })
            .await;
        }
    }

    fn has_chunk_sending_work(&self) -> bool {
        for world in self.worlds.values() {
            if world.players.is_empty() {
                continue;
            }
            let mut needs_work = false;
            world.players.iter_players(|_uuid, player| {
                let player_needs_work = player
                    .chunk_sender()
                    .try_lock()
                    .is_none_or(|sender| sender.needs_tick());
                if player_needs_work {
                    needs_work = true;
                    return false;
                }
                true
            });
            if needs_work {
                return true;
            }
        }
        false
    }

    /// Executes one chunk sending tick across all worlds and players.
    ///
    /// Players are fanned out across the encoding pool: loading a fresh view can
    /// mean hundreds of chunks per player, and encoding them all on the tick
    /// thread left every encoding core idle while one player's queue drained.
    /// `scope` only hands out work, so the per-player state (chunk sender,
    /// connection, tracker) stays owned by whoever processes that player.
    ///
    /// Each player keeps a private encode cache. A shared cache would need to be
    /// mutated from several workers at once, and a chunk only overlaps between
    /// players whose view areas meet, so the duplicated work is negligible next
    /// to the serialization that would otherwise be needed.
    ///
    /// The batch encoder inside `send_chunks_for_player` fans out over the same
    /// pool. That nesting is safe: `Rayon` hands the worker's share of the inner
    /// work to whatever threads are free, and every thread waiting on an inner
    /// `install` also executes part of it, so the pool cannot starve itself.
    fn tick_chunk_sending(&self) {
        let tick_start = Instant::now();
        let prof_enabled = self.mspt_profiler.is_enabled();
        let encoding_pool = self.chunk_encoding_pool.as_ref();
        for world in self.worlds.values() {
            let player_count = world.players.len();
            if player_count == 0 {
                continue;
            }

            // Prepare each player's batch first; steady-state players with no
            // pending chunks return `None` without touching Rayon or allocating
            // a 64-entry encode cache.
            let prep_start = prof_enabled.then(Instant::now);
            let mut prepared = Vec::with_capacity(player_count);
            world.players.iter_players(|_uuid, player| {
                if let Some(batch) = Self::prepare_chunks_for_player(player, world) {
                    prepared.push((Arc::clone(player), batch));
                }
                true
            });
            if let Some(start) = prep_start {
                self.mspt_profiler.record_world_span(
                    MsptCategory::ChunkSend,
                    world.profiler_world_tag(),
                    "chunk_send.prepare_batches",
                    start.elapsed(),
                    player_count as u64,
                    "steel-core/src/player/chunk_sender.rs (ChunkSender::prepare_batch)",
                    "Keep steady-state pending chunk check lock-free or O(1).",
                );
            }
            if prepared.is_empty() {
                continue;
            }

            let enc_start = prof_enabled.then(Instant::now);
            let batch_count = prepared.len() as u64;
            let shared_chunk_cache = world.chunk_map.encoded_chunk_cache();
            if prepared.len() == 1 || encoding_pool.current_num_threads() <= 1 {
                // MSPT/RAM имба: пре-резерв 64 чанка — до 90% хитрейта encode_batch, 0 realloc на вид дистансе 10
                let mut encode_cache = FxHashMap::with_capacity_and_hasher(64, FxBuildHasher);
                for (player, batch) in &prepared {
                    Self::encode_and_commit_chunks_for_player(
                        player,
                        world,
                        batch,
                        &mut encode_cache,
                        encoding_pool,
                    );
                }
            } else {
                // Deduplicate unique chunk misses across all players in the world before
                // parallel encoding so shared spawn/hub chunks are serialized and zlib-compressed
                // only once instead of once per player, and reuse the world's bounded cross-tick
                // cache for unchanged chunks.
                let mut encode_cache: FxHashMap<EncodedChunkCacheKey, EncodedChunk> =
                    FxHashMap::with_capacity_and_hasher(
                        prepared.len().saturating_mul(8).min(512),
                        FxBuildHasher,
                    );
                let batch_refs: Vec<(&PreparedBatch, _)> = prepared
                    .iter()
                    .map(|(player, batch)| (batch, player.connection.compression()))
                    .collect();
                ChunkSender::encode_unique_for_batches(
                    &batch_refs,
                    shared_chunk_cache,
                    &mut encode_cache,
                    encoding_pool,
                );

                for (player, batch) in &prepared {
                    let encoded = ChunkSender::resolve_batch_from_cache(
                        batch,
                        player.connection.compression(),
                        &encode_cache,
                    );
                    Self::commit_encoded_chunks_for_player(player, world, batch, encoded);
                }
            }
            if let Some(start) = enc_start {
                self.mspt_profiler.record_world_span(
                    MsptCategory::ChunkSend,
                    world.profiler_world_tag(),
                    "chunk_send.encode_and_commit",
                    start.elapsed(),
                    batch_count,
                    "steel-core/src/player/chunk_sender.rs (ChunkSender::encode_batch)",
                    "Optimize chunk serialization, palette encoding, or compression level.",
                );
            }
        }

        let elapsed = tick_start.elapsed();
        if elapsed >= SLOW_CHUNK_TICK_THRESHOLD {
            tracing::warn!(?elapsed, "Chunk sending tick slow");
        }
    }

    fn prepare_chunks_for_player(
        player: &Arc<Player>,
        world: &Arc<World>,
    ) -> Option<PreparedBatch> {
        let chunk_pos = *player.last_chunk_pos.lock();
        let lead = world.player_predictive_chunk_lead(player.id());
        let mut sender = player.chunk_sender().lock();
        sender.prepare_batch_predictive(world, chunk_pos, lead, &player.chunk_send_epoch)
    }

    fn encode_and_commit_chunks_for_player(
        player: &Arc<Player>,
        world: &Arc<World>,
        batch: &PreparedBatch,
        encode_cache: &mut FxHashMap<ChunkPos, EncodedChunk>,
        encoding_pool: &ThreadPool,
    ) {
        let compression = player.connection.compression();
        let encoded = ChunkSender::encode_batch_with_shared_cache(
            batch,
            encode_cache,
            Some(world.chunk_map.encoded_chunk_cache()),
            compression,
            encoding_pool,
        );
        Self::commit_encoded_chunks_for_player(player, world, batch, encoded);
    }

    fn commit_encoded_chunks_for_player(
        player: &Arc<Player>,
        world: &Arc<World>,
        batch: &PreparedBatch,
        encoded: Vec<EncodedChunk>,
    ) {
        let connection = &player.connection;

        // Phase 3: commit while holding the tracking view that world detachment invalidates.
        // This makes membership validation, packet commit, and tracker refresh one side of
        // the same synchronization boundary.
        let tracking_view = player.last_tracking_view.lock();
        let Some(view) = *tracking_view else {
            return;
        };
        if !world.contains_player(player) {
            return;
        }
        let sent_chunks = {
            let mut sender = player.chunk_sender().lock();
            sender.commit_batch(batch, encoded, connection, &player.chunk_send_epoch)
        };

        if sent_chunks.is_empty() {
            return;
        }

        let sent_chunks = player.chunk_sender().lock().sent_chunks_shared();
        world
            .entity_tracker()
            .update_player(player, &view, |chunk| sent_chunks.contains(&chunk));
    }

    /// Three-phase chunk send for a single player: prepare (lock briefly),
    /// encode (no lock), commit (lock briefly + generation check).
    #[cfg(test)]
    fn send_chunks_for_player(
        player: &Arc<Player>,
        world: &Arc<World>,
        encode_cache: &mut FxHashMap<ChunkPos, EncodedChunk>,
        encoding_pool: &ThreadPool,
    ) {
        let Some(batch) = Self::prepare_chunks_for_player(player, world) else {
            return;
        };
        Self::encode_and_commit_chunks_for_player(
            player,
            world,
            &batch,
            encode_cache,
            encoding_pool,
        );
    }

    /// Ticks every dimension once.
    ///
    /// Returns whether at least one dimension simulated this tick instead of
    /// taking its idle fast path; the caller feeds that into the profiler so
    /// idle ticks stop diluting steady-state MSPT.
    #[expect(
        clippy::too_many_lines,
        reason = "the profiler records timings next to each vanilla tick phase"
    )]
    #[tracing::instrument(level = "trace", skip(self, workers), name = "tick_worlds")]
    pub(super) async fn tick_worlds_game(
        &self,
        workers: &WorldTickWorkers,
        tick_count: u64,
        runs_normally: bool,
    ) -> Result<bool, WorldTickWorkerError> {
        let prof_enabled = self.mspt_profiler.is_enabled();
        let t0 = prof_enabled.then(Instant::now);
        if runs_normally {
            self.worlds.advance_domain_game_times();
            // Vanilla advances `ServerScoreboard` stopwatches once per tick,
            // alongside the game time.
            let stopwatch_start = prof_enabled.then(Instant::now);
            let () = self.scoreboards.tick_stopwatches();
            if let Some(start) = stopwatch_start {
                self.mspt_profiler.record_span(
                    MsptCategory::Server,
                    "server",
                    "server.scoreboard_stopwatches",
                    start.elapsed(),
                    1,
                    "steel-core/src/server/run_loop.rs (tick_worlds_game)",
                    "Skip stopwatch iteration when no objectives have active timers.",
                );
            }
        }
        // Vanilla ticks locator-bar transmission after the world tick, from the
        // per-world `WaypointManager`; it only needs the post-move positions.
        for world in self.worlds.values() {
            let waypoint_start = prof_enabled.then(Instant::now);
            world.waypoints.tick(world);
            if let Some(start) = waypoint_start {
                self.mspt_profiler.record_world_span(
                    MsptCategory::World,
                    world.profiler_world_tag(),
                    "world.waypoints",
                    start.elapsed(),
                    1,
                    "steel-core/src/world/waypoint.rs (WaypointManager::tick)",
                    "Index waypoint candidates spatially while preserving exact range and spectator rules.",
                );
            }
            // Vanilla ticks `ServerLevel.raidManager` every tick: it advances the
            // waves, stops finished raids and grants hero of the village.
            if runs_normally {
                let raid_start = prof_enabled.then(Instant::now);
                world.raids.tick(world);
                if let Some(start) = raid_start {
                    self.mspt_profiler.record_world_span(
                        MsptCategory::World,
                        world.profiler_world_tag(),
                        "world.raids",
                        start.elapsed(),
                        1,
                        "steel-core/src/world/raid.rs (RaidManager::tick)",
                        "Short-circuit inactive raids and update only their current members.",
                    );
                }
            }
        }
        let damage_history_start = prof_enabled.then(Instant::now);
        // `expire` short-circuits internally when nothing is retained, so the
        // call stays unconditional: branching here would cost the same check.
        self.damage_history.expire();
        if let Some(start) = damage_history_start {
            self.mspt_profiler.record_span(
                MsptCategory::Server,
                "server",
                "server.damage_history_expire",
                start.elapsed(),
                1,
                "steel-core/src/entity/damage/history.rs (DamageHistory::expire)",
                "Use expiry or ownership indexes to avoid scanning all retained records every tick.",
            );
        }
        if let Some(start) = t0 {
            self.mspt_profiler.record_span(
                MsptCategory::Server,
                "server",
                "server.waypoints_raids_scoreboards",
                start.elapsed(),
                1,
                "steel-core/src/server/run_loop.rs (tick_worlds_game)",
                "Short-circuit waypoints, raids, and damage history when empty.",
            );
        }
        let all_timings = workers.tick_all(tick_count, runs_normally).await?;
        let simulated = all_timings.iter().any(|timings| timings.simulated);
        for (i, timings) in all_timings.iter().enumerate() {
            if timings.elapsed < SLOW_CHUNK_TICK_THRESHOLD {
                continue;
            }
            let cm = &timings.chunk_map;
            let scheduling = &cm.scheduling;
            tracing::warn!(
                world = i,
                elapsed = ?timings.elapsed,
                tick_count,
                entity_tick = ?timings.entity_tick,
                ticket_updates = ?scheduling.ticket_updates,
                block_entity_unloads = ?scheduling.block_entity_unloads,
                readiness_demotions = ?scheduling.readiness_demotions,
                lifecycle_commit = ?scheduling.lifecycle_commit,
                readiness_reconcile = ?scheduling.readiness_reconcile,
                post_process_generation = ?scheduling.post_process_generation,
                post_process_chunk_count = scheduling.post_process_chunk_count,
                post_process_position_count = scheduling.post_process_position_count,
                readiness_candidate_count = scheduling.readiness_candidate_count,
                ticking_snapshot_rebuild = ?scheduling.ticking_snapshot_rebuild,
                rebuilt_ticking_chunk_count = scheduling.rebuilt_ticking_chunk_count,
                schedule_generation = ?scheduling.schedule_generation,
                scheduled_count = scheduling.scheduled_count,
                run_generation = ?scheduling.run_generation,
                process_unloads = ?scheduling.process_unloads,
                broadcast_changes = ?cm.broadcast_changes,
                collect_tickable = ?cm.collect_tickable,
                tick_chunks = ?cm.tick_chunks,
                tick_block_entities = ?cm.tick_block_entities,
                tickable_count = cm.tickable_count,
                total_chunks = cm.total_chunks,
                lookup_cache_holder_hits = cm.lookup_cache.holder_hits,
                lookup_cache_missing_hits = cm.lookup_cache.missing_hits,
                lookup_cache_scc_lookups = cm.lookup_cache.scc_lookups,
                lookup_cache_foreign_map_bypasses = cm.lookup_cache.foreign_map_bypasses,
                lookup_cache_evictions = cm.lookup_cache.evictions,
                "Game tick slow"
            );
        }
        Ok(simulated)
    }

    pub(super) fn tick_jobs(self: &Arc<Self>, tick_count: u64, runs_normally: bool) {
        let stats = self
            .jobs
            .tick(Arc::downgrade(self), tick_count, runs_normally);
        if stats.polled > 0 && stats.pending > 0 && tick_count.is_multiple_of(100) {
            tracing::debug!(
                polled = stats.polled,
                finished = stats.finished,
                pending = stats.pending,
                "Server jobs pending"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::Server;

    use crate::{
        player::ResetReason,
        test_support::{TestPlayerBuilder, fresh_test_world, insert_ready_full_chunk},
    };
    use rustc_hash::FxHashMap;
    use steel_utils::ChunkPos;

    #[test]
    fn chunk_send_commit_rechecks_live_world_membership() {
        let world_fixture = fresh_test_world("chunk_send_membership_revalidation");
        let world = &world_fixture.world;
        let center = ChunkPos::new(0, 0);
        insert_ready_full_chunk(world, center);
        let player = TestPlayerBuilder::new(Arc::clone(world), "ChunkTester", 1).build();
        assert!(world.add_player(Arc::clone(&player), ResetReason::InitialJoin));
        assert!(world.players.remove_player_sync(&player).is_some());

        let encoding_pool = rayon::ThreadPoolBuilder::new().num_threads(1).build();
        let Ok(encoding_pool) = encoding_pool else {
            panic!("test chunk encoding pool should initialize");
        };
        let mut encode_cache = FxHashMap::default();
        Server::send_chunks_for_player(&player, world, &mut encode_cache, &encoding_pool);

        let sender = player.chunk_sender().lock();
        assert!(sender.pending_chunks.contains(&center));
        assert!(!sender.is_chunk_sent(center));
        assert_eq!(sender.unacknowledged_batch_count_for_test(), 0);
        drop(sender);

        assert!(world.players.insert(Arc::clone(&player)));
        world.remove_player_for_world_change(&player);
    }
}
