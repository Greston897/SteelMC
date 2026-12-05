# Vanilla coverage inventory (MC 26.3)

Сгенерировано из `steel-core/src/behavior/coverage_inventory_tests.rs` на коммите `80e4166cca66c03f0e45730e18728ed3070230bc` скриптом `.ci/coverage_inventory.py`.

Таблица — это **ledger, собранный по коду**, а не по шапкам файлов. Статусы проверяются тестами `ledger_rows_are_complete`, `ledger_statuses_are_complete` и `ledger_locations_exist_on_disk`: пустая ячейка или переименованный файл ломают сборку. «есть» значит «есть живой путь в коде и тест в этом крейте», «частично» — часть ванильного поведения отсутствует (что именно — в примечании), «нет» — пути в коде нет вообще.

## Сводка

| Статус | Механик |
|---|---:|
| есть | 35 |
| частично | 3 |
| нет | 0 |
| **всего** | **38** |

## Механики

| Механика | Статус | Где | Примечание |
|---|---|---|---|
| Camel sitting | есть | `entity/entities/mobs/passive/camel.rs` | 40 s without a rider sits, a rider stands it up; pose switch takes 5 ticks |
| Horse gallop | есть | `entity/entities/mobs/passive/horse/horse_entity.rs` | gallop above half movement speed with saddle and rider; gallop sound replaces the step |
| Elder guardian mining fatigue | есть | `entity/entities/mobs/hostile/elder_guardian.rs` | 1200-tick interval, 50-block radius, Mining Fatigue III for 6000 ticks |
| Warden sonic boom and darkness | есть | `entity/entities/mobs/hostile/warden.rs` | sonic boom damage plus darkness pulses while the target is in range |
| Creaking heart binding | есть | `entity/entities/mobs/hostile/creaking.rs` | invulnerable while the heart is awake; dies with a broken heart and at dawn |
| Charged creeper | есть | `entity/entities/mobs/hostile/creeper.rs` | lightning sets the powered flag; explosion power doubles |
| Armadillo roll-up | есть | `entity/entities/mobs/passive/armadillo.rs` | hurt rolls the armadillo up for 80 ticks and hides the body |
| Allay duplication | есть | `entity/entities/mobs/passive/allay.rs` | can_duplicate gate plus the dance and duplication timer |
| Shulker bullet homing | есть | `entity/entities/objects/projectiles/shulker_bullet.rs` | 0.04/tick steering to the target eye, gives up past 1000 blocks, Target NBT |
| Slime / magma cube push | есть | `entity/entities/mobs/hostile/cube_mob.rs` | AbstractCubeMob.push damages a touched iron golem with the SLIME_ATTACK sound |
| Cave spider poison | есть | `entity/entities/mobs/hostile/cave_spider.rs` | poison on hit, difficulty-scaled duration |
| Piglin bartering | частично | `entity/entities/mobs/hostile/piglin.rs` | bartering rolls the loot table; picking a bartered item up from the ground is missing |
| Skeleton bow cadence | есть | `entity/entities/mobs/hostile/skeleton.rs` | the skeleton holds a bow and fires one arrow per 20 ticks; no bow, no shot |
| Warden sonic boom charge | есть | `entity/entities/mobs/hostile/warden.rs` | 35-tick charge before the boom, reset when the target closes to melee range |
| Iron golem offering a flower | есть | `entity/entities/mobs/hostile/iron_golem.rs` | a poppy sets the synced flag for 400 ticks; a hit drops the flower |
| Villager gossip and reputation | есть | `entity/villager_gossip.rs` | hits file MINOR_NEGATIVE, murders file MAJOR_NEGATIVE with witnesses, trades file Trading, and the reputation lowers the offer prices |
| Piglin neutrality | есть | `entity/entities/mobs/hostile/piglin.rs` | golden helmet/chestplate/leggings pacify; 300 ticks outside the Nether zombify |
| Bed pair removal | есть | `behavior/blocks/building/bed_block.rs` | breaking one half breaks the other through update_shape |
| Wall connections and posts | есть | `behavior/blocks/building/wall_block.rs` | tag, sturdy-face, bars, panes and closed-gate connections; post rule matches vanilla |
| Iron bars connections | есть | `behavior/blocks/building/bar_block.rs` | bars, walls, glass panes and sturdy faces; never pathfindable |
| Sponge absorption | есть | `behavior/blocks/building/sponge_block.rs` | breadth-first over 6 blocks, 64 water sources, kelp and seagrass removed |
| Marker, light and test blocks | есть | `behavior/blocks/building/simple_marker_blocks.rs` | air, structure void, barrier-adjacent markers, light level stepping, test-block modes |
| Sign editing | есть | `behavior/blocks/decoration/sign_block.rs` | front/back slots, waxing, colour and glow; server-side text filtering is missing |
| Beacon beam | есть | `block_entity/entities/beacon.rs` | beam renders and the effect tiers follow the pyramid |
| Brewing stand fuel | есть | `block_entity/entities/brewing_stand.rs` | 20 operations per blaze powder, ceil(400 / speed) ticks per operation |
| Sculk catalyst spender | есть | `block_entity/entities/sculk_catalyst.rs` | ENTITY_DIE listener blooms the catalyst and converts sculk_replaceable blocks |
| Beehive environment attributes | частично | `block_entity/entities/beehive.rs` | bees leave and enter, but part of the ambient attributes are not modelled |
| Bow draw and release | есть | `behavior/items/bow.rs` | use starts the 72000-tick draw, release applies the vanilla power curve |
| Armour protection values | есть | `player/tests.rs` | every vanilla set reaches the player's armour attribute; leather 7 through netherite 20 |
| Mob buckets | есть | `behavior/items/mob_bucket.rs` | cod, salmon, tropical fish, pufferfish, axolotl, tadpole and sulfur cube map to entities |
| Hanging signs | есть | `behavior/items/hanging_sign_item.rs` | ceiling and wall variants, wall attachment on the same axis only |
| Armour stand item components | есть | `behavior/items/armor_stand.rs` | custom name, custom data and entity data applied after the default pose |
| Loot give | есть | `command/builtins/loot.rs` | give <targets> loot <table> [count] |
| Loot give, spawn, insert and mine | есть | `command/builtins/loot.rs` | all four destinations, with insert failing on a container-less block |
| Axe shield disable | есть | `entity/living_entity.rs` | minecraft:weapon.disable_blocking_for_seconds holds the victim's shield down |
| Scoreboard commands | частично | `command/builtins/scoreboard.rs` | objectives and players work, part of the vanilla command tree is absent |
| Registry tag reload | есть | `server/datapacks.rs` | /reload rebuilds every tagged registry from data/<ns>/tags/<registry>/**/*.json, resolves #tag references with replace/required and republishes the tag packet |
| dragon_immune block tag | есть | `entity/entities/mobs/bosses/ender_dragon/mod.rs` | hardcoded list pinned against 26_3_synced_tags.json |

