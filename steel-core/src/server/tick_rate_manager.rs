use std::time::Instant;
use steel_utils::TICKS_PER_SECOND;

/// Number of tick samples to keep for the vanilla 5-second window (`/tick query`).
const TICK_STATS_SPAN: usize = 100;

/// Number of tick samples for the 10-second MSPT window at 20 TPS.
const MSPT_WINDOW_10S_TICKS: usize = 200;

/// Number of tick samples for the 1-minute MSPT window at 20 TPS.
const MSPT_WINDOW_1M_TICKS: usize = 1_200;

/// Nanoseconds per millisecond.
const NANOS_PER_MS: f64 = 1_000_000.0;

/// Nanoseconds per second as `f64`.
const NANOS_PER_SEC: f64 = 1_000_000_000.0;

/// Nanoseconds per second as `u64`.
const NANOS_PER_SEC_U64: u64 = 1_000_000_000;

/// Milliseconds per second.
const MS_PER_SEC: f64 = 1000.0;

/// Smoothing factor for exponential moving average (matches vanilla's 0.8).
const TICK_TIME_SMOOTHING: f32 = 0.8;

/// Minimum wall-clock interval before updating 1m/5m/15m TPS averages.
const TPS_SAMPLE_INTERVAL_SECS: f64 = 1.0;

/// Time constant in seconds for the 1-minute TPS exponential moving average.
const TPS_WINDOW_1M_SECS: f64 = 60.0;

/// Time constant in seconds for the 5-minute TPS exponential moving average.
const TPS_WINDOW_5M_SECS: f64 = 300.0;

/// Time constant in seconds for the 15-minute TPS exponential moving average.
const TPS_WINDOW_15M_SECS: f64 = 900.0;

/// Report data returned when a sprint finishes.
#[derive(Debug, Clone)]
pub struct SprintReport {
    /// Ticks per second achieved during the sprint.
    pub ticks_per_second: i32,
    /// Milliseconds per tick during the sprint.
    pub ms_per_tick: f64,
}

/// Summary statistics for a rolling MSPT sample window.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct MsptWindowStats {
    /// Number of recorded ticks included in this window.
    pub sample_count: usize,
    /// Minimum tick duration in milliseconds.
    pub min_ms: f64,
    /// Arithmetic mean tick duration in milliseconds.
    pub avg_ms: f64,
    /// Median (P50) tick duration in milliseconds.
    pub median_ms: f64,
    /// 95th percentile tick duration in milliseconds.
    pub p95_ms: f64,
    /// 99th percentile tick duration in milliseconds.
    pub p99_ms: f64,
    /// Maximum tick duration in milliseconds.
    pub max_ms: f64,
}

/// Snapshot of real wall-clock TPS across standard rolling windows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TpsSnapshot {
    /// Current TPS over the recent 5-second rolling tick window, capped at `target_tick_rate`.
    pub current_tps: f64,
    /// Exponentially smoothed 1-minute TPS, capped at `target_tick_rate`.
    pub tps_1m: f64,
    /// Exponentially smoothed 5-minute TPS, capped at `target_tick_rate`.
    pub tps_5m: f64,
    /// Exponentially smoothed 15-minute TPS, capped at `target_tick_rate`.
    pub tps_15m: f64,
    /// Configured target tick rate (default `20.0`).
    pub target_tick_rate: f32,
}

/// Complete MSPT and TPS snapshot backing `/mspt` and telemetry views.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MsptSnapshot {
    /// Duration of the most recently completed tick in milliseconds.
    pub last_ms: f64,
    /// Vanilla-style exponentially smoothed MSPT (80/20 EMA).
    pub smoothed_ms: f64,
    /// Target milliseconds per tick (`1000.0 / target_tick_rate`, normally `50.0`).
    pub target_ms: f64,
    /// Statistics over the last 100 ticks (~5 seconds at 20 TPS).
    pub window_5s: MsptWindowStats,
    /// Statistics over the last 200 ticks (~10 seconds at 20 TPS).
    pub window_10s: MsptWindowStats,
    /// Statistics over the last 1200 ticks (~1 minute at 20 TPS).
    pub window_1m: MsptWindowStats,
    /// Wall-clock TPS snapshot across 5s / 1m / 5m / 15m windows.
    pub tps: TpsSnapshot,
    /// Total number of completed ticks recorded since startup.
    pub recorded_ticks: u64,
    /// Whether game elements are currently frozen (`/tick freeze`).
    pub is_frozen: bool,
    /// Whether the server is currently sprinting (`/tick sprint`).
    pub is_sprinting: bool,
}

