use std::env;
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::{self, Cursor, Write as _};
use std::path::Path;
use std::slice;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use glam::DVec3;
use steel_protocol::packet_traits::{CompressionInfo, EncodedPacket};
use steel_registry::entity_type::EntityTypeRef;
use steel_registry::packets::play::C_SYSTEM_CHAT;
use steel_registry::vanilla_game_rules::RANDOM_TICK_SPEED;
use steel_registry::{vanilla_blocks, vanilla_dimension_types, vanilla_entities, vanilla_fluids};
use steel_utils::codec::VarInt;
use steel_utils::locks::SyncMutex;
use steel_utils::serial::ReadFrom;
use steel_utils::types::{Difficulty, UpdateFlags};
use steel_utils::{BlockPos, ChunkPos, Identifier};
use text_components::TextComponent;
use text_components::content::Content;
use text_components::interactivity::ClickEvent;
use tokio::runtime::{Builder, Runtime};

use super::{MAX_CLIPBOARD_REPORT_BYTES, MAX_TOP_ENTRIES, MsptCategory, MsptProfiler, MsptSortBy};
use crate::bootstrap::init_globals;
use crate::chunk::Chunk;
use crate::chunk::chunk_holder::{ChunkHolder, TickingReadiness};
use crate::chunk::chunk_ticket_manager::ChunkTicketLevel;
use crate::chunk::player_chunk_view::PlayerChunkView;
use crate::chunk::section::{ChunkSection, Sections};
use crate::chunk::status::ChunkStatus;
use crate::command::execution::{
    CommandExecutionContext, CommandResultCallback, CommandSource, ExecutionStop,
};
use crate::command::sender::CommandSender;
use crate::config::ResolvedDomainConfig;
use crate::entity::Entity as _;
use crate::entity::spawn::{
    EntitySpawnPlacement, EntitySpawnReason, EntitySpawnRequest, spawn_entity,
};
use crate::level_data::GameTimeSource;
use crate::permission::PermissionSubjectIndex;
use crate::player::connection::NetworkConnection;
use crate::player::{PlayerConnection, ResetReason};
use crate::server::world_tick_workers::WorldTickWorkers;
use crate::server::{Server, test_server_with_worlds_and_config};
use crate::test_support::{
    TestPlayerBuilder, TestWorld, create_test_world_with_time_source, fresh_test_world,
    test_runtime_config,
};
use crate::world::World;
use crate::world::activation::EntityTickDecision;

#[path = "tests/hotspots.rs"]
mod hotspots;

struct RecordingConnection {
    closed: AtomicBool,
    packets: Arc<SyncMutex<Vec<EncodedPacket>>>,
}

impl RecordingConnection {
    fn pair() -> (Arc<PlayerConnection>, Arc<SyncMutex<Vec<EncodedPacket>>>) {
        let packets = Arc::new(SyncMutex::new(Vec::new()));
        let conn = Arc::new(PlayerConnection::Other(Box::new(Self {
            closed: AtomicBool::new(false),
            packets: Arc::clone(&packets),
        })));
        (conn, packets)
    }
}

impl NetworkConnection for RecordingConnection {
    fn compression(&self) -> Option<CompressionInfo> {
        None
    }

    fn send_encoded(&self, packet: EncodedPacket) {
        self.packets.lock().push(packet);
    }

    fn send_encoded_bundle(&self, packets: Vec<EncodedPacket>) {
        self.packets.lock().extend(packets);
    }

    fn disconnect_with_reason(&self, _reason: TextComponent) {
        self.close();
    }

    fn tick(&self) {}

    fn latency(&self) -> i32 {
        0
    }

    fn close(&self) {
        self.closed.store(true, Ordering::Release);
    }

    fn closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }
}

fn stress_ticks(default_release: usize, default_debug: usize) -> usize {
    if let Ok(raw) = env::var("STEEL_MSPT_STRESS_TICKS")
        && let Ok(parsed) = raw.parse::<usize>()
        && parsed > 0
    {
        return parsed;
    }
    if cfg!(debug_assertions) {
        default_debug
    } else {
        default_release
    }
}

/// Chunks around the single survival player, overridable so a run can measure a
/// real view distance instead of the 11x11 fixture.
///
/// The fixture used 121 chunks while a real player with view-distance 12 keeps
/// ~2209 chunks loaded, and per-tick chunk work scales with that number. Without
/// this knob the probe fundamentally cannot see the cost a live world pays.
fn single_player_radius_chunks(release_default: i32, debug_default: i32) -> i32 {
    if let Ok(raw) = env::var("STEEL_MSPT_SINGLE_PLAYER_RADIUS")
        && let Ok(parsed) = raw.parse::<i32>()
        && (1..=32).contains(&parsed)
    {
        return parsed;
    }
    if cfg!(debug_assertions) {
        debug_default
    } else {
        release_default
    }
}

fn stress_warmup_ticks() -> u64 {
    env::var("STEEL_MSPT_WARMUP_TICKS")
        .ok()
        .and_then(|raw| raw.parse().ok())
        .unwrap_or(2)
}

fn crowd_benchmark_diagnostics(
    elapsed_ms: &[f64],
    warmup_ticks: u64,
    ticking_start: usize,
    ticking_end: usize,
) -> String {
    let mut diagnostics = format!(
        "bench_population: warmup_ticks={warmup_ticks} ticking_start={ticking_start} ticking_end={ticking_end}\n"
    );
    let window_size = elapsed_ms.len().div_ceil(4).max(1);
    for (index, window) in elapsed_ms.chunks(window_size).enumerate() {
        let mean = window.iter().sum::<f64>() / window.len() as f64;
        let max = window.iter().copied().fold(0.0_f64, f64::max);
        let _ = writeln!(
            diagnostics,
            "bench_window: index={} ticks={} avg_ms={mean:.4} max_ms={max:.4}",
            index + 1,
            window.len()
        );
    }
    diagnostics
}

fn emit_ci_report_section(slug: &str, section_title: &str, body: &str) {
    if let Ok(dir) = env::var("STEEL_MSPT_REPORT_DIR")
        && !dir.is_empty()
    {
        let _ = fs::create_dir_all(&dir);
        let file_path = Path::new(&dir).join(format!("{slug}.txt"));
        if let Ok(mut file) = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&file_path)
        {
            let _ = writeln!(
                file,
                "============================================================"
            );
            let _ = writeln!(file, "SCENARIO: {section_title}");
            let _ = writeln!(
                file,
                "============================================================"
            );
            let _ = writeln!(file, "{body}");
        }
    }
    if let Ok(path) = env::var("STEEL_MSPT_REPORT_PATH")
        && !path.is_empty()
        && let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path)
    {
        let _ = writeln!(
            file,
            "\n============================================================"
        );
        let _ = writeln!(file, "SCENARIO: {section_title}");
        let _ = writeln!(
            file,
            "============================================================"
        );
        let _ = writeln!(file, "{body}");
    }
    let _ = writeln!(
        io::stderr(),
        "\n=== MSPT PROBE: {section_title} ===\n{body}"
    );
}

fn insert_entity_ticking_chunk(world: &Arc<World>, pos: ChunkPos) -> Arc<ChunkHolder> {
    insert_entity_ticking_chunk_with_floor(world, pos, false)
}

fn fixture_sections(world: &Arc<World>, with_floor: bool) -> Box<[ChunkSection]> {
    let min_y = world.get_min_y();
    let height = world.get_height();
    let mut sections = (0..height / 16)
        .map(|_| ChunkSection::new_empty())
        .collect::<Vec<_>>()
        .into_boxed_slice();
    if with_floor {
        let stone = vanilla_blocks::STONE.default_state();
        let dirt = vanilla_blocks::DIRT.default_state();
        let grass = vanilla_blocks::GRASS_BLOCK.default_state();
        for (y, state) in [(62i32, stone), (63i32, dirt), (64i32, grass)] {
            let sec_idx = ((y - min_y) / 16) as usize;
            let local_y = (y - min_y).rem_euclid(16) as usize;
            if let Some(section) = sections.get_mut(sec_idx) {
                for lx in 0..16 {
                    for lz in 0..16 {
                        section.set_block_state(lx, local_y, lz, state);
                    }
                }
            }
        }
    }
    sections
}

