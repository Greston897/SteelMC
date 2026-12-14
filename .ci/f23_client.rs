//! F-23 paired protocol-client scenarios, compiled inside pinned FlintCLI.
//!
//! This is an Azalea 26.3 protocol client, not the official rendered client.
//! It proves server/network mechanics and records raw packet observations; it
//! deliberately makes no claim about models, pixels, audible output or F3.

#[path = "../bot.rs"]
mod bot;

use std::{
    collections::HashMap,
    fs,
    io::{self, Write},
    path::PathBuf,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use azalea::{
    BlockPos, Vec3,
    container::{ContainerHandle, ContainerHandleRef},
    entity::inventory::Inventory,
    protocol::packets::game::ClientboundGamePacket,
    registry::{Holder, builtin::SoundEvent, item::ItemStack},
};
use bot::TestBot;
use flint_core::test_spec::{GameMode, Item, PlayerSlot};
use serde_json::{Value, json};
use tokio::runtime::Runtime;

const OBSERVER_NAME: &str = "f23_sound_obs";

#[derive(Clone, Copy)]
enum ExpectedPackets {
    Open,
    Close,
    InventoryUpdate,
    BlockUpdate([i32; 3]),
}

impl ExpectedPackets {
    fn satisfied(self, packets: &[Value]) -> bool {
        let has = |kind: &str| packets.iter().any(|p| p["packet"] == kind);
        let lid = |parameter: i64| packets.iter().any(|p| {
            p["packet"] == "block_event" && p["action_id"] == 1 && p["action_parameter"] == parameter
        });
        let hinge = |suffix: &str| packets.iter().any(|p| {
            p["packet"] == "sound"
                && p["sound"].as_str().is_some_and(|id| {
                    id.starts_with("minecraft:block.copper_chest") && id.ends_with(suffix)
                })
        });
        match self {
            Self::Open => has("open_screen") && has("container_set_content") && lid(1) && hinge(".open"),
            Self::Close => lid(0) && hinge(".close"),
            Self::InventoryUpdate => has("container_set_slot") || has("container_set_content"),
            Self::BlockUpdate(pos) => packets.iter().any(|p| {
                p["packet"] == "block_update" && p["pos"] == json!(pos)
            }),
        }
    }
}

#[derive(Default)]
struct Recorder {
    packets: HashMap<String, Vec<Value>>,
    containers: Vec<Value>,
    blocks: HashMap<String, Option<String>>,
    inventories: HashMap<String, Value>,
    crosshair: HashMap<String, String>,
}

impl Recorder {
    fn clear_packets(bot: &TestBot) {
        let _ = bot.take_packet_lines();
    }

    fn drain(bot: &TestBot, parsed: &mut Vec<Value>) -> Result<()> {
        for line in bot.take_packet_lines() {
            parsed.push(serde_json::from_str(&line).context("invalid packet observation")?);
        }
        Ok(())
    }

    fn capture(&mut self, bot: &TestBot, phase: &str) -> Result<()> {
        let mut parsed = Vec::new();
        Self::drain(bot, &mut parsed)?;
        self.packets.insert(phase.to_owned(), parsed);
        Ok(())
    }

    /// Event::Chat and Event::Packet are independent Bevy listener outputs, so
    /// a command acknowledgement alone does not order the public packet event
    /// stream. Fence the server first, then wait for the actual required packet
    /// observation. A missing packet is retained as an empty/partial phase and
    /// rejected by the Python fail-closed semantic validator.
    fn capture_expected(
        &mut self,
        rt: &Runtime,
        bot: &TestBot,
        phase: &str,
        expected: ExpectedPackets,
    ) -> Result<()> {
        let client = bot.client()?;
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut parsed = Vec::new();
        loop {
            Self::drain(bot, &mut parsed)?;
            if expected.satisfied(&parsed) {
                // Drain the remainder of the same packet burst as well.
                rt.block_on(client.wait_updates(2));
                Self::drain(bot, &mut parsed)?;
                break;
            }
            if Instant::now() >= deadline {
                break;
            }
            rt.block_on(client.wait_updates(1));
        }
        self.packets.insert(phase.to_owned(), parsed);
        Ok(())
    }

    /// Vanilla excludes the initiating player from transform Sound packets because
    /// the official client predicts that audio locally. A second nearby protocol
    /// client observes the actual server sound event instead of mistaking the
    /// wax/scrape particle LevelEvent for an audio packet.
    fn capture_observer_sound(
        &mut self,
        rt: &Runtime,
        observer: &TestBot,
        phase: &str,
        expected_sound: &str,
    ) -> Result<()> {
        let client = observer.client()?;
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut parsed = Vec::new();
        loop {
            Self::drain(observer, &mut parsed)?;
            if parsed.iter().any(|p| {
                p["packet"] == "sound" && p["sound"].as_str() == Some(expected_sound)
            }) {
                rt.block_on(client.wait_updates(2));
                Self::drain(observer, &mut parsed)?;
                break;
            }
            if Instant::now() >= deadline {
                break;
            }
            rt.block_on(client.wait_updates(1));
        }
        for packet in &mut parsed {
            packet["observer"] = json!(OBSERVER_NAME);
        }
        self.packets.entry(phase.to_owned()).or_default().extend(parsed);
        Ok(())
    }

    fn block(&mut self, bot: &TestBot, label: &str, pos: [i32; 3]) -> Result<Option<String>> {
        bot.wait_for_block_chunk(pos)?;
        let state = bot.get_block(pos)?;
        self.blocks.insert(label.to_owned(), state.clone());
        Ok(state)
    }

    fn finish(self, mode: &str, extra: Value) -> Value {
        json!({
            "schema": 1,
            "client_evidence": "azalea-26.3-protocol",
            "human_live": "NOT RUN",
            "mode": mode,
            "packets": self.packets,
            "containers": self.containers,
            "blocks": self.blocks,
            "inventories": self.inventories,
            "crosshair": self.crosshair,
            "scenario": extra,
        })
    }
}

struct Args {
    mode: String,
    server: String,
    output: PathBuf,
    values: HashMap<String, String>,
}

impl Args {
    fn parse() -> Result<Self> {
        let mut iter = std::env::args().skip(1);
        let mode = iter.next().context("missing scenario mode")?;
        let mut values = HashMap::new();
        while let Some(key) = iter.next() {
            let value = iter.next().with_context(|| format!("missing value for {key}"))?;
            values.insert(key.trim_start_matches('-').to_owned(), value);
        }
        let server = values.get("server").context("missing --server")?.clone();
        let output = PathBuf::from(values.get("output").context("missing --output")?);
        Ok(Self { mode, server, output, values })
    }

    fn text(&self, key: &str) -> Result<&str> {
        self.values.get(key).map(String::as_str).with_context(|| format!("missing --{key}"))
    }

    fn pos(&self, key: &str) -> Result<[i32; 3]> {
        let raw = self.text(key)?;
        let parts = raw.split(',').map(str::parse::<i32>).collect::<std::result::Result<Vec<_>, _>>()?;
        parts.try_into().map_err(|_| anyhow::anyhow!("--{key} must be x,y,z"))
    }

    fn count(&self, key: &str, default: i32) -> Result<i32> {
        self.values.get(key).map_or(Ok(default), |value| {
            value
                .parse()
                .map_err(|error| anyhow::anyhow!("invalid --{key}: {error}"))
        })
    }

    fn flag(&self, key: &str) -> bool {
        self.values.get(key).is_some_and(|v| v == "true")
    }
}

fn sound_id(sound: &Holder<SoundEvent, azalea::core::sound::CustomSound>) -> String {
    match sound {
        Holder::Reference(event) => event.to_str().to_owned(),
        Holder::Direct(custom) => custom.sound_id.to_string(),
    }
}

fn stack_json(stack: &ItemStack) -> Value {
    if stack.is_empty() {
        Value::Null
    } else {
        let mut value = json!({"id": stack.kind().to_str(), "count": stack.count()});
        if let Some(damage) = stack.get_component::<azalea::registry::item::components::Damage>()
            && damage.amount != 0
        {
            value["damage"] = json!(damage.amount);
        }
        value
    }
}

/// Called by the strictly anchored instrumentation in the ephemeral bot module.
pub fn f23_packet_line(packet: &ClientboundGamePacket) -> Option<String> {
    let value = match packet {
        ClientboundGamePacket::OpenScreen(p) => json!({
            "packet": "open_screen",
            "container_id": p.container_id,
            "menu": p.menu_type.to_str(),
            "title": p.title.to_string(),
            "title_protocol": format!("{:?}", p.title),
        }),
        ClientboundGamePacket::ContainerSetContent(p) => json!({
            "packet": "container_set_content",
            "container_id": p.container_id,
            "state_id": p.state_id,
            "items": p.items.iter().map(stack_json).collect::<Vec<_>>(),
            "carried": stack_json(&p.carried_item),
        }),
        ClientboundGamePacket::ContainerSetSlot(p) => json!({
            "packet": "container_set_slot",
            "container_id": p.container_id,
            "state_id": p.state_id,
            "slot": p.slot,
            "item": stack_json(&p.item_stack),
        }),
        ClientboundGamePacket::ContainerClose(p) => json!({
            "packet": "container_close",
            "container_id": p.container_id,
        }),
        ClientboundGamePacket::BlockEvent(p) => json!({
            "packet": "block_event",
            "pos": [p.pos.x, p.pos.y, p.pos.z],
            "action_id": p.action_id,
            "action_parameter": p.action_parameter,
            "block": p.block.to_str(),
        }),
        ClientboundGamePacket::BlockUpdate(p) => json!({
            "packet": "block_update",
            "pos": [p.pos.x, p.pos.y, p.pos.z],
            "block": block_state_text(p.block_state),
        }),
        ClientboundGamePacket::Sound(p) => json!({
            "packet": "sound",
            "sound": sound_id(&p.sound),
            "source": format!("{:?}", p.source),
            "raw_pos": [p.x, p.y, p.z],
            "pos": [p.x as f64 / 8.0, p.y as f64 / 8.0, p.z as f64 / 8.0],
            "volume": p.volume,
            "pitch": p.pitch,
            "seed": p.seed,
        }),
        _ => return None,
    };
    Some(value.to_string())
}

fn hotbar_slot(index: usize) -> PlayerSlot {
    [
        PlayerSlot::Hotbar1, PlayerSlot::Hotbar2, PlayerSlot::Hotbar3,
        PlayerSlot::Hotbar4, PlayerSlot::Hotbar5, PlayerSlot::Hotbar6,
        PlayerSlot::Hotbar7, PlayerSlot::Hotbar8, PlayerSlot::Hotbar9,
    ][index]
}

fn bp(pos: [i32; 3]) -> BlockPos {
    BlockPos::new(pos[0], pos[1], pos[2])
}

fn block_pos_label(pos: [i32; 3]) -> String {
    format!("{}_{}_{}", pos[0], pos[1], pos[2])
}

fn block_state_text(state: azalea::block::BlockState) -> String {
    let block = state.to_trait();
    let mut props = block.property_map().into_iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect::<Vec<_>>();
    props.sort();
    if props.is_empty() {
        format!("minecraft:{}", block.id())
    } else {
        format!("minecraft:{}[{}]", block.id(), props.join(","))
    }
}

fn state_id(state: &str) -> &str {
    state.split('[').next().unwrap_or(state)
}

fn property<'a>(state: &'a str, name: &str) -> Option<&'a str> {
    state.split('[').nth(1)?.trim_end_matches(']').split(',').find_map(|entry| {
        let (key, value) = entry.split_once('=')?;
        (key == name).then_some(value)
    })
}