/// Manages the server tick rate, including freezing, stepping, and sprinting.
pub struct TickRateManager {
    /// The current tick rate in ticks per second.
    pub tick_rate: f32,
    /// The number of nanoseconds per tick based on the tick rate.
    pub nanoseconds_per_tick: u64,
    /// The current server tick count, including ticks where game elements are frozen.
    pub tick_count: u64,
    /// Whether the server is currently frozen.
    is_frozen: bool,
    /// The number of ticks to run while frozen (stepping).
    frozen_ticks_to_run: i32,
    /// Whether game elements should run this tick.
    run_game_elements: bool,

    // Sprinting
    /// The number of ticks remaining to sprint.
    remaining_sprint_ticks: i64,
    /// The total number of ticks scheduled for the current sprint.
    scheduled_current_sprint_ticks: i64,
    /// The start time of the current sprint tick.
    sprint_tick_start_time: Option<Instant>,
    /// The total time spent sprinting in nanoseconds.
    sprint_time_spent: i64,
    /// Whether the server was frozen before sprinting started.
    previous_is_frozen: bool,

    // Tick time tracking (vanilla-style + 1m history + wall-clock TPS)
    /// Rolling buffer of the last 100 tick work durations in nanoseconds.
    tick_times_nanos: [u64; TICK_STATS_SPAN],
    /// Aggregated sum of `tick_times_nanos` for O(1) average MSPT calculation.
    aggregated_tick_times_nanos: u64,
    /// Rolling buffer of the last 100 wall-clock intervals between ticks in nanoseconds.
    tick_intervals_nanos: [u64; TICK_STATS_SPAN],
    /// Aggregated sum of `tick_intervals_nanos` for O(1) 5-second TPS calculation.
    aggregated_tick_intervals_nanos: u64,
    /// Exact number of completed ticks recorded via `record_tick_time*`.
    recorded_ticks: u64,
    /// Duration of the last completed tick in nanoseconds.
    last_tick_time_nanos: u64,
    /// Exponentially smoothed tick time in milliseconds.
    smoothed_tick_time_ms: f32,
    /// Ring buffer of up to the last 1200 tick work durations (~1 minute at 20 TPS).
    tick_history_nanos: Vec<u64>,
    /// Next overwrite index in `tick_history_nanos` once it reaches capacity.
    tick_history_write_idx: usize,
    /// Completion timestamp of the previous tick for wall-clock TPS measurement.
    last_tick_instant: Option<Instant>,
    /// Start timestamp of the current 1-second TPS sampling interval.
    tps_sample_start: Option<Instant>,
    /// Ticks completed since `tps_sample_start` (or since the last virtual sample flush).
    tps_sample_ticks: u64,
    /// Accumulated synthetic elapsed time for `record_tick_time` callers without an `Instant`.
    virtual_tps_elapsed_nanos: u64,
    /// 1-minute exponentially smoothed TPS.
    tps_1m: f64,
    /// 5-minute exponentially smoothed TPS.
    tps_5m: f64,
    /// 15-minute exponentially smoothed TPS.
    tps_15m: f64,
}

impl TickRateManager {
    /// Creates a new `TickRateManager` with the default tick rate (20.0 TPS).
    #[must_use]
    pub const fn new() -> Self {
        Self {
            tick_rate: TICKS_PER_SECOND as f32,
            nanoseconds_per_tick: (NANOS_PER_SEC / TICKS_PER_SECOND as f64) as u64,
            tick_count: 0,
            is_frozen: false,
            frozen_ticks_to_run: 0,
            run_game_elements: true,
            remaining_sprint_ticks: 0,
            scheduled_current_sprint_ticks: 0,
            sprint_tick_start_time: None,
            sprint_time_spent: 0,
            previous_is_frozen: false,
            tick_times_nanos: [0; TICK_STATS_SPAN],
            aggregated_tick_times_nanos: 0,
            tick_intervals_nanos: [0; TICK_STATS_SPAN],
            aggregated_tick_intervals_nanos: 0,
            recorded_ticks: 0,
            last_tick_time_nanos: 0,
            smoothed_tick_time_ms: 0.0,
            tick_history_nanos: Vec::new(),
            tick_history_write_idx: 0,
            last_tick_instant: None,
            tps_sample_start: None,
            tps_sample_ticks: 0,
            virtual_tps_elapsed_nanos: 0,
            tps_1m: TICKS_PER_SECOND as f64,
            tps_5m: TICKS_PER_SECOND as f64,
            tps_15m: TICKS_PER_SECOND as f64,
        }
    }