fn insert_entity_ticking_chunk_with_floor(
    world: &Arc<World>,
    pos: ChunkPos,
    with_floor: bool,
) -> Arc<ChunkHolder> {
    let min_y = world.get_min_y();
    let height = world.get_height();
    let proto = Chunk::new(
        Sections::from_owned(fixture_sections(world, with_floor)),
        pos,
        min_y,
        height,
        Arc::downgrade(world),
    );
    let _ = proto.promote_to_full();
    let holder = Arc::new(ChunkHolder::new(
        pos,
        ChunkTicketLevel::ENTITY_TICKING_CHUNK,
        Some(ChunkTicketLevel::ENTITY_TICKING_CHUNK),
        min_y,
        height,
    ));
    holder.insert_chunk(proto, ChunkStatus::Full);
    let _ = holder.transition_ticking_readiness(TickingReadiness::EntityTicking);
    let _ = world.chunk_map.chunks.insert_sync(pos, Arc::clone(&holder));
    world.chunk_map.force_load(pos);
    world.on_entity_chunk_loaded(pos);
    world.update_entity_chunk_visibility(pos, holder.entity_visibility());
    world
        .chunk_map
        .activate_block_entities(slice::from_ref(&holder));
    holder
}

/// Inserts a full chunk that only completes the ticking-readiness neighborhood
/// of a fixture square: it is never force-loaded and its readiness is left to
/// the normal pipeline.
///
/// A real world settles its ticket radius before it is measured. The two rings
/// around an entity-ticking square are part of that settled state: the inner
/// ring is the block-ticking band that ticket propagation keeps active one
/// chunk beyond the entity-ticking square, and the outer ring keeps every
/// ticking chunk's 5x5 full neighborhood complete. Without them the fixture
/// measures a world still streaming its rings into place — ring publications
/// drag the edge band across the readiness thresholds and every crossing
/// rebuilds the ticking snapshot, which dominates the p95 tail these probes
/// exist to measure.
fn insert_neighborhood_ring_chunk(
    world: &Arc<World>,
    pos: ChunkPos,
    load_level: ChunkTicketLevel,
    simulation_level: Option<ChunkTicketLevel>,
    with_floor: bool,
) -> Arc<ChunkHolder> {
    let min_y = world.get_min_y();
    let height = world.get_height();
    let proto = Chunk::new(
        Sections::from_owned(fixture_sections(world, with_floor)),
        pos,
        min_y,
        height,
        Arc::downgrade(world),
    );
    let _ = proto.promote_to_full();
    let holder = Arc::new(ChunkHolder::new(
        pos,
        load_level,
        simulation_level,
        min_y,
        height,
    ));
    holder.insert_chunk(proto, ChunkStatus::Full);
    let _ = world.chunk_map.chunks.insert_sync(pos, Arc::clone(&holder));
    world.on_entity_chunk_loaded(pos);
    world.update_entity_chunk_visibility(pos, holder.entity_visibility());
    world
        .chunk_map
        .activate_block_entities(slice::from_ref(&holder));
    holder
}

/// Fills the two rings around the chunk rectangle `[min_cx, max_cx] x
/// [min_cz, max_cz]` with full neighborhood chunks so the fixture square starts
/// settled: no readiness transitions and no ticking snapshot rebuilds during
/// the measured window.
fn insert_neighborhood_rings(
    world: &Arc<World>,
    min_cx: i32,
    max_cx: i32,
    min_cz: i32,
    max_cz: i32,
    with_floor: bool,
) {
    let rings = [
        (
            1i32,
            ChunkTicketLevel::BLOCK_TICKING_CHUNK,
            Some(ChunkTicketLevel::BLOCK_TICKING_CHUNK),
        ),
        (2i32, ChunkTicketLevel::FULL_CHUNK, None),
    ];
    for (ring, load_level, simulation_level) in rings {
        let (lo_x, hi_x) = (min_cx - ring, max_cx + ring);
        let (lo_z, hi_z) = (min_cz - ring, max_cz + ring);
        for cx in lo_x..=hi_x {
            for cz in lo_z..=hi_z {
                if cx > lo_x && cx < hi_x && cz > lo_z && cz < hi_z {
                    continue;
                }
                let _ = insert_neighborhood_ring_chunk(
                    world,
                    ChunkPos::new(cx, cz),
                    load_level,
                    simulation_level,
                    with_floor,
                );
            }
        }
    }
}

fn build_terrain_floor(world: &Arc<World>, radius_chunks: i32) {
    for cx in -radius_chunks..=radius_chunks {
        for cz in -radius_chunks..=radius_chunks {
            let _ = insert_entity_ticking_chunk(world, ChunkPos::new(cx, cz));
        }
    }
    insert_neighborhood_rings(
        world,
        -radius_chunks,
        radius_chunks,
        -radius_chunks,
        radius_chunks,
        false,
    );
    let _ = world.chunk_map.rebuild_ticking_chunk_snapshot();

    let stone = vanilla_blocks::STONE.default_state();
    let dirt = vanilla_blocks::DIRT.default_state();
    let grass = vanilla_blocks::GRASS_BLOCK.default_state();
    let min_coord = -radius_chunks * 16;
    let max_coord = (radius_chunks + 1) * 16 - 1;
    for x in min_coord..=max_coord {
        for z in min_coord..=max_coord {
            let _ = world.set_block(BlockPos::new(x, 62, z), stone, UpdateFlags::empty());
            let _ = world.set_block(BlockPos::new(x, 63, z), dirt, UpdateFlags::empty());
            let _ = world.set_block(BlockPos::new(x, 64, z), grass, UpdateFlags::empty());
        }
    }
}