fn require_state(state: Option<&str>, expected_id: &str) -> Result<()> {
    let state = state.with_context(|| format!("missing client block state for {expected_id}"))?;
    if state_id(state) != expected_id {
        bail!("expected block {expected_id}, client observed {state}");
    }
    Ok(())
}

fn poll_block_state(
    rt: &Runtime,
    bot: &TestBot,
    rec: &mut Recorder,
    label: &str,
    pos: [i32; 3],
    predicate: impl Fn(&str) -> bool,
) -> Result<Option<String>> {
    let client = bot.client()?;
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let state = rec.block(bot, label, pos)?;
        if state.as_deref().is_some_and(|state| predicate(state)) || Instant::now() >= deadline {
            return Ok(state);
        }
        rt.block_on(client.wait_updates(1));
    }
}

fn poll_block_id(
    rt: &Runtime,
    bot: &TestBot,
    rec: &mut Recorder,
    label: &str,
    pos: [i32; 3],
    expected_id: &str,
) -> Result<Option<String>> {
    poll_block_state(rt, bot, rec, label, pos, |state| state_id(state) == expected_id)
}

fn setup_player(
    bot: &TestBot,
    stacks: &[(usize, &str, u8)],
    player_pos: [f64; 3],
) -> Result<()> {
    let slots = stacks.iter().map(|&(index, id, count)| {
        (hotbar_slot(index), Item::with_count(format!("minecraft:{id}"), count))
    }).collect::<HashMap<_, _>>();
    bot.restore_player(
        bot.allocate_inventory_owner(),
        &slots,
        1,
        Some(player_pos),
        Some([180.0, 25.0]),
        GameMode::Survival,
    )
}

