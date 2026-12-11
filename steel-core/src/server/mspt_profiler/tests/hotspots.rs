//! Focused headless workloads for vanilla MSPT hotspots not isolated by the broad mixed probe.

use super::*;
use crate::entity::PathfinderMob;
use crate::entity::spawn::spawn_entity;
use steel_registry::item_stack::ItemStack;
use steel_registry::vanilla_items;

/// Summary of one hostile-pursuit run, for probe reporting.
struct PursuitOutcome {
    ticks: usize,
    mob_count: usize,
    active_paths: usize,
    report: String,
}

/// One run of the hostile-pursuit workload. `async_pathfinding` selects the
/// configuration under test so the paired A/B probe can flip the switch on the
/// same runner; the standalone probe pins the default (`on`) explicitly.
#[expect(
    clippy::too_many_lines,
    reason = "pathfinding workload setup, controlled pursuit, and measurement belong together"
)]
fn run_pathfinding_pursuit(async_pathfinding: bool) -> PursuitOutcome {
    let (runtime, server, overworld, _nether, _end) = build_three_dimension_server();
    let world = &overworld.world;
    let mut config = world.performance_config();
    config.async_pathfinding = async_pathfinding;
    world.set_performance_config(config);
    build_terrain_floor(world, 4);

    // Break line-of-sight from a ring of hostile mobs to the player. This forces
    // their normal target/navigation goals to request paths through the arena.
    for z in -8..=8 {
        if z % 4 != 0 {
            let _ = world.set_block(
                BlockPos::new(3, 65, z),
                vanilla_blocks::STONE.default_state(),
                UpdateFlags::UPDATE_ALL,
            );
        }
    }

    let mut mobs = Vec::new();
    let mob_count = if cfg!(debug_assertions) { 8 } else { 48 };
    for i in 0..mob_count {
        let angle = i as f64 * 2.399_963;
        let radius = 14.0 + (i % 3) as f64 * 2.0;
        let pos = BlockPos::new(
            (radius * angle.cos()).round() as i32,
            65,
            (radius * angle.sin()).round() as i32,
        );
        if let Ok(mob) = spawn_entity(
            world,
            EntitySpawnRequest {
                entity_type: &vanilla_entities::ZOMBIE,
                placement: EntitySpawnPlacement::Block {
                    pos,
                    try_move_down: false,
                    moved_up: false,
                },
                reason: EntitySpawnReason::Natural,
                finalize_spawn: true,
                play_ambient_sound: false,
                item_stack: None,
                user_is_operator: true,
            },
        ) {
            mobs.push(mob);
        }
    }
    assert!(
        mobs.len() >= mob_count / 2,
        "most pursuit mobs should spawn"
    );

    let (conn, _packets) = RecordingConnection::pair();
    let player = TestPlayerBuilder::new(Arc::clone(world), "PathTarget", 61_001)
        .connection(conn)
        .server(&server)
        .build();
    player.base().set_position_local(DVec3::new(0.5, 65.0, 0.5));
    assert!(server.online_players.insert(Arc::clone(&player)));
    assert!(world.add_player(Arc::clone(&player), ResetReason::InitialJoin));
    let _ = player.mark_joined_world();
    let view = PlayerChunkView::new(ChunkPos::new(0, 0), 4);
    world
        .entity_tracker()
        .update_player(&player, &view, |_| true);

    let workers =
        WorldTickWorkers::spawn(server.worlds.values()).expect("world tick workers should start");
    // Pathfinding mobs are spawn-immune for their first 20 ticks; keep debug
    // probes past that window before measuring their navigation workload.
    let warmup = if cfg!(debug_assertions) { 28 } else { 24 };
    runtime.block_on(async {
        for tick in 1..=warmup {
            server
                .tick_worlds_game(&workers, tick, true)
                .await
                .expect("pathfinding warmup tick should succeed");
        }
    });
    server.mspt_profiler.reset();

    let ticks = stress_ticks(80, 6);
    let mut saw_active_path = false;
    runtime.block_on(async {
        for tick in 1..=ticks as u64 {
            // A moving target exercises path refresh/reuse rather than just idle AI.
            let offset = (tick as f64 * 0.15).sin() * 5.0;
            let _ = player.try_set_position(DVec3::new(0.5 + offset, 65.0, 0.5));
            let start = Instant::now();
            server
                .tick_worlds_game(&workers, warmup + tick, true)
                .await
                .expect("pathfinding pursuit tick should succeed");
            server.mspt_profiler.record_tick_total(start.elapsed());
            saw_active_path |= mobs.iter().any(|mob| {
                mob.as_pathfinder_mob()
                    .is_some_and(PathfinderMob::is_path_finding)
            });
        }
    });

    let active_paths = mobs
        .iter()
        .filter(|mob| {
            mob.as_pathfinder_mob()
                .is_some_and(PathfinderMob::is_path_finding)
        })
        .count();
    assert!(
        saw_active_path,
        "the headless pursuit workload must exercise active navigation paths"
    );
    let report = server
        .mspt_profiler
        .format_full_report(MsptSortBy::Avg, Some(&server.mspt_server_context()));
    assert!(
        server
            .mspt_profiler
            .snapshot(MsptSortBy::Avg, 50)
            .entries
            .iter()
            .any(|entry| entry.name == "entity:zombie"),
        "pathfinding workload should be represented in entity profiler rows"
    );
    let entries = server.mspt_profiler.snapshot(MsptSortBy::Avg, 1024).entries;
    for name in [
        "player.tick.inventory_pose",
        "player.tick.inventory_resync",
        "player.tick.inventory_broadcast",
        "player.tick.pose",
    ] {
        assert!(
            entries.iter().any(|entry| entry.name == name),
            "player profiler should record {name}"
        );
    }

    PursuitOutcome {
        ticks,
        mob_count,
        active_paths,
        report,
    }
}