fn spawn_mob_at(world: &Arc<World>, entity_type: EntityTypeRef, pos: BlockPos) -> bool {
    // Keep the fixed-size stress fixture independent of administrator spawn limits.
    let mut config = world.performance_config();
    config.natural_monster_type_limit_per_chunk = 0;
    config.natural_animal_type_limit_per_chunk = 0;
    world.set_performance_config(config);
    spawn_entity(
        world,
        EntitySpawnRequest {
            entity_type,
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
    )
    .is_ok()
}

fn run_command_for_source(server: &Server, source: CommandSource, command: &str) {
    let chain = {
        let dispatcher = server.command_dispatcher.read();
        let parse = dispatcher.parse(command, source.clone());
        dispatcher.context_chain(parse)
    };
    let chain = match chain {
        Ok(chain) => chain,
        Err(error) => panic!("command '{command}' should parse: {error}"),
    };
    let mut execution = CommandExecutionContext::for_source(&source);
    execution.queue_initial_command(chain, source, CommandResultCallback::empty());
    assert!(
        matches!(execution.run(), ExecutionStop::Completed),
        "command '{command}' should complete"
    );
}

fn decode_last_system_chat(packets: &SyncMutex<Vec<EncodedPacket>>) -> TextComponent {
    let guard = packets.lock();
    let Some(packet) = guard.iter().rev().find(|pkt| {
        let mut cursor = Cursor::new(pkt.encoded_data.as_slice());
        VarInt::read(&mut cursor).is_ok()
            && matches!(VarInt::read(&mut cursor), Ok(id) if id.0 == C_SYSTEM_CHAT)
    }) else {
        panic!("expected at least one C_SYSTEM_CHAT packet");
    };
    let mut cursor = Cursor::new(packet.encoded_data.as_slice());
    assert!(VarInt::read(&mut cursor).is_ok());
    let id = VarInt::read(&mut cursor).expect("packet id should decode");
    assert_eq!(id.0, C_SYSTEM_CHAT);
    TextComponent::read(&mut cursor).expect("system chat TextComponent should decode cleanly")
}

fn collect_click_events(component: &TextComponent, out: &mut Vec<ClickEvent>) {
    if let Some(click) = &component.interactions.click {
        out.push(click.clone());
    }
    for child in &component.children {
        collect_click_events(child, out);
    }
}

fn flatten_plain_text(component: &TextComponent, out: &mut String) {
    if let Content::Text { text } = &component.content {
        out.push_str(text);
    }
    for child in &component.children {
        flatten_plain_text(child, out);
    }
}

fn build_three_dimension_server() -> (Runtime, Arc<Server>, TestWorld, TestWorld, TestWorld) {
    init_globals();
    let overworld = fresh_test_world("overworld");
    let nether = create_test_world_with_time_source(
        Identifier::vanilla_static("the_nether"),
        Difficulty::Normal,
        &vanilla_dimension_types::THE_NETHER,
        GameTimeSource::Derived(Arc::clone(&overworld.world.game_time)),
    );
    let the_end = create_test_world_with_time_source(
        Identifier::vanilla_static("the_end"),
        Difficulty::Normal,
        &vanilla_dimension_types::THE_END,
        GameTimeSource::Derived(Arc::clone(&overworld.world.game_time)),
    );
    let runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime should build");
    let server = runtime.block_on(async {
        let domain = ResolvedDomainConfig {
            name: overworld.world.domain().to_owned(),
            default_world: overworld.world.key.clone(),
            worlds: vec![
                overworld.world.key.clone(),
                nether.world.key.clone(),
                the_end.world.key.clone(),
            ],
        };
        let worlds = [
            Arc::clone(&overworld.world),
            Arc::clone(&nether.world),
            Arc::clone(&the_end.world),
        ];
        test_server_with_worlds_and_config(
            domain.name.clone(),
            slice::from_ref(&domain),
            &worlds,
            PermissionSubjectIndex::new(),
            test_runtime_config(16),
        )
        .await
        .expect("3-dimension test server should build")
    });
    (runtime, server, overworld, nether, the_end)
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end command test verifies pagination, sorting, clipboard export, and toggle commands"
)]
fn msptcheck_command_pagination_sort_and_clipboard_export() {
    let (_runtime, server, overworld, _nether, _end) = build_three_dimension_server();
    let (conn, packets) = RecordingConnection::pair();
    let player = TestPlayerBuilder::new(Arc::clone(&overworld.world), "ProfilerAdmin", 10_001)
        .connection(conn)
        .server(&server)
        .build();
    let world = &overworld.world;
    assert!(server.online_players.insert(Arc::clone(&player)));
    assert!(world.add_player(Arc::clone(&player), ResetReason::InitialJoin));
    let _ = player.mark_joined_world();

    // Seed 115 distinct synthetic processes across 20 ticks to test TOP-100 cap and 10-page navigation.
    server.mspt_profiler.reset();
    for tick in 0..20u64 {
        server
            .mspt_profiler
            .record_tick_total(Duration::from_micros(22_000 + tick * 200));
        for idx in 0..115u64 {
            let name = format!("synthetic_proc_{idx:03}");
            let spike = if idx == 42 && tick == 5 { 18_000 } else { 0 };
            let dur = Duration::from_micros(10 + (115 - idx) * 8 + spike);
            server.mspt_profiler.record_dynamic_span(
                MsptCategory::Entity,
                "minecraft:overworld",
                &name,
                dur,
                (idx % 7) + 1,
                "steel-core/src/entity/manager/mod.rs",
                "Synthetic stress entry used to validate pagination and clipboard report export.",
            );
        }
    }

    let source = CommandSource::new(
        CommandSender::Player(Arc::clone(&player)),
        Arc::clone(&server),
    );

    // Page 1 (default)
    packets.lock().clear();
    run_command_for_source(&server, source.clone(), "msptcheck");
    let page1 = decode_last_system_chat(&packets);
    let mut text1 = String::new();
    flatten_plain_text(&page1, &mut text1);
    assert!(
        text1.contains("[Page 1/10]"),
        "expected Page 1/10, got:\n{text1}"
    );
    assert!(text1.contains("#1  "), "page 1 must contain rank #1");
    assert!(text1.contains("#10 "), "page 1 must contain rank #10");
    assert!(
        !text1.contains("#11 "),
        "page 1 must not spill into rank #11"
    );

    let mut clicks1 = Vec::new();
    collect_click_events(&page1, &mut clicks1);
    assert!(
        clicks1.iter().any(|c| matches!(
            c,
            ClickEvent::RunCommand { command } if command.as_ref() == "/msptcheck sort avg 2"
        )),
        "page 1 must include clickable Next page button"
    );
    let clipboard_text = clicks1
        .iter()
        .find_map(|c| match c {
            ClickEvent::CopyToClipboard { value } => Some(value.as_ref()),
            _ => None,
        })
        .expect("msptcheck must include a CopyToClipboard button");
    assert!(
        clipboard_text.len() <= MAX_CLIPBOARD_REPORT_BYTES,
        "clipboard payload ({} bytes) must stay below Minecraft NBT string limit",
        clipboard_text.len()
    );
    assert!(clipboard_text.contains("SteelMC MSPT Diagnostic Report (TOP-100)"));
    assert!(clipboard_text.contains("SPIKE #"));
    assert!(clipboard_text.contains("synthetic_proc_000"));
    assert!(clipboard_text.contains("Code Hotspots & Fix Hints"));

    // Page 2 must have both Prev and Next buttons and ranks #11..#20
    packets.lock().clear();
    run_command_for_source(&server, source.clone(), "msptcheck 2");
    let page2 = decode_last_system_chat(&packets);
    let mut text2 = String::new();
    flatten_plain_text(&page2, &mut text2);
    assert!(text2.contains("[Page 2/10]"));
    assert!(text2.contains("#11 "));
    assert!(text2.contains("#20 "));
    let mut clicks2 = Vec::new();
    collect_click_events(&page2, &mut clicks2);
    assert!(clicks2.iter().any(|c| matches!(
        c,
        ClickEvent::RunCommand { command } if command.as_ref() == "/msptcheck sort avg 1"
    )));
    assert!(clicks2.iter().any(|c| matches!(
        c,
        ClickEvent::RunCommand { command } if command.as_ref() == "/msptcheck sort avg 3"
    )));

    // Page 10 must contain rank #100 and no #101
    packets.lock().clear();
    run_command_for_source(&server, source.clone(), "msptcheck page 10");
    let page10 = decode_last_system_chat(&packets);
    let mut text10 = String::new();
    flatten_plain_text(&page10, &mut text10);
    assert!(text10.contains("[Page 10/10]"));
    assert!(text10.contains("#100"));
    assert!(!text10.contains("#101"));

    // Sort by max spike puts synthetic_proc_042 at rank #1
    packets.lock().clear();
    run_command_for_source(&server, source.clone(), "msptcheck sort max 1");
    let max_page = decode_last_system_chat(&packets);
    let mut max_text = String::new();
    flatten_plain_text(&max_page, &mut max_text);
    assert!(max_text.contains("Sort: max"));
    assert!(max_text.contains("synthetic_proc_042"));

    // Dump, off, on, reset
    packets.lock().clear();
    run_command_for_source(&server, source.clone(), "msptcheck dump");
    let dump_comp = decode_last_system_chat(&packets);
    let mut dump_clicks = Vec::new();
    collect_click_events(&dump_comp, &mut dump_clicks);
    assert!(
        dump_clicks
            .iter()
            .any(|c| matches!(c, ClickEvent::CopyToClipboard { .. }))
    );

    run_command_for_source(&server, source.clone(), "msptcheck off");
    assert!(!server.mspt_profiler.is_enabled());
    run_command_for_source(&server, source.clone(), "msptcheck on");
    assert!(server.mspt_profiler.is_enabled());
    run_command_for_source(&server, source.clone(), "msptcheck reset");
    assert_eq!(
        server
            .mspt_profiler
            .snapshot(MsptSortBy::Avg, 10)
            .sampled_ticks,
        0
    );

    // `/mspt` reports live MSPT & TPS from `TickRateManager`.
    {
        let mut manager = server.tick_rate_manager.write();
        for _ in 0..20 {
            manager.record_tick_time(8_250_000);
        }
    }
    packets.lock().clear();
    run_command_for_source(&server, source, "mspt");
    let mspt_comp = decode_last_system_chat(&packets);
    let mut mspt_text = String::new();
    flatten_plain_text(&mspt_comp, &mut mspt_text);
    assert!(
        mspt_text.contains("Current MSPT: 8.25ms"),
        "mspt output missing current MSPT: {mspt_text}"
    );
    assert!(
        mspt_text.contains("TPS (5s / 1m / 5m / 15m): 20.0"),
        "mspt output missing TPS: {mspt_text}"
    );
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end mixed workload probe constructs realistic chunks, mobs, block entities, redstone, fluids, and executes real server ticks"
)]
fn mspt_probe_real_mixed_server_workload_top_100() {
    let (runtime, server, overworld, _nether, _end) = build_three_dimension_server();
    let world = &overworld.world;

    // 7x7 = 49 loaded EntityTicking chunks with solid grass/dirt/stone terrain.
    build_terrain_floor(world, 3);

    // Populate diverse random-tickable blocks, crops, fluids, redstone, and block entities.
    let mut placed_be = 0usize;
    let be_blocks = [
        &vanilla_blocks::FURNACE,
        &vanilla_blocks::BLAST_FURNACE,
        &vanilla_blocks::SMOKER,
        &vanilla_blocks::HOPPER,
        &vanilla_blocks::CHEST,
        &vanilla_blocks::BREWING_STAND,
        &vanilla_blocks::BEACON,
        &vanilla_blocks::CAMPFIRE,
    ];
    for (idx, block) in be_blocks.iter().enumerate() {
        for rep in 0..4i32 {
            let x = -24 + (idx as i32) * 6;
            let z = -24 + rep * 12;
            let _ = world.set_block(
                BlockPos::new(x, 65, z),
                block.default_state(),
                UpdateFlags::UPDATE_ALL,
            );
            placed_be += 1;
        }
    }

    // Crops, saplings, leaves, farmland for random tick workload.
    for x in (-20..=20).step_by(2) {
        for z in (12..=28).step_by(2) {
            let _ = world.set_block(
                BlockPos::new(x, 64, z),
                vanilla_blocks::FARMLAND.default_state(),
                UpdateFlags::empty(),
            );
            let crop = if (x + z) % 4 == 0 {
                vanilla_blocks::WHEAT.default_state()
            } else {
                vanilla_blocks::OAK_SAPLING.default_state()
            };
            let _ = world.set_block(BlockPos::new(x, 65, z), crop, UpdateFlags::empty());
            let _ = world.set_block(
                BlockPos::new(x, 70, z),
                vanilla_blocks::OAK_LEAVES.default_state(),
                UpdateFlags::empty(),
            );
        }
    }

    // Water channels for fluid ticks + redstone / pistons / note blocks for scheduled ticks & block events.
    for i in 0..16i32 {
        let wp = BlockPos::new(-30 + i * 2, 65, -30);
        let _ = world.set_block(
            wp,
            vanilla_blocks::WATER.default_state(),
            UpdateFlags::UPDATE_ALL,
        );
        world.schedule_fluid_tick_default(wp, &vanilla_fluids::WATER, 1);

        let rp = BlockPos::new(-30 + i * 2, 65, -34);
        let _ = world.set_block(
            rp,
            vanilla_blocks::REPEATER.default_state(),
            UpdateFlags::UPDATE_ALL,
        );
        world.schedule_block_tick_default(rp, &vanilla_blocks::REPEATER, 1);

        let op = BlockPos::new(-30 + i * 2, 65, -36);
        let _ = world.set_block(
            op,
            vanilla_blocks::OBSERVER.default_state(),
            UpdateFlags::UPDATE_ALL,
        );
        world.schedule_block_tick_default(op, &vanilla_blocks::OBSERVER, 1);

        let np = BlockPos::new(-30 + i * 2, 65, -38);
        let _ = world.set_block(
            np,
            vanilla_blocks::NOTE_BLOCK.default_state(),
            UpdateFlags::UPDATE_ALL,
        );
        world.block_event(np, &vanilla_blocks::NOTE_BLOCK, 0, 1);
    }

    // Spawn 256+ real vanilla entities across 32 distinct entity types.
    let entity_roster: &[EntityTypeRef] = &[
        &vanilla_entities::ZOMBIE,
        &vanilla_entities::SKELETON,
        &vanilla_entities::CREEPER,
        &vanilla_entities::SPIDER,
        &vanilla_entities::ENDERMAN,
        &vanilla_entities::VILLAGER,
        &vanilla_entities::COW,
        &vanilla_entities::SHEEP,
        &vanilla_entities::PIG,
        &vanilla_entities::CHICKEN,
        &vanilla_entities::WOLF,
        &vanilla_entities::HORSE,
        &vanilla_entities::IRON_GOLEM,
        &vanilla_entities::SLIME,
        &vanilla_entities::WITCH,
        &vanilla_entities::DROWNED,
        &vanilla_entities::PILLAGER,
        &vanilla_entities::FOX,
        &vanilla_entities::CAT,
        &vanilla_entities::RABBIT,
        &vanilla_entities::BAT,
        &vanilla_entities::SQUID,
        &vanilla_entities::AXOLOTL,
        &vanilla_entities::VINDICATOR,
        &vanilla_entities::EVOKER,
        &vanilla_entities::LLAMA,
        &vanilla_entities::PIGLIN,
        &vanilla_entities::BLAZE,
        &vanilla_entities::MINECART,
        &vanilla_entities::OAK_BOAT,
        &vanilla_entities::ARMOR_STAND,
        &vanilla_entities::EXPERIENCE_ORB,
    ];
    let per_type = if cfg!(debug_assertions) { 2 } else { 8 };
    let mut spawned = 0usize;
    for (t_idx, &etype) in entity_roster.iter().enumerate() {
        for copy in 0..per_type {
            let x = -36 + ((t_idx * 3 + copy * 5) as i32 % 72);
            let z = -36 + ((t_idx * 7 + copy * 11) as i32 % 72);
            if spawn_mob_at(world, etype, BlockPos::new(x, 65, z)) {
                spawned += 1;
            }
        }
    }
    assert!(
        spawned >= entity_roster.len(),
        "expected diverse entities to spawn, spawned={spawned}"
    );

    // Attach a live test player at center so AI, despawn checks, spawners, and EntityTracker run realistically.
    let (conn, packets) = RecordingConnection::pair();
    let player = TestPlayerBuilder::new(Arc::clone(world), "BenchPlayer", 20_001)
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

    // Warmup 2 ticks, then reset profiler for clean steady-state measurement.
    runtime.block_on(async {
        for warmup in 1..=2u64 {
            let _ = server.tick_worlds_game(&workers, warmup, true).await;
        }
    });
    server.mspt_profiler.reset();

    let ticks = stress_ticks(80, 6);
    runtime.block_on(async {
        for tick in 1..=ticks as u64 {
            // Re-seed periodic redstone/water/block-event activity every 4 ticks so steady state stays busy.
            if tick.is_multiple_of(4) {
                for i in 0..8i32 {
                    world.schedule_block_tick_default(
                        BlockPos::new(-30 + i * 2, 65, -34),
                        &vanilla_blocks::REPEATER,
                        1,
                    );
                    world.schedule_fluid_tick_default(
                        BlockPos::new(-30 + i * 2, 65, -30),
                        &vanilla_fluids::WATER,
                        1,
                    );
                    world.block_event(
                        BlockPos::new(-30 + i * 2, 65, -38),
                        &vanilla_blocks::NOTE_BLOCK,
                        0,
                        1,
                    );
                }
            }
            let t0 = Instant::now();
            server
                .tick_worlds_game(&workers, tick + 2, true)
                .await
                .expect("real world tick should succeed");
            server.mspt_profiler.record_tick_total(t0.elapsed());
        }
    });

    let ctx = server.mspt_server_context();
    let snapshot = server
        .mspt_profiler
        .snapshot(MsptSortBy::Avg, MAX_TOP_ENTRIES);
    let full_report = server
        .mspt_profiler
        .format_full_report(MsptSortBy::Avg, Some(&ctx));
    emit_ci_report_section(
        "04_mixed_workload",
        &format!(
            "Mixed Server Workload (49 chunks, {spawned} entities across {} types, {placed_be} block entities, {ticks} ticks)",
            entity_roster.len()
        ),
        &full_report,
    );

    // Verify profiler actually captured real diverse subsystems and entities.
    assert_eq!(snapshot.sampled_ticks, ticks as u64);
    assert!(
        snapshot.entries.len() >= 25,
        "expected >= 25 real profiled processes in mixed workload, got {}",
        snapshot.entries.len()
    );
    assert!(
        snapshot
            .entries
            .iter()
            .any(|e| e.category == MsptCategory::Entity && e.name.starts_with("entity:")),
        "expected per-entity-type samples"
    );
    assert!(
        snapshot
            .entries
            .iter()
            .any(|e| e.category == MsptCategory::Chunk),
        "expected chunk phase samples"
    );
    assert!(
        snapshot
            .entries
            .iter()
            .any(|e| e.category == MsptCategory::Tracker),
        "expected entity tracker samples"
    );

    // Verify `/msptcheck` executes cleanly against the real workload data and produces a valid clipboard report.
    packets.lock().clear();
    let source = CommandSource::new(
        CommandSender::Player(Arc::clone(&player)),
        Arc::clone(&server),
    );
    run_command_for_source(&server, source, "msptcheck");
    let chat = decode_last_system_chat(&packets);
    let mut clicks = Vec::new();
    collect_click_events(&chat, &mut clicks);
    let clip = clicks
        .iter()
        .find_map(|c| match c {
            ClickEvent::CopyToClipboard { value } => Some(value.as_ref()),
            _ => None,
        })
        .expect("live /msptcheck must include CopyToClipboard button");
    assert!(clip.len() <= MAX_CLIPBOARD_REPORT_BYTES);
    assert!(clip.contains("entity:"));
}