fn wait_updates(rt: &Runtime, bot: &TestBot, count: usize) -> Result<()> {
    let client = bot.client()?;
    rt.block_on(client.wait_updates(count));
    Ok(())
}

fn set_crouching_synced(rt: &Runtime, bot: &TestBot, crouching: bool) -> Result<()> {
    let client = bot.client()?;
    client.set_crouching(crouching)?;
    // Allow the next game tick to emit the movement/input packet before the
    // same-connection command marker proves the server has applied it.
    rt.block_on(client.wait_ticks(4));
    bot.sync_client_world()
}

fn aim(rt: &Runtime, bot: &TestBot, target: Vec3, expected: [i32; 3], rec: &mut Recorder, label: &str) -> Result<()> {
    let client = bot.client()?;
    client.look_at(target);
    rt.block_on(async {
        client.wait_updates(3).await;
        client.wait_ticks(2).await;
    });
    let hit = client.hit_result()?;
    rec.crosshair.insert(label.to_owned(), format!("{hit:?}"));
    let block = hit.as_block_hit_result_if_not_miss()
        .with_context(|| format!("crosshair missed {expected:?}: {hit:?}"))?;
    if block.block_pos != bp(expected) {
        bail!("crosshair hit {:?}, expected {expected:?}", block.block_pos);
    }
    Ok(())
}

fn aim_top(rt: &Runtime, bot: &TestBot, support: [i32; 3], rec: &mut Recorder, label: &str) -> Result<()> {
    aim(
        rt, bot,
        // Aim just inside the top face rather than exactly on its plane. At
        // shallow angles f32 direction rounding can otherwise miss the block.
        Vec3::new(support[0] as f64 + 0.5, support[1] as f64 + 0.95, support[2] as f64 + 0.5),
        support, rec, label,
    )
}

fn held_stack(bot: &TestBot, hotbar_index: usize) -> Result<ItemStack> {
    let menu = bot.client()?.menu()?;
    let player = menu.try_as_player().context("a container is unexpectedly open")?;
    Ok(player.inventory[27 + hotbar_index].clone())
}

fn record_held(rec: &mut Recorder, bot: &TestBot, label: &str, hotbar_index: usize) -> Result<Value> {
    let value = stack_json(&held_stack(bot, hotbar_index)?);
    rec.inventories.insert(label.to_owned(), value.clone());
    Ok(value)
}

fn snapshot_container(handle: &ContainerHandleRef, label: &str) -> Result<Value> {
    let menu = handle.menu()?.context("container closed before snapshot")?;
    let hotbar = menu.hotbar_slots_range();
    let slots = handle.slots().context("container slots unavailable")?;
    Ok(json!({
        "label": label,
        "raw_container_id": handle.id(),
        "title": handle.title().map(|t| t.to_string()),
        "contents": handle.contents().unwrap_or_default().iter().map(stack_json).collect::<Vec<_>>(),
        "hotbar": slots[*hotbar.start()..=*hotbar.end()].iter().map(stack_json).collect::<Vec<_>>(),
        "slot_count": slots.len(),
    }))
}

