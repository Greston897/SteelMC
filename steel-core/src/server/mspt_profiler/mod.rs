//! Continuous low-overhead MSPT profiler ("прослушка") and report generator.
//!
//! Captures tick phase timings across the server loop, worlds, chunk map,
//! entity ticking (per entity type), block entity ticking (per block entity
//! type), scheduled block/fluid ticks, block events, spawners, entity tracker,
//! chunk sending, and inbound packet handlers.
//!
//! Hot loops accumulate per-type timings on the stack via [`BatchAccum`] and
//! flush once per tick under a single lock, keeping overhead negligible while
//! exposing the real TOP-100 MSPT contributors via `/msptcheck` and CI probes.

use std::cmp::Ordering as CmpOrdering;
use std::collections::VecDeque;
use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use rustc_hash::{FxBuildHasher, FxHashMap};
use steel_utils::locks::SyncMutex;

#[cfg(test)]
mod tests;

/// Maximum number of top processes returned in `/msptcheck` and reports.
pub const MAX_TOP_ENTRIES: usize = 100;
/// Number of rows shown per `/msptcheck` chat page (10 pages = TOP-100).
pub const ENTRIES_PER_PAGE: usize = 10;
/// Maximum byte length for the clipboard report so it safely fits inside a
/// Minecraft chat `ClickEvent::CopyToClipboard` NBT string (`<= 32_767` bytes).
pub const MAX_CLIPBOARD_REPORT_BYTES: usize = 26_000;
/// Rolling tick window size used for recent averages and p95/p99 percentiles.
const ROLLING_WINDOW_TICKS: usize = 120;
/// Simulated-tick samples kept for the steady-state percentiles.
///
/// A minute of simulated ticks at 20 TPS. This is deliberately longer than
/// `ROLLING_WINDOW_TICKS`: the short window is shared with idle ticks, so in
/// normal play it is mostly empty-server samples and its p95 says nothing about
/// what one player actually costs. A separate deeper window means the reported
/// simulated percentiles keep describing real gameplay even when few ticks per
/// minute simulate anything.
const ACTIVE_WINDOW_TICKS: usize = 1_200;
/// Target tick budget in milliseconds at 20 TPS.
const TARGET_TICK_MS: f64 = 50.0;
/// Nanoseconds in one millisecond.
const NANOS_PER_MS: f64 = 1_000_000.0;
/// Hard cap on distinct tracked keys to guard against unbounded RAM growth.
const MAX_TRACKED_KEYS: usize = 1024;
/// Extra divisor ticks assumed for the very first ticks after a reset, so the
/// steady-state average never divides by a sample count that is still warming
/// up. Without it the first few ticks (which still include cold caches, player
/// joins and chunk generation) would report a steady state far below the
/// running cost that follows.
pub const STEADY_STATE_MIN_DIVISOR_TICKS: u64 = 50;

/// High-level subsystem category for a profiled MSPT process.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum MsptCategory {
    /// Server-wide tick loop phase (commands, joins, jobs, saves).
    Server,
    /// World-level tick orchestration phase.
    World,
    /// Chunk map scheduling, generation handoff, tickets, random ticks, unloads.
    Chunk,
    /// Entity ticking grouped by entity type.
    Entity,
    /// Block-entity ticking grouped by block entity type.
    BlockEntity,
    /// Scheduled block tick callbacks grouped by block type.
    ScheduledBlock,
    /// Scheduled fluid tick callbacks grouped by fluid type.
    ScheduledFluid,
    /// Server block events (pistons, note blocks, chests, etc.).
    BlockEvent,
    /// Natural and custom mob spawners.
    Spawner,
    /// Entity visibility tracking and delta synchronization.
    Tracker,
    /// Inbound play packet handlers grouped by packet kind.
    Packet,
    /// Chunk preparation, encoding, and network commit.
    ChunkSend,
}

impl MsptCategory {
    /// Compact bracket tag displayed in `/msptcheck` and reports.
    #[must_use]
    pub const fn tag(self) -> &'static str {
        match self {
            Self::Server => "server",
            Self::World => "world",
            Self::Chunk => "chunk",
            Self::Entity => "entity",
            Self::BlockEntity => "block_entity",
            Self::ScheduledBlock => "sched_block",
            Self::ScheduledFluid => "sched_fluid",
            Self::BlockEvent => "block_event",
            Self::Spawner => "spawner",
            Self::Tracker => "tracker",
            Self::Packet => "packet",
            Self::ChunkSend => "chunk_send",
        }
    }
}

/// Sort metric for `/msptcheck` rankings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MsptSortBy {
    /// Average milliseconds per server tick (default).
    #[default]
    Avg,
    /// Single-tick peak spike in milliseconds.
    Max,
    /// 95th percentile per active tick in the rolling window.
    P95,
    /// Cumulative milliseconds spent since the last reset.
    Total,
    /// Average calls per tick.
    Calls,
}

impl MsptSortBy {
    /// Canonical lowercase CLI identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Avg => "avg",
            Self::Max => "max",
            Self::P95 => "p95",
            Self::Total => "total",
            Self::Calls => "calls",
        }
    }

    /// Parses a CLI sort key.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value.to_ascii_lowercase().as_str() {
            "avg" | "mspt" => Some(Self::Avg),
            "max" | "spike" | "peak" => Some(Self::Max),
            "p95" => Some(Self::P95),
            "total" | "sum" => Some(Self::Total),
            "calls" | "count" => Some(Self::Calls),
            _ => None,
        }
    }

    /// Cycles to the next sort mode for interactive chat buttons.
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Avg => Self::P95,
            Self::P95 => Self::Max,
            Self::Max => Self::Total,
            Self::Total => Self::Calls,
            Self::Calls => Self::Avg,
        }
    }
}

/// Stack-local accumulator used by hot per-type loops (entities, block
/// entities, scheduled ticks) to avoid taking the profiler lock per item.
#[derive(Clone, Copy, Debug, Default)]
pub struct BatchAccum {
    /// Accumulated nanoseconds across all calls in the current tick.
    pub total_nanos: u64,
    /// Number of calls recorded in the current tick.
    pub calls: u64,
    /// Slowest single call in nanoseconds during the current tick.
    pub max_call_nanos: u64,
}