    /// Sets the tick rate.
    pub fn set_tick_rate(&mut self, rate: f32) {
        self.tick_rate = rate.max(1.0);
        let rate_f64 = f64::from(self.tick_rate);
        self.nanoseconds_per_tick = (NANOS_PER_SEC / rate_f64) as u64;
        if self.recorded_ticks == 0 {
            self.tps_1m = rate_f64;
            self.tps_5m = rate_f64;
            self.tps_15m = rate_f64;
        }
    }

    /// Returns the tick rate.
    #[must_use]
    pub const fn tick_rate(&self) -> f32 {
        self.tick_rate
    }

    /// Returns milliseconds per tick based on the current tick rate.
    #[must_use]
    pub const fn milliseconds_per_tick(&self) -> f32 {
        self.nanoseconds_per_tick as f32 / NANOS_PER_MS as f32
    }

    /// Sets the frozen state of the server.
    pub const fn set_frozen(&mut self, frozen: bool) {
        self.is_frozen = frozen;
    }

    /// Returns whether the server is frozen.
    #[must_use]
    pub const fn is_frozen(&self) -> bool {
        self.is_frozen
    }

    /// Returns whether the server is currently stepping forward.
    #[must_use]
    pub const fn is_stepping_forward(&self) -> bool {
        self.frozen_ticks_to_run > 0
    }

    /// Returns the number of frozen ticks to run.
    #[must_use]
    pub const fn frozen_ticks_to_run(&self) -> i32 {
        self.frozen_ticks_to_run
    }

    /// Returns whether game elements should run this tick.
    #[must_use]
    pub const fn runs_normally(&self) -> bool {
        self.run_game_elements
    }

    /// Updates the state for the current tick.
    /// Call this at the start of each server tick.
    pub const fn tick(&mut self) {
        self.run_game_elements = !self.is_frozen || self.frozen_ticks_to_run > 0;
        if self.frozen_ticks_to_run > 0 {
            self.frozen_ticks_to_run -= 1;
        }
    }

    /// Increments the server tick count.
    pub const fn increment_tick_count(&mut self) {
        self.tick_count += 1;
    }

    // Stepping logic (for /tick step)

    /// Steps the game forward by the given number of ticks if paused.
    /// Returns true if stepping was started, false if the game is not frozen.
    pub const fn step_game_if_paused(&mut self, ticks: i32) -> bool {
        if !self.is_frozen {
            return false;
        }
        self.frozen_ticks_to_run = ticks;
        true
    }

    /// Stops the current step operation.
    /// Returns true if stepping was stopped, false if not stepping.
    pub const fn stop_stepping(&mut self) -> bool {
        if self.frozen_ticks_to_run > 0 {
            self.frozen_ticks_to_run = 0;
            true
        } else {
            false
        }
    }

    // Sprinting logic

    /// Returns whether the server is currently sprinting.
    #[must_use]
    pub const fn is_sprinting(&self) -> bool {
        self.scheduled_current_sprint_ticks > 0
    }

    /// Requests the game to sprint for a given number of ticks.
    /// Returns true if an existing sprint was interrupted.
    pub fn request_game_to_sprint(&mut self, ticks: i32) -> bool {
        let interrupted = self.remaining_sprint_ticks > 0;
        self.sprint_time_spent = 0;
        self.scheduled_current_sprint_ticks = i64::from(ticks);
        self.remaining_sprint_ticks = i64::from(ticks);
        self.previous_is_frozen = self.is_frozen;
        self.set_frozen(false);
        interrupted
    }

    /// Stops the current sprint.
    /// Returns the sprint report if a sprint was stopped, None otherwise.
    pub fn stop_sprinting(&mut self) -> Option<SprintReport> {
        if self.remaining_sprint_ticks > 0 {
            Some(self.finish_tick_sprint())
        } else {
            None
        }
    }