fn check_contents(snapshot: &Value, expected_size: usize, id: Option<&str>, count: i32, anywhere: bool) -> Result<()> {
    let contents = snapshot["contents"].as_array().context("contents is not an array")?;
    if contents.len() != expected_size {
        bail!("expected {expected_size} container slots, got {}", contents.len());
    }
    let expected_title = if expected_size == 27 { "Chest" } else { "Large Chest" };
    if snapshot["title"].as_str() != Some(expected_title) {
        bail!("expected title {expected_title:?}, got {}", snapshot["title"]);
    }
    let present = contents.iter().enumerate().filter(|(_, stack)| !stack.is_null()).collect::<Vec<_>>();
    match id {
        None if count == 0 => {
            if !present.is_empty() { bail!("expected empty container, got {contents:?}"); }
        }
        Some(id) => {
            if present.len() != 1
                || present[0].1["id"].as_str() != Some(id)
                || present[0].1["count"].as_i64() != Some(i64::from(count))
                || (!anywhere && present[0].0 != 0)
            {
                bail!("expected one {id} x{count} stack (anywhere={anywhere}), got {contents:?}");
            }
        }
        _ => bail!("invalid expected contents"),
    }
    Ok(())
}

fn open_container(rt: &Runtime, bot: &TestBot, pos: [i32; 3], rec: &mut Recorder, phase: &str) -> Result<ContainerHandle> {
    aim(rt, bot, bp(pos).center(), pos, rec, &format!("{phase}_aim"))?;
    Recorder::clear_packets(bot);
    let client = bot.client()?;
    let handle = rt.block_on(client.open_container_at(bp(pos)))?
        .with_context(|| format!("server did not open container at {pos:?}"))?;
    bot.sync_client_world()?;
    rec.capture_expected(rt, bot, phase, ExpectedPackets::Open)?;
    Ok(handle)
}

fn close_container(rt: &Runtime, bot: &TestBot, handle: ContainerHandle, rec: &mut Recorder, phase: &str) -> Result<()> {
    Recorder::clear_packets(bot);
    handle.close();
    wait_updates(rt, bot, 3)?;
    bot.sync_client_world()?;
    let id = bot.client()?.component::<Inventory>()?.id;
    if id != 0 { bail!("container still open after close: id={id}"); }
    rec.capture_expected(rt, bot, phase, ExpectedPackets::Close)
}

fn shift_hotbar(rt: &Runtime, bot: &TestBot, handle: &ContainerHandle, hotbar_index: usize, rec: &mut Recorder, phase: &str) -> Result<()> {
    let menu = handle.menu()?.context("container closed before shift-click")?;
    let slot = *menu.hotbar_slots_range().start() + hotbar_index;
    Recorder::clear_packets(bot);
    handle.shift_click(slot);
    // The command fence is ordered after ServerboundContainerClick on the same
    // connection; then require the corresponding clientbound inventory packet.
    bot.sync_client_world()?;
    rec.capture_expected(rt, bot, phase, ExpectedPackets::InventoryUpdate)
}

fn place_on(rt: &Runtime, bot: &TestBot, support: [i32; 3], hotbar_index: usize, rec: &mut Recorder, phase: &str) -> Result<()> {
    aim_top(rt, bot, support, rec, &format!("{phase}_aim"))?;
    bot.select_hotbar((hotbar_index + 1) as u8)?;
    // Re-aim after the hotbar round trip so the server and client agree on the selected slot.
    aim_top(rt, bot, support, rec, &format!("{phase}_aim_selected"))?;
    Recorder::clear_packets(bot);
    bot.interact()?;
    rec.capture(bot, phase)
}

fn connect_sound_observer(
    rt: &Runtime,
    server: &str,
    pos: [i32; 3],
    expected_block: &str,
) -> Result<TestBot> {
    let mut observer = TestBot::new();
    observer.connect_as(server, OBSERVER_NAME)?;
    let client = observer.client()?;
    let destination = [
        pos[0] as f64 + 2.5,
        f64::from(pos[1] - 1),
        pos[2] as f64 + 0.5,
    ];
    client.chat(&format!(
        "/execute in minecraft:overworld run tp {OBSERVER_NAME} {} {} {} 180 0",
        destination[0], destination[1], destination[2],
    ));
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let in_overworld = client.world_name()
            .is_ok_and(|world| world.to_string() == "minecraft:overworld");
        let at_destination = client.position().is_ok_and(|actual| {
            (actual.x - destination[0]).abs() < 0.01
                && (actual.y - destination[1]).abs() < 0.75
                && (actual.z - destination[2]).abs() < 0.01
        });
        if in_overworld && at_destination {
            break;
        }
        if Instant::now() >= deadline {
            bail!("sound observer did not reach {destination:?}");
        }
        rt.block_on(client.wait_updates(1));
    }
    rt.block_on(client.wait_ticks(2));
    observer.wait_for_block_chunk(pos)?;
    let observed = observer.get_block(pos)?;
    require_state(observed.as_deref(), expected_block)?;
    Recorder::clear_packets(&observer);
    Ok(observer)
}

fn use_block(
    rt: &Runtime,
    bot: &TestBot,
    observer: &TestBot,
    pos: [i32; 3],
    hotbar_index: usize,
    rec: &mut Recorder,
    phase: &str,
    secondary_use: bool,
) -> Result<()> {
    bot.select_hotbar((hotbar_index + 1) as u8)?;
    if secondary_use {
        // Vanilla 26.3 ChestBlock inherits BlockBehaviour.useItemOn's
        // TRY_WITH_EMPTY_HAND. Without secondary use that opens the chest before
        // HoneycombItem/AxeItem.useOn can run. Sneaking suppresses block use.
        set_crouching_synced(rt, bot, true)?;
    }
    aim(rt, bot, bp(pos).center(), pos, rec, &format!("{phase}_aim"))?;
    Recorder::clear_packets(bot);
    Recorder::clear_packets(observer);
    let (expected, observer_sound) = match phase {
        "honeycomb_on_waxed" => (ExpectedPackets::Open, None),
        "wax" | "rewax" => (
            ExpectedPackets::BlockUpdate(pos),
            Some("minecraft:item.honeycomb.wax_on"),
        ),
        // Every scrape in this suite removes wax from the same-age chest;
        // direct oxidation scraping is a distinct Vanilla sound/mechanic.
        "scrape" => (
            ExpectedPackets::BlockUpdate(pos),
            Some("minecraft:item.axe.wax_off"),
        ),
        other => bail!("unknown block-use phase {other}"),
    };
    let interaction = bot.interact().and_then(|()| {
        rec.capture_expected(rt, bot, phase, expected)
    });
    if secondary_use {
        set_crouching_synced(rt, bot, false)?;
    }
    interaction?;
    if let Some(sound) = observer_sound {
        rec.capture_observer_sound(rt, observer, phase, sound)?;
        // Retain any late acting-client packets as well. Vanilla excludes the
        // actor from this broadcast; an erroneous extra Steel Sound must not be
        // silently discarded by the next phase's clear_packets call.
        let mut actor_tail = Vec::new();
        Recorder::drain(bot, &mut actor_tail)?;
        rec.packets.entry(phase.to_owned()).or_default().extend(actor_tail);
    }
    Ok(())
}

