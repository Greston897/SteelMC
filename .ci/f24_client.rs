//! F-24 DecoratedPot paired protocol scenarios, compiled inside pinned FlintCLI.
//!
//! The client drives real protocol interactions against official Vanilla 26.3
//! and Steel. It is not the rendered Minecraft client and never upgrades its
//! observations into human-live visual or audible evidence.

#[path = "../bot.rs"]
mod bot;

use std::{
    any::Any,
    collections::{BTreeMap, HashMap},
    fs,
    io::{self, Cursor, Write},
    path::PathBuf,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use azalea::{
    BlockPos, Client, Vec3,
    connection::RawConnection,
    container::ContainerHandleRef,
    core::{direction::Direction, identifier::Identifier},
    entity::inventory::Inventory,
    protocol::packets::game::{
        ClientboundGamePacket,
        s_player_action::{Action, ServerboundPlayerAction},
    },
    registry::{
        DataRegistry, Holder,
        builtin::{ItemKind, SoundEvent},
        item::{
            ItemStack, ItemStackData, ItemStackTemplate,
            components::{
                BlockEntityData, Container, CustomData, Damage, Enchantments,
                EncodableDataComponent, MaxStackSize, PotDecorations, RepairCost,
            },
        },
        registry_holder::{RegistryHolder, particle::Particle},
    },
};
use azalea_buf::AzBuf;
use bot::TestBot;
use flint_core::test_spec::{GameMode, Item, PlayerSlot};
use serde_json::{Map, Value, json};
use simdnbt::owned::{Nbt, NbtCompound, NbtList, NbtTag};
use tokio::runtime::Runtime;

const OBSERVER_NAME: &str = "f24_pot_obs";
const POT: &str = "minecraft:decorated_pot";
const INSERT_SOUND: &str = "minecraft:block.decorated_pot.insert";
const FAIL_SOUND: &str = "minecraft:block.decorated_pot.insert_fail";
const SHERDS: [(&str, &str); 4] = [
    ("back", "minecraft:angler_pottery_sherd"),
    ("left", "minecraft:archer_pottery_sherd"),
    ("right", "minecraft:arms_up_pottery_sherd"),
    ("front", "minecraft:blade_pottery_sherd"),
];

#[derive(Default)]
struct Recorder {
    packets: BTreeMap<String, Vec<Value>>,
    blocks: BTreeMap<String, Option<String>>,
    inventories: BTreeMap<String, Value>,
    crosshair: BTreeMap<String, String>,
}

impl Recorder {
    fn clear(bot: &TestBot) {
        let _ = bot.take_packet_lines();
    }

    fn drain(bot: &TestBot, output: &mut Vec<Value>) -> Result<()> {
        for line in bot.take_packet_lines() {
            output.push(serde_json::from_str(&line).context("invalid packet observation")?);
        }
        Ok(())
    }

    fn capture(&mut self, bot: &TestBot, phase: &str) -> Result<()> {
        let mut packets = Vec::new();
        Self::drain(bot, &mut packets)?;
        self.packets
            .entry(phase.to_owned())
            .or_default()
            .extend(packets);
        Ok(())
    }

    /// The command fence and public Event::Packet stream have independent
    /// listeners. Wait for the semantic packet burst, never for a fixed sleep.
    fn capture_until(
        &mut self,
        rt: &Runtime,
        bot: &TestBot,
        phase: &str,
        gate: impl Fn(&[Value]) -> bool,
    ) -> Result<()> {
        let client = bot.client()?;
        let deadline = Instant::now() + Duration::from_secs(4);
        let mut packets = Vec::new();
        loop {
            Self::drain(bot, &mut packets)?;
            if gate(&packets) {
                rt.block_on(client.wait_updates(2));
                Self::drain(bot, &mut packets)?;
                break;
            }
            if Instant::now() >= deadline {
                break;
            }
            rt.block_on(client.wait_updates(1));
        }
        // Missing packets remain visible as a partial phase and are rejected by
        // the fail-closed Python semantic validator.
        self.packets.insert(phase.to_owned(), packets);
        Ok(())
    }

    fn capture_observer_until(
        &mut self,
        rt: &Runtime,
        observer: &TestBot,
        phase: &str,
        gate: impl Fn(&[Value]) -> bool,
    ) -> Result<()> {
        let client = observer.client()?;
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut packets = Vec::new();
        loop {
            Self::drain(observer, &mut packets)?;
            if gate(&packets) {
                rt.block_on(client.wait_updates(2));
                Self::drain(observer, &mut packets)?;
                break;
            }
            if Instant::now() >= deadline {
                break;
            }
            rt.block_on(client.wait_updates(1));
        }
        for packet in &mut packets {
            packet["observer"] = json!(OBSERVER_NAME);
        }
        self.packets
            .entry(phase.to_owned())
            .or_default()
            .extend(packets);
        Ok(())
    }

    fn block(&mut self, bot: &TestBot, label: &str, pos: [i32; 3]) -> Result<Option<String>> {
        bot.wait_for_block_chunk(pos)?;
        let state = bot.get_block(pos)?;
        self.blocks.insert(label.to_owned(), state.clone());
        Ok(state)
    }

    fn finish(self, mode: &str, scenario: Value) -> Value {
        json!({
            "schema": 1,
            "client_evidence": "azalea-26.3-protocol",
            "client_codec_compat": "26.3-item-stack-template:79090af4+39822ca0",
            "client_protocol_compat": "26.3-player-action:300dfaf4",
            "human_live": "NOT RUN",
            "mode": mode,
            "packets": self.packets,
            "blocks": self.blocks,
            "inventories": self.inventories,
            "crosshair": self.crosshair,
            "scenario": scenario,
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
            let value = iter
                .next()
                .with_context(|| format!("missing value for {key}"))?;
            values.insert(key.trim_start_matches('-').to_owned(), value);
        }
        let server = values.get("server").context("missing --server")?.clone();
        let output = PathBuf::from(values.get("output").context("missing --output")?);
        Ok(Self {
            mode,
            server,
            output,
            values,
        })
    }

    fn text(&self, key: &str) -> Result<&str> {
        self.values
            .get(key)
            .map(String::as_str)
            .with_context(|| format!("missing --{key}"))
    }

    fn pos(&self, key: &str) -> Result<[i32; 3]> {
        let parts = self
            .text(key)?
            .split(',')
            .map(str::parse::<i32>)
            .collect::<std::result::Result<Vec<_>, _>>()?;
        parts
            .try_into()
            .map_err(|_| anyhow::anyhow!("--{key} must be x,y,z"))
    }

    fn count(&self, key: &str) -> Result<i32> {
        self.text(key)?
            .parse()
            .with_context(|| format!("invalid --{key}"))
    }

    fn optional_count(&self, key: &str) -> Result<Option<i32>> {
        self.values.get(key).map_or(Ok(None), |value| {
            value
                .parse()
                .map(Some)
                .with_context(|| format!("invalid --{key}"))
        })
    }
}

fn bp(pos: [i32; 3]) -> BlockPos {
    BlockPos::new(pos[0], pos[1], pos[2])
}

fn pos_label(pos: [i32; 3]) -> String {
    format!("{}_{}_{}", pos[0], pos[1], pos[2])
}

fn block_state_text(state: azalea::block::BlockState) -> String {
    let block = state.to_trait();
    let mut props = block
        .property_map()
        .into_iter()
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

fn require_state(state: Option<&str>, expected: &str) -> Result<()> {
    let state = state.with_context(|| format!("missing client block state for {expected}"))?;
    if state_id(state) != expected {
        bail!("expected block {expected}, client observed {state}");
    }
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(char::from(DIGITS[usize::from(byte >> 4)]));
        out.push(char::from(DIGITS[usize::from(byte & 15)]));
    }
    out
}

fn compound_json(compound: &NbtCompound) -> Value {
    let entries = compound
        .iter()
        .map(|(key, tag)| (key.to_string(), tag_json(tag)))
        .collect::<Map<_, _>>();
    Value::Object(entries)
}

fn list_json(list: &NbtList) -> Value {
    let (kind, values) = match list {
        NbtList::Empty => ("end", Vec::new()),
        NbtList::Byte(v) => ("byte", v.iter().map(|x| json!({"t":"byte","v":x})).collect()),
        NbtList::Short(v) => ("short", v.iter().map(|x| json!({"t":"short","v":x})).collect()),
        NbtList::Int(v) => ("int", v.iter().map(|x| json!({"t":"int","v":x})).collect()),
        NbtList::Long(v) => ("long", v.iter().map(|x| json!({"t":"long","v":x.to_string()})).collect()),
        NbtList::Float(v) => ("float", v.iter().map(|x| json!({"t":"float","bits":x.to_bits()})).collect()),
        NbtList::Double(v) => ("double", v.iter().map(|x| json!({"t":"double","bits":x.to_bits()})).collect()),
        NbtList::ByteArray(v) => ("byte_array", v.iter().map(|x| json!({"t":"byte_array","v":x})).collect()),
        NbtList::String(v) => ("string", v.iter().map(|x| json!({"t":"string","v":x.to_string()})).collect()),
        NbtList::List(v) => ("list", v.iter().map(list_json).collect()),
        NbtList::Compound(v) => ("compound", v.iter().map(|x| json!({"t":"compound","v":compound_json(x)})).collect()),
        NbtList::IntArray(v) => ("int_array", v.iter().map(|x| json!({"t":"int_array","v":x})).collect()),
        NbtList::LongArray(v) => ("long_array", v.iter().map(|x| json!({"t":"long_array","v":x.iter().map(i64::to_string).collect::<Vec<_>>()})).collect()),
    };
    json!({"t":"list","element":kind,"v":values})
}

/// Preserve NBT numeric types and i64/float precision instead of flattening
/// everything into ambiguous JSON numbers or Debug strings.
fn tag_json(tag: &NbtTag) -> Value {
    match tag {
        NbtTag::Byte(v) => json!({"t":"byte","v":v}),
        NbtTag::Short(v) => json!({"t":"short","v":v}),
        NbtTag::Int(v) => json!({"t":"int","v":v}),
        NbtTag::Long(v) => json!({"t":"long","v":v.to_string()}),
        NbtTag::Float(v) => json!({"t":"float","bits":v.to_bits()}),
        NbtTag::Double(v) => json!({"t":"double","bits":v.to_bits()}),
        NbtTag::ByteArray(v) => json!({"t":"byte_array","v":v}),
        NbtTag::String(v) => json!({"t":"string","v":v.to_string()}),
        NbtTag::List(v) => list_json(v),
        NbtTag::Compound(v) => json!({"t":"compound","v":compound_json(v)}),
        NbtTag::IntArray(v) => json!({"t":"int_array","v":v}),
        NbtTag::LongArray(v) => {
            json!({"t":"long_array","v":v.iter().map(i64::to_string).collect::<Vec<_>>()})
        }
    }
}

fn optional_nbt_json(tag: &Nbt) -> Value {
    match tag {
        Nbt::Some(root) => json!({"name":root.name().to_string(),"tag":compound_json(root)}),
        Nbt::None => Value::Null,
    }
}

fn template_stack_json(template: &ItemStackTemplate, registries: &RegistryHolder) -> Value {
    stack_json(
        &ItemStack::from(ItemStackData {
            kind: template.kind,
            count: template.count,
            component_patch: template.component_patch.clone(),
        }),
        registries,
    )
}

fn decorations_json(value: &PotDecorations, registries: &RegistryHolder) -> Value {
    let side = |template: &Option<ItemStackTemplate>| {
        template
            .as_ref()
            .map_or(Value::Null, |stack| template_stack_json(stack, registries))
    };
    json!({
        "back": side(&value.back),
        "left": side(&value.left),
        "right": side(&value.right),
        "front": side(&value.front),
    })
}

fn container_json(value: &Container, registries: &RegistryHolder) -> Value {
    json!({
        "items": value.items.iter()
            .map(|slot| slot.as_ref().map_or(Value::Null, |stack| template_stack_json(stack, registries)))
            .collect::<Vec<_>>()
    })
}

fn enchantments_json(value: &Enchantments, registries: &RegistryHolder) -> Value {
    Value::Object(
        value
            .levels
            .iter()
            .map(|(key, level)| {
                let name = registries
                    .protocol_id_to_identifier(
                        Identifier::from("minecraft:enchantment"),
                        key.protocol_id(),
                    )
                    .map_or_else(
                        || format!("<unresolved-enchantment:{}>", key.protocol_id()),
                        ToString::to_string,
                    );
                (name, json!(level))
            })
            .collect(),
    )
}

fn typed_component_json(
    component: &dyn EncodableDataComponent,
    registries: &RegistryHolder,
) -> Option<Value> {
    let any = component as &dyn Any;
    if let Some(value) = any.downcast_ref::<MaxStackSize>() {
        Some(json!({"count":value.count}))
    } else if let Some(value) = any.downcast_ref::<Damage>() {
        Some(json!({"amount":value.amount}))
    } else if let Some(value) = any.downcast_ref::<RepairCost>() {
        Some(json!({"cost":value.cost}))
    } else if let Some(value) = any.downcast_ref::<PotDecorations>() {
        Some(decorations_json(value, registries))
    } else if let Some(value) = any.downcast_ref::<Container>() {
        Some(container_json(value, registries))
    } else if let Some(value) = any.downcast_ref::<BlockEntityData>() {
        Some(json!({"kind":value.kind.to_str(),"data":compound_json(&value.data)}))
    } else if let Some(value) = any.downcast_ref::<CustomData>() {
        Some(compound_json(&value.nbt))
    } else if let Some(value) = any.downcast_ref::<Enchantments>() {
        Some(enchantments_json(value, registries))
    } else {
        None
    }
}

fn component_patch_json(stack: &ItemStack, registries: &RegistryHolder) -> Value {
    Value::Object(
        stack
            .component_patch()
            .iter()
            .map(|(kind, component)| {
                let value = if let Some(component) = component {
                    let mut wire = Vec::new();
                    component
                        .encode(&mut wire)
                        .expect("encoding a decoded component cannot fail");
                    let mut entry = json!({"wire_hex":hex(&wire)});
                    if let Some(typed) = typed_component_json(component, registries) {
                        entry["typed"] = typed;
                    }
                    entry
                } else {
                    json!({"removed":true})
                };
                (kind.to_str().to_owned(), value)
            })
            .collect(),
    )
}

fn stack_json(stack: &ItemStack, registries: &RegistryHolder) -> Value {
    if stack.is_empty() {
        return Value::Null;
    }
    let mut effective = Map::new();
    if let Some(value) = stack.get_component::<MaxStackSize>() {
        effective.insert(
            "minecraft:max_stack_size".into(),
            json!({"count":value.count}),
        );
    }
    if let Some(value) = stack.get_component::<PotDecorations>() {
        effective.insert(
            "minecraft:pot_decorations".into(),
            decorations_json(&value, registries),
        );
    }
    if let Some(value) = stack.get_component::<Container>() {
        effective.insert(
            "minecraft:container".into(),
            container_json(&value, registries),
        );
    }
    if let Some(value) = stack.get_component::<Damage>()
        && value.amount != 0
    {
        effective.insert("minecraft:damage".into(), json!({"amount":value.amount}));
    }
    if let Some(value) = stack.get_component::<Enchantments>()
        && !value.levels.is_empty()
    {
        effective.insert(
            "minecraft:enchantments".into(),
            enchantments_json(&value, registries),
        );
    }
    json!({
        "id": stack.kind().to_str(),
        "count": stack.count(),
        "components": component_patch_json(stack, registries),
        "effective": effective,
    })
}

fn sound_id(sound: &Holder<SoundEvent, azalea::core::sound::CustomSound>) -> String {
    match sound {
        Holder::Reference(event) => event.to_str().to_owned(),
        Holder::Direct(custom) => custom.sound_id.to_string(),
    }
}

fn particle_id(particle: &Particle) -> String {
    match particle {
        Particle::DustPlume => "minecraft:dust_plume".to_owned(),
        other => format!("{other:?}"),
    }
}

fn chunk_be_json(
    chunk_x: i32,
    chunk_z: i32,
    be: &azalea::protocol::packets::game::c_level_chunk_with_light::BlockEntity,
) -> Value {
    json!({
        "pos": [chunk_x * 16 + i32::from(be.packed_xz >> 4),
                i32::from(be.y as i16),
                chunk_z * 16 + i32::from(be.packed_xz & 15)],
        "kind": be.kind.to_str(),
        "tag": be.tag.0.as_ref().map(|tag| json!({"name":"","tag":compound_json(tag)})),
    })
}

/// Called by the anchored instrumentation in the ephemeral Flint bot module.
pub fn f24_packet_line(packet: &ClientboundGamePacket, client: &Client) -> Result<Option<String>> {
    let value = match packet {
        ClientboundGamePacket::OpenScreen(p) => json!({
            "packet":"open_screen", "container_id":p.container_id,
            "menu":p.menu_type.to_str(), "title":p.title.to_string(),
            "title_protocol":format!("{:?}", p.title),
        }),
        ClientboundGamePacket::ContainerClose(p) => json!({
            "packet":"container_close", "container_id":p.container_id,
        }),
        ClientboundGamePacket::ContainerSetContent(p) => {
            client.with_registry_holder(|registries| {
                json!({
                    "packet":"container_set_content", "container_id":p.container_id,
                    "state_id":p.state_id,
                    "items":p.items.iter().map(|stack| stack_json(stack, registries)).collect::<Vec<_>>(),
                    "carried":stack_json(&p.carried_item, registries),
                })
            })?
        }
        ClientboundGamePacket::ContainerSetSlot(p) => {
            client.with_registry_holder(|registries| {
                json!({
                    "packet":"container_set_slot", "container_id":p.container_id,
                    "state_id":p.state_id, "slot":p.slot, "item":stack_json(&p.item_stack, registries),
                })
            })?
        }
        ClientboundGamePacket::SetCursorItem(p) => {
            client.with_registry_holder(|registries| {
                json!({
                    "packet":"set_cursor_item", "item":stack_json(&p.contents, registries),
                })
            })?
        }
        ClientboundGamePacket::SetPlayerInventory(p) => {
            client.with_registry_holder(|registries| {
                json!({
                    "packet":"set_player_inventory", "slot":p.slot, "item":stack_json(&p.contents, registries),
                })
            })?
        }
        ClientboundGamePacket::SetHeldSlot(p) => json!({
            "packet":"set_held_slot", "slot":p.slot,
        }),
        ClientboundGamePacket::BlockEntityData(p) => json!({
            "packet":"block_entity_data", "pos":[p.pos.x,p.pos.y,p.pos.z],
            "kind":p.block_entity_type.to_str(), "tag":optional_nbt_json(&p.tag),
        }),
        ClientboundGamePacket::LevelChunkWithLight(p) => {
            if p.chunk_data.block_entities.is_empty() {
                return Ok(None);
            }
            json!({
                "packet":"level_chunk",
                "block_entities":p.chunk_data.block_entities.iter()
                    .map(|be| chunk_be_json(p.x, p.z, be)).collect::<Vec<_>>(),
            })
        }
        ClientboundGamePacket::BlockEvent(p) => json!({
            "packet":"block_event", "pos":[p.pos.x,p.pos.y,p.pos.z],
            "action_id":p.action_id, "action_parameter":p.action_parameter,
            "block":p.block.to_str(),
        }),
        ClientboundGamePacket::BlockUpdate(p) => json!({
            "packet":"block_update", "pos":[p.pos.x,p.pos.y,p.pos.z],
            "block":block_state_text(p.block_state),
        }),
        ClientboundGamePacket::Sound(p) => json!({
            "packet":"sound", "sound":sound_id(&p.sound),
            "source":format!("{:?}",p.source), "raw_pos":[p.x,p.y,p.z],
            "pos":[f64::from(p.x)/8.0,f64::from(p.y)/8.0,f64::from(p.z)/8.0],
            "volume":p.volume, "pitch":p.pitch, "seed":p.seed,
        }),
        ClientboundGamePacket::LevelParticles(p) => json!({
            "packet":"level_particles", "particle":particle_id(&p.particle),
            "override_limiter":p.override_limiter, "always_show":p.always_show,
            "pos":[p.pos.x,p.pos.y,p.pos.z],
            "dist":[p.x_dist,p.y_dist,p.z_dist],
            "max_speed":[p.x_max_speed,p.y_max_speed,p.z_max_speed],
            "count":p.count, "randomization":format!("{:?}",p.randomization_kind),
        }),
        ClientboundGamePacket::LevelEvent(p) => {
            let state = azalea::block::BlockState::try_from(p.data).ok();
            json!({
                "packet":"level_event", "event_type":p.event_type,
                "pos":[p.pos.x,p.pos.y,p.pos.z], "data":p.data,
                "block_state":state.map(block_state_text),
                "global_event":p.global_event,
            })
        }
        _ => return Ok(None),
    };
    Ok(Some(value.to_string()))
}

fn hotbar_slot(index: usize) -> PlayerSlot {
    [
        PlayerSlot::Hotbar1,
        PlayerSlot::Hotbar2,
        PlayerSlot::Hotbar3,
        PlayerSlot::Hotbar4,
        PlayerSlot::Hotbar5,
        PlayerSlot::Hotbar6,
        PlayerSlot::Hotbar7,
        PlayerSlot::Hotbar8,
        PlayerSlot::Hotbar9,
    ][index]
}

fn component_item(id: &str, count: u8, components: &[(&str, &str)]) -> Item {
    let mut item = Item::with_count(id, count);
    for &(key, value) in components {
        let key = if key.contains(':') {
            key.to_owned()
        } else {
            format!("minecraft:{key}")
        };
        item.data.insert(key, value.to_owned());
    }
    item
}

fn setup_player(
    bot: &TestBot,
    stacks: &[(usize, Item)],
    selected: usize,
    position: [f64; 3],
    mode: GameMode,
) -> Result<()> {
    let slots = stacks
        .iter()
        .cloned()
        .map(|(index, item)| (hotbar_slot(index), item))
        .collect();
    bot.restore_player(
        bot.allocate_inventory_owner(),
        &slots,
        (selected + 1) as u8,
        Some(position),
        Some([180.0, 25.0]),
        mode,
    )
}

fn wait_ticks(rt: &Runtime, bot: &TestBot, count: usize) -> Result<()> {
    let client = bot.client()?;
    rt.block_on(client.wait_ticks(count));
    Ok(())
}

fn aim(
    rt: &Runtime,
    bot: &TestBot,
    target: Vec3,
    expected: [i32; 3],
    rec: &mut Recorder,
    label: &str,
) -> Result<()> {
    let client = bot.client()?;
    client.look_at(target);
    rt.block_on(async {
        client.wait_updates(3).await;
        client.wait_ticks(2).await;
    });
    let hit = client.hit_result()?;
    rec.crosshair.insert(label.to_owned(), format!("{hit:?}"));
    let block = hit
        .as_block_hit_result_if_not_miss()
        .with_context(|| format!("crosshair missed {expected:?}: {hit:?}"))?;
    if block.block_pos != bp(expected) {
        bail!("crosshair hit {:?}, expected {expected:?}", block.block_pos);
    }
    Ok(())
}

fn aim_pot(
    rt: &Runtime,
    bot: &TestBot,
    pos: [i32; 3],
    rec: &mut Recorder,
    label: &str,
) -> Result<()> {
    aim(rt, bot, bp(pos).center(), pos, rec, label)
}

fn aim_support(
    rt: &Runtime,
    bot: &TestBot,
    support: [i32; 3],
    rec: &mut Recorder,
    label: &str,
) -> Result<()> {
    aim(
        rt,
        bot,
        Vec3::new(
            f64::from(support[0]) + 0.5,
            f64::from(support[1]) + 0.95,
            f64::from(support[2]) + 0.5,
        ),
        support,
        rec,
        label,
    )
}

fn held_stack(bot: &TestBot, index: usize) -> Result<ItemStack> {
    let menu = bot.client()?.menu()?;
    let player = menu
        .try_as_player()
        .context("a container is unexpectedly open")?;
    Ok(player.inventory[27 + index].clone())
}

fn record_held(rec: &mut Recorder, bot: &TestBot, label: &str, index: usize) -> Result<Value> {
    let stack = held_stack(bot, index)?;
    let value = bot
        .client()?
        .with_registry_holder(|registries| stack_json(&stack, registries))?;
    rec.inventories.insert(label.to_owned(), value.clone());
    Ok(value)
}

fn record_hotbar(rec: &mut Recorder, bot: &TestBot, label: &str) -> Result<Value> {
    let client = bot.client()?;
    let menu = client.menu()?;
    let player = menu
        .try_as_player()
        .context("a container is unexpectedly open")?;
    let selected = client.selected_hotbar_slot()?;
    let value = client.with_registry_holder(|registries| {
        json!({
            "hotbar":player.inventory[27..36].iter().map(|stack| stack_json(stack, registries)).collect::<Vec<_>>(),
            "main":player.inventory[0..27].iter().map(|stack| stack_json(stack, registries)).collect::<Vec<_>>(),
            "selected":selected,
        })
    })?;
    rec.inventories.insert(label.to_owned(), value.clone());
    Ok(value)
}

fn poll_block(
    rt: &Runtime,
    bot: &TestBot,
    rec: &mut Recorder,
    label: &str,
    pos: [i32; 3],
    expected: &str,
) -> Result<Option<String>> {
    let client = bot.client()?;
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        let state = rec.block(bot, label, pos)?;
        if state
            .as_deref()
            .is_some_and(|state| state_id(state) == expected)
            || Instant::now() >= deadline
        {
            return Ok(state);
        }
        rt.block_on(client.wait_updates(1));
    }
}

fn has_feedback(
    packets: &[Value],
    pos: [i32; 3],
    style: i32,
    sound: &str,
    particles: bool,
) -> bool {
    let wobble = packets.iter().any(|p| {
        p["packet"] == "block_event"
            && p["pos"] == json!(pos)
            && p["action_id"] == 1
            && p["action_parameter"] == style
    });
    let sound = packets
        .iter()
        .any(|p| p["packet"] == "sound" && p["sound"] == sound);
    let dust = !particles
        || packets.iter().any(|p| {
            p["packet"] == "level_particles"
                && p["particle"] == "minecraft:dust_plume"
                && p["count"] == 7
        });
    wobble && sound && dust
}

fn use_pot(
    rt: &Runtime,
    bot: &TestBot,
    pos: [i32; 3],
    hotbar: usize,
    phase: &str,
    style: i32,
    sound: &str,
    rec: &mut Recorder,
) -> Result<()> {
    bot.select_hotbar((hotbar + 1) as u8)?;
    aim_pot(rt, bot, pos, rec, &format!("{phase}_aim"))?;
    Recorder::clear(bot);
    bot.interact()?;
    rec.capture_until(rt, bot, phase, |packets| {
        has_feedback(packets, pos, style, sound, style == 0)
    })
}

fn place_on(
    rt: &Runtime,
    bot: &TestBot,
    support: [i32; 3],
    target: [i32; 3],
    hotbar: usize,
    phase: &str,
    rec: &mut Recorder,
) -> Result<()> {
    bot.select_hotbar((hotbar + 1) as u8)?;
    aim_support(rt, bot, support, rec, &format!("{phase}_aim"))?;
    Recorder::clear(bot);
    bot.interact()?;
    rec.capture_until(rt, bot, phase, |packets| {
        packets.iter().any(|p| {
            p["packet"] == "block_update"
                && p["pos"] == json!(target)
                && p["block"]
                    .as_str()
                    .is_some_and(|state| state_id(state) == POT)
        })
    })?;
    require_state(
        poll_block(rt, bot, rec, &format!("{phase}_block"), target, POT)?.as_deref(),
        POT,
    )
}

fn read_command(expected: &str) -> Result<()> {
    let mut line = String::new();
    if io::stdin().read_line(&mut line)? == 0 {
        bail!("controller closed stdin");
    }
    if line.trim() != expected {
        bail!("expected controller command {expected:?}, got {line:?}");
    }
    Ok(())
}

fn checkpoint(marker: &str) -> Result<()> {
    println!("{marker}");
    io::stdout().flush().context("flush controller marker")?;
    read_command("continue")
}

fn expected_decorations() -> Value {
    Value::Object(
        SHERDS
            .iter()
            .map(|(side, id)| {
                (
                    (*side).to_owned(),
                    json!({"id":id,"count":1,"components":{},"effective":{}}),
                )
            })
            .collect(),
    )
}

fn require_decorations(stack: &Value) -> Result<()> {
    let actual = &stack["effective"]["minecraft:pot_decorations"];
    let expected = expected_decorations();
    // Side stacks may expose harmless registry defaults in `effective`; compare
    // the semantic id/count/components shape here and retain the full stack in JSON.
    for (side, id) in SHERDS {
        if actual[side]["id"] != json!(id) || actual[side]["count"] != 1 {
            bail!(
                "wrong pot decoration {side}: expected {id}, got {actual}; full expected {expected}"
            );
        }
    }
    Ok(())
}

fn storage(args: &Args, bot: &TestBot, rt: &Runtime, rec: &mut Recorder) -> Result<Value> {
    let pos = args.pos("pos")?;
    let support = [pos[0], pos[1] - 1, pos[2]];
    let player = [
        f64::from(pos[0]) + 0.5,
        f64::from(pos[1]) - 1.0,
        f64::from(pos[2]) + 2.5,
    ];
    Recorder::clear(bot);
    setup_player(
        bot,
        &[
            (0, Item::new(POT)),
            // Vanilla 26.3 ItemInput rejects an overstacked command stack. Keep
            // the matching seventeenth item in a separate legal stack instead.
            (
                1,
                component_item("minecraft:diamond", 16, &[("max_stack_size", "16")]),
            ),
            (
                2,
                component_item("minecraft:diamond", 1, &[("max_stack_size", "16")]),
            ),
            (3, Item::new("minecraft:emerald")),
        ],
        0,
        player,
        GameMode::Survival,
    )?;
    rec.capture(bot, "setup")?;
    place_on(rt, bot, support, pos, 0, "place", rec)?;
    if !record_held(rec, bot, "pot_after_place", 0)?.is_null() {
        bail!("survival pot placement did not consume the pot");
    }
    checkpoint("F24_PLACED")?;

    for count in 1..=16_i32 {
        let phase = format!("insert_{count:02}");
        use_pot(rt, bot, pos, 1, &phase, 0, INSERT_SOUND, rec)?;
        let held = record_held(rec, bot, &format!("held_after_{count:02}"), 1)?;
        let remaining = 16 - count;
        if (remaining == 0 && !held.is_null())
            || (remaining > 0 && held["count"] != json!(remaining))
        {
            bail!("{phase}: expected {remaining} held diamonds in slot 1, got {held}");
        }
        if matches!(count, 1 | 8 | 16) {
            checkpoint(&format!("F24_COUNT_{count}"))?;
        }
    }
    use_pot(rt, bot, pos, 2, "reject_full", 1, FAIL_SOUND, rec)?;
    if record_held(rec, bot, "held_after_full", 2)?["count"] != 1 {
        bail!("17th insertion consumed the separate matching item at max_stack_size=16");
    }
    use_pot(rt, bot, pos, 3, "reject_other", 1, FAIL_SOUND, rec)?;
    if record_held(rec, bot, "held_after_other", 3)?["count"] != 1 {
        bail!("different-item rejection consumed the emerald");
    }
    use_pot(rt, bot, pos, 8, "reject_empty", 1, FAIL_SOUND, rec)?;
    record_hotbar(rec, bot, "final_inventory")?;
    rec.block(bot, "final", pos)?;
    Ok(json!({"pos":pos,"targets":[pos],"max_stack_size":16,"stored_count":16}))
}

fn menu_snapshot(bot: &TestBot, handle: &ContainerHandleRef, label: &str) -> Result<Value> {
    let slots = handle.slots().context("menu slots unavailable")?;
    let menu = handle.menu()?.map(|menu| format!("{menu:?}"));
    let client = bot.client()?;
    let carried_stack = client.component::<Inventory>()?.carried.clone();
    let snapshot = client.with_registry_holder(|registries| {
        json!({
            "label":label,
            "menu":menu,
            "slots":slots.iter().map(|stack| stack_json(stack, registries)).collect::<Vec<_>>(),
            "carried":stack_json(&carried_stack, registries),
        })
    })?;
    Ok(snapshot)
}

fn click_menu(
    rt: &Runtime,
    bot: &TestBot,
    phase: &str,
    click: impl FnOnce(),
    rec: &mut Recorder,
) -> Result<()> {
    Recorder::clear(bot);
    click();
    bot.sync_client_world()?;
    rec.capture_until(rt, bot, phase, |packets| {
        packets.iter().any(|p| {
            matches!(
                p["packet"].as_str(),
                Some("container_set_slot" | "container_set_content" | "set_cursor_item")
            )
        })
    })
}

fn crafting(args: &Args, bot: &TestBot, rt: &Runtime, rec: &mut Recorder) -> Result<Value> {
    let table = args.pos("table")?;
    let target = args.pos("target")?;
    let support = [target[0], target[1] - 1, target[2]];
    setup_player(
        bot,
        &[
            (0, Item::new(SHERDS[0].1)),
            (1, Item::new(SHERDS[1].1)),
            (2, Item::new(SHERDS[2].1)),
            (3, Item::new(SHERDS[3].1)),
        ],
        8,
        [
            f64::from(table[0]) + 0.5,
            f64::from(table[1]) - 1.0,
            f64::from(table[2]) + 2.5,
        ],
        GameMode::Survival,
    )?;
    aim_pot(rt, bot, table, rec, "table_aim")?;
    Recorder::clear(bot);
    let handle = rt
        .block_on(bot.client()?.open_container_at(bp(table)))?
        .context("crafting table did not open")?;
    bot.sync_client_world()?;
    rec.capture_until(rt, bot, "open_crafting", |packets| {
        packets
            .iter()
            .any(|p| p["packet"] == "open_screen" && p["menu"] == "minecraft:crafting")
            && packets
                .iter()
                .any(|p| p["packet"] == "container_set_content")
    })?;
    let menu = handle.menu()?.context("crafting menu missing")?;
    let first_hotbar = *menu.hotbar_slots_range().start();
    // Vanilla decorated_pot recipe positions:
    // back=(1,0)->slot 2, left=(0,1)->4, right=(2,1)->6, front=(1,2)->8.
    for (index, grid_slot) in [2_usize, 4, 6, 8].into_iter().enumerate() {
        click_menu(
            rt,
            bot,
            &format!("pickup_{index}"),
            || handle.left_click(first_hotbar + index),
            rec,
        )?;
        click_menu(
            rt,
            bot,
            &format!("grid_{index}"),
            || handle.left_click(grid_slot),
            rec,
        )?;
    }
    let before = menu_snapshot(bot, &handle, "recipe_result")?;
    if !before["carried"].is_null() {
        bail!("crafting cursor is not empty after placing all four sherds: {before}");
    }
    let result = &before["slots"][0];
    if result["id"] != POT || result["count"] != 1 {
        bail!("crafting grid did not produce one decorated pot: {before}");
    }
    require_decorations(result)?;
    rec.inventories
        .insert("recipe_result".into(), result.clone());
    click_menu(rt, bot, "take_result", || handle.shift_click(0_usize), rec)?;
    let after = menu_snapshot(bot, &handle, "after_take")?;
    if !after["slots"][0].is_null()
        || (1..=9).any(|slot| !after["slots"][slot].is_null())
        || !after["carried"].is_null()
    {
        bail!("crafting grid/result/cursor not empty after shift-click: {after}");
    }
    rec.inventories
        .insert("recipe_menu_after_take".into(), after);
    Recorder::clear(bot);
    handle.close();
    rt.block_on(bot.client()?.wait_updates(3));
    bot.sync_client_world()?;
    rec.capture(bot, "close_crafting")?;
    let inventory_id = bot.client()?.component::<Inventory>()?.id;
    if inventory_id != 0 {
        bail!("crafting menu remained open: {inventory_id}");
    }
    let hotbar = record_hotbar(rec, bot, "crafted_inventory")?;
    let pots = hotbar["hotbar"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
        .filter(|(_, stack)| stack["id"] == POT)
        .collect::<Vec<_>>();
    if pots.len() != 1 {
        bail!("expected exactly one crafted pot in hotbar: {hotbar}");
    }
    let pot_slot = pots[0].0;
    require_decorations(pots[0].1)?;
    bot.teleport(
        [
            f64::from(target[0]) + 0.5,
            f64::from(target[1]) - 1.0,
            f64::from(target[2]) + 2.5,
        ],
        Some([180.0, 25.0]),
    )?;
    place_on(rt, bot, support, target, pot_slot, "place_crafted", rec)?;
    record_hotbar(rec, bot, "after_place_inventory")?;
    Ok(json!({"table":table,"pos":target,"targets":[table,target],"crafted_hotbar_slot":pot_slot}))
}

fn loot(args: &Args, bot: &TestBot, rt: &Runtime, rec: &mut Recorder) -> Result<Value> {
    let pos = args.pos("pos")?;
    Recorder::clear(bot);
    setup_player(
        bot,
        &[(0, Item::new("minecraft:diamond_block"))],
        8,
        [
            f64::from(pos[0]) + 0.5,
            f64::from(pos[1]) - 1.0,
            f64::from(pos[2]) + 2.5,
        ],
        GameMode::Survival,
    )?;
    rec.capture(bot, "setup")?;
    rec.block(bot, "before", pos)?;
    use_pot(rt, bot, pos, 8, "loot_empty", 1, FAIL_SOUND, rec)?;
    record_held(rec, bot, "empty_after_loot", 8)?;
    checkpoint("F24_LOOT_UNPACKED")?;
    use_pot(rt, bot, pos, 0, "loot_insert", 0, INSERT_SOUND, rec)?;
    if !record_held(rec, bot, "block_after_insert", 0)?.is_null() {
        bail!("survival diamond_block insertion did not consume the stack");
    }
    record_hotbar(rec, bot, "final_inventory")?;
    rec.block(bot, "final", pos)?;
    Ok(json!({"pos":pos,"targets":[pos],"loot_table":"minecraft:blocks/diamond_block","seed":"23"}))
}

fn packed_pos(pos: [i32; 3]) -> i64 {
    (i64::from(pos[0]) & 0x3ff_ffff) << 38
        | (i64::from(pos[2]) & 0x3ff_ffff) << 12
        | (i64::from(pos[1]) & 0xfff)
}

/// Disclosed 26.3 ServerboundPickItemFromBlock codec. Pinned Azalea's packet
/// still has the pre-26.3 `slot` field, so emit the pinned Vanilla layout:
/// packet 0x24, packed big-endian BlockPos, include_data bool.
fn pick_packet_bytes(pos: [i32; 3], include_data: bool) -> Vec<u8> {
    let mut bytes = vec![0x24];
    bytes.extend_from_slice(&packed_pos(pos).to_be_bytes());
    bytes.push(u8::from(include_data));
    bytes
}

fn pick_block(
    rt: &Runtime,
    bot: &TestBot,
    pos: [i32; 3],
    hotbar: usize,
    include_data: bool,
    phase: &str,
    rec: &mut Recorder,
) -> Result<Value> {
    bot.select_hotbar((hotbar + 1) as u8)?;
    aim_pot(rt, bot, pos, rec, &format!("{phase}_aim"))?;
    let bytes = pick_packet_bytes(pos, include_data);
    Recorder::clear(bot);
    let client = bot.client()?;
    client.query_self::<&mut RawConnection, _>(|mut connection| {
        connection
            .net_conn()
            .context("game network connection missing")?
            .write_raw(&bytes)
            .map_err(|error| anyhow::anyhow!("pick packet write failed: {error}"))
    })??;
    bot.sync_client_world()?;
    rec.capture_until(rt, bot, phase, |packets| {
        packets.iter().any(|p| p["packet"] == "set_held_slot")
            && packets.iter().any(|p| {
                matches!(
                    p["packet"].as_str(),
                    Some("container_set_slot" | "set_player_inventory")
                )
            })
    })?;
    let selected = usize::from(client.selected_hotbar_slot()?);
    rec.inventories
        .insert(format!("{phase}_held_selected"), json!(selected));
    let held = record_held(rec, bot, &format!("{phase}_held"), selected)?;
    if held["id"] != POT || held["count"] != 1 {
        bail!("{phase}: pick-block did not select one decorated pot in slot {selected}: {held}");
    }
    Ok(
        json!({"packet_id":"0x24","wire_hex":hex(&bytes),"include_data":include_data,
              "requested_hotbar":hotbar,"selected_hotbar":selected}),
    )
}

fn pick_replace(args: &Args, bot: &TestBot, rt: &Runtime, rec: &mut Recorder) -> Result<Value> {
    let source = args.pos("pos")?;
    let plain_target = args.pos("plain-target")?;
    let data_target = args.pos("data-target")?;
    Recorder::clear(bot);
    setup_player(
        bot,
        &[],
        0,
        [
            f64::from(source[0]) + 0.5,
            f64::from(source[1]) - 1.0,
            f64::from(source[2]) + 2.5,
        ],
        GameMode::Creative,
    )?;
    rec.capture(bot, "setup")?;
    let plain_wire = pick_block(rt, bot, source, 0, false, "pick_plain", rec)?;
    let plain_slot = plain_wire["selected_hotbar"].as_u64().unwrap() as usize;
    require_decorations(&rec.inventories["pick_plain_held"])?;
    bot.teleport(
        [
            f64::from(plain_target[0]) + 0.5,
            f64::from(plain_target[1]) - 1.0,
            f64::from(plain_target[2]) + 2.5,
        ],
        Some([180.0, 25.0]),
    )?;
    place_on(
        rt,
        bot,
        [plain_target[0], plain_target[1] - 1, plain_target[2]],
        plain_target,
        plain_slot,
        "place_plain",
        rec,
    )?;

    bot.teleport(
        [
            f64::from(source[0]) + 0.5,
            f64::from(source[1]) - 1.0,
            f64::from(source[2]) + 2.5,
        ],
        Some([180.0, 25.0]),
    )?;
    let data_wire = pick_block(rt, bot, source, 1, true, "pick_data", rec)?;
    let data_slot = data_wire["selected_hotbar"].as_u64().unwrap() as usize;
    require_decorations(&rec.inventories["pick_data_held"])?;
    let stored = &rec.inventories["pick_data_held"]["effective"]["minecraft:container"]["items"][0];
    if stored["id"] != "minecraft:diamond" || stored["count"] != 5 {
        bail!("Ctrl+pick-block lost pot contents: {stored}");
    }
    bot.teleport(
        [
            f64::from(data_target[0]) + 0.5,
            f64::from(data_target[1]) - 1.0,
            f64::from(data_target[2]) + 2.5,
        ],
        Some([180.0, 25.0]),
    )?;
    place_on(
        rt,
        bot,
        [data_target[0], data_target[1] - 1, data_target[2]],
        data_target,
        data_slot,
        "place_data",
        rec,
    )?;
    record_hotbar(rec, bot, "final_inventory")?;
    Ok(
        json!({"pos":source,"plain_target":plain_target,"data_target":data_target,
              "targets":[source,plain_target,data_target],
              "plain_pick":plain_wire,"data_pick":data_wire}),
    )
}

fn restart_pick(args: &Args, bot: &TestBot, rt: &Runtime, rec: &mut Recorder) -> Result<Value> {
    let pos = args.pos("pos")?;
    let expected_item = args.text("expect-item")?;
    let expected_count = args.count("expect-count")?;
    let expected_max_stack = args.optional_count("expect-max-stack")?;
    // The packet channel starts before login. Preserve its backlog here: origin
    // reset can finish after the target chunk was already queued, so clearing it
    // would make reconnect evidence depend on chunk-delivery timing.
    setup_player(
        bot,
        &[],
        0,
        [
            f64::from(pos[0]) + 0.5,
            f64::from(pos[1]) - 1.0,
            f64::from(pos[2]) + 2.5,
        ],
        GameMode::Creative,
    )?;
    // Keep the initial chunk block-entity payload as direct reconnect evidence.
    rec.capture_until(rt, bot, "setup", |packets| {
        packets.iter().any(|p| {
            (p["packet"] == "level_chunk"
                && p["block_entities"].as_array().is_some_and(|entries| {
                    entries.iter().any(|be| {
                        be["pos"] == json!(pos) && be["kind"] == "minecraft:decorated_pot"
                    })
                }))
                || (p["packet"] == "block_entity_data" && p["pos"] == json!(pos))
        })
    })?;
    require_state(rec.block(bot, "reloaded", pos)?.as_deref(), POT)?;
    let wire = pick_block(rt, bot, pos, 0, true, "restart_pick", rec)?;
    let held = &rec.inventories["restart_pick_held"];
    let stored = &held["effective"]["minecraft:container"]["items"][0];
    if expected_count == 0 {
        if !stored.is_null() {
            bail!("reloaded pot unexpectedly retained contents: {stored}");
        }
    } else if stored["id"] != json!(expected_item) || stored["count"] != json!(expected_count) {
        bail!(
            "reloaded pot contents differ: expected {expected_item} x{expected_count}, got {stored}"
        );
    }
    Ok(
        json!({"pos":pos,"targets":[pos],"expect_item":expected_item,
              "expect_count":expected_count,"expect_max_stack":expected_max_stack,"pick":wire}),
    )
}

fn connect_observer(rt: &Runtime, server: &str, pos: [i32; 3]) -> Result<TestBot> {
    let mut observer = TestBot::new();
    observer.connect_as(server, OBSERVER_NAME)?;
    let client = observer.client()?;
    let destination = [
        f64::from(pos[0]) + 2.5,
        f64::from(pos[1]) - 1.0,
        f64::from(pos[2]) + 0.5,
    ];
    client.chat(&format!(
        "/execute in minecraft:overworld run tp {OBSERVER_NAME} {} {} {} 90 0",
        destination[0], destination[1], destination[2]
    ));
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let ready = client
            .world_name()
            .is_ok_and(|world| world.to_string() == "minecraft:overworld")
            && client.position().is_ok_and(|actual| {
                (actual.x - destination[0]).abs() < 0.01
                    && (actual.y - destination[1]).abs() < 0.75
                    && (actual.z - destination[2]).abs() < 0.01
            });
        if ready {
            break;
        }
        if Instant::now() >= deadline {
            bail!("observer did not reach {destination:?}");
        }
        rt.block_on(client.wait_updates(1));
    }
    wait_ticks(rt, &observer, 2)?;
    observer.wait_for_block_chunk(pos)?;
    require_state(observer.get_block(pos)?.as_deref(), POT)?;
    Recorder::clear(&observer);
    Ok(observer)
}

fn destruction_tool(tool: &str) -> Result<Option<Item>> {
    Ok(match tool {
        "empty" => None,
        "sword" => Some(Item::new("minecraft:diamond_sword")),
        "silk_sword" => Some(component_item(
            "minecraft:diamond_sword",
            1,
            &[("enchantments", "{\"minecraft:silk_touch\":1}")],
        )),
        "trident" => Some(Item::new("minecraft:trident")),
        "mace" => Some(Item::new("minecraft:mace")),
        other => bail!("unknown destruction tool {other}"),
    })
}

fn break_pot(args: &Args, bot: &TestBot, rt: &Runtime, rec: &mut Recorder) -> Result<Value> {
    let pos = args.pos("pos")?;
    let tool = args.text("tool")?;
    let item = destruction_tool(tool)?;
    let stacks = item.into_iter().map(|stack| (0, stack)).collect::<Vec<_>>();
    setup_player(
        bot,
        &stacks,
        0,
        [
            f64::from(pos[0]) + 0.5,
            f64::from(pos[1]) - 1.0,
            f64::from(pos[2]) + 2.5,
        ],
        GameMode::Survival,
    )?;
    record_held(rec, bot, "tool_before", 0)?;
    let observer = connect_observer(rt, &args.server, pos)?;
    aim_pot(rt, bot, pos, rec, "break_aim")?;
    Recorder::clear(bot);
    Recorder::clear(&observer);
    let client = bot.client()?;
    rt.block_on(client.mine(bp(pos)));
    bot.sync_client_world()?;
    rec.capture(bot, "break")?;
    rec.capture_observer_until(rt, &observer, "break_observer", |packets| {
        packets.iter().any(|p| {
            p["packet"] == "level_event" && p["event_type"] == 2001 && p["pos"] == json!(pos)
        })
    })?;
    Recorder::drain(bot, rec.packets.entry("break".into()).or_default())?;
    require_state(
        poll_block(rt, bot, rec, "after", pos, "minecraft:air")?.as_deref(),
        "minecraft:air",
    )?;
    record_held(rec, bot, "tool_after", 0)?;
    let cracked = matches!(tool, "sword" | "trident" | "mace");
    Ok(
        json!({"pos":pos,"targets":[pos],"tool":tool,"expected_cracked":cracked,
              "observer":OBSERVER_NAME}),
    )
}

fn break_bow(args: &Args, bot: &TestBot, rt: &Runtime, rec: &mut Recorder) -> Result<Value> {
    let pos = args.pos("pos")?;
    let player = [
        f64::from(pos[0]) - 3.5,
        f64::from(pos[1]) - 1.0,
        f64::from(pos[2]) + 0.5,
    ];
    setup_player(
        bot,
        &[
            (0, Item::new("minecraft:bow")),
            (1, Item::new("minecraft:arrow")),
        ],
        0,
        player,
        GameMode::Survival,
    )?;
    let observer = connect_observer(rt, &args.server, pos)?;
    let client = bot.client()?;
    // Start drawing while looking into empty sky, as an official client does;
    // right-clicking directly at a pot would run its rejection interaction.
    client.look_at(Vec3::new(player[0], player[1] + 30.0, player[2]));
    rt.block_on(client.wait_ticks(3));
    let (y_rot, x_rot) = {
        let direction = client.component::<azalea::entity::LookDirection>()?;
        (direction.y_rot(), direction.x_rot())
    };
    let seq = client.query_self::<&mut azalea::interact::BlockStatePredictionHandler, _>(
        |mut prediction| prediction.start_predicting(),
    )?;
    client.write_packet(
        azalea::protocol::packets::game::s_use_item::ServerboundUseItem {
            hand: azalea::protocol::packets::game::s_interact::InteractionHand::MainHand,
            seq,
            y_rot,
            x_rot,
        },
    );
    rt.block_on(client.wait_ticks(22));
    if !client
        .component::<azalea::entity::metadata::AbstractLivingUsingItem>()?
        .0
    {
        let arrow = record_held(rec, bot, "arrow_before_failed_release", 1)?;
        bail!("server did not enter bow drawing state; held arrow={arrow}");
    }
    aim(
        rt,
        bot,
        // Arrows spawn 0.1 below the eye; aim slightly above center so the
        // short gravitational drop still lands inside the pot's voxel shape.
        Vec3::new(
            f64::from(pos[0]) + 0.5,
            f64::from(pos[1]) + 0.65,
            f64::from(pos[2]) + 0.5,
        ),
        pos,
        rec,
        "bow_aim",
    )?;
    Recorder::clear(bot);
    Recorder::clear(&observer);
    client.write_packet(ServerboundPlayerAction {
        action: Action::ReleaseUseItem,
        pos: BlockPos::new(0, 0, 0),
        direction: Direction::Down,
        seq: 0,
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if rec
            .block(bot, "after", pos)?
            .as_deref()
            .is_some_and(|state| state_id(state) == "minecraft:air")
        {
            break;
        }
        if Instant::now() >= deadline {
            let arrow = record_held(rec, bot, "arrow_after_failed_shot", 1)?;
            let drawing = client
                .component::<azalea::entity::metadata::AbstractLivingUsingItem>()?
                .0;
            let hit = client.hit_result()?;
            bail!(
                "charged arrow did not destroy the decorated pot; block={:?}, arrow={arrow}, drawing={drawing}, hit={hit:?}",
                rec.blocks.get("after")
            );
        }
        rt.block_on(client.wait_updates(1));
    }
    bot.sync_client_world()?;
    rec.capture(bot, "break")?;
    rec.capture_observer_until(rt, &observer, "break_observer", |packets| {
        packets.iter().any(|p| {
            p["packet"] == "level_event" && p["event_type"] == 2001 && p["pos"] == json!(pos)
        })
    })?;
    Recorder::drain(bot, rec.packets.entry("break".into()).or_default())?;
    if !record_held(rec, bot, "arrow_after", 1)?.is_null() {
        bail!("charged bow shot did not consume its single arrow");
    }
    record_held(rec, bot, "bow_after", 0)?;
    Ok(
        json!({"pos":pos,"targets":[pos],"tool":"bow","expected_cracked":true,
              "observer":OBSERVER_NAME}),
    )
}

fn verify_vanilla_player_action_codec() -> Result<()> {
    let actions = [
        (Action::StartDestroyBlock, 0_u8),
        (Action::ChangeDestroyDirection, 1),
        (Action::AbortDestroyBlock, 2),
        (Action::StopDestroyBlock, 3),
        (Action::DropAllItems, 4),
        (Action::DropItem, 5),
        (Action::ReleaseUseItem, 6),
        (Action::SwapItemWithOffhand, 7),
        (Action::Stab, 8),
    ];
    for (action, ordinal) in actions {
        let mut wire = Vec::new();
        action.azalea_write(&mut wire)?;
        if wire != [ordinal] {
            bail!("{action:?} encoded as {wire:?}, expected Vanilla 26.3 ordinal {ordinal}");
        }
        let mut cursor = Cursor::new(wire.as_slice());
        if Action::azalea_read(&mut cursor)? != action || cursor.position() != 1 {
            bail!("{action:?} did not round-trip its Vanilla 26.3 ordinal");
        }
    }

    let release = ServerboundPlayerAction {
        action: Action::ReleaseUseItem,
        pos: BlockPos::new(0, 0, 0),
        direction: Direction::Down,
        seq: 0,
    };
    let mut wire = Vec::new();
    release.azalea_write(&mut wire)?;
    let mut expected = vec![6];
    expected.resize(11, 0); // BlockPos(0), Direction::Down, sequence 0.
    if wire != expected {
        bail!(
            "ReleaseUseItem wire mismatch: got {}, expected {}",
            hex(&wire),
            hex(&expected)
        );
    }
    Ok(())
}

fn verify_vanilla_template_codecs() -> Result<()> {
    let template = ItemStackTemplate {
        kind: ItemKind::Diamond,
        count: 5,
        component_patch: Default::default(),
    };
    let mut template_wire = Vec::new();
    template.azalea_write(&mut template_wire)?;

    let decorations = PotDecorations {
        back: Some(template.clone()),
        left: None,
        right: None,
        front: None,
    };
    let mut actual = Vec::new();
    decorations.azalea_write(&mut actual)?;
    let mut expected = vec![1];
    expected.extend_from_slice(&template_wire);
    expected.extend_from_slice(&[0, 0, 0]);
    if actual != expected {
        bail!("PotDecorations is not using Vanilla's Optional<ItemStackTemplate> codec");
    }
    let mut cursor = Cursor::new(actual.as_slice());
    if PotDecorations::azalea_read(&mut cursor)? != decorations
        || usize::try_from(cursor.position())? != actual.len()
    {
        bail!("PotDecorations template codec did not round-trip exactly");
    }

    let container = Container {
        items: vec![None, Some(template)],
    };
    actual.clear();
    container.azalea_write(&mut actual)?;
    expected = vec![2, 0, 1];
    expected.extend_from_slice(&template_wire);
    if actual != expected {
        bail!("Container is not using Vanilla's Vec<Optional<ItemStackTemplate>> codec");
    }
    let mut cursor = Cursor::new(actual.as_slice());
    if Container::azalea_read(&mut cursor)? != container
        || usize::try_from(cursor.position())? != actual.len()
    {
        bail!("Container template codec did not round-trip exactly");
    }
    Ok(())
}

fn run(args: &Args) -> Result<Value> {
    verify_vanilla_player_action_codec()?;
    verify_vanilla_template_codecs()?;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let mut bot = TestBot::new();
    bot.connect(&args.server)?;
    let mut rec = Recorder::default();
    let scenario = match args.mode.as_str() {
        "storage" => storage(args, &bot, &rt, &mut rec)?,
        "crafting" => crafting(args, &bot, &rt, &mut rec)?,
        "loot" => loot(args, &bot, &rt, &mut rec)?,
        "pick_replace" => pick_replace(args, &bot, &rt, &mut rec)?,
        "restart_pick" => restart_pick(args, &bot, &rt, &mut rec)?,
        "break" => break_pot(args, &bot, &rt, &mut rec)?,
        "break_bow" => break_bow(args, &bot, &rt, &mut rec)?,
        other => bail!("unknown scenario mode {other}"),
    };
    Ok(rec.finish(&args.mode, scenario))
}

fn main() -> Result<()> {
    let args = Args::parse()?;
    let output = args.output.clone();
    match run(&args) {
        Ok(value) => {
            if let Some(parent) = output.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(output, serde_json::to_vec_pretty(&value)?)?;
            Ok(())
        }
        Err(error) => {
            if let Some(parent) = output.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let failure = json!({"schema":1,"passed":false,"human_live":"NOT RUN",
                                 "error":format!("{error:#}")});
            let _ = fs::write(output, serde_json::to_vec_pretty(&failure)?);
            Err(error)
        }
    }
}