    /// Checks if the server should sprint this tick.
    /// Returns Some(report) when the sprint finishes, None otherwise.
    /// The bool indicates whether we should sprint (skip sleep).
    pub fn check_should_sprint_this_tick(&mut self) -> (bool, Option<SprintReport>) {
        if !self.run_game_elements {
            return (false, None);
        }
        if self.remaining_sprint_ticks > 0 {
            self.sprint_tick_start_time = Some(Instant::now());
            self.remaining_sprint_ticks -= 1;
            (true, None)
        } else if self.scheduled_current_sprint_ticks > 0 {
            // Sprint just finished
            (false, Some(self.finish_tick_sprint()))
        } else {
            (false, None)
        }
    }

    /// Ends the work for the current tick sprint.
    /// Call this at the end of each tick during a sprint.
    pub fn end_tick_work(&mut self) {
        if let Some(start) = self.sprint_tick_start_time.take() {
            self.sprint_time_spent += start.elapsed().as_nanos() as i64;
        }
    }

    /// Finishes the current tick sprint and returns the sprint report.
    fn finish_tick_sprint(&mut self) -> SprintReport {
        let completed_ticks = self.scheduled_current_sprint_ticks - self.remaining_sprint_ticks;
        let time_spent_ms = (self.sprint_time_spent.max(1) as f64) / NANOS_PER_MS;

        let ticks_per_second = (MS_PER_SEC * completed_ticks as f64 / time_spent_ms) as i32;
        let ms_per_tick = if completed_ticks == 0 {
            f64::from(self.milliseconds_per_tick())
        } else {
            time_spent_ms / completed_ticks as f64
        };

        self.scheduled_current_sprint_ticks = 0;
        self.sprint_time_spent = 0;
        self.remaining_sprint_ticks = 0;
        self.set_frozen(self.previous_is_frozen);

        SprintReport {
            ticks_per_second,
            ms_per_tick,
        }
    }

    // Tick time tracking methods (vanilla-style + wall-clock TPS)

    /// Records the duration of a tick in nanoseconds without an explicit
    /// completion timestamp.
    ///
    /// Uses `max(tick_time_nanos, nanoseconds_per_tick)` as the effective tick
    /// interval so TPS stays accurate even in synthetic tests without real
    /// sleeps. Prefer [`Self::record_tick_time_at`] from the live tick loop.
    pub fn record_tick_time(&mut self, tick_time_nanos: u64) {
        let effective_interval = tick_time_nanos.max(self.nanoseconds_per_tick).max(1);
        self.record_tick_sample(tick_time_nanos, effective_interval);

        self.tps_sample_ticks = self.tps_sample_ticks.saturating_add(1);
        self.virtual_tps_elapsed_nanos = self
            .virtual_tps_elapsed_nanos
            .saturating_add(effective_interval);
        if self.virtual_tps_elapsed_nanos >= NANOS_PER_SEC_U64 {
            let elapsed_secs = self.virtual_tps_elapsed_nanos as f64 / NANOS_PER_SEC;
            self.update_tps_averages(self.tps_sample_ticks, elapsed_secs);
            self.tps_sample_ticks = 0;
            self.virtual_tps_elapsed_nanos = 0;
        }
    }

    /// Records the duration of a tick in nanoseconds together with its
    /// completion timestamp.
    ///
    /// MSPT tracks the tick's active work duration (`tick_time_nanos`), while
    /// TPS tracks the true wall-clock interval between completed ticks.
    pub fn record_tick_time_at(&mut self, tick_time_nanos: u64, recorded_at: Instant) {
        let interval_nanos = match self.last_tick_instant {
            Some(prev) => {
                let wall_nanos = recorded_at
                    .saturating_duration_since(prev)
                    .as_nanos()
                    .min(u128::from(u64::MAX)) as u64;
                if wall_nanos == 0 {
                    tick_time_nanos.max(self.nanoseconds_per_tick).max(1)
                } else {
                    wall_nanos.max(tick_time_nanos)
                }
            }
            None => tick_time_nanos.max(self.nanoseconds_per_tick).max(1),
        };
        self.last_tick_instant = Some(recorded_at);
        self.record_tick_sample(tick_time_nanos, interval_nanos);

        if let Some(window_start) = self.tps_sample_start {
            self.tps_sample_ticks = self.tps_sample_ticks.saturating_add(1);
            let elapsed_secs = recorded_at
                .saturating_duration_since(window_start)
                .as_secs_f64();
            if elapsed_secs >= TPS_SAMPLE_INTERVAL_SECS {
                self.update_tps_averages(self.tps_sample_ticks, elapsed_secs);
                self.tps_sample_start = Some(recorded_at);
                self.tps_sample_ticks = 0;
            }
        } else {
            self.tps_sample_start = Some(recorded_at);
            self.tps_sample_ticks = 0;
        }
    }

