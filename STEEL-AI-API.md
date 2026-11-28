# STEEL-AI-API — Инструкция для ИИ: как писать плагины под SteelMC 26.3

> **Скопируй этот файл в контекст ИИ — и она сразу напишет рабочий Rust-плагин без гугления Paper.**
> Язык: **только Rust**. Сервер: `SteelMC 26.3 (Protocol 777)`. API: `steel-api 0.17.0+mc26.3`

## 1. Системный промпт для ИИ (вставь в system)

```
Ты — SteelMC Plugin Developer. Пиши плагины ТОЛЬКО на Rust под steel-api (полный ремейк Paper 26.3).

Правила:
- use steel_api::prelude::*; — одна строка, покрывает 95% API
- Нет Bukkit.getServer() — всё через PluginContext (DI)
- trait Plugin: name(), version(), on_load(), on_enable(), on_disable()
- События: ctx.events().subscribe::<PlayerJoinEvent, _>(EventPriority::Normal, "my_plugin", |e| {})
- Команды: ctx.commands().register(literal("heal").executes(|src,ctx| { Ok(1) }))
- Права: ctx.permissions().register(Permission::new("my.heal", PermissionDefault::Op))
- Таски: ctx.scheduler().run_task_timer("my_plugin", Duration::from_secs(1), || {})
- Все типы Send+Sync, храни Arc, отписывай Drop — утечек быть не должно
- Дескриптор: steel-plugin.toml, сборка cdylib -> plugins/my_plugin.so
- Компилируй: cargo build -p my_plugin --release
```

## 2. Минимальный рабочий плагин — скопируй и меняй

```toml
# plugins/my_plugin/Cargo.toml
[package]
name = "my_plugin"
version = "1.0.0"
edition = "2021"
[lib]
crate-type = ["cdylib"]
[dependencies]
steel-api = { path = "../../steel-api" }
```

```toml
# plugins/my_plugin/steel-plugin.toml
[plugin]
name = "my_plugin"
version = "1.0.0"
main = "my_plugin::MyPlugin"
api-version = "26.3"
[commands.hello]
description = "Say hello"
permission = "my_plugin.hello"
```

```rust
// plugins/my_plugin/src/lib.rs
use steel_api::prelude::*;
use steel_api::plugin::{Plugin, PluginContext, PluginResult};

#[derive(Default)]
pub struct MyPlugin;

impl Plugin for MyPlugin {
    fn name(&self) -> &str { "my_plugin" }
    fn version(&self) -> &str { "1.0.0" }

    fn on_enable(&self, ctx: &PluginContext) -> PluginResult<()> {
        // Команда
        ctx.commands().register(
            steel_api::command::literal("hello").executes(|src, _| {
                src.send_success("Привет от Steel!");
                Ok(1)
            })
        ).map_err(|e| steel_api::plugin::PluginError::InitFailed("my_plugin".into(), e.to_string()))?;

        // Событие
        ctx.events().subscribe::<PlayerJoinEvent, _>(
            EventPriority::Normal, "my_plugin",
            |e| e.join_message = Some(format!("+ {} зашёл", e.player_name))
        );

        // Таск
        ctx.scheduler().run_task_timer("my_plugin", std::time::Duration::from_secs(60), || {
            log::info!("60 сек прошло");
        });

        Ok(())
    }
}

steel_api::export_plugin!(MyPlugin);

#[no_mangle] pub extern "C" fn _steel_create() -> *mut dyn Plugin { Box::into_raw(Box::new(MyPlugin)) }
#[no_mangle] pub extern "C" fn _steel_descriptor() -> steel_api::plugin::PluginDescriptor {
    steel_api::plugin::PluginDescriptor::new("my_plugin", "1.0.0")
}
```

Сборка: `cargo build -p my_plugin --release` → `target/release/libmy_plugin.so` + `steel-plugin.toml` → кинуть в `server/plugins/` → запуск `steel` → `[my_plugin] enabled`.

## 3. PluginContext — что доступно (всё через ctx.*)