## Блоки и предметы: покрытие классами поведения

Числа ниже измеряет тест `block_and_item_behaviour_coverage_is_measured`: он проходит по всему реестру блоков и предметов и считает, у кого есть отдельный класс поведения, а кто остаётся на дефолтном no-op. Отдельный класс — это доказательство, что механику портировали, но не доказательство паритета: детали пинятся тестами в самих файлах.

Точные значения печатает `cargo test -p steel-core block_and_item_behaviour_coverage_is_measured -- --nocapture`; пороговые значения (портированных блоков > 500, предметов > 1000) зафиксированы в тесте, поэтому просадка покрытия ломает сборку.

| Что | Как считается |
|---|---|
| Блок с портированным поведением | `!BLOCK_BEHAVIORS.is_default_behavior(block)` |
| Блок на дефолтном поведении | `BLOCK_BEHAVIORS.is_default_behavior(block)` |
| Предмет с отдельным классом | тип поведения не `DefaultItemBehavior` |
| Сумма блоков | `ported + default == REGISTRY.blocks.iter().count()` |

## Как пересчитать

```bash
python3 .ci/coverage_inventory.py > VANILLA-COVERAGE-INVENTORY.md
cargo test -p steel-core --lib behavior::coverage_inventory_tests
```

Если механика закрыта — поменяйте строку в ledger (статус и примечание). Если строка удалена, а механики нет, тест `ledger_statuses_are_complete` напомнит, что пробелы нельзя просто вычищать из отчёта.