    fn record_tick_sample(&mut self, tick_time_nanos: u64, interval_nanos: u64) {
        let slot = (self.recorded_ticks as usize) % TICK_STATS_SPAN;

        // Replace the evicted sample in the 100-tick rolling sum so the
        // valid samples always occupy `tick_times_nanos[..get_sample_count()]`.
        self.aggregated_tick_times_nanos = self
            .aggregated_tick_times_nanos
            .saturating_sub(self.tick_times_nanos[slot])
            .saturating_add(tick_time_nanos);
        self.tick_times_nanos[slot] = tick_time_nanos;

        self.aggregated_tick_intervals_nanos = self
            .aggregated_tick_intervals_nanos
            .saturating_sub(self.tick_intervals_nanos[slot])
            .saturating_add(interval_nanos);
        self.tick_intervals_nanos[slot] = interval_nanos;

        self.last_tick_time_nanos = tick_time_nanos;

        if self.tick_history_nanos.len() < MSPT_WINDOW_1M_TICKS {
            if self.tick_history_nanos.is_empty() {
                self.tick_history_nanos.reserve_exact(MSPT_WINDOW_1M_TICKS);
            }
            self.tick_history_nanos.push(tick_time_nanos);
        } else {
            self.tick_history_nanos[self.tick_history_write_idx] = tick_time_nanos;
            self.tick_history_write_idx = (self.tick_history_write_idx + 1) % MSPT_WINDOW_1M_TICKS;
        }

        // Vanilla uses 80/20 exponential smoothing; seed from the first real
        // tick instead of 0.0 so early MSPT readings are not under-reported.
        let tick_time_ms = tick_time_nanos as f32 / NANOS_PER_MS as f32;
        if self.recorded_ticks == 0 {
            self.smoothed_tick_time_ms = tick_time_ms;
        } else {
            self.smoothed_tick_time_ms = self.smoothed_tick_time_ms * TICK_TIME_SMOOTHING
                + tick_time_ms * (1.0 - TICK_TIME_SMOOTHING);
        }

        self.recorded_ticks = self.recorded_ticks.saturating_add(1);
    }

    fn update_tps_averages(&mut self, ticks_in_window: u64, elapsed_secs: f64) {
        if elapsed_secs <= 0.0 || !elapsed_secs.is_finite() {
            return;
        }
        let target = f64::from(self.tick_rate);
        let sample_tps = (ticks_in_window as f64 / elapsed_secs).min(target);
        self.tps_1m = update_ema(self.tps_1m, sample_tps, elapsed_secs, TPS_WINDOW_1M_SECS);
        self.tps_5m = update_ema(self.tps_5m, sample_tps, elapsed_secs, TPS_WINDOW_5M_SECS);
        self.tps_15m = update_ema(self.tps_15m, sample_tps, elapsed_secs, TPS_WINDOW_15M_SECS);
    }

    /// Returns the total number of completed ticks recorded since startup.
    #[must_use]
    pub const fn get_recorded_ticks(&self) -> u64 {
        self.recorded_ticks
    }

    /// Returns the duration of the most recently completed tick in nanoseconds.
    #[must_use]
    pub const fn get_last_tick_time_nanos(&self) -> u64 {
        self.last_tick_time_nanos
    }

    /// Returns the duration of the most recently completed tick in milliseconds.
    #[must_use]
    pub const fn get_last_mspt(&self) -> f32 {
        self.last_tick_time_nanos as f32 / NANOS_PER_MS as f32
    }

    /// Returns the average tick time in nanoseconds over the last 100 recorded ticks.
    #[must_use]
    pub fn get_average_tick_time_nanos(&self) -> u64 {
        let sample_count = self.get_sample_count() as u64;
        if sample_count == 0 {
            return 0;
        }
        self.aggregated_tick_times_nanos / sample_count
    }