fn require_block_update(
    rec: &Recorder,
    phase: &str,
    pos: [i32; 3],
    expected_id: &str,
) -> Result<()> {
    let packets = rec.packets.get(phase).cloned().unwrap_or_default();
    let updates = packets.iter().filter(|p| {
        p["packet"] == "block_update" && p["pos"] == json!(pos)
    }).collect::<Vec<_>>();
    if updates.is_empty() {
        bail!("{phase}: missing server block update at {pos:?}, observed {packets:?}");
    }
    // Vanilla 26.3 can repeat the identical chest state notification while
    // replacing its block entity. Require every target update to agree; exact
    // duplicate notifications are normalized by the differential comparator.
    for update in updates {
        let observed = update["block"].as_str().context("block update has no state")?;
        if state_id(observed) != expected_id {
            bail!("{phase}: expected server block update {expected_id}, observed {packets:?}");
        }
    }
    Ok(())
}

fn read_stdin_command(expected: &str) -> Result<String> {
    let mut line = String::new();
    if io::stdin().read_line(&mut line)? == 0 { bail!("controller closed stdin"); }
    let line = line.trim().to_owned();
    if !line.starts_with(expected) { bail!("expected controller command {expected:?}, got {line:?}"); }
    Ok(line)
}

fn ready(marker: &str) -> Result<()> {
    println!("{marker}");
    io::stdout().flush().context("flush controller marker")
}

fn place_transfer(args: &Args, bot: &TestBot, rt: &Runtime, rec: &mut Recorder) -> Result<Value> {
    let variant = format!("minecraft:{}", args.text("variant")?);
    let pos = args.pos("pos")?;
    let support = [pos[0], pos[1] - 1, pos[2]];
    let short = variant.trim_start_matches("minecraft:");
    setup_player(bot, &[(0, short, 1), (1, "diamond", 64)], [pos[0] as f64 + 0.5, f64::from(pos[1]) - 1.0, pos[2] as f64 + 2.5])?;
    place_on(rt, bot, support, 0, rec, "place")?;
    let held = record_held(rec, bot, "chest_after_place", 0)?;
    if !held.is_null() { bail!("survival chest placement did not consume the stack: {held}"); }
    let placed = rec.block(bot, &block_pos_label(pos), pos)?;
    require_state(placed.as_deref(), &variant)?;
    let state = placed.as_deref().unwrap();
    if property(state, "facing") != Some("south") || property(state, "type") != Some("single") || property(state, "waterlogged") != Some("false") {
        bail!("unexpected placed chest state: {state}");
    }

    bot.select_hotbar(2)?;
    let chest = open_container(rt, bot, pos, rec, "open_empty")?;
    let empty = snapshot_container(&chest, "empty")?;
    check_contents(&empty, 27, None, 0, false)?;
    shift_hotbar(rt, bot, &chest, 1, rec, "shift_diamond")?;
    let filled = snapshot_container(&chest, "diamond_64")?;
    check_contents(&filled, 27, Some("minecraft:diamond"), 64, false)?;
    if !filled["hotbar"][1].is_null() { bail!("shift-click left source hotbar stack: {filled}"); }
    rec.containers.push(empty);
    rec.containers.push(filled);
    close_container(rt, bot, chest, rec, "close")?;
    Ok(json!({"variant": variant, "pos": pos, "targets": [pos]}))
}

fn inspect_only(args: &Args, bot: &TestBot, rt: &Runtime, rec: &mut Recorder) -> Result<Value> {
    let pos = args.pos("pos")?;
    let expected_size = args.count("size", 27)? as usize;
    let id = args.text("expect-item")?;
    let count = args.count("expect-count", 64)?;
    setup_player(bot, &[], [pos[0] as f64 + 0.5, f64::from(pos[1]) - 1.0, pos[2] as f64 + 2.5])?;
    rec.block(bot, &block_pos_label(pos), pos)?;
    let chest = open_container(rt, bot, pos, rec, "reconnect_open")?;
    let snapshot = snapshot_container(&chest, "persisted")?;
    check_contents(&snapshot, expected_size, Some(id), count, expected_size == 54)?;
    rec.containers.push(snapshot);
    close_container(rt, bot, chest, rec, "reconnect_close")?;
    Ok(json!({"pos": pos, "targets": [pos], "size": expected_size}))
}