#[test]
fn mspt_probe_entity_crowd_collision_and_ai() {
    let (runtime, server, overworld, _nether, _end) = build_three_dimension_server();
    let world = &overworld.world;
    build_terrain_floor(world, 2);

    let crowd_types: &[EntityTypeRef] = &[
        &vanilla_entities::ZOMBIE,
        &vanilla_entities::SKELETON,
        &vanilla_entities::VILLAGER,
        &vanilla_entities::COW,
        &vanilla_entities::SHEEP,
        &vanilla_entities::CREEPER,
    ];
    let per_type = if cfg!(debug_assertions) { 5 } else { 30 };
    let mut spawned = 0usize;
    for (idx, &etype) in crowd_types.iter().enumerate() {
        for i in 0..per_type {
            // Pack mobs tightly into a 16x16 pen so collision/pushing/AI/pathfinding are heavily stressed.
            let x = -8 + ((idx * 3 + i) as i32 % 16);
            let z = -8 + ((idx * 5 + i * 2) as i32 % 16);
            if spawn_mob_at(world, etype, BlockPos::new(x, 65, z)) {
                spawned += 1;
            }
        }
    }

    let (conn, _packets) = RecordingConnection::pair();
    let player = TestPlayerBuilder::new(Arc::clone(world), "CrowdWatcher", 20_002)
        .connection(conn)
        .server(&server)
        .build();
    player.base().set_position_local(DVec3::new(0.5, 65.0, 0.5));
    assert!(server.online_players.insert(Arc::clone(&player)));
    assert!(world.add_player(Arc::clone(&player), ResetReason::InitialJoin));
    let _ = player.mark_joined_world();
    let view = PlayerChunkView::new(ChunkPos::new(0, 0), 3);
    world
        .entity_tracker()
        .update_player(&player, &view, |_| true);

    let workers =
        WorldTickWorkers::spawn(server.worlds.values()).expect("world tick workers should start");
    // The terrain fixture queues light work through normal block updates. Drain
    // setup before profiling so the first sample measures steady entity/collision
    // work rather than construction of the 5x5 test arena.
    let warmup_ticks = stress_warmup_ticks();
    runtime.block_on(async {
        for warmup in 1..=warmup_ticks {
            server
                .tick_worlds_game(&workers, warmup, true)
                .await
                .expect("crowd setup warmup should succeed");
        }
    });
    server.mspt_profiler.reset();
    let ticks = stress_ticks(60, 5);
    let mut elapsed_ms = Vec::with_capacity(ticks);
    let ticking_start = world.entity_manager().ticking_entity_count();
    runtime.block_on(async {
        for tick in 1..=ticks as u64 {
            let t0 = Instant::now();
            server
                .tick_worlds_game(&workers, tick + warmup_ticks, true)
                .await
                .expect("crowd tick should succeed");
            let elapsed = t0.elapsed();
            elapsed_ms.push(elapsed.as_secs_f64() * 1000.0);
            server.mspt_profiler.record_tick_total(elapsed);
        }
    });

    let ctx = server.mspt_server_context();
    let report = server
        .mspt_profiler
        .format_full_report(MsptSortBy::Avg, Some(&ctx));
    let diagnostics = crowd_benchmark_diagnostics(
        &elapsed_ms,
        warmup_ticks,
        ticking_start,
        world.entity_manager().ticking_entity_count(),
    );
    let report = format!("{report}\n{diagnostics}");
    emit_ci_report_section(
        "02_entity_crowd",
        &format!("Entity Crowd Stress ({spawned} packed mobs in 16x16, {ticks} ticks)"),
        &report,
    );
    assert_crowd_profiler_rows(&server.mspt_profiler);
}