    /// Returns the average tick time in milliseconds over the last 100 recorded ticks.
    #[must_use]
    pub fn get_average_mspt(&self) -> f32 {
        self.get_average_tick_time_nanos() as f32 / NANOS_PER_MS as f32
    }

    /// Returns the exponentially smoothed tick time in milliseconds.
    #[must_use]
    pub const fn get_smoothed_mspt(&self) -> f32 {
        self.smoothed_tick_time_ms
    }

    /// Returns the current 5-second TPS as `f64`, capped at the configured tick rate.
    #[must_use]
    fn get_current_tps_f64(&self) -> f64 {
        let sample_count = self.get_sample_count();
        let target = f64::from(self.tick_rate);
        if sample_count == 0 || self.aggregated_tick_intervals_nanos == 0 {
            return target;
        }
        let raw_tps =
            (sample_count as f64 * NANOS_PER_SEC) / self.aggregated_tick_intervals_nanos as f64;
        raw_tps.min(target)
    }

    /// Returns the current TPS (ticks per second) measured over the last 100
    /// completed tick intervals, capped at the configured tick rate (default 20.0).
    #[must_use]
    pub fn get_tps(&self) -> f32 {
        self.get_current_tps_f64() as f32
    }

    /// Returns the current 5s / 1m / 5m / 15m wall-clock TPS snapshot.
    #[must_use]
    pub fn get_tps_snapshot(&self) -> TpsSnapshot {
        let target = f64::from(self.tick_rate);
        TpsSnapshot {
            current_tps: self.get_current_tps_f64(),
            tps_1m: self.tps_1m.min(target),
            tps_5m: self.tps_5m.min(target),
            tps_15m: self.tps_15m.min(target),
            target_tick_rate: self.tick_rate,
        }
    }

    /// Returns a complete MSPT and TPS snapshot across 5s, 10s, and 1m windows.
    #[must_use]
    pub fn mspt_snapshot(&self) -> MsptSnapshot {
        let mut scratch = Vec::with_capacity(self.tick_history_nanos.len());

        MsptSnapshot {
            last_ms: self.last_tick_time_nanos as f64 / NANOS_PER_MS,
            smoothed_ms: f64::from(self.smoothed_tick_time_ms),
            target_ms: self.nanoseconds_per_tick as f64 / NANOS_PER_MS,
            window_5s: self.window_stats_into(TICK_STATS_SPAN, &mut scratch),
            window_10s: self.window_stats_into(MSPT_WINDOW_10S_TICKS, &mut scratch),
            window_1m: self.window_stats_into(MSPT_WINDOW_1M_TICKS, &mut scratch),
            tps: self.get_tps_snapshot(),
            recorded_ticks: self.recorded_ticks,
            is_frozen: self.is_frozen,
            is_sprinting: self.is_sprinting(),
        }
    }

    fn window_stats_into(&self, max_samples: usize, scratch: &mut Vec<u64>) -> MsptWindowStats {
        scratch.clear();
        let history_len = self.tick_history_nanos.len();
        if history_len == 0 || max_samples == 0 {
            return MsptWindowStats::default();
        }
        let count = history_len.min(max_samples);
        if history_len < MSPT_WINDOW_1M_TICKS {
            scratch.extend_from_slice(&self.tick_history_nanos[history_len - count..history_len]);
        } else {
            let start =
                (self.tick_history_write_idx + MSPT_WINDOW_1M_TICKS - count) % MSPT_WINDOW_1M_TICKS;
            if start < self.tick_history_write_idx {
                scratch.extend_from_slice(
                    &self.tick_history_nanos[start..self.tick_history_write_idx],
                );
            } else {
                scratch.extend_from_slice(&self.tick_history_nanos[start..]);
                scratch.extend_from_slice(&self.tick_history_nanos[..self.tick_history_write_idx]);
            }
        }
        compute_window_stats(scratch)
    }

    /// Returns a copy of the tick times array for percentile calculation.
    #[must_use]
    pub const fn get_tick_times_nanos(&self) -> [u64; TICK_STATS_SPAN] {
        self.tick_times_nanos
    }

    // Percentile methods (vanilla-style, used by /tick query)

    /// Returns the P50 (median) tick time in milliseconds.
    #[must_use]
    pub fn get_p50(&self) -> f32 {
        self.get_percentile(50)
    }

