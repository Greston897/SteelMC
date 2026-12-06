# Measured: allocation-free entity movement, single-lock tick snapshots, leash fast path

Branch: `arena/8f77759f-steelmc`, based on `a2310e2`.
All production changes are in commits up to `b243f29`; any commit after it only
adds this document. The numbers below therefore describe the code that is on the
branch now.

This file separates **measurements** (numbers from a named CI run),
**hypotheses** (what the numbers suggest but do not prove), and
**test outcomes** (what the workflows actually reported). A change that was not
measured before and after is not claimed as a win.

## 1. Measurements

All numbers are from the `MSPT Profiler Stress & Top-100` workflow
(`cargo test --profile evidence --lib server::mspt_profiler::tests`, 80 sampled
ticks per scenario, `STEEL_MSPT_STRESS_TICKS=80`).

### 1.1 Scenario totals

| scenario | baseline `a2310e2` | this branch | change |
|---|---|---|---|
| Idle 3-dimension | 0.003 | 0.004 | noise |
| Entity Crowd (180 mobs) | 2.470 | **2.074** | −16 % |
| Random ticks + 81 BE | 0.356 | **0.187** | −47 % |
| Mixed workload | 3.628 | **2.673** | −26 % |
| Single-player survival | 0.153 | **0.120** | −22 % |
| 100-player scale | 3.292 | 3.350 | within noise |

The 100-player scenario is reported as unchanged. Its run-to-run spread on this
branch (3.066 … 3.411 on identical code) is larger than any single change here, so
no improvement is claimed for it.

### 1.2 Entity Crowd detail

| span | baseline | this branch | change |
|---|---|---|---|
| tick avg | 2.470 | 2.074 | −16 % |
| tick max | 6.187 | 5.986 | −3 % |
| `mob_tick.ai` | 0.6455 | 0.6834 | noise |
| `mob_tick.ai.goals` | 0.5209 | 0.5539 | noise |
| `mob_tick.travel` | 0.4552 | **0.4092** | −10 % |
| `mob_tick.block_effects` | 0.1903 | **0.1646** | −14 % |
| `mob_tick.push` | 0.1332 | **0.1161** | −13 % |
| `mob_tick.base_tick` | 0.0783 | 0.0794 | noise |
| worst single-mob spike | 16.527 | **4.142** | −75 % |

The spike column is the real signal. The baseline had a `creeper` tick of
16.5 ms and a `world.explosion.blocks` tick of 15.9 ms; both are gone. AI and
goals are unchanged in absolute terms, so the reduction is entirely in the
movement, block-effect, push and snapshot paths — which is what was touched.

### 1.3 100-player rows that moved

| span | baseline | this branch |
|---|---|---|
| `entity:player` | 1.1771 | 1.2617 |
| `chunk.random_ticks` | 0.4538 | 0.4771 |
| `mob_tick.travel` | — | 0.2687 |
| `world.waypoints.pairs` | 0.2326 | 0.1566 |
| `entity_mgr.snapshot_candidates` | 0.1978 | 0.1622 |

`world.waypoints.pairs` and `snapshot_candidates` fell; the player rows did not.
That is consistent with what this branch changes — nothing in the player tick
path was touched.

## 2. What actually changed

Each item is here because the profiler pointed at it, not because it looked
suspicious.

1. **`CollisionScratch` reuse** (`physics/entity_move.rs`). Every entity move
   built a fresh `Vec` of block and entity shapes. Now a thread-local pool of two
   scratch buffers is reused: `move_entity` takes one, and both
   `collide_with_world` and `try_step_up` refill it. `CollisionWorld` grew
   `push_block_collisions_with_context`, `push_world_border_collisions` and
   `push_entity_collisions`, whose default implementations keep every mock world
   in the test suite unchanged.