fn assert_crowd_profiler_rows(profiler: &MsptProfiler) {
    let snapshot = profiler.snapshot(MsptSortBy::Avg, 100);
    for phase in [
        "mob_tick.ai.goals.cleanup",
        "mob_tick.ai.goals.select",
        "mob_tick.ai.goals.can_use",
        "mob_tick.ai.goals.running",
    ] {
        assert!(
            snapshot.entries.iter().any(|entry| entry.name == phase),
            "crowd report must include {phase}"
        );
    }

    assert!(
        snapshot
            .entries
            .iter()
            .any(|entry| entry.name.starts_with("goal.can_use:")),
        "crowd report must attribute goal start predicates by type"
    );
    assert!(
        profiler
            .snapshot(MsptSortBy::Avg, 20)
            .entries
            .iter()
            .any(|e| e.name.starts_with("entity:"))
    );
}

#[test]
fn mspt_probe_chunk_random_ticks_fluids_and_block_entities() {
    let (runtime, server, overworld, _nether, _end) = build_three_dimension_server();
    let world = &overworld.world;
    build_terrain_floor(world, 3);
    let _ = world.set_game_rule(&RANDOM_TICK_SPEED, 12);

    // Dense grid of ticking block entities (hoppers, furnaces, smokers, blast furnaces, beacons).
    let mut be_count = 0usize;
    for x in (-24i32..=24).step_by(6) {
        for z in (-24i32..=24).step_by(6) {
            let block = match (x + z).rem_euclid(5) {
                0 => &vanilla_blocks::HOPPER,
                1 => &vanilla_blocks::FURNACE,
                2 => &vanilla_blocks::BLAST_FURNACE,
                3 => &vanilla_blocks::SMOKER,
                _ => &vanilla_blocks::BREWING_STAND,
            };
            let _ = world.set_block(
                BlockPos::new(x, 65, z),
                block.default_state(),
                UpdateFlags::UPDATE_ALL,
            );
            be_count += 1;
        }
    }

    // Dense farmland + wheat + saplings across 49 chunks for heavy random-tick pressure.
    for x in (-40..=40).step_by(3) {
        for z in (-40..=40).step_by(3) {
            let _ = world.set_block(
                BlockPos::new(x, 64, z),
                vanilla_blocks::FARMLAND.default_state(),
                UpdateFlags::empty(),
            );
            let _ = world.set_block(
                BlockPos::new(x, 65, z),
                vanilla_blocks::WHEAT.default_state(),
                UpdateFlags::empty(),
            );
        }
    }

    let workers =
        WorldTickWorkers::spawn(server.worlds.values()).expect("world tick workers should start");
    // Settle fixture block/light updates before measurement; otherwise the first
    // timed tick absorbs the full initial light propagation over the 7x7 arena.
    runtime.block_on(async {
        for warmup in 1..=2u64 {
            server
                .tick_worlds_game(&workers, warmup, true)
                .await
                .expect("random-tick setup warmup should succeed");
        }
    });
    server.mspt_profiler.reset();
    let ticks = stress_ticks(60, 5);
    runtime.block_on(async {
        for tick in 1..=ticks as u64 {
            let t0 = Instant::now();
            server
                .tick_worlds_game(&workers, tick + 2, true)
                .await
                .expect("chunk/BE tick should succeed");
            server.mspt_profiler.record_tick_total(t0.elapsed());
        }
    });

    let ctx = server.mspt_server_context();
    let report = server
        .mspt_profiler
        .format_full_report(MsptSortBy::Avg, Some(&ctx));
    emit_ci_report_section(
        "03_random_ticks_be",
        &format!("Chunk Random Ticks (speed=12) + {be_count} Block Entities ({ticks} ticks)"),
        &report,
    );
    let snap = server.mspt_profiler.snapshot(MsptSortBy::Avg, 50);
    assert!(
        snap.entries.iter().any(|e| e.name == "chunk.random_ticks"),
        "expected chunk.random_ticks to be recorded"
    );
}