impl BatchAccum {
    /// An accumulator with no recorded calls, usable in `const` thread locals.
    pub const ZERO: Self = Self {
        total_nanos: 0,
        calls: 0,
        max_call_nanos: 0,
    };

    /// Adds one measured call duration to this batch accumulator.
    pub fn add(&mut self, elapsed: Duration) {
        let nanos = duration_to_u64_nanos(elapsed);
        self.total_nanos = self.total_nanos.saturating_add(nanos);
        self.calls = self.calls.saturating_add(1);
        if nanos > self.max_call_nanos {
            self.max_call_nanos = nanos;
        }
    }
}

/// Optional server-wide runtime context attached to exported diagnostic reports.
#[derive(Clone, Debug, Default)]
pub struct MsptServerContext {
    /// Current number of online players.
    pub online_players: usize,
    /// Whether the overload guard currently considers the server overloaded.
    pub is_overloaded: bool,
    /// Consecutive ticks spent overloaded.
    pub overload_ticks: u32,
    /// Per-world live counts `(world_key, loaded_chunks, ticking_entities, players)`.
    pub worlds: Vec<(String, usize, usize, usize)>,
}

/// Snapshot of one profiled process row for `/msptcheck` and reports.
#[derive(Clone, Debug)]
pub struct MsptProcessStats {
    /// 1-based rank in the sorted report.
    pub rank: usize,
    /// Subsystem category.
    pub category: MsptCategory,
    /// Scope such as `"server"` or `"minecraft:overworld"`.
    pub scope: String,
    /// Specific process identifier (e.g. `"entity:zombie"`, `"chunk.random_ticks"`).
    pub name: String,
    /// Average milliseconds per sampled server tick since reset.
    pub avg_ms_per_tick: f64,
    /// Average milliseconds per active tick in the recent rolling window.
    pub rolling_avg_ms: f64,
    /// 95th percentile milliseconds per active tick in the rolling window.
    pub p95_ms: f64,
    /// Peak single-tick duration in milliseconds.
    pub max_tick_ms: f64,
    /// Peak single-call duration in milliseconds.
    pub max_call_ms: f64,
    /// Percentage of the server's average tick duration.
    pub share_percent: f64,
    /// Average calls per sampled tick.
    pub avg_calls_per_tick: f64,
    /// Total calls since reset.
    pub total_calls: u64,
    /// Total milliseconds spent since reset.
    pub total_ms: f64,
    /// Number of ticks in which this process executed.
    pub active_ticks: u64,
    /// Server ticks since this process last executed; `0` means it ran on the
    /// most recent tick. A large value means the row is historical only.
    pub idle_ticks: u64,
    /// Source file / subsystem location for fixing the bottleneck.
    pub code_location: &'static str,
    /// Concise optimization hint for this process.
    pub fix_hint: &'static str,
}

impl MsptProcessStats {
    /// Number of ticks after which a silent process is treated as history.
    ///
    /// Matches the rolling report window, so a process that has not run for the
    /// whole window is no longer reported as a live bottleneck.
    pub const STALE_AFTER_TICKS: u64 = ROLLING_WINDOW_TICKS as u64;

    /// Whether this row stopped running long enough ago to be historical only.
    #[must_use]
    pub const fn is_stale(&self) -> bool {
        self.idle_ticks > Self::STALE_AFTER_TICKS
    }
}

/// Complete profiler snapshot used to render `/msptcheck` pages and reports.
#[derive(Clone, Debug)]
pub struct MsptReportSnapshot {
    /// Whether profiling is currently enabled.
    pub enabled: bool,
    /// Sort mode used to rank `entries`.
    pub sort_by: MsptSortBy,
    /// Total game ticks recorded since the last reset.
    pub sampled_ticks: u64,
    /// Number of recorded ticks exceeding 50 ms.
    pub overloaded_ticks: u64,
    /// Seconds elapsed since the last reset.
    pub uptime_secs: f64,
    /// Average full-tick duration in milliseconds (rolling window).
    pub avg_tick_ms: f64,
    /// Average full-tick duration since reset, matching process share denominators.
    pub overall_avg_tick_ms: f64,
    /// Median (p50) full-tick duration in milliseconds (rolling window).
    pub median_tick_ms: f64,
    /// 95th percentile full-tick duration in milliseconds (rolling window).
    pub p95_tick_ms: f64,
    /// 99th percentile full-tick duration in milliseconds (rolling window).
    pub p99_tick_ms: f64,
    /// Peak full-tick duration in milliseconds since reset.
    pub max_tick_ms: f64,
    /// Estimated TPS derived from `avg_tick_ms`.
    pub estimated_tps: f64,
    /// Total distinct tracked processes across all categories.
    pub total_tracked_processes: usize,
    /// Ticks that ran world simulation rather than the idle fast path.
    pub active_ticks: u64,
    /// Average full-tick duration over simulated ticks only; `None` until one exists.
    pub steady_avg_tick_ms: Option<f64>,
    /// Median full-tick duration over the last `ROLLING_WINDOW_TICKS` simulated ticks.
    pub steady_median_tick_ms: Option<f64>,
    /// 95th percentile full-tick duration over the last `ACTIVE_WINDOW_TICKS` simulated ticks.
    pub steady_p95_tick_ms: Option<f64>,
    /// 99th percentile full-tick duration over the same simulated-tick window.
    pub steady_p99_tick_ms: Option<f64>,
    /// Number of simulated ticks behind the simulated-window percentiles.
    pub steady_sample_ticks: u64,
    /// Peak full-tick duration over simulated ticks.
    pub steady_max_tick_ms: Option<f64>,
    /// How many of the simulated ticks exceeded twice the simulated average.
    ///
    /// Two times the mean is the cheapest useful definition of a spike here: it
    /// reacts to a single bad tick without flagging normal jitter, and the mean
    /// is already computed for every report.
    pub steady_spike_ticks: u64,
    /// Worst spike of the simulated ticks as a multiple of the simulated average.
    ///
    /// `1.0` means the worst tick was exactly the average, i.e. perfectly flat.
    pub steady_spike_ratio: f64,
    /// Top ranked entries (up to `MAX_TOP_ENTRIES`).
    pub entries: Vec<MsptProcessStats>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ProcessKey {
    category: MsptCategory,
    scope: Arc<str>,
    name: Arc<str>,
}

#[derive(Debug)]
struct ProcessEntry {
    total_nanos: u64,
    total_calls: u64,
    active_ticks: u64,
    max_tick_nanos: u64,
    max_call_nanos: u64,
    recent_tick_nanos: VecDeque<u64>,
    /// Server tick counter of the last flush that touched this process.
    last_active_tick: u64,
    code_location: &'static str,
    fix_hint: &'static str,
}

impl ProcessEntry {
    fn new(code_location: &'static str, fix_hint: &'static str) -> Self {
        Self {
            total_nanos: 0,
            total_calls: 0,
            active_ticks: 0,
            max_tick_nanos: 0,
            max_call_nanos: 0,
            recent_tick_nanos: VecDeque::with_capacity(ROLLING_WINDOW_TICKS),
            last_active_tick: 0,
            code_location,
            fix_hint,
        }
    }

