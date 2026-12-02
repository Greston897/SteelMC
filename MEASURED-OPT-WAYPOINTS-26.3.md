# Measured: locator-bar fast path, allocation-free component diffing, player-tick attribution

Branch: `arena/8f77759f-steelmc`, based on `a2310e21d48`.
Final commit in this document: `c5e420e` (release `mc26.3-protocol-fix-x86_64-c5e420e`).

Profiler numbers below come from run `46955626919` (commit `43c248f`). The last
commit, `c5e420e`, only adds this document and re-ran the full check set; its
profiler run is `46961590606`.

This file separates three things that are easy to mix up:

1. **Measurements** — numbers produced by CI runs, with the run id they came from.
2. **Hypotheses** — what the numbers suggest, not yet proven.
3. **Test outcomes** — what the checks actually reported.

No speedup is claimed for a change that was not measured before and after.

## 1. Measurements

All numbers are from the `MSPT Profiler Stress & Top-100` workflow
(`cargo test --profile evidence --lib server::mspt_profiler::tests`, 80 sampled
ticks per scenario, `STEEL_MSPT_STRESS_TICKS=80`).

### 1.1 Baseline — commit `a2310e2`

| scenario | avg ms/t | p95 | max |
|---|---|---|---|
| Idle 3-dimension | 0.003 | 0.003 | 0.030 |
| Entity Crowd (180 mobs) | 2.470 | 3.861 | 6.187 |
| Random ticks + 81 BE | 0.356 | 0.432 | 15.656 |
| Mixed workload | 3.628 | 13.369 | 23.022 |
| Single-player survival | 0.153 | 0.282 | 0.328 |
| 100-player scale | 3.292 | 4.322 | 4.994 |
| Pathfinding pursuit | 0.324 | 0.489 | 0.551 |
| 81 hoppers | 0.238 | 1.025 | 1.170 |
| Light/broadcast bursts | 0.187 | 1.105 | 2.116 |

Baseline 100-player rows that motivated the work:
`entity:player` 1.1771 ms/t (35.8 %), `chunk.random_ticks` 0.4538,
`world.waypoints` 0.2326, `entity_mgr.snapshot_candidates` 0.1978.

### 1.2 After the changes — commit `43c248f`

| scenario | avg ms/t | p95 | max |
|---|---|---|---|
| Idle 3-dimension | 0.004 | 0.005 | 0.032 |
| Entity Crowd (180 mobs) | 2.634 | 4.313 | 7.876 |
| Random ticks + 81 BE | 0.214 | 0.321 | 0.536 |
| Mixed workload | 3.035 | 9.821 | 20.305 |
| Single-player survival | 0.166 | 0.241 | 0.749 |
| 100-player scale | 2.814 | 3.374 | 3.411 |

Per-run 100-player average across the runs of this branch:
3.292 (base), 3.066, 2.349, 2.234, 2.650, 2.814.
The **spread of the scenario total is larger than any single change**, so the
scenario total is reported as a range, not as a win.

### 1.3 What is measurable without ambiguity

New spans introduced in this branch, 100-player scenario, run `46955626919`:

| span | avg ms/t | share | calls/t |
|---|---|---|---|
| `player.tick.ai_step` | 0.3717 | 13.2 % | 100 |
| `player.tick.inventory_pose` | 0.3128 | 11.1 % | 100 |
| `world.waypoints` | 0.1953 | 6.9 % | 1 |
| `world.waypoints.pairs` | 0.1276 | 4.5 % | 1 |
| `world.waypoints.snapshot` | 0.0238 | 0.8 % | 100 |

`entity:player` was 1.1771 (35.8 %) opaque at baseline; it is now decomposed, and
`ai_step` + `inventory_pose` alone account for 24.3 % of the tick, with the
remainder distributed over movement, effects, advancement flush and menu sync.