fn inspect_hold(args: &Args, bot: &TestBot, rt: &Runtime, rec: &mut Recorder) -> Result<Value> {
    let pos = args.pos("pos")?;
    let id = args.text("expect-item")?;
    let count = args.count("expect-count", 64)?;
    let reinsert_id = args.text("reinsert-item")?;
    let reinsert_count = args.count("reinsert-count", 32)?;
    let reinsert_short = reinsert_id.trim_start_matches("minecraft:");
    setup_player(bot, &[(2, reinsert_short, reinsert_count as u8)], [pos[0] as f64 + 0.5, f64::from(pos[1]) - 1.0, pos[2] as f64 + 2.5])?;
    rec.block(bot, &block_pos_label(pos), pos)?;
    let chest = open_container(rt, bot, pos, rec, "reconnect_open")?;
    let snapshot = snapshot_container(&chest, "before_automation")?;
    check_contents(&snapshot, 27, Some(id), count, false)?;
    rec.containers.push(snapshot);
    close_container(rt, bot, chest, rec, "reconnect_close")?;

    ready("F23_READY")?;
    read_stdin_command("reinsert")?;
    rec.block(bot, "after_hopper", pos)?;
    let chest = open_container(rt, bot, pos, rec, "reinsert_open")?;
    let empty = snapshot_container(&chest, "after_hopper_empty")?;
    check_contents(&empty, 27, None, 0, false)?;
    shift_hotbar(rt, bot, &chest, 2, rec, "reinsert_shift")?;
    let filled = snapshot_container(&chest, "persistence_stack")?;
    check_contents(&filled, 27, Some(reinsert_id), reinsert_count, false)?;
    rec.containers.push(empty);
    rec.containers.push(filled);
    close_container(rt, bot, chest, rec, "reinsert_close")?;
    Ok(json!({"pos": pos, "targets": [pos], "reinserted": reinsert_id, "count": reinsert_count}))
}

fn place_pair_half(rt: &Runtime, bot: &TestBot, pos: [i32; 3], hotbar_index: usize, rec: &mut Recorder, phase: &str) -> Result<()> {
    place_on(rt, bot, [pos[0], pos[1] - 1, pos[2]], hotbar_index, rec, phase)?;
    let held = record_held(rec, bot, &format!("{phase}_held"), hotbar_index)?;
    if !held.is_null() { bail!("pair placement did not consume hotbar slot {hotbar_index}"); }
    Ok(())
}

fn pair(args: &Args, bot: &TestBot, rt: &Runtime, rec: &mut Recorder) -> Result<Value> {
    let first = format!("minecraft:{}", args.text("first-variant")?);
    let second = format!("minecraft:{}", args.text("second-variant")?);
    let expected = format!("minecraft:{}", args.text("expected-variant")?);
    let east = args.pos("first-pos")?;
    let west = args.pos("second-pos")?;
    let preinsert = args.flag("preinsert");
    let player = [west[0] as f64 + 1.0, f64::from(west[1]) - 1.0, west[2] as f64 + 2.8];
    setup_player(bot, &[
        (0, first.trim_start_matches("minecraft:"), 1),
        (1, second.trim_start_matches("minecraft:"), 1),
        (2, "diamond", 64),
    ], player)?;
    place_pair_half(rt, bot, east, 0, rec, "place_existing")?;
    require_state(rec.block(bot, "east_single", east)?.as_deref(), &first)?;
    if preinsert {
        bot.select_hotbar(3)?;
        let chest = open_container(rt, bot, east, rec, "existing_open")?;
        shift_hotbar(rt, bot, &chest, 2, rec, "existing_shift")?;
        let filled = snapshot_container(&chest, "existing_diamond")?;
        check_contents(&filled, 27, Some("minecraft:diamond"), 64, false)?;
        rec.containers.push(filled);
        close_container(rt, bot, chest, rec, "existing_close")?;
    }
    place_pair_half(rt, bot, west, 1, rec, "place_connected")?;
    let east_state = rec.block(bot, "east", east)?;
    let west_state = rec.block(bot, "west", west)?;
    for state in [east_state.as_deref(), west_state.as_deref()] {
        require_state(state, &expected)?;
        if property(state.unwrap(), "facing") != Some("south") { bail!("pair facing changed: {state:?}"); }
    }
    if property(east_state.as_deref().unwrap(), "type") != Some("left")
        || property(west_state.as_deref().unwrap(), "type") != Some("right")
    {
        bail!("unexpected pair halves: east={east_state:?}, west={west_state:?}");
    }

    bot.select_hotbar(3)?;
    let chest = open_container(rt, bot, west, rec, "double_open")?;
    if preinsert {
        let retained = snapshot_container(&chest, "double_retained")?;
        check_contents(&retained, 54, Some("minecraft:diamond"), 64, true)?;
        rec.containers.push(retained);
    } else {
        let empty = snapshot_container(&chest, "double_empty")?;
        check_contents(&empty, 54, None, 0, true)?;
        shift_hotbar(rt, bot, &chest, 2, rec, "double_shift")?;
        let filled = snapshot_container(&chest, "double_filled")?;
        check_contents(&filled, 54, Some("minecraft:diamond"), 64, false)?;
        rec.containers.push(empty);
        rec.containers.push(filled);
    }
    close_container(rt, bot, chest, rec, "double_close")?;
    Ok(json!({"first": first, "second": second, "expected": expected, "preinsert": preinsert, "targets": [west, east]}))
}