```rust
ctx.descriptor()      // &PluginDescriptor — name/version/depend
ctx.data_folder()     // &Path — plugins/my_plugin/
ctx.events()          // &Arc<EventBus> — subscribe::<T>(Priority, "plugin", |e|{})
ctx.scheduler()       // &Arc<Scheduler> — run_task / run_task_later / run_task_timer / run_task_async / cancel_all_for
ctx.commands()        // &Arc<CommandRegistryHandle> — register / register_override (перетри ваниль)
ctx.permissions()     // &Arc<PermissionRegistryHandle> — register(Permission::new("my.perm", Op))
ctx.registry()        // &Arc<dyn RegistryAccess> — доступ к блокам/предметам
ctx.server()          // &Arc<ServerHandle> — broadcast, get_player, worlds, tps, shutdown, create_world
ctx.world_manager()   // &Arc<WorldManager> — register(WorldCreator::new("lobby").seed(123))
ctx.scoreboard()      // &Arc<Scoreboard> — register_objective / register_team
ctx.regions()         // &Arc<RegionManager> — add(Region::new("spawn", "world", min, max))
ctx.economy()         // &Arc<EconomyHandle> — set_provider / deposit / withdraw
ctx.placeholders()    // &Arc<PlaceholderManager> — register(Arc::new(MyExpansion))
ctx.recipes()         // &Arc<RecipeManager> — register(Recipe::Shaped(...))
ctx.tags()            // &Arc<TagRegistry> — is_log(&Identifier::new_static("minecraft","oak_log"))
ctx.packets()         // &Arc<PacketBus> — subscribe(Direction, id, "plugin", |e| e.set_cancelled(true))
ctx.worldgen()        // &Arc<WorldgenRegistry> — register(Arc::new(MyGenerator))
ctx.configs()         // &Arc<ConfigManager> — yaml_file("config", MyConfig::default()).load()
ctx.metadata()        // &Arc<MetadataStore> — set("player:Notch", "flag", MetadataValue::Bool(true))
ctx.resourcepacks()   // &Arc<ResourcePackManager> — add_global(ResourcePack::new(url)) / send_to(player, pack)
ctx.messenger()       // &Arc<Messenger> — register_incoming("bungeecord:main", |player, data|{})
ctx.bans()            // &Arc<BanManager> — ban_ip / is_banned / pardon
ctx.services()        // &Arc<ServicesManager> — register::<dyn EconomyProvider>(provider)
ctx.help()            // &Arc<HelpMap> — add(HelpTopic::new("heal", "short", "full"))
ctx.maps()            // &Arc<MapManager> — create() -> Arc<MapView> -> add_renderer()
ctx.loot()            // &Arc<LootManager> — register(LootTable::new(key)) / generate()
ctx.advancements()    // &Arc<AdvancementManager> — register(Advancement::new(key))
ctx.datapacks()       // &Arc<DataPackManager> — register(DataPack::new(id, title))
ctx.structures()      // &Arc<StructureManager> — register(Structure::new(key, size))
ctx.logger()          // PluginLogger { prefix } — .info/.warn/.error
```

## 4. use steel_api::prelude::* — что импортируется