    fn record(&mut self, tick_nanos: u64, calls: u64, max_call_nanos: u64, tick: u64) {
        self.last_active_tick = tick;
        self.total_nanos = self.total_nanos.saturating_add(tick_nanos);
        self.total_calls = self.total_calls.saturating_add(calls);
        self.active_ticks = self.active_ticks.saturating_add(1);
        if tick_nanos > self.max_tick_nanos {
            self.max_tick_nanos = tick_nanos;
        }
        if max_call_nanos > self.max_call_nanos {
            self.max_call_nanos = max_call_nanos;
        }
        if self.recent_tick_nanos.len() == ROLLING_WINDOW_TICKS {
            self.recent_tick_nanos.pop_front();
        }
        self.recent_tick_nanos.push_back(tick_nanos);
    }
}

#[derive(Debug)]
struct ProfilerState {
    started_at: Instant,
    sampled_ticks: u64,
    overloaded_ticks: u64,
    total_tick_nanos: u64,
    max_tick_nanos: u64,
    recent_tick_nanos: VecDeque<u64>,
    /// Ticks that actually ran world simulation work (a player was online, or
    /// chunks/entities were ticking) instead of taking the idle fast path.
    ///
    /// Ambient server loops keep ticking at 20 TPS while no simulation happens,
    /// so averaging every tick mixes ~0.03 ms idle samples with ~1.3 ms
    /// simulation samples and reports a number that describes neither. Splitting
    /// the two is what makes an MSPT report comparable between a world that has
    /// a player standing in it and one that does not.
    active_ticks: u64,
    active_tick_nanos: u64,
    max_active_tick_nanos: u64,
    /// Rolling window of simulated-tick durations, mirroring `recent_tick_nanos`
    /// so steady-state percentiles are not diluted by idle ticks.
    recent_active_tick_nanos: VecDeque<u64>,
    /// Simulated-tick samples over `ACTIVE_WINDOW_TICKS` for the steady percentiles.
    steady_tick_nanos: VecDeque<u64>,
    /// Number of spans written since the last `record_tick_total`, used as the
    /// fallback activity signal when a caller cannot say for itself.
    spans_this_tick: u64,
    entries: FxHashMap<ProcessKey, ProcessEntry>,
    /// Reusable intern table for common scopes (`"server"`, world keys) to avoid
    /// allocating `Arc<str>` on every span write.
    interned_scopes: FxHashMap<String, Arc<str>>,
    /// Reusable intern table for static process names to avoid reallocating
    /// `Arc<str>` on hot paths.
    interned_names: FxHashMap<&'static str, Arc<str>>,
    /// Reusable intern table for `(prefix, static_name)` pairs (entities, block
    /// entities, scheduled ticks) so batch flushes allocate zero bytes after warmup.
    interned_prefixed_names: FxHashMap<(&'static str, &'static str), Arc<str>>,
}

impl ProfilerState {
    fn new() -> Self {
        Self {
            started_at: Instant::now(),
            sampled_ticks: 0,
            overloaded_ticks: 0,
            total_tick_nanos: 0,
            max_tick_nanos: 0,
            recent_tick_nanos: VecDeque::with_capacity(ROLLING_WINDOW_TICKS),
            active_ticks: 0,
            active_tick_nanos: 0,
            max_active_tick_nanos: 0,
            recent_active_tick_nanos: VecDeque::with_capacity(ROLLING_WINDOW_TICKS),
            steady_tick_nanos: VecDeque::with_capacity(ACTIVE_WINDOW_TICKS),
            spans_this_tick: 0,
            entries: FxHashMap::with_capacity_and_hasher(128, FxBuildHasher),
            interned_scopes: FxHashMap::with_capacity_and_hasher(8, FxBuildHasher),
            interned_names: FxHashMap::with_capacity_and_hasher(128, FxBuildHasher),
            interned_prefixed_names: FxHashMap::with_capacity_and_hasher(128, FxBuildHasher),
        }
    }

    fn reset(&mut self) {
        self.started_at = Instant::now();
        self.sampled_ticks = 0;
        self.overloaded_ticks = 0;
        self.total_tick_nanos = 0;
        self.max_tick_nanos = 0;
        self.recent_tick_nanos.clear();
        self.active_ticks = 0;
        self.active_tick_nanos = 0;
        self.max_active_tick_nanos = 0;
        self.recent_active_tick_nanos.clear();
        self.steady_tick_nanos.clear();
        self.spans_this_tick = 0;
        self.entries.clear();
    }

    fn intern_scope(&mut self, scope: &str) -> Arc<str> {
        if let Some(existing) = self.interned_scopes.get(scope) {
            return Arc::clone(existing);
        }
        let arc: Arc<str> = Arc::from(scope);
        self.interned_scopes
            .insert(scope.to_owned(), Arc::clone(&arc));
        arc
    }