#[test]
fn mspt_probe_pathfinding_pursuit() {
    let outcome = run_pathfinding_pursuit(true);
    let active_paths = outcome.active_paths;
    let mob_count = outcome.mob_count;
    let ticks = outcome.ticks;
    emit_ci_report_section(
        "07_pathfinding_pursuit",
        &format!(
            "Hostile pathfinding pursuit ({active_paths}/{mob_count} active paths, {ticks} ticks)"
        ),
        &outcome.report,
    );
}

/// Paired A/B for the async pathfinding switch: the identical pursuit workload
/// runs with `async_pathfinding` off and then on inside one test process on one
/// runner, so runner-class variance cannot pollute the comparison. The fixed
/// order slightly favors the second run, so a win for the first is the
/// conservative direction.
#[test]
fn mspt_probe_pathfinding_pursuit_async_ab() {
    let off = run_pathfinding_pursuit(false);
    let on = run_pathfinding_pursuit(true);
    {
        let active_paths = off.active_paths;
        let mob_count = off.mob_count;
        let ticks = off.ticks;
        emit_ci_report_section(
            "pathfinding_pursuit_async_off",
            &format!(
                "Pursuit A/B async_pathfinding=off ({active_paths}/{mob_count} active paths, {ticks} ticks)"
            ),
            &off.report,
        );
    }
    {
        let active_paths = on.active_paths;
        let mob_count = on.mob_count;
        let ticks = on.ticks;
        emit_ci_report_section(
            "pathfinding_pursuit_async_on",
            &format!(
                "Pursuit A/B async_pathfinding=on ({active_paths}/{mob_count} active paths, {ticks} ticks)"
            ),
            &on.report,
        );
    }
}