#[test]
fn mspt_probe_idle_dimensions_baseline() {
    let (runtime, server, _overworld, _nether, _end) = build_three_dimension_server();
    let workers =
        WorldTickWorkers::spawn(server.worlds.values()).expect("world tick workers should start");
    server.mspt_profiler.reset();

    let ticks = stress_ticks(120, 20);
    runtime.block_on(async {
        for tick in 1..=ticks as u64 {
            let t0 = Instant::now();
            server
                .tick_worlds_game(&workers, tick, true)
                .await
                .expect("idle tick should succeed");
            server.mspt_profiler.record_tick_total(t0.elapsed());
        }
    });

    let ctx = server.mspt_server_context();
    let snap = server.mspt_profiler.snapshot(MsptSortBy::Avg, 30);
    let report = server
        .mspt_profiler
        .format_full_report(MsptSortBy::Avg, Some(&ctx));
    emit_ci_report_section(
        "01_idle",
        &format!("Idle 3-Dimension Baseline ({ticks} ticks)"),
        &report,
    );
    assert_eq!(snap.sampled_ticks, ticks as u64);
    if !cfg!(debug_assertions) {
        assert!(
            snap.avg_tick_ms < 5.0,
            "idle 3-dimension server avg tick should be < 5.0ms in release/evidence, got {:.3}ms",
            snap.avg_tick_ms
        );
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "the probe keeps fixture, warmup, measurement and assertion in one readable scenario"
)]
fn mspt_probe_single_player_survival() {
    let (runtime, server, overworld, _nether, _end) = build_three_dimension_server();
    let world = &overworld.world;

    // 11x11 = 121 loaded chunks around one survival player with flat terrain
    // floor by default; STEEL_MSPT_SINGLE_PLAYER_RADIUS=23 reproduces the
    // ~2209-chunk world a real view-distance-12 player keeps loaded.
    let radius_chunks = single_player_radius_chunks(5, 3);
    for cx in -radius_chunks..=radius_chunks {
        for cz in -radius_chunks..=radius_chunks {
            let _ = insert_entity_ticking_chunk_with_floor(world, ChunkPos::new(cx, cz), true);
        }
    }
    insert_neighborhood_rings(
        world,
        -radius_chunks,
        radius_chunks,
        -radius_chunks,
        radius_chunks,
        true,
    );
    let _ = world.chunk_map.rebuild_ticking_chunk_snapshot();

    // Realistic survival mob distribution: a few close, some in DAB ring, most distant (EAR).
    let mob_types: &[EntityTypeRef] = &[
        &vanilla_entities::COW,
        &vanilla_entities::SHEEP,
        &vanilla_entities::PIG,
        &vanilla_entities::CHICKEN,
        &vanilla_entities::ZOMBIE,
        &vanilla_entities::SKELETON,
        &vanilla_entities::CREEPER,
        &vanilla_entities::SPIDER,
        &vanilla_entities::VILLAGER,
    ];
    let mob_count_target = if cfg!(debug_assertions) { 18 } else { 60 };
    let mut spawned = 0usize;
    for i in 0..mob_count_target {
        let etype = mob_types[i % mob_types.len()];
        // Ring distances: 10% close (10 blocks), 25% DAB (20 blocks), 65% distant (44-76 blocks).
        let ring = if i % 10 == 0 {
            10.0
        } else if i % 4 == 0 {
            20.0
        } else {
            44.0 + ((i % 4) as f64) * 10.0
        };
        let angle = (i as f64) * 2.399_963;
        let x = (ring * angle.cos()).round() as i32;
        let z = (ring * angle.sin()).round() as i32;
        if spawn_mob_at(world, etype, BlockPos::new(x, 65, z)) {
            spawned += 1;
        }
    }

    let (conn, _packets) = RecordingConnection::pair();
    let player = TestPlayerBuilder::new(Arc::clone(world), "SoloPlayer", 30_001)
        .connection(conn)
        .server(&server)
        .build();
    player.base().set_position_local(DVec3::new(0.5, 65.0, 0.5));
    assert!(server.online_players.insert(Arc::clone(&player)));
    assert!(world.add_player(Arc::clone(&player), ResetReason::InitialJoin));
    let _ = player.mark_joined_world();
    let view = PlayerChunkView::new(ChunkPos::new(0, 0), radius_chunks as u8);
    world
        .entity_tracker()
        .update_player(&player, &view, |_| true);

    let workers =
        WorldTickWorkers::spawn(server.worlds.values()).expect("world tick workers should start");

    // Warmup 25 ticks so fresh-spawn immunity (20 ticks) settles into realistic steady state.
    let warmup_ticks = if cfg!(debug_assertions) { 4 } else { 25 };
    runtime.block_on(async {
        for warmup in 1..=warmup_ticks {
            let _ = server.tick_worlds_game(&workers, warmup, true).await;
        }
    });
    server.mspt_profiler.reset();

    let ticks = stress_ticks(80, 6);
    let half = (ticks / 2).max(1) as u64;
    runtime.block_on(async {
        for tick in 1..=ticks as u64 {
            // Second half: player starts running east so predictive wake-up activates ahead.
            if tick > half {
                let step = (tick - half) as f64;
                let _ = player.try_set_position(DVec3::new(0.5 + step * 0.35, 65.0, 0.5));
            }
            let t0 = Instant::now();
            let simulated = server
                .tick_worlds_game(&workers, warmup_ticks + tick, true)
                .await
                .expect("solo survival tick should succeed");
            server
                .mspt_profiler
                .record_tick_total_measured(t0.elapsed(), Some(simulated));
        }
    });

    let ctx = server.mspt_server_context();
    let report = server
        .mspt_profiler
        .format_full_report(MsptSortBy::Avg, Some(&ctx));
    let chunk_count = (radius_chunks * 2 + 1) * (radius_chunks * 2 + 1);
    emit_ci_report_section(
        "05_single_player_survival",
        &format!(
            "Single-Player Survival ({chunk_count} chunks, {spawned} mobs, 1 player stationary+moving, {ticks} ticks)"
        ),
        &report,
    );
    let snap = server.mspt_profiler.snapshot(MsptSortBy::Avg, 30);
    assert_eq!(snap.sampled_ticks, ticks as u64);
    // The world keeps a player online for the whole probe, so every tick must be
    // classified as simulated. This is what stops an idle-averaged MSPT number
    // from being reported as if it described a live server.
    assert!(
        snap.active_ticks >= ticks as u64 * 9 / 10,
        "a probe with a joined player must report nearly every tick as simulated, got {} of {}",
        snap.active_ticks,
        ticks
    );
    assert!(
        snap.steady_avg_tick_ms.is_some(),
        "single-player survival must produce a simulated-tick average"
    );
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "100-player scale benchmark sets up grid, players, mobs, warmup, and profiling loop"
)]
fn mspt_probe_hundred_players_scale() {
    let (runtime, server, overworld, _nether, _end) = build_three_dimension_server();
    let world = &overworld.world;

    // 100 players in release/evidence (16 in debug) across a 10x10 grid spaced 48 blocks apart.
    let grid_side: i32 = if cfg!(debug_assertions) { 4 } else { 10 };
    let spacing = 48i32;
    let half_span = (grid_side * spacing) / 2;
    let min_chunk = (-half_span - 32).div_euclid(16);
    let max_chunk = (half_span + 32).div_euclid(16);
    let mut chunk_count = 0usize;
    for cx in min_chunk..=max_chunk {
        for cz in min_chunk..=max_chunk {
            let _ = insert_entity_ticking_chunk_with_floor(world, ChunkPos::new(cx, cz), true);
            chunk_count += 1;
        }
    }
    insert_neighborhood_rings(world, min_chunk, max_chunk, min_chunk, max_chunk, true);
    let _ = world.chunk_map.rebuild_ticking_chunk_snapshot();

    let mob_types: &[EntityTypeRef] = &[
        &vanilla_entities::COW,
        &vanilla_entities::SHEEP,
        &vanilla_entities::PIG,
        &vanilla_entities::ZOMBIE,
        &vanilla_entities::SKELETON,
        &vanilla_entities::VILLAGER,
    ];

    let mut players = Vec::with_capacity((grid_side * grid_side) as usize);
    let mut packet_sinks = Vec::with_capacity((grid_side * grid_side) as usize);
    let mut spawned_mobs = 0usize;
    let mut player_idx = 0i32;
    for gx in 0..grid_side {
        for gz in 0..grid_side {
            let px = f64::from(-half_span + gx * spacing + 24);
            let pz = f64::from(-half_span + gz * spacing + 24);
            let (conn, packets) = RecordingConnection::pair();
            let player = TestPlayerBuilder::new(
                Arc::clone(world),
                format!("Player{player_idx:03}"),
                40_000 + player_idx,
            )
            .connection(conn)
            .server(&server)
            .build();
            player.base().set_position_local(DVec3::new(px, 65.0, pz));
            assert!(server.online_players.insert(Arc::clone(&player)));
            assert!(world.add_player(Arc::clone(&player), ResetReason::InitialJoin));
            let _ = player.mark_joined_world();
            let cpos = ChunkPos::from_entity_pos(DVec3::new(px, 65.0, pz));
            let view = PlayerChunkView::new(cpos, 3);
            world
                .entity_tracker()
                .update_player(&player, &view, |_| true);
            players.push((player, px, pz, player_idx % 2 == 0));
            packet_sinks.push(packets);

            // Spawn 4 mobs per player at varied distances (near, DAB, distant EAR).
            let offsets = [(10, 0), (18, 8), (-26, 12), (34, -18)];
            for (oi, (dx, dz)) in offsets.iter().enumerate() {
                let etype = mob_types[(player_idx as usize + oi) % mob_types.len()];
                let pos = BlockPos::new(px as i32 + dx, 65, pz as i32 + dz);
                if spawn_mob_at(world, etype, pos) {
                    spawned_mobs += 1;
                }
            }
            player_idx += 1;
        }
    }

    let workers =
        WorldTickWorkers::spawn(server.worlds.values()).expect("world tick workers should start");

    let warmup_ticks = if cfg!(debug_assertions) { 4 } else { 25 };
    runtime.block_on(async {
        for warmup in 1..=warmup_ticks {
            let _ = server.tick_worlds_game(&workers, warmup, true).await;
        }
    });
    server.mspt_profiler.reset();

    let ticks = stress_ticks(60, 4);
    runtime.block_on(async {
        for tick in 1..=ticks as u64 {
            // Half the players actively move each tick to exercise predictive corridors + spatial grid.
            for (player, base_x, base_z, is_mover) in &players {
                if *is_mover {
                    let offset = (tick as f64) * 0.3;
                    let _ = player.try_set_position(DVec3::new(base_x + offset, 65.0, *base_z));
                }
            }
            let t0 = Instant::now();
            server
                .tick_worlds_game(&workers, warmup_ticks + tick, true)
                .await
                .expect("100-player tick should succeed");
            server.mspt_profiler.record_tick_total(t0.elapsed());
        }
    });

    let ctx = server.mspt_server_context();
    let report = server
        .mspt_profiler
        .format_full_report(MsptSortBy::Avg, Some(&ctx));
    emit_ci_report_section(
        "06_hundred_players_scale",
        &format!(
            "100-Player Scale Test ({} players, {chunk_count} chunks, {spawned_mobs} mobs, {ticks} ticks)",
            players.len()
        ),
        &report,
    );
    let snap = server.mspt_profiler.snapshot(MsptSortBy::Avg, 30);
    assert_eq!(snap.sampled_ticks, ticks as u64);
    assert_eq!(packet_sinks.len(), players.len());
}