    fn intern_static_name(&mut self, name: &'static str) -> Arc<str> {
        if let Some(existing) = self.interned_names.get(name) {
            return Arc::clone(existing);
        }
        let arc: Arc<str> = Arc::from(name);
        self.interned_names.insert(name, Arc::clone(&arc));
        arc
    }

    fn intern_prefixed_name(&mut self, prefix: &'static str, name: &'static str) -> Arc<str> {
        if prefix.is_empty() {
            return self.intern_static_name(name);
        }
        if let Some(existing) = self.interned_prefixed_names.get(&(prefix, name)) {
            return Arc::clone(existing);
        }
        let mut combined = String::with_capacity(prefix.len() + name.len());
        combined.push_str(prefix);
        combined.push_str(name);
        let arc: Arc<str> = Arc::from(combined);
        self.interned_prefixed_names
            .insert((prefix, name), Arc::clone(&arc));
        arc
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "profiler insertion receives all static metadata and sample fields directly without intermediate heap structs"
    )]
    fn record_internal(
        &mut self,
        category: MsptCategory,
        scope: Arc<str>,
        name: Arc<str>,
        tick_nanos: u64,
        calls: u64,
        max_call_nanos: u64,
        code_location: &'static str,
        fix_hint: &'static str,
    ) {
        let key = ProcessKey {
            category,
            scope,
            name,
        };
        let tick = self.sampled_ticks;
        self.spans_this_tick = self.spans_this_tick.saturating_add(1);
        if let Some(entry) = self.entries.get_mut(&key) {
            entry.record(tick_nanos, calls, max_call_nanos, tick);
            return;
        }
        if self.entries.len() >= MAX_TRACKED_KEYS {
            return;
        }
        let mut entry = ProcessEntry::new(code_location, fix_hint);
        entry.record(tick_nanos, calls, max_call_nanos, tick);
        self.entries.insert(key, entry);
    }
}

/// Thread-safe server-wide MSPT profiler attached to [`crate::server::Server`]
/// and shared with every [`crate::world::World`].
#[derive(Debug)]
pub struct MsptProfiler {
    enabled: AtomicBool,
    state: SyncMutex<ProfilerState>,
}

impl Default for MsptProfiler {
    fn default() -> Self {
        Self::new()
    }
}

impl MsptProfiler {
    /// Creates a new profiler enabled by default so `/msptcheck` always has
    /// live data immediately.
    #[must_use]
    pub fn new() -> Self {
        Self {
            enabled: AtomicBool::new(true),
            state: SyncMutex::new(ProfilerState::new()),
        }
    }

    /// Returns whether profiling is currently active.
    #[must_use]
    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    /// Enables or disables profiling and returns the previous state.
    pub fn set_enabled(&self, enabled: bool) -> bool {
        self.enabled.swap(enabled, Ordering::Relaxed)
    }

    /// Clears all accumulated tick and process metrics.
    pub fn reset(&self) {
        self.state.lock().reset();
    }

    /// Records the total wall-clock execution duration of one server game tick.
    ///
    /// Equivalent to [`Self::record_tick_total_measured`] with `active: None`,
    /// which keeps every existing caller (and every probe that measures a
    /// uniformly busy server) unchanged: `active` falls back to
    /// "the feed saw simulation work this tick".
    pub fn record_tick_total(&self, duration: Duration) {
        self.record_tick_total_measured(duration, None);
    }

    /// Records the total wall-clock execution duration of one server game tick.
    ///
    /// `active` separates simulated ticks from the idle fast path so the report
    /// can show both. `None` means "derive it from this tick's own samples",
    /// which is what callers that do not know better want: a tick that recorded
    /// world/entity/chunk work was a simulation tick.
    pub fn record_tick_total_measured(&self, duration: Duration, active: Option<bool>) {
        if !self.is_enabled() {
            return;
        }
        let nanos = duration_to_u64_nanos(duration);
        let mut state = self.state.lock();
        state.sampled_ticks = state.sampled_ticks.saturating_add(1);
        state.total_tick_nanos = state.total_tick_nanos.saturating_add(nanos);
        if nanos > state.max_tick_nanos {
            state.max_tick_nanos = nanos;
        }
        if nanos > 50_000_000 {
            state.overloaded_ticks = state.overloaded_ticks.saturating_add(1);
        }
        if state.recent_tick_nanos.len() == ROLLING_WINDOW_TICKS {
            state.recent_tick_nanos.pop_front();
        }
        state.recent_tick_nanos.push_back(nanos);

        let spans_this_tick = state.spans_this_tick;
        let active = active.unwrap_or(spans_this_tick > 0);
        if active {
            state.active_ticks = state.active_ticks.saturating_add(1);
            state.active_tick_nanos = state.active_tick_nanos.saturating_add(nanos);
            if nanos > state.max_active_tick_nanos {
                state.max_active_tick_nanos = nanos;
            }
            if state.recent_active_tick_nanos.len() == ROLLING_WINDOW_TICKS {
                state.recent_active_tick_nanos.pop_front();
            }
            state.recent_active_tick_nanos.push_back(nanos);
            if state.steady_tick_nanos.len() == ACTIVE_WINDOW_TICKS {
                state.steady_tick_nanos.pop_front();
            }
            state.steady_tick_nanos.push_back(nanos);
        }
        // The per-tick counter is cleared here, so it always describes the tick
        // that just finished. `record_internal` bumps it for every span it
        // writes; aggregation never clears it mid-tick.
        state.spans_this_tick = 0;
    }