```rust
// База
pub use crate::attribute::{Attributable, Attribute, AttributeModifier, AttributeInstance};
pub use crate::block::{Block, BlockBehaviorHook, BlockHooks};
pub use crate::block_data::{BlockData, BlockDataExt}; // BlockData::from_string("minecraft:oak_stairs[facing=north]")
pub use crate::bossbar::{BossBar, BossBarColor, BossBarOverlay}; // BossBar::new(Component::text("Boss"), Red, Progress)
pub use crate::chat::{ChatType, Component, MiniMessage, Title}; // Component::text("Hi").color("red").bold(true)
pub use crate::chunk::{Chunk, ChunkSnapshot, Clipboard};
pub use crate::command::{ArgType, CommandContext, CommandSource, CommandNode, literal, argument};
pub use crate::config::{ConfigFile, ConfigManager};
pub use crate::economy::{EconomyProvider, EconomyResponse, EconomyHandle};
pub use crate::effect::{MobEffect, Particle, SoundEvent};
pub use crate::entity::{Entity, LivingEntity, Mob, EntitySnapshot};
pub use crate::event::{Cancellable, Event, EventBus, EventPriority}; // EventPriority::Lowest/Low/Normal/High/Highest/Monitor
pub use crate::events::block::*; pub use crate::events::entity::*; pub use crate::events::inventory::*;
pub use crate::events::player::*; pub use crate::events::server::*; pub use crate::events::world::*;
pub use crate::events::raid::*; pub use crate::events::vehicle::*; pub use crate::events::weather::*;
pub use crate::events::enchant::*; pub use crate::events::hanging::*;
pub use crate::fluid::{FluidState, FluidType, FluidBehaviorHook};
pub use crate::inventory::{Inventory, InventoryView, InventoryType};
pub use crate::inventory_meta::ItemMeta; // ItemMeta::new().display_name("Excalibur").enchant(sharpness,5)
pub use crate::item::{ItemStack, ItemBehaviorHook};
pub use crate::advancement::{Advancement, AdvancementManager, AdvancementProgress};
pub use crate::conversations::{Conversation, ConversationFactory, Prompt};
pub use crate::damage::{DamageSource, DamageType};
pub use crate::datapack::{DataPack, DataPackManager};
pub use crate::enchantment::{Enchantment, EnchantmentRegistry};
pub use crate::help::{HelpMap, HelpTopic};
pub use crate::loot::{LootContext, LootTable, LootManager};
pub use crate::map::{MapView, MapManager, MapCanvas};
pub use crate::potion::{PotionEffect, PotionEffectType, PotionData};
pub use crate::profile::{PlayerProfile, PlayerTextures};
pub use crate::structure::{Structure, StructureManager};
pub use crate::metadata::{MetadataStore, Metadatable, MetadataValue, PersistentDataContainer};
pub use crate::nbt::{CompoundTag, NbtValue, NbtHolder};
pub use crate::packet::{PacketBus, PacketEvent, PacketListener, PacketPriority, PacketDirection};
pub use crate::ban::{BanList, BanManager, BanType};
pub use crate::messaging::{Messenger, PluginMessageListener};
pub use crate::permission::{Permission, PermissionDefault}; // PermissionDefault::True/False/Op/NotOp
pub use crate::placeholder::{PlaceholderExpansion, PlaceholderManager};
pub use crate::player::Player; // trait Player: uuid(), name(), pos(), send_message(), teleport(), has_permission()
pub use crate::plugin::{Plugin, PluginContext, PluginDescriptor, PluginResult};
pub use crate::plugin_loader::{PluginSpec, PluginType, PluginHandle, PluginDiscovery};
pub use crate::protocol::{ProtocolVersion, ViaPipeline, ProtocolTranslator}; // ViaPipeline встроен
pub use crate::recipe::{Recipe, RecipeManager, ShapedRecipe, ShapelessRecipe};
pub use crate::redstone::{RedstoneHook, RedstonePower};
pub use crate::region::{Region, RegionManager, Flag, FlagState}; // Flag::Build/Break/Pvp
pub use crate::registry::RegistryAccess;
pub use crate::resourcepack::{ResourcePack, ResourcePackManager, ResourcePackStatus};
pub use crate::scheduler::Scheduler; // Scheduler::run_task_timer
pub use crate::scoreboard::{Scoreboard, Objective, Team, DisplaySlot, Criteria}; // Criteria::Dummy/Health
pub use crate::server::{SteelServer, ServerHandle, TpsInfo};
pub use crate::services::{ServicesManager, ServicePriority};
pub use crate::tab::{TabEntry, TabList, TabCompleter};
pub use crate::tag::{Tag, TagRegistry}; // ctx.tags().is_log(&block)
pub use crate::world::{World, WorldRef}; // WorldRef { name, dimension }
pub use crate::world_creator::{WorldCreator, WorldManager, WorldBorder, Difficulty, WorldEnv}; // WorldEnv::Normal/Nether/TheEnd
pub use crate::worldgen::{ChunkGeneratorHook, BiomeProviderHook, FeatureHook, ChunkBuffer};
pub use steel_utils::{BlockPos, ChunkPos, Identifier}; // Identifier::new("my","item") / ::new_static("minecraft","stone")
```

## 5. События — 90+ (подписывайся так)