#[test]
fn smart_activation_wakes_entities_predictively_on_player_movement() {
    let (runtime, server, overworld, _nether, _end) = build_three_dimension_server();
    let world = &overworld.world;
    for cx in -4..=5 {
        for cz in -2..=2 {
            let _ = insert_entity_ticking_chunk_with_floor(world, ChunkPos::new(cx, cz), true);
        }
    }
    insert_neighborhood_rings(world, -4, 5, -2, 2, true);
    let _ = world.chunk_map.rebuild_ticking_chunk_snapshot();

    // Spawn a cow 40 blocks east (outside animal activation range 24, inside predictive reach 48).
    let cow = spawn_entity(
        world,
        EntitySpawnRequest {
            entity_type: &vanilla_entities::COW,
            placement: EntitySpawnPlacement::Block {
                pos: BlockPos::new(40, 65, 0),
                try_move_down: false,
                moved_up: false,
            },
            reason: EntitySpawnReason::Natural,
            finalize_spawn: true,
            play_ambient_sound: false,
            item_stack: None,
            user_is_operator: true,
        },
    )
    .expect("cow should spawn");

    let (conn, _packets) = RecordingConnection::pair();
    let player = TestPlayerBuilder::new(Arc::clone(world), "MoverPlayer", 31_001)
        .connection(conn)
        .server(&server)
        .build();
    player.base().set_position_local(DVec3::new(0.5, 65.0, 0.5));
    assert!(server.online_players.insert(Arc::clone(&player)));
    assert!(world.add_player(Arc::clone(&player), ResetReason::InitialJoin));
    let _ = player.mark_joined_world();

    let workers =
        WorldTickWorkers::spawn(server.worlds.values()).expect("world tick workers should start");

    // Advance 25 ticks while player stands still so the cow passes its 20-tick spawn immunity.
    runtime.block_on(async {
        for tick in 1..=25u64 {
            let _ = server.tick_worlds_game(&workers, tick, true).await;
        }
    });

    // Three live-state immunities in `entity_tick_decision` would otherwise make
    // this assertion depend on the cow's own walk cycle instead of the
    // activation rule: `!on_ground`, a mob impulse, and `tick_count < 20`
    // (vanilla's spawn immunity). A sleeping entity advances its own tick count
    // only on the rare housekeeping ticks, so a freshly spawned distant cow can
    // stay "newborn" for hundreds of world ticks. Pin the state instead.
    cow.base().set_velocity(DVec3::ZERO);
    cow.base().set_on_ground(true);
    cow.base().set_tick_count(255);

    // Stationary player: distant cow should sleep on most ticks (19 out of 20).
    let still_snap = world.activation_snapshot();
    let sleeping_ticks = (26..46u64)
        .filter(|&t| {
            still_snap.entity_tick_decision(cow.as_ref(), t) == EntityTickDecision::InactiveSkip
        })
        .count();
    assert!(
        sleeping_ticks >= 18,
        "expected distant cow to sleep while player is still, sleeping_ticks={sleeping_ticks}"
    );

    // Player starts moving east toward the cow: predictive wake-up activates immediately.
    runtime.block_on(async {
        for step in 1..=4u64 {
            let _ = player.try_set_position(DVec3::new(0.5 + (step as f64) * 0.6, 65.0, 0.5));
            let _ = server.tick_worlds_game(&workers, 25 + step, true).await;
        }
    });

    let moving_snap = world.activation_snapshot();
    assert_eq!(
        moving_snap.entity_tick_decision(cow.as_ref(), 30),
        EntityTickDecision::Full,
        "expected predictive corridor to immediately wake cow ahead of moving player"
    );
}