    /// Records a single named span duration.
    #[expect(
        clippy::too_many_arguments,
        reason = "call sites pass category, scope, static process name, timing, count, and diagnostic metadata inline"
    )]
    pub fn record_span(
        &self,
        category: MsptCategory,
        scope: &str,
        name: &'static str,
        duration: Duration,
        calls: u64,
        code_location: &'static str,
        fix_hint: &'static str,
    ) {
        if !self.is_enabled() || calls == 0 {
            return;
        }
        let nanos = duration_to_u64_nanos(duration);
        let max_call = if calls <= 1 { nanos } else { nanos / calls };
        let mut state = self.state.lock();
        let scope_arc = state.intern_scope(scope);
        let name_arc = state.intern_static_name(name);
        state.record_internal(
            category,
            scope_arc,
            name_arc,
            nanos,
            calls,
            max_call,
            code_location,
            fix_hint,
        );
    }

    /// Records a single span using a pre-interned world scope `Arc<str>`.
    #[expect(
        clippy::too_many_arguments,
        reason = "world call sites pass pre-interned Arc<str> scope directly to avoid lock-time hash lookup"
    )]
    pub fn record_world_span(
        &self,
        category: MsptCategory,
        scope: &Arc<str>,
        name: &'static str,
        duration: Duration,
        calls: u64,
        code_location: &'static str,
        fix_hint: &'static str,
    ) {
        if !self.is_enabled() || calls == 0 {
            return;
        }
        let nanos = duration_to_u64_nanos(duration);
        let max_call = if calls <= 1 { nanos } else { nanos / calls };
        let mut state = self.state.lock();
        let name_arc = state.intern_static_name(name);
        state.record_internal(
            category,
            Arc::clone(scope),
            name_arc,
            nanos,
            calls,
            max_call,
            code_location,
            fix_hint,
        );
    }

    /// Flushes a stack-local per-type batch (entities, block entities,
    /// scheduled ticks, block events) under a single lock acquisition.
    pub fn record_batch(
        &self,
        category: MsptCategory,
        scope: &Arc<str>,
        prefix: &'static str,
        code_location: &'static str,
        fix_hint: &'static str,
        batch: &FxHashMap<&'static str, BatchAccum>,
    ) {
        if !self.is_enabled() || batch.is_empty() {
            return;
        }
        let mut state = self.state.lock();
        for (&item_name, accum) in batch {
            if accum.calls == 0 {
                continue;
            }
            let full_name = state.intern_prefixed_name(prefix, item_name);
            state.record_internal(
                category,
                Arc::clone(scope),
                full_name,
                accum.total_nanos,
                accum.calls,
                accum.max_call_nanos,
                code_location,
                fix_hint,
            );
        }
    }

    /// Records a custom owned process name (primarily for tests or dynamic scopes).
    #[expect(
        clippy::too_many_arguments,
        reason = "dynamic span helper mirrors record_span with owned name"
    )]
    pub fn record_dynamic_span(
        &self,
        category: MsptCategory,
        scope: &str,
        name: &str,
        duration: Duration,
        calls: u64,
        code_location: &'static str,
        fix_hint: &'static str,
    ) {
        if !self.is_enabled() || calls == 0 {
            return;
        }
        let nanos = duration_to_u64_nanos(duration);
        let max_call = if calls <= 1 { nanos } else { nanos / calls };
        let mut state = self.state.lock();
        let scope_arc = state.intern_scope(scope);
        let name_arc: Arc<str> = Arc::from(name);
        state.record_internal(
            category,
            scope_arc,
            name_arc,
            nanos,
            calls,
            max_call,
            code_location,
            fix_hint,
        );
    }

    /// Captures a ranked snapshot of up to `limit` processes.
    #[must_use]
    pub fn snapshot(&self, sort_by: MsptSortBy, limit: usize) -> MsptReportSnapshot {
        let enabled = self.is_enabled();
        let state = self.state.lock();
        let sampled_ticks = state.sampled_ticks;
        let divisor_ticks = sampled_ticks.max(1) as f64;
        let uptime_secs = state.started_at.elapsed().as_secs_f64();

        let rolling = RollingTickMetrics::from_state(&state);
        let (avg_tick_ms, median_tick_ms) = (rolling.avg_ms, rolling.median_ms);
        let (p95_tick_ms, p99_tick_ms) = (rolling.p95_ms, rolling.p99_ms);
        let estimated_tps = rolling.estimated_tps;
        let max_tick_ms = state.max_tick_nanos as f64 / NANOS_PER_MS;
        let steady = SteadyTickMetrics::from_state(&state);
        let overall_avg_tick_ms = if sampled_ticks > 0 {
            (state.total_tick_nanos as f64 / divisor_ticks) / NANOS_PER_MS
        } else {
            avg_tick_ms
        };

        let mut entries = Vec::with_capacity(state.entries.len());
        let mut scratch = Vec::with_capacity(ROLLING_WINDOW_TICKS);

        for (key, entry) in &state.entries {
            let total_ms = entry.total_nanos as f64 / NANOS_PER_MS;

            scratch.clear();
            scratch.extend(entry.recent_tick_nanos.iter().copied());
            let (rolling_avg_ms, p95_ms) = if scratch.is_empty() {
                (0.0, 0.0)
            } else {
                let sum: u64 = scratch.iter().copied().sum();
                let ravg = (sum as f64 / scratch.len() as f64) / NANOS_PER_MS;
                scratch.sort_unstable();
                (ravg, percentile_ms(&scratch, 95))
            };

            // `avg` stays an average over every sampled tick, so a row's share of
            // the tick is honest; whether the row is still live is a separate
            // question answered by `idle_ticks`/`is_stale` below.
            let avg_ms_per_tick = total_ms / divisor_ticks;

            let share_percent = if overall_avg_tick_ms > 0.0 {
                (avg_ms_per_tick / overall_avg_tick_ms) * 100.0
            } else {
                0.0
            };

            entries.push(MsptProcessStats {
                rank: 0,
                category: key.category,
                scope: key.scope.to_string(),
                name: key.name.to_string(),
                avg_ms_per_tick,
                rolling_avg_ms,
                p95_ms,
                max_tick_ms: entry.max_tick_nanos as f64 / NANOS_PER_MS,
                max_call_ms: entry.max_call_nanos as f64 / NANOS_PER_MS,
                share_percent,
                avg_calls_per_tick: entry.total_calls as f64 / divisor_ticks,
                total_calls: entry.total_calls,
                total_ms,
                active_ticks: entry.active_ticks,
                idle_ticks: sampled_ticks.saturating_sub(entry.last_active_tick),
                code_location: entry.code_location,
                fix_hint: entry.fix_hint,
            });
        }

        let total_tracked_processes = entries.len();
        entries.sort_by(|a, b| compare_entries(a, b, sort_by));
        let capped = limit.min(MAX_TOP_ENTRIES);
        entries.truncate(capped);
        for (idx, row) in entries.iter_mut().enumerate() {
            row.rank = idx + 1;
        }

        MsptReportSnapshot {
            enabled,
            sort_by,
            sampled_ticks,
            overloaded_ticks: state.overloaded_ticks,
            uptime_secs,
            avg_tick_ms,
            overall_avg_tick_ms,
            median_tick_ms,
            p95_tick_ms,
            p99_tick_ms,
            max_tick_ms,
            estimated_tps,
            total_tracked_processes,
            active_ticks: state.active_ticks,
            steady_avg_tick_ms: steady.avg_ms,
            steady_median_tick_ms: steady.median_ms,
            steady_p95_tick_ms: steady.p95_ms,
            steady_p99_tick_ms: steady.p99_ms,
            steady_sample_ticks: steady.sample_ticks,
            steady_max_tick_ms: steady.max_ms,
            steady_spike_ticks: steady.spike_ticks,
            steady_spike_ratio: steady.spike_ratio,
            entries,
        }
    }

    /// Formats a comprehensive diagnostic report bounded to fit inside a
    /// Minecraft `ClickEvent::CopyToClipboard` payload (`<= 28_000` bytes).
    #[must_use]
    pub fn format_clipboard_report(
        &self,
        sort_by: MsptSortBy,
        server_context: Option<&MsptServerContext>,
    ) -> String {
        let snapshot = self.snapshot(sort_by, MAX_TOP_ENTRIES);
        format_report_text(&snapshot, server_context, Some(MAX_CLIPBOARD_REPORT_BYTES))
    }

    /// Formats an unbounded full diagnostic report for CI logs, files, and
    /// server console dumps.
    #[must_use]
    pub fn format_full_report(
        &self,
        sort_by: MsptSortBy,
        server_context: Option<&MsptServerContext>,
    ) -> String {
        let snapshot = self.snapshot(sort_by, MAX_TOP_ENTRIES);
        format_report_text(&snapshot, server_context, None)
    }
}