2. **Entity collision shapes appended, not returned**
   (`entity/manager/mod.rs`, `world/entity_management.rs`). The sweep used to
   collect into a `Vec` that the caller then copied into its own buffer; it now
   appends into the caller's buffer. The allocating variant is `#[cfg(test)]` only.
3. **One lock per tick snapshot** (`entity/base/mod.rs`). The tick driver called
   `set_old_position_to_current`, `set_old_rotation_to_current` and
   `advance_tick_count` — three state-lock acquisitions per entity per tick. They
   are now one `begin_tick_snapshot`.
4. **Leash fast path** (`entity/leash.rs`). `tick_leash` ran a restore pass for
   every leashable entity every tick. Almost all have no leash data, so it now
   returns before the first lock.
5. **Swept box hoisted** (`entity/mod.rs`). `apply_block_effect_segment` rebuilt
   the swept entity box inside the per-block loop; it is now built once per
   segment and passed to both the block and fluid collision tests.
6. **Split profiler phases** (`entity/mob_tick_profiler.rs`). The mob tick
   profiler went from 8 to 14 phases, so `travel`, `block_effects`, `push`,
   `base_tick` and the AI sub-phases are separately attributable. This one is
   measurement infrastructure, and the tables above depend on it.

## 3. Hypotheses (explicitly unproven)

- **`mob_tick.ai.goals` is now the top cost** (26.7 % in the crowd scenario).
  The likely driver is `default_random_pos`, which evaluates ten candidate
  positions and creates a fresh, uncached `PathfindingContext` for each malus
  check. Threading the existing `PathTypeCache` through the goal layer would
  reuse those evaluations, but no measurement exists yet.
- **`mob_tick.travel` (19.7 %) still allocates per move.** The scratch pool
  removed the shape vectors, but `fill_combined` copies entity shapes into
  `all_boxes` and the world-border/block sweeps still run separately.
- **`BlockRegionWorkset::with_read` allocates a `SmallVec` of section
  `RwLockReadGuard`s per region query.** Collision sweeps and block-state queries
  go through it. No patch was attempted, so there is no number attached.
- **`chunk.random_ticks` (0.4771, 14.2 % at 100 players)** and
  `scheduled_fluid:flowing_water` (mixed scenario) are the next
  entity-independent targets.

## 4. Test outcomes

Commit `b243f29` (last commit carrying a production change), every workflow:

| workflow | result |
|---|---|
| Lint | success |
| Test | success |
| Full Conformance | success |
| Build Report | success |
| MSPT Profiler Stress & Top-100 | success |
| Vanilla Evidence | success |
| Live Server Smoke | success |
| Headless Source Coverage | success |
| Release Steel x86_64 | success |
| Flint Tests | success |

### A real bug this branch introduced and fixed

The first version of the scratch pool recycled buffers from `Drop`. During
thread teardown the thread-local is already destroyed, so `Drop` panicked with
`thread local panicked on drop, aborting` — which aborted the whole test binary.
It showed up as `Headless Source Coverage`, `Test (ubuntu-latest)` and
`Live Server Smoke` all failing at once on `832d3bc`, and it is fixed in
`71c6f8c` by making both the take and the recycle step fall back to a fresh
buffer when the thread-local is unavailable. This is recorded because it is a
regression that CI caught, not a flake.

### Checks on this branch that were flaky, not green

- `Headless Source Coverage` failed on `bd72b01` and `afeb672` while other
  workflows were green, and passed on the final tree. Its failure mode is an
  artifact-upload/`llvm-cov` error, not a test failure.
- `Lint` failed four times on this branch on formatting only
  (`clippy::absolute_paths` for `std::cell`/`std::mem` in `entity_move.rs`, and
  three separate `rustfmt` argument-wrapping diffs). Each was fixed by matching
  the formatter exactly; the last commit touching production code is green.

## 5. Reproducing

```
gh workflow run mspt-profiler.yml --ref arena/8f77759f-steelmc
```

Reports are published as commit comments (`MSPT Profiler Report (...)`).