fn sneak_pair(args: &Args, bot: &TestBot, rt: &Runtime, rec: &mut Recorder) -> Result<Value> {
    let variant = format!("minecraft:{}", args.text("variant")?);
    let east = args.pos("first-pos")?;
    let west = args.pos("second-pos")?;
    let short = variant.trim_start_matches("minecraft:");
    setup_player(bot, &[(0, short, 1), (1, short, 1)], [west[0] as f64 + 1.0, f64::from(west[1]) - 1.0, west[2] as f64 + 2.8])?;
    place_pair_half(rt, bot, east, 0, rec, "place_first")?;
    set_crouching_synced(rt, bot, true)?;
    place_pair_half(rt, bot, west, 1, rec, "place_sneaking")?;
    set_crouching_synced(rt, bot, false)?;
    for (label, pos) in [("east", east), ("west", west)] {
        let state = rec.block(bot, label, pos)?;
        require_state(state.as_deref(), &variant)?;
        if property(state.as_deref().unwrap(), "type") != Some("single") {
            bail!("sneaking placement paired chests: {state:?}");
        }
        let chest = open_container(rt, bot, pos, rec, &format!("{label}_open"))?;
        let empty = snapshot_container(&chest, label)?;
        check_contents(&empty, 27, None, 0, false)?;
        rec.containers.push(empty);
        close_container(rt, bot, chest, rec, &format!("{label}_close"))?;
    }
    Ok(json!({"variant": variant, "targets": [west, east]}))
}

fn transform(args: &Args, bot: &TestBot, rt: &Runtime, rec: &mut Recorder) -> Result<Value> {
    let original = args.text("variant")?.to_owned();
    let base = original.strip_prefix("waxed_").unwrap_or(&original).to_owned();
    let unwaxed = format!("minecraft:{base}");
    let waxed = format!("minecraft:waxed_{base}");
    let pos = args.pos("pos")?;
    setup_player(bot, &[
        (0, &original, 1), (1, "diamond", 64), (2, "honeycomb", 2), (3, "iron_axe", 1),
    ], [pos[0] as f64 + 0.5, f64::from(pos[1]) - 1.0, pos[2] as f64 + 2.5])?;
    place_on(rt, bot, [pos[0], pos[1] - 1, pos[2]], 0, rec, "place")?;
    require_state(rec.block(bot, "placed", pos)?.as_deref(), &format!("minecraft:{original}"))?;
    bot.select_hotbar(2)?;
    let chest = open_container(rt, bot, pos, rec, "initial_open")?;
    shift_hotbar(rt, bot, &chest, 1, rec, "initial_shift")?;
    close_container(rt, bot, chest, rec, "initial_close")?;
    let observer = connect_sound_observer(
        rt,
        &args.server,
        pos,
        &format!("minecraft:{original}"),
    )?;

    if original.starts_with("waxed_") {
        // Honeycomb cannot re-wax this chest, so normal block-use priority falls through to its GUI.
        use_block(rt, bot, &observer, pos, 2, rec, "honeycomb_on_waxed", false)?;
        let inventory = bot.client()?.get_inventory()?;
        if inventory.id() == 0 { bail!("honeycomb on waxed chest did not fall through to chest GUI"); }
        let snapshot = snapshot_container(&inventory, "waxed_honeycomb_control")?;
        check_contents(&snapshot, 27, Some("minecraft:diamond"), 64, false)?;
        rec.containers.push(snapshot);
        Recorder::clear_packets(bot);
        inventory.close();
        wait_updates(rt, bot, 3)?;
        bot.sync_client_world()?;
        rec.capture_expected(rt, bot, "honeycomb_on_waxed_close", ExpectedPackets::Close)?;
        if record_held(rec, bot, "honeycomb_after_negative", 2)?["count"].as_i64() != Some(2) {
            bail!("already-waxed chest consumed honeycomb");
        }
    } else {
        use_block(rt, bot, &observer, pos, 2, rec, "wax", true)?;
        require_block_update(rec, "wax", pos, &waxed)?;
        let after_wax = poll_block_id(rt, bot, rec, "after_wax", pos, &waxed)?;
        let remaining = record_held(rec, bot, "honeycomb_after_wax", 2)?;
        if after_wax.as_deref().is_none_or(|state| state_id(state) != waxed.as_str()) {
            let container_id = bot.client()?.component::<Inventory>()?.id;
            bail!(
                "wax did not produce {waxed}: client={after_wax:?}, remaining={remaining}, \
                 container_id={container_id}, wax_packets={:?}, crosshair={:?}",
                rec.packets.get("wax").cloned().unwrap_or_default(),
                rec.crosshair,
            );
        }
        if remaining["count"].as_i64() != Some(1) {
            bail!("waxing did not consume exactly one honeycomb");
        }
        // A second honeycomb must not be consumed; it opens the waxed chest instead.
        let chest = open_container(rt, bot, pos, rec, "waxed_open")?;
        let retained = snapshot_container(&chest, "waxed_retained")?;
        check_contents(&retained, 27, Some("minecraft:diamond"), 64, false)?;
        rec.containers.push(retained);
        close_container(rt, bot, chest, rec, "waxed_close")?;
        if record_held(rec, bot, "honeycomb_after_waxed_open", 2)?["count"].as_i64() != Some(1) {
            bail!("opening waxed chest consumed the remaining honeycomb");
        }
    }

    use_block(rt, bot, &observer, pos, 3, rec, "scrape", true)?;
    require_block_update(rec, "scrape", pos, &unwaxed)?;
    let after_scrape = poll_block_id(rt, bot, rec, "after_scrape", pos, &unwaxed)?;
    require_state(after_scrape.as_deref(), &unwaxed)?;
    let axe = record_held(rec, bot, "axe_after_scrape", 3)?;
    if axe["count"].as_i64() != Some(1) || axe["damage"].as_i64() != Some(1) {
        bail!("scraping must retain one axe with exactly one damage, observed {axe}");
    }
    if original.starts_with("waxed_") {
        use_block(rt, bot, &observer, pos, 2, rec, "rewax", true)?;
        require_block_update(rec, "rewax", pos, &waxed)?;
        let after_rewax = poll_block_id(rt, bot, rec, "after_rewax", pos, &waxed)?;
        require_state(after_rewax.as_deref(), &waxed)?;
        if record_held(rec, bot, "honeycomb_after_rewax", 2)?["count"].as_i64() != Some(1) {
            bail!("rewaxing did not consume exactly one honeycomb");
        }
    }
    bot.select_hotbar(1)?;
    let chest = open_container(rt, bot, pos, rec, "final_open")?;
    let retained = snapshot_container(&chest, "final_retained")?;
    check_contents(&retained, 27, Some("minecraft:diamond"), 64, false)?;
    rec.containers.push(retained);
    close_container(rt, bot, chest, rec, "final_close")?;
    Ok(json!({
        "original": format!("minecraft:{original}"),
        "unwaxed": unwaxed,
        "waxed": waxed,
        "targets": [pos],
        "sound_observer": OBSERVER_NAME,
    }))
}