/// Rolling-window tick metrics over the last `ROLLING_WINDOW_TICKS` samples.
struct RollingTickMetrics {
    avg_ms: f64,
    median_ms: f64,
    p95_ms: f64,
    p99_ms: f64,
    estimated_tps: f64,
}

impl RollingTickMetrics {
    fn from_state(state: &ProfilerState) -> Self {
        let mut samples: Vec<u64> = state.recent_tick_nanos.iter().copied().collect();
        if samples.is_empty() {
            return Self {
                avg_ms: 0.0,
                median_ms: 0.0,
                p95_ms: 0.0,
                p99_ms: 0.0,
                estimated_tps: 20.0,
            };
        }
        let sum: u64 = samples.iter().copied().sum();
        let avg_ms = (sum as f64 / samples.len() as f64) / NANOS_PER_MS;
        // Spark-style TPS: a tick that finished early still counts as a full
        // 50 ms slot, so the estimate never reads above 20.
        let target_nanos = (TARGET_TICK_MS * NANOS_PER_MS) as u64;
        let effective_sum_nanos: u128 = samples
            .iter()
            .copied()
            .map(|ns| u128::from(ns.max(target_nanos)))
            .sum();
        let effective_secs = effective_sum_nanos as f64 / 1_000_000_000.0;
        let estimated_tps = (samples.len() as f64 / effective_secs).min(20.0);
        samples.sort_unstable();
        Self {
            avg_ms,
            median_ms: percentile_ms(&samples, 50),
            p95_ms: percentile_ms(&samples, 95),
            p99_ms: percentile_ms(&samples, 99),
            estimated_tps,
        }
    }
}

/// Simulated-tick MSPT summary: the cost of a tick that actually simulated.
///
/// This is the only number that answers "what does a tick cost while somebody is
/// playing". The ambient server loop keeps ticking at 20 TPS on an empty world,
/// so a since-reset average over every tick collapses towards the idle fast-path
/// cost as soon as the player logs off, and springs back the moment somebody
/// joins. Reporting both is what stops "0.10 ms" and "0.63 ms" from being read
/// as two different builds.
struct SteadyTickMetrics {
    avg_ms: Option<f64>,
    median_ms: Option<f64>,
    p95_ms: Option<f64>,
    p99_ms: Option<f64>,
    max_ms: Option<f64>,
    spike_ticks: u64,
    spike_ratio: f64,
    /// Simulated ticks behind the percentiles, so a reading is never mistaken
    /// for a settled distribution when only a handful of ticks exist.
    sample_ticks: u64,
}

/// A simulated tick counts as a spike above this multiple of the simulated average.
const SPIKE_AVG_MULTIPLE: f64 = 2.0;

impl SteadyTickMetrics {
    fn from_state(state: &ProfilerState) -> Self {
        if state.active_ticks == 0 {
            return Self {
                avg_ms: None,
                median_ms: None,
                p95_ms: None,
                p99_ms: None,
                max_ms: None,
                spike_ticks: 0,
                spike_ratio: 1.0,
                sample_ticks: 0,
            };
        }
        // The floor divisor keeps the first few simulated ticks from claiming to
        // be a steady state; they still carry cold caches and chunk generation.
        let divisor = state.active_ticks.max(STEADY_STATE_MIN_DIVISOR_TICKS) as f64;
        // Percentiles come from the deeper simulated-only window, so they keep
        // describing real gameplay when most ticks in the short window were idle.
        let mut samples: Vec<u64> = state.steady_tick_nanos.iter().copied().collect();
        let (median_ms, p95_ms, p99_ms) = if samples.is_empty() {
            (None, None, None)
        } else {
            samples.sort_unstable();
            (
                Some(percentile_ms(&samples, 50)),
                Some(percentile_ms(&samples, 95)),
                Some(percentile_ms(&samples, 99)),
            )
        };
        let avg_nanos = state.active_tick_nanos as f64 / divisor;
        let max_nanos = state.max_active_tick_nanos as f64;
        // Counting spikes over the same rolling window the percentiles use keeps
        // the three numbers describing one population instead of three eras.
        let spike_threshold = avg_nanos * SPIKE_AVG_MULTIPLE;
        let spike_ticks = state
            .recent_active_tick_nanos
            .iter()
            .filter(|&&nanos| nanos as f64 > spike_threshold)
            .count() as u64;
        Self {
            avg_ms: Some(avg_nanos / NANOS_PER_MS),
            median_ms,
            p95_ms,
            p99_ms,
            max_ms: Some(max_nanos / NANOS_PER_MS),
            spike_ticks,
            spike_ratio: if avg_nanos > 0.0 {
                max_nanos / avg_nanos
            } else {
                1.0
            },
            sample_ticks: state.steady_tick_nanos.len() as u64,
        }
    }
}