#[test]
fn profiler_disable_and_rolling_percentiles_work() {
    let profiler = MsptProfiler::new();
    assert!(profiler.is_enabled());
    profiler.set_enabled(false);
    profiler.record_tick_total(Duration::from_millis(40));
    assert_eq!(profiler.snapshot(MsptSortBy::Avg, 10).sampled_ticks, 0);

    profiler.set_enabled(true);
    for i in 1..=100u64 {
        profiler.record_tick_total(Duration::from_millis(i));
    }
    let snap = profiler.snapshot(MsptSortBy::Avg, 10);
    assert_eq!(snap.sampled_ticks, 100);
    assert_eq!(snap.overloaded_ticks, 50);
    assert!((snap.p95_tick_ms - 95.0).abs() <= 2.0);
    assert!((snap.max_tick_ms - 100.0).abs() <= 0.1);
}

#[test]
fn simulated_tick_average_ignores_idle_ticks() {
    // Mirror of what a live server looks like: a few hundred idle ticks at the
    // fast-path cost, with a short stretch of simulation. Averaging all of them
    // is exactly how "0.10 ms" turned into "0.63 ms" between two reports of the
    // same build, so the steady-state view must ignore the idle ones entirely.
    let profiler = MsptProfiler::new();
    for _ in 0..400 {
        profiler.record_tick_total_measured(Duration::from_micros(120), Some(false));
    }
    // 50 simulated ticks is exactly the warming-up divisor, so the expected
    // steady cost is the plain 1.3 ms and the assertion is exact.
    for _ in 0..50 {
        profiler.record_tick_total_measured(Duration::from_micros(1300), Some(true));
    }

    let snapshot = profiler.snapshot(MsptSortBy::Avg, 10);
    assert_eq!(snapshot.sampled_ticks, 450);
    assert_eq!(snapshot.active_ticks, 50);
    let steady = snapshot
        .steady_avg_tick_ms
        .expect("simulated ticks must produce a steady-state average");
    assert!(
        (steady - 1.3).abs() < 1e-6,
        "steady average must describe only simulated ticks, got {steady}"
    );
    // The diluted average over every tick is what the report used to headline.
    assert!(
        snapshot.overall_avg_tick_ms < 0.3,
        "since-reset average must stay diluted, got {}",
        snapshot.overall_avg_tick_ms
    );
    let report = profiler.format_full_report(MsptSortBy::Avg, None);
    assert!(report.contains("tick_ms_simulated: avg=1.300"));
    assert!(report.contains("simulated_ticks=50"));
    assert!(
        report.contains("describe an idle server"),
        "report must warn that the other averages are idle-dominated"
    );
}

#[test]
fn ticks_without_an_explicit_activity_flag_use_recorded_spans() {
    // Callers that cannot classify their tick (`record_tick_total`, used by the
    // synthetic probes) must be classified by "did this tick record work".
    let profiler = MsptProfiler::new();
    profiler.record_tick_total(Duration::from_micros(200));
    assert_eq!(profiler.snapshot(MsptSortBy::Avg, 10).active_ticks, 0);

    profiler.record_span(
        MsptCategory::World,
        "minecraft:overworld",
        "world.tick_total",
        Duration::from_micros(900),
        1,
        "steel-core/src/world/mod.rs (World::tick_game)",
        "synthetic",
    );
    profiler.record_tick_total(Duration::from_micros(1200));
    let snapshot = profiler.snapshot(MsptSortBy::Avg, 10);
    assert_eq!(snapshot.active_ticks, 1);
    let steady = snapshot.steady_avg_tick_ms.expect("one simulated tick");
    // Fifty ticks is the floor divisor, so a single simulated tick cannot claim
    // the whole 1.2 ms as the steady cost.
    assert!(
        (steady - (1.2 / 50.0)).abs() < 1e-9,
        "expected the warming-up divisor, got {steady}"
    );
    // The percentiles read the simulated-tick window, which holds one sample.
    assert!(
        (snapshot.steady_p95_tick_ms.expect("one sample") - 1.2).abs() < 1e-9,
        "steady percentiles must ignore the idle ticks entirely"
    );
}

#[test]
fn report_distinguishes_rolling_and_since_reset_tick_averages() {
    let profiler = MsptProfiler::new();
    for _ in 0..40 {
        profiler.record_tick_total(Duration::from_millis(10));
    }
    for _ in 0..120 {
        profiler.record_tick_total(Duration::from_millis(2));
    }
    let snapshot = profiler.snapshot(MsptSortBy::Avg, 10);
    assert_eq!(snapshot.sampled_ticks, 160);
    assert!((snapshot.avg_tick_ms - 2.0).abs() < f64::EPSILON);
    assert!((snapshot.overall_avg_tick_ms - 4.0).abs() < f64::EPSILON);
    let report = super::format_report_text(&snapshot, None, None);
    assert!(report.contains("tick_ms_since_reset: avg=4.000"));
}

/// A process that stopped running must not keep its old average at the top of
/// the report. The live reports showed `entity:tnt` stuck at 2.5 ms/t with a
/// 283 ms peak long after the blast: the row was history, not a live cost.
#[test]
fn idle_processes_are_marked_stale_and_sink_below_live_ones() {
    let profiler = MsptProfiler::new();
    let stale_name = "entity:tnt_idle_probe";
    let live_name = "entity:pig_live_probe";
    let hint = "test hint";
    let location = "mspt_profiler/tests.rs";

    for _ in 0..4 {
        profiler.record_tick_total(Duration::from_millis(2));
        profiler.record_dynamic_span(
            MsptCategory::Entity,
            "minecraft:overworld",
            stale_name,
            Duration::from_millis(40),
            1,
            location,
            hint,
        );
    }

    let warm = profiler.snapshot(MsptSortBy::Avg, MAX_TOP_ENTRIES);
    let stale_row = warm
        .entries
        .iter()
        .find(|row| row.name == stale_name)
        .expect("the probe should be tracked");
    assert_eq!(stale_row.idle_ticks, 0, "it just ran");
    assert!(!stale_row.is_stale());
    assert_eq!(warm.entries[0].name, stale_name, "the hot row ranks first");

    // Let the TNT row go silent for longer than the rolling window.
    let idle_ticks = super::MsptProcessStats::STALE_AFTER_TICKS + 5;
    for _ in 0..idle_ticks {
        profiler.record_tick_total(Duration::from_millis(2));
    }
    profiler.record_dynamic_span(
        MsptCategory::Entity,
        "minecraft:overworld",
        live_name,
        Duration::from_micros(500),
        1,
        location,
        hint,
    );

    let cold = profiler.snapshot(MsptSortBy::Avg, MAX_TOP_ENTRIES);
    let stale_row = cold
        .entries
        .iter()
        .find(|row| row.name == stale_name)
        .expect("historical rows stay listed");
    assert!(stale_row.idle_ticks >= idle_ticks);
    assert!(stale_row.is_stale(), "an idle process is not a bottleneck");
    assert!(
        stale_row.avg_ms_per_tick > 1.0,
        "the historical average is still there, it is just not live"
    );

    let live_rank = cold
        .entries
        .iter()
        .position(|row| row.name == live_name)
        .expect("the live probe should be tracked");
    let stale_rank = cold
        .entries
        .iter()
        .position(|row| row.name == stale_name)
        .expect("the stale probe should stay listed");
    assert!(
        live_rank < stale_rank,
        "a live 0.0005 ms row must outrank a stale 40 ms row"
    );

    let report = profiler.format_full_report(MsptSortBy::Avg, None);
    assert!(
        report.contains(&format!("{stale_name} (idle")),
        "the report must label historical rows: {report}"
    );
    let findings = report
        .split("--- Detected MSPT Bottlenecks & Spikes ---")
        .nth(1)
        .unwrap_or_default()
        .split("--- TOP-")
        .next()
        .unwrap_or_default();
    assert!(
        !findings.contains(stale_name),
        "a stale row must not be reported as a live bottleneck"
    );
}