    /// Returns the P95 tick time in milliseconds.
    #[must_use]
    pub fn get_p95(&self) -> f32 {
        self.get_percentile(95)
    }

    /// Returns the P99 tick time in milliseconds.
    #[must_use]
    pub fn get_p99(&self) -> f32 {
        self.get_percentile(99)
    }

    /// Returns the number of tick samples currently available in the 100-tick buffer.
    #[must_use]
    pub fn get_sample_count(&self) -> usize {
        (self.recorded_ticks as usize).min(TICK_STATS_SPAN)
    }

    /// Returns the tick time at a given percentile in milliseconds.
    fn get_percentile(&self, percentile: u8) -> f32 {
        let sample_count = self.get_sample_count();
        if sample_count == 0 {
            return 0.0;
        }

        // Copy and sort only the valid samples
        let mut sorted = self.tick_times_nanos;
        sorted[..sample_count].sort_unstable();

        let idx = (sample_count * percentile as usize / 100).min(sample_count - 1);
        sorted[idx] as f32 / NANOS_PER_MS as f32
    }
}

impl Default for TickRateManager {
    fn default() -> Self {
        Self::new()
    }
}

fn update_ema(current: f64, sample: f64, dt_secs: f64, window_secs: f64) -> f64 {
    let alpha = 1.0 - (-dt_secs / window_secs).exp();
    current + alpha * (sample - current)
}