fn golem(args: &Args, bot: &TestBot, rt: &Runtime, rec: &mut Recorder) -> Result<Value> {
    let pos = args.pos("pos")?;
    let adjacent = args.pos("adjacent")?;
    let expected_copper = format!("minecraft:{}", args.text("expected-copper")?);
    let expected_adjacent = format!("minecraft:{}", args.text("expected-adjacent")?);
    let expected = format!("minecraft:{}", args.text("expected-chest")?);
    setup_player(bot, &[(0, "jack_o_lantern", 1)], [pos[0] as f64 + 0.5, f64::from(pos[1]), pos[2] as f64 + 2.8])?;
    require_state(rec.block(bot, "copper_before", pos)?.as_deref(), &expected_copper)?;
    require_state(rec.block(bot, "adjacent_before", adjacent)?.as_deref(), &expected_adjacent)?;
    place_on(rt, bot, pos, 0, rec, "build_golem")?;
    if !record_held(rec, bot, "lantern_after_build", 0)?.is_null() {
        bail!("golem construction did not consume jack_o_lantern");
    }
    let paired = |state: &str| {
        state_id(state) == expected && matches!(property(state, "type"), Some("left" | "right"))
    };
    let converted = poll_block_state(rt, bot, rec, "converted_chest", pos, paired)?;
    require_state(converted.as_deref(), &expected)?;
    let adjacent_state = poll_block_state(rt, bot, rec, "adjacent_after", adjacent, paired)?;
    require_state(adjacent_state.as_deref(), &expected)?;
    let above = [pos[0], pos[1] + 1, pos[2]];
    require_state(rec.block(bot, "pumpkin_after", above)?.as_deref(), "minecraft:air")?;
    Ok(json!({"expected_chest": expected, "targets": [pos, adjacent], "golem_origin": pos}))
}

fn oxidation_hold(args: &Args, bot: &TestBot, rt: &Runtime, rec: &mut Recorder) -> Result<Value> {
    let pos = args.pos("pos")?;
    let initial = format!("minecraft:{}", args.text("initial")?);
    setup_player(bot, &[], [pos[0] as f64 + 0.5, f64::from(pos[1]), pos[2] as f64 + 2.5])?;
    require_state(rec.block(bot, "initial", pos)?.as_deref(), &initial)?;
    let chest = open_container(rt, bot, pos, rec, "gate_open")?;
    let empty = snapshot_container(&chest, "gate_empty")?;
    check_contents(&empty, 27, None, 0, false)?;
    rec.containers.push(empty);
    ready("F23_READY")?;
    read_stdin_command("close")?;
    // The controller holds this menu open for at least six seconds. Preserve
    // the buffered five-tick lid rechecks before close_container clears the tail.
    rec.capture(bot, "gate_held")?;
    close_container(rt, bot, chest, rec, "gate_close")?;
    ready("F23_CLOSED")?;
    let command = read_stdin_command("finish ")?;
    let expected = command.trim_start_matches("finish ").trim();
    let after_gate = poll_block_id(rt, bot, rec, "after_gate", pos, expected)?;
    require_state(after_gate.as_deref(), expected)?;
    Ok(json!({"initial": initial, "expected_after": expected, "targets": [pos]}))
}

fn run() -> Result<Value> {
    let args = Args::parse()?;
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let mut bot = TestBot::new();
    bot.connect(&args.server)?;
    let mut rec = Recorder::default();
    let extra = match args.mode.as_str() {
        "place_transfer" => place_transfer(&args, &bot, &rt, &mut rec)?,
        "inspect" => inspect_only(&args, &bot, &rt, &mut rec)?,
        "inspect_hold" => inspect_hold(&args, &bot, &rt, &mut rec)?,
        "pair" => pair(&args, &bot, &rt, &mut rec)?,
        "sneak_pair" => sneak_pair(&args, &bot, &rt, &mut rec)?,
        "transform" => transform(&args, &bot, &rt, &mut rec)?,
        "golem" => golem(&args, &bot, &rt, &mut rec)?,
        "oxidation_hold" => oxidation_hold(&args, &bot, &rt, &mut rec)?,
        other => bail!("unknown scenario mode {other}"),
    };
    Ok(rec.finish(&args.mode, extra))
}

fn main() -> Result<()> {
    let args = Args::parse()?;
    let output = args.output.clone();
    let result = run();
    match result {
        Ok(value) => {
            if let Some(parent) = output.parent() { fs::create_dir_all(parent)?; }
            fs::write(&output, serde_json::to_vec_pretty(&value)?)?;
            Ok(())
        }
        Err(error) => {
            if let Some(parent) = output.parent() { let _ = fs::create_dir_all(parent); }
            let failure = json!({"schema": 1, "passed": false, "human_live": "NOT RUN", "error": format!("{error:#}")});
            let _ = fs::write(&output, serde_json::to_vec_pretty(&failure)?);
            Err(error)
        }
    }
}