fn compare_entries(a: &MsptProcessStats, b: &MsptProcessStats, sort_by: MsptSortBy) -> CmpOrdering {
    // Rows that stopped running sink below every live row, whatever the metric:
    // they cannot be the current bottleneck.
    let staleness = a.is_stale().cmp(&b.is_stale());
    if staleness != CmpOrdering::Equal {
        return staleness;
    }
    let primary = match sort_by {
        MsptSortBy::Avg => b.avg_ms_per_tick.total_cmp(&a.avg_ms_per_tick),
        MsptSortBy::Max => b.max_tick_ms.total_cmp(&a.max_tick_ms),
        MsptSortBy::P95 => b.p95_ms.total_cmp(&a.p95_ms),
        MsptSortBy::Total => b.total_ms.total_cmp(&a.total_ms),
        MsptSortBy::Calls => b.avg_calls_per_tick.total_cmp(&a.avg_calls_per_tick),
    };
    primary
        .then_with(|| b.total_ms.total_cmp(&a.total_ms))
        .then_with(|| a.scope.cmp(&b.scope))
        .then_with(|| a.name.cmp(&b.name))
}

fn percentile_ms(sorted_nanos: &[u64], pct: usize) -> f64 {
    if sorted_nanos.is_empty() {
        return 0.0;
    }
    let idx = ((sorted_nanos.len().saturating_sub(1)) * pct) / 100;
    sorted_nanos[idx] as f64 / NANOS_PER_MS
}

fn duration_to_u64_nanos(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}

/// Formats a complete, self-contained MSPT diagnostic report suitable for
/// copying straight into an issue or optimization session.
#[must_use]
pub fn format_report_text(
    snapshot: &MsptReportSnapshot,
    server_context: Option<&MsptServerContext>,
    max_bytes: Option<usize>,
) -> String {
    let mut out = String::with_capacity(8192);
    append_report_header(&mut out, snapshot, server_context);
    append_findings_section(&mut out, snapshot);
    append_table_and_hints(&mut out, snapshot, max_bytes);
    out
}

fn append_report_header(
    out: &mut String,
    snapshot: &MsptReportSnapshot,
    server_context: Option<&MsptServerContext>,
) {
    let _ = writeln!(out, "=== SteelMC MSPT Diagnostic Report (TOP-100) ===");
    let _ = writeln!(
        out,
        "status={} sort={} ticks={} overloaded_gt_50ms={} uptime_s={:.1} tracked_processes={}",
        if snapshot.enabled { "ON" } else { "OFF" },
        snapshot.sort_by.as_str(),
        snapshot.sampled_ticks,
        snapshot.overloaded_ticks,
        snapshot.uptime_secs,
        snapshot.total_tracked_processes,
    );
    let _ = writeln!(
        out,
        "tick_ms: avg={:.3} p50={:.3} p95={:.3} p99={:.3} max={:.3} est_tps={:.2}",
        snapshot.avg_tick_ms,
        snapshot.median_tick_ms,
        snapshot.p95_tick_ms,
        snapshot.p99_tick_ms,
        snapshot.max_tick_ms,
        snapshot.estimated_tps,
    );

    let _ = writeln!(
        out,
        "tick_ms_since_reset: avg={:.3} (tick_ms avg and percentiles use last {} ticks; process shares use since-reset avg)",
        snapshot.overall_avg_tick_ms, ROLLING_WINDOW_TICKS,
    );

    // "MSPT went from 0.10 to 0.63" is almost never a regression: an idle server
    // keeps ticking at 20 TPS, so the since-reset average drifts towards the idle
    // fast path (tens of microseconds) whenever nobody is playing, and the
    // rolling window swings back to the real cost the moment a player logs in.
    // Printing the simulated-tick view next to it makes the two impossible to
    // confuse, and states how much of the window was actually simulated.
    match snapshot.steady_avg_tick_ms {
        Some(steady_avg) => {
            let idle_ticks = snapshot.sampled_ticks.saturating_sub(snapshot.active_ticks);
            let active_share = if snapshot.sampled_ticks > 0 {
                snapshot.active_ticks as f64 * 100.0 / snapshot.sampled_ticks as f64
            } else {
                0.0
            };
            let _ = writeln!(
                out,
                "tick_ms_simulated: avg={:.3} p50={:.3} p95={:.3} p99={:.3} max={:.3} window={} simulated_ticks={} idle_ticks={} simulated_share={:.1}% (cost of a tick that actually simulated; idle ticks are excluded)",
                steady_avg,
                snapshot.steady_median_tick_ms.unwrap_or(steady_avg),
                snapshot.steady_p95_tick_ms.unwrap_or(steady_avg),
                snapshot.steady_p99_tick_ms.unwrap_or(steady_avg),
                snapshot.steady_max_tick_ms.unwrap_or(steady_avg),
                snapshot.steady_sample_ticks,
                snapshot.active_ticks,
                idle_ticks,
                active_share,
            );
            let spike_share = if snapshot.active_ticks > 0 {
                snapshot.steady_spike_ticks as f64 * 100.0 / snapshot.active_ticks as f64
            } else {
                0.0
            };
            let _ = writeln!(
                out,
                "tick_spikes: {} of {} simulated ticks exceeded {SPIKE_AVG_MULTIPLE:.0}x the simulated average ({:.1}%), worst was {:.2}x the average",
                snapshot.steady_spike_ticks,
                snapshot.active_ticks,
                spike_share,
                snapshot.steady_spike_ratio,
            );
            if active_share < 50.0 {
                let _ = writeln!(
                    out,
                    "note: only {active_share:.1}% of ticks simulated anything, so tick_ms and tick_ms_since_reset describe an idle server; compare tick_ms_simulated between runs instead",
                );
            }
        }
        None => {
            let _ = writeln!(
                out,
                "tick_ms_simulated: unavailable (no simulated tick recorded since reset)",
            );
        }
    }

    if let Some(ctx) = server_context {
        let _ = writeln!(
            out,
            "server: online_players={} overloaded={} overload_streak={}",
            ctx.online_players, ctx.is_overloaded, ctx.overload_ticks,
        );
        for (world_key, chunks, entities, players) in &ctx.worlds {
            let _ = writeln!(
                out,
                "  world={world_key} chunks={chunks} ticking_entities={entities} players={players}",
            );
        }
    }
}