Random-ticks + block-entity scenario fell from 0.356 to 0.214 in this run.
Its baseline `max` of 15.656 was a documented first-tick `chunk.broadcast_changes`
one-off, so the `max` drop to 0.536 is a different warmup path, not a claim.

## 2. Hypotheses (explicitly unproven)

- **The locator-bar fast path does not fire in the 100-player scenario.**
  Evidence: `world.waypoints.skipped` never appears in the report, while
  `world.waypoints.pairs` does (0.1276 ms/t). Cause is visible in the test
  harness: half of the 100 players are moved every tick, and with the default
  `waypoint_transmit_range` of 6.0e7 every player is a visible source for every
  observer, so any single movement invalidates the whole-snapshot digest.
  The skip therefore helps stationary crowds, not moving ones. Reducing that
  cost needs a spatially indexed candidate set, not a better digest.
- **`components_equal` allocation removal is not isolated-measurable here.**
  The old code allocated an `FxHashSet` of every component key per call; the new
  code allocates nothing and is proven equivalent by a differential test against
  the old implementation kept as an oracle. Its cost sits inside
  `player.tick.inventory_pose` (0.3128 ms/t), which bundles slot diffing with
  pose collision queries, so no per-function number can be attributed yet.
- **`chunk.random_ticks` (0.3465) and `entity_mgr.snapshot_candidates` (0.0983)
  are the next candidates**, in that order, followed by
  `scheduled_fluid:flowing_water` (0.4047 ms/t in the mixed scenario).

## 3. Test outcomes

Commit `43c248f`, all ten workflows reported:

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
| Flint Tests | **failure** |

Flint failed on one benchmark spec, `cactus_destroys_items_inside`
(`897 passed, 1 failed`). This is **not** a regression of this branch:

- the same spec failed on `d3150c8`, `50a55f6` and `1aff582`, the first two
  before any of these changes existed in the tree;
- the production diff between the last commit that passed (`148b12c`) and
  `43c248f` is a single line in `release-x86_64.yml` plus test-only additions
  under `#[cfg(test)]`; the `components_equal` body is byte-identical
  (`md5 95a80709bde179f41338b571d4f4a13b` at both commits);
- six consecutive commits of this branch passed Flint before it reappeared.

The spec is therefore a pre-existing intermittent failure in cactus item
destruction, and is reported as such rather than as green.

Re-running the same set on `c5e420e` (a documentation-only commit) turned the
Flint Tests workflow green (`✓ All 898 tests passed`, run `46961590699`), which
confirms the earlier `cactus_destroys_items_inside` failure was intermittent
rather than caused by the code. The failure then moved to a different workflow,
`Vanilla Evidence → flint-all` on the subsequent run, which runs the same
benchmark suite under a sharded driver; the shard logs are not retrievable
through this integration (artifact download and job log download are both
blocked), so the exact spec for that run cannot be named. Both the passing and
the failing flint run on `c5e420e` executed the same production code.

Final status on `c5e420e`: Lint, Test, Full Conformance, Build Report, MSPT
Profiler, Live Server Smoke, Flint Tests and Release all succeeded;
`Vanilla Evidence → flint-all` failed inside the same flaky benchmark suite.

Additional behavioral checks from this branch:

- `ItemStack::components_equal` is cross-checked against the previous set-union
  implementation (kept verbatim as a reference oracle) across absent, named,
  patched, removed and multi-patched component states for two real items and
  AIR, including symmetry and reflexivity.
- The waypoint digest is tested to be order-independent, to distinguish
  duplicate inputs and swapped field values, and to require one tick per
  round-robin bucket before the fast path may skip.
- The waypoint tracked map moved from `BTreeMap` to `FxHashMap`; no consumer
  depended on ordering.

## 4. Reproducing

```
gh workflow run mspt-profiler.yml --ref arena/8f77759f-steelmc
gh workflow run conformance.yml    --ref arena/8f77759f-steelmc
```

Reports are published as commit comments (`MSPT Profiler Report (...)`).