fn compute_window_stats(samples: &mut [u64]) -> MsptWindowStats {
    let sample_count = samples.len();
    if sample_count == 0 {
        return MsptWindowStats::default();
    }
    let sum: u128 = samples.iter().map(|&ns| u128::from(ns)).sum();
    samples.sort_unstable();
    MsptWindowStats {
        sample_count,
        min_ms: samples[0] as f64 / NANOS_PER_MS,
        avg_ms: (sum as f64 / sample_count as f64) / NANOS_PER_MS,
        median_ms: samples[(sample_count * 50 / 100).min(sample_count - 1)] as f64 / NANOS_PER_MS,
        p95_ms: samples[(sample_count * 95 / 100).min(sample_count - 1)] as f64 / NANOS_PER_MS,
        p99_ms: samples[(sample_count * 99 / 100).min(sample_count - 1)] as f64 / NANOS_PER_MS,
        max_ms: samples[sample_count - 1] as f64 / NANOS_PER_MS,
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::TickRateManager;

    const fn ms_to_ns(ms: u64) -> u64 {
        ms * 1_000_000
    }

    #[test]
    fn first_tick_populates_slot_zero_and_matches_live_command_timing() {
        let mut manager = TickRateManager::new();
        // Mirrors `run_loop`: `increment_tick_count` runs BEFORE commands and
        // `record_tick_time` runs at the END of the tick.
        manager.increment_tick_count();
        assert_eq!(manager.get_sample_count(), 0);
        assert_eq!(manager.get_average_tick_time_nanos(), 0);
        assert!(manager.get_p50().abs() < 1e-6);

        manager.record_tick_time(ms_to_ns(12));
        assert_eq!(manager.get_sample_count(), 1);
        assert_eq!(manager.get_tick_times_nanos()[0], ms_to_ns(12));
        assert!((manager.get_average_mspt() - 12.0).abs() < 1e-4);
        assert!((manager.get_smoothed_mspt() - 12.0).abs() < 1e-4);
        assert!((manager.get_last_mspt() - 12.0).abs() < 1e-4);
        assert!((manager.get_p50() - 12.0).abs() < 1e-4);
        assert!((manager.get_p95() - 12.0).abs() < 1e-4);
        assert!((manager.get_p99() - 12.0).abs() < 1e-4);

        // Next tick starts before finishing: average must still divide by 1, not 2.
        manager.increment_tick_count();
        assert_eq!(manager.get_sample_count(), 1);
        assert!((manager.get_average_mspt() - 12.0).abs() < 1e-4);
    }

    #[test]
    fn tps_reflects_partial_window_lag_instead_of_masking_via_average_mspt() {
        let mut manager = TickRateManager::new();
        // 80 fast ticks (2ms -> 50ms interval) + 20 overloaded ticks (100ms).
        // Old `1000 / avg_mspt` gave avg=21.6ms -> falsely reported 20.0 TPS.
        // Actual elapsed time is 80*50ms + 20*100ms = 6000ms -> 100/6.0 = 16.67 TPS.
        for _ in 0..80 {
            manager.record_tick_time(ms_to_ns(2));
        }
        for _ in 0..20 {
            manager.record_tick_time(ms_to_ns(100));
        }

        let expected_avg_mspt = (80.0 * 2.0 + 20.0 * 100.0) / 100.0;
        let expected_tps = 100.0 / 6.0;
        assert!((manager.get_average_mspt() - expected_avg_mspt).abs() < 0.01);
        assert!((manager.get_tps() - expected_tps).abs() < 0.05);
    }

    #[test]
    fn wall_clock_tps_detects_non_work_stalls_and_updates_multi_window_emas() {
        let mut manager = TickRateManager::new();
        let base = Instant::now();
        // Each tick only spends 20ms of measured work, but wall-clock spacing is
        // 100ms (10 TPS) due to external stalls/waits.
        for tick in 0..40_u64 {
            let at = base + Duration::from_millis(tick * 100);
            manager.record_tick_time_at(ms_to_ns(20), at);
        }

        let snap = manager.mspt_snapshot();
        assert!((snap.window_5s.avg_ms - 20.0).abs() < 0.01);
        // 1st sample has 50ms default interval, remaining 39 have 100ms -> 40 / 3.95s ~= 10.13 TPS.
        assert!(
            snap.tps.current_tps > 9.8 && snap.tps.current_tps < 10.5,
            "unexpected current_tps: {}",
            snap.tps.current_tps
        );
        assert!(
            snap.tps.tps_1m < 19.6,
            "1m TPS should drop below 20: {}",
            snap.tps.tps_1m
        );
        assert!(
            snap.tps.tps_1m < snap.tps.tps_5m && snap.tps.tps_5m < snap.tps.tps_15m,
            "shorter EMA window must react faster: {:?}",
            snap.tps
        );
    }

    #[test]
    fn rolling_windows_5s_10s_1m_track_exact_tail_after_wraparound() {
        let mut manager = TickRateManager::new();
        // Fill 1500 ticks so the 1200-tick ring buffer wraps cleanly:
        // oldest 1000 of the retained 1200 are 4ms, next 100 are 10ms, last 100 are 20ms.
        for _ in 0..1_300 {
            manager.record_tick_time(ms_to_ns(4));
        }
        for _ in 0..100 {
            manager.record_tick_time(ms_to_ns(10));
        }
        for _ in 0..100 {
            manager.record_tick_time(ms_to_ns(20));
        }

        let snap = manager.mspt_snapshot();
        assert_eq!(snap.recorded_ticks, 1_500);
        assert_eq!(snap.window_5s.sample_count, 100);
        assert!((snap.window_5s.avg_ms - 20.0).abs() < 1e-4);
        assert!((snap.window_5s.min_ms - 20.0).abs() < 1e-4);
        assert!((snap.window_5s.max_ms - 20.0).abs() < 1e-4);

        assert_eq!(snap.window_10s.sample_count, 200);
        assert!((snap.window_10s.avg_ms - 15.0).abs() < 1e-4);
        assert!((snap.window_10s.min_ms - 10.0).abs() < 1e-4);
        assert!((snap.window_10s.max_ms - 20.0).abs() < 1e-4);

        assert_eq!(snap.window_1m.sample_count, 1_200);
        let expected_1m = (1_000.0 * 4.0 + 100.0 * 10.0 + 100.0 * 20.0) / 1_200.0;
        assert!((snap.window_1m.avg_ms - expected_1m).abs() < 1e-4);
        assert!((snap.window_1m.min_ms - 4.0).abs() < 1e-4);
        assert!((snap.window_1m.max_ms - 20.0).abs() < 1e-4);
    }

    #[test]
    fn custom_tick_rate_caps_tps_and_updates_target_mspt() {
        let mut manager = TickRateManager::new();
        manager.set_tick_rate(40.0);
        let base = Instant::now();
        for tick in 0..50_u64 {
            manager.record_tick_time_at(ms_to_ns(5), base + Duration::from_millis(tick * 25));
        }

        let snap = manager.mspt_snapshot();
        assert!((snap.target_ms - 25.0).abs() < 1e-4);
        assert!((snap.tps.current_tps - 40.0).abs() < 0.05);
    }
}