fn append_findings_section(out: &mut String, snapshot: &MsptReportSnapshot) {
    let mut findings = Vec::new();
    for row in &snapshot.entries {
        if is_aggregate_rollup(row) {
            continue;
        }
        // A process that stopped running is history, not a bottleneck. Primed
        // TNT used to keep its 283 ms spike at the top of the report forever
        // after the blast, which read as "the TNT still eats MSPT".
        if row.is_stale() {
            continue;
        }
        if row.avg_ms_per_tick >= 2.0 {
            // Report the cost per simulated tick next to the amortized average.
            // `cost` is what the process really costs while the server is doing
            // work; `avg` divides it over idle ticks too and therefore shrinks
            // every time the player stands still doing nothing.
            let per_simulated_tick = if snapshot.active_ticks > 0 {
                row.total_ms / snapshot.active_ticks as f64
            } else {
                0.0
            };
            findings.push(format!(
                "HOT_AVG #{}: [{}] {}::{} per_simulated_tick={:.3}ms ({} calls/t) avg={:.3}ms/t ({:.1}%) p95={:.3}ms max={:.3}ms calls/t={:.1} @ {} -> {}",
                row.rank,
                row.category.tag(),
                row.scope,
                row.name,
                per_simulated_tick,
                if snapshot.active_ticks > 0 {
                    (row.total_calls as f64 / snapshot.active_ticks as f64).round()
                } else {
                    0.0
                },
                row.avg_ms_per_tick,
                row.share_percent,
                row.p95_ms,
                row.max_tick_ms,
                row.avg_calls_per_tick,
                row.code_location,
                row.fix_hint,
            ));
        } else if row.max_tick_ms >= 15.0 {
            findings.push(format!(
                "SPIKE #{}: [{}] {}::{} max={:.3}ms avg={:.3}ms/t p95={:.3}ms @ {} -> {}",
                row.rank,
                row.category.tag(),
                row.scope,
                row.name,
                row.max_tick_ms,
                row.avg_ms_per_tick,
                row.p95_ms,
                row.code_location,
                row.fix_hint,
            ));
        }
        if findings.len() >= 15 {
            break;
        }
    }

    if !findings.is_empty() {
        let _ = writeln!(out, "\n--- Detected MSPT Bottlenecks & Spikes ---");
        for line in &findings {
            let _ = writeln!(out, "{line}");
        }
    }
}

fn append_table_and_hints(
    out: &mut String,
    snapshot: &MsptReportSnapshot,
    max_bytes: Option<usize>,
) {
    let _ = writeln!(
        out,
        "\n--- TOP-{} Processes (sorted by {}) ---",
        snapshot.entries.len(),
        snapshot.sort_by.as_str()
    );
    let _ = writeln!(
        out,
        "rank | cat | scope | process | avg_ms/t | p95_ms | max_ms | max_call_ms | share% | calls/t | ticks | total_ms | code_location"
    );

    let reserve_tail = 120usize;
    let mut truncated_rows = 0usize;
    for row in &snapshot.entries {
        let name = if row.is_stale() {
            format!("{} (idle {}t)", row.name, row.idle_ticks)
        } else {
            row.name.clone()
        };
        let line = format!(
            "#{:<3} | {} | {} | {} | {:.4} | {:.4} | {:.4} | {:.4} | {:.1}% | {:.1} | {} | {:.2} | {}\n",
            row.rank,
            row.category.tag(),
            row.scope,
            name,
            row.avg_ms_per_tick,
            row.p95_ms,
            row.max_tick_ms,
            row.max_call_ms,
            row.share_percent,
            row.avg_calls_per_tick,
            row.active_ticks,
            row.total_ms,
            row.code_location,
        );
        if let Some(cap) = max_bytes
            && out.len() + line.len() + reserve_tail > cap
        {
            truncated_rows += 1;
            continue;
        }
        out.push_str(&line);
    }

    if truncated_rows > 0 {
        let _ = writeln!(
            out,
            "... ({truncated_rows} lower-ranked rows omitted to stay within Minecraft clipboard limit)"
        );
    }

    let mut seen_locations = Vec::new();
    let mut hints_block = String::new();
    for row in &snapshot.entries {
        if seen_locations.len() >= 12 {
            break;
        }
        if seen_locations.contains(&row.code_location) {
            continue;
        }
        seen_locations.push(row.code_location);
        let _ = writeln!(hints_block, "- {}: {}", row.code_location, row.fix_hint);
    }
    if !hints_block.is_empty() {
        let header = "\n--- Code Hotspots & Fix Hints ---\n";
        let fits = max_bytes.is_none_or(|cap| out.len() + header.len() + hints_block.len() <= cap);
        if fits {
            out.push_str(header);
            out.push_str(&hints_block);
        }
    }
}

/// Identifies top-level rollups so automatic bottleneck detection prioritizes
/// leaf subsystems instead of flagging only `worlds_tick_total`.
fn is_aggregate_rollup(row: &MsptProcessStats) -> bool {
    matches!(
        row.name.as_str(),
        "server.worlds_tick_total"
            | "world.tick_total"
            | "world.chunk_map_total"
            | "world.entities_total"
            | "world.block_entities_total"
            | "world.entity_tracker_total"
            | "chunk.exec_scheduled_blocks_total"
            | "chunk.exec_scheduled_fluids_total"
    )
}