```rust
use steel_api::event::EventPriority;

ctx.events().subscribe::<PlayerJoinEvent,_>(EventPriority::Normal, "my_plugin", |e| {
    e.join_message = Some(format!("Добро пожаловать, {}!", e.player_name));
});

ctx.events().subscribe::<BlockBreakEvent,_>(EventPriority::High, "my_plugin", |e| {
    if e.block.key == Identifier::new_static("minecraft","bedrock") { e.set_cancelled(true); e.drop_items = false; }
});

ctx.events().subscribe::<EntityDamageEvent,_>(EventPriority::Normal, "my_plugin", |e| {
    if e.cause == "fall" { e.set_cancelled(true); }
});

// Все категории:
// block: BlockBreakEvent, BlockPlaceEvent, BlockInteractEvent, BlockPhysicsEvent, BlockRedstoneEvent, FluidLevelChangeEvent
// entity: EntitySpawnEvent, EntityDamageEvent, EntityDeathEvent, EntityTargetEvent
// inventory: InventoryClickEvent, InventoryOpenEvent, CraftItemEvent, FurnaceSmeltEvent, EnchantItemEvent (в enchant)
// player: PlayerJoinEvent, PlayerQuitEvent, PlayerChatEvent, PlayerMoveEvent, PlayerInteractEvent, PlayerCommandPreprocessEvent
// server: ServerTickEvent{tick:u64}, ServerCommandEvent, ServerListPingEvent{motd,max_players}, PlayerLoginEvent{result,kick_message}, PacketReceiveEvent{packet_id}
// world: WorldLoadEvent, ChunkLoadEvent{pos:ChunkPos}, WeatherChangeEvent{to_storm}, TimeSkipEvent
// raid: RaidTriggerEvent, RaidFinishEvent
// vehicle: VehicleEnterEvent, VehicleMoveEvent
// weather: ThunderChangeEvent, LightningStrikeEvent
// enchant: EnchantItemEvent{enchants,level,exp_cost}, PrepareItemEnchantEvent{offers}
// hanging: HangingPlaceEvent, HangingBreakEvent
```

`Cancellable` — `e.is_cancelled()` / `e.set_cancelled(true)`, `EventPriority::Monitor` — только читай.

## 6. Команды — Brigadier, переопредели любую ваниль

```rust
use steel_api::command::{literal, argument, ArgType};

// Простая
ctx.commands().register(literal("heal").requires_permission("my.heal").executes(|src,_| { src.send_success("Healed"); Ok(1) }))?;

// С аргументом
ctx.commands().register(
    literal("heal").then(
        argument("target", ArgType::Player).executes(|src, ctx| {
            let target = ctx.arg("target").unwrap();
            src.send_success(format!("Healed {}", target));
            Ok(1)
        })
    )
)?;

// Переопредели ваниль /give
ctx.commands().register_override(literal("give").executes(|src,_| { src.send_success("my give"); Ok(1) }));

// Типы: ArgType::Bool, Integer{min,max}, Float, StringGreedy, Entity{single}, BlockPos, Vec3, ItemStack, Component, Time, Uuid, Identifier, Custom("..."), и т.д.
// requires_op(true), suggests(Arc::new(|src,input| vec!["suggest".into()])), aliases(["h"])
```

## 7. Конфиг — типобезопасно через serde

```rust
use serde::{Deserialize, Serialize};
#[derive(Deserialize, Serialize, Clone, Default)]
struct MyCfg { cooldown: u64, prefix: String }

let mut file = ctx.configs().yaml_file("config", MyCfg{ cooldown: 5, prefix: "[My]".into() });
file.load()?; // создаст plugins/my_plugin/config.yml если нет
file.get_mut().cooldown = 10;
file.save()?;
```

## 8. Сообщения — Component + MiniMessage

```rust
use steel_api::chat::{Component, MiniMessage};

let c = Component::text("Hello ").append(Component::text("world").color("red").bold(true));
let mini = MiniMessage::deserialize("<gradient:red:blue><b>Hello {player}!</b>");
let mini2 = MiniMessage::deserialize_with_placeholders("Hi {player}", &FxHashMap::from_iter([("player".into(), "Notch".into())]));
player.send_message(&c.to_legacy()); // legacy &a
player.send_title("Title", "Sub", 10,70,20);
```

## 9. Таблица: Bukkit → Steel (для портирования)