#[test]
fn mspt_probe_hopper_item_suction() {
    let (runtime, server, overworld, _nether, _end) = build_three_dimension_server();
    let world = &overworld.world;
    build_terrain_floor(world, 2);

    let mut hoppers = 0usize;
    for x in (-16i32..=16).step_by(4) {
        for z in (-16i32..=16).step_by(4) {
            let pos = BlockPos::new(x, 65, z);
            let _ = world.set_block(
                pos,
                vanilla_blocks::HOPPER.default_state(),
                UpdateFlags::UPDATE_ALL,
            );
            // A full stack makes the hopper perform repeated real item-entity
            // suction attempts and inventory mutations over the measured ticks.
            let _ = world.spawn_item(
                DVec3::new(f64::from(x) + 0.5, 66.8, f64::from(z) + 0.5),
                ItemStack::with_count(&vanilla_items::COBBLESTONE, 64),
            );
            hoppers += 1;
        }
    }
    assert!(hoppers >= 64);

    let workers =
        WorldTickWorkers::spawn(server.worlds.values()).expect("world tick workers should start");
    runtime.block_on(async {
        for tick in 1..=3u64 {
            server
                .tick_worlds_game(&workers, tick, true)
                .await
                .expect("hopper setup warmup should succeed");
        }
    });
    server.mspt_profiler.reset();

    let ticks = stress_ticks(80, 6);
    runtime.block_on(async {
        for tick in 1..=ticks as u64 {
            let start = Instant::now();
            server
                .tick_worlds_game(&workers, tick + 3, true)
                .await
                .expect("hopper transfer tick should succeed");
            server.mspt_profiler.record_tick_total(start.elapsed());
        }
    });

    let report = server
        .mspt_profiler
        .format_full_report(MsptSortBy::Avg, Some(&server.mspt_server_context()));
    emit_ci_report_section(
        "08_hopper_item_suction",
        &format!("{hoppers} active hoppers sucking item stacks ({ticks} ticks)"),
        &report,
    );
    assert!(
        server
            .mspt_profiler
            .snapshot(MsptSortBy::Avg, 100)
            .entries
            .iter()
            .any(|entry| entry.name == "block_entity:hopper"),
        "active hopper workload should be represented in block-entity profiler rows"
    );
}

#[test]
fn mspt_probe_block_light_and_broadcast_bursts() {
    let (runtime, server, overworld, _nether, _end) = build_three_dimension_server();
    let world = &overworld.world;
    build_terrain_floor(world, 2);
    let positions: Vec<_> = (-8i32..=8)
        .step_by(4)
        .flat_map(|x| (-8i32..=8).step_by(4).map(move |z| BlockPos::new(x, 65, z)))
        .collect();

    for pos in &positions {
        let _ = world.set_block(
            *pos,
            vanilla_blocks::TORCH.default_state(),
            UpdateFlags::UPDATE_ALL,
        );
    }
    let workers =
        WorldTickWorkers::spawn(server.worlds.values()).expect("world tick workers should start");
    runtime.block_on(async {
        for tick in 1..=3u64 {
            server
                .tick_worlds_game(&workers, tick, true)
                .await
                .expect("light setup warmup should succeed");
        }
    });
    server.mspt_profiler.reset();

    let ticks = stress_ticks(80, 6);
    runtime.block_on(async {
        for tick in 1..=ticks as u64 {
            // Alternate block-light sources in a compact loaded arena to create
            // repeated light propagation and chunk-delta publication bursts.
            if tick.is_multiple_of(8) {
                let state = if (tick / 8).is_multiple_of(2) {
                    vanilla_blocks::AIR.default_state()
                } else {
                    vanilla_blocks::TORCH.default_state()
                };
                for pos in &positions {
                    let _ = world.set_block(*pos, state, UpdateFlags::UPDATE_ALL);
                }
            }
            let start = Instant::now();
            server
                .tick_worlds_game(&workers, tick + 3, true)
                .await
                .expect("light/broadcast tick should succeed");
            server.mspt_profiler.record_tick_total(start.elapsed());
        }
    });

    let report = server
        .mspt_profiler
        .format_full_report(MsptSortBy::Avg, Some(&server.mspt_server_context()));
    emit_ci_report_section(
        "09_block_light_broadcast",
        &format!(
            "Block-light and chunk-broadcast bursts ({} positions, {ticks} ticks)",
            positions.len()
        ),
        &report,
    );
    let entries = server.mspt_profiler.snapshot(MsptSortBy::Avg, 100).entries;
    assert!(
        entries
            .iter()
            .any(|entry| entry.name == "chunk.broadcast_changes"),
        "light burst workload should record chunk broadcast costs"
    );
}