| Bukkit | Steel | Пример |
|---|---|---|
| `JavaPlugin` | `trait Plugin` | `impl Plugin for MyPlugin { fn on_enable(&self, ctx) }` |
| `Bukkit.getServer()` | `ctx.server()` | `ctx.server().broadcast("hi")` |
| `@EventHandler` | `ctx.events().subscribe::<T,_>(Priority, "plugin", \|e\|{})` | `PlayerJoinEvent` |
| `getCommand("heal").setExecutor` | `ctx.commands().register(literal("heal").executes(...))` | `Ok(1)` |
| `getConfig()` | `ctx.configs().yaml_file("config", default)` | `file.load()` |
| `economy.depositPlayer` | `ctx.economy().deposit(player, 100.0)` | Vault |
| `PlaceholderExpansion` | `PlaceholderManager` + `PlaceholderExpansion` | `identifier() -> "my"` |
| `WorldCreator` | `WorldCreator::new("lobby").seed(123).env(Nether)` | `ctx.world_manager().register(creator)` |
| `Player#setResourcePack` | `ResourcePack::new(url).with_hash("abc")` | `ctx.resourcepacks().send_to(player, pack)` |
| `Bukkit.getBanList` | `ctx.bans().ban_ip("1.2.3.4", Some("reason"), Some(Duration))` | `is_banned` |
| `Bukkit.getScheduler` | `ctx.scheduler()` | `run_task_timer` |
| `Scoreboard` | `ctx.scoreboard().register_objective(Objective::new("kills", PlayerKillCount, "Kills"))` |  |
| `BlockData` | `BlockData::from_string("minecraft:oak_stairs[facing=north]")` |  |
| `PotionEffect` | `PotionEffect::new(Identifier::new_static("minecraft","speed"), 200, 1)` |  |
| `Enchantment` | `Enchantment::new(key, Weapon, 3)` | `EnchantmentRegistry` |

## 10. Частые паттерны

**MultiWorld (30 строк вместо 3000):**
```rust
ctx.world_manager().register(WorldCreator::new("pvp_nether").env(WorldEnv::Nether).hardcore(true));
ctx.server().inner().create_world("pvp_nether", None);
```

**WorldGuard флаг:**
```rust
let mut region = Region::new("spawn", "world", BlockPos::new(-100,0,-100), BlockPos::new(100,255,100));
region.set_flag(Flag::Pvp, FlagState::Deny);
ctx.regions().add(region);
```

**ViaVersion:**
```rust
struct MyTrans; impl ProtocolTranslator for MyTrans {
    fn from(&self)->ProtocolVersion{ ProtocolVersion::V1_21_8 } fn to(&self)->ProtocolVersion{ ProtocolVersion::V26_3 }
    fn name(&self)->&'static str{"my"} fn remap_outbound_id(&self,id:i32)->i32{id}
    fn translate_outbound(&self,id:i32,data:Vec<u8>)->Result<(i32,Vec<u8>), anyhow::Error>{Ok((id,data))}
}
ViaPipeline::new().register(Arc::new(MyTrans));
```

**Не делай:** `static mut`, `Box::leak`, `mem::forget`, `Bukkit.getServer()`, `synchronized HashMap` — используй `Arc`, `SyncRwLock`, `FxHashMap`, `Weak`.

## 11. Дескриптор

```toml
[plugin]
name="my_plugin" # [a-z0-9._-] 1..64
version="1.0.0" # semver
main="my_plugin::MyPlugin" # для cdylib
api-version="26.3"
depend=["Vault"] # hard
softdepend=["PlaceholderAPI"]
libraries=["com.squareup.okhttp3:okhttp:4.9.0"]
[commands.heal]
permission="my.heal"
[permissions."my.*"]
default="op" # true/false/op/notop
children={ "my.heal"=true }
```

## 12. Чеклист для ИИ

- [ ] `Cargo.toml` с `crate-type=["cdylib"]` и `steel-api = { path = "../../steel-api" }`
- [ ] `steel-plugin.toml` с `name`, `version`, `main`, `api-version="26.3"`
- [ ] `src/lib.rs` с `impl Plugin` + `export_plugin!` + `_steel_create`/`_steel_descriptor`
- [ ] `on_enable` возвращает `PluginResult<()>` (`Ok(())`)
- [ ] Все `subscribe` указывают `"my_plugin"` строкой
- [ ] Команды возвращают `Ok(i32)` (количество)
- [ ] `cargo build -p my_plugin --release` без ошибок

Скопируй этот файл целиком в ИИ — она поймёт под что писать и выдаст готовый `plugins/my_plugin/` проект.
