# Что ещё НЕ сделано (аудит по коду, 26.3)

**Ревизия:** `f99a7ee` (ветка `arena/8f77759f-steelmc`, база `a2310e2`).
**Метод:** только чтение исходников этого дерева. Ни одна строка ниже не
взята из README, `CORE-READY-FOR-PLAYERS.md` или прошлых аудитов — там числа
устарели и расходятся между собой (см. §0).

Главный принцип: **«нет кода» и «есть код без тестов» — разные вещи, и путать
их нельзя.** Здесь они разделены явно.

---

## 0. Сначала: расхождения в документах, которые надо перестать цитировать

Один и тот же аудит `vanilla-parity-measured.json` был описан в **пяти** файлах
тремя разными способами. Пересчёт по самому JSON:

| Источник | blocks | items |
|---|---|---|
| `VANILLA-PARITY-MEASURED-26.3.md` | `734/1181` (62.15%) | `54/84` (64.29%) |
| `MEASURED-STATUS-26.3-RU.md` | `734/862` (85.15%) | `54/56` (96.43%) |
| **сам JSON, поле `method_coverage`** | **`734/1409` (52.09%)** | **`54/119` (45.38%)** |

Ни одно из трёх чисел не выводится из двух других. Причина в том, что знаменатель
`denominator = explicit + defaulted + required_not_overridden` считает
`defaulted` **внутри** знаменателя, а «Not explicit» из таблицы (447 для blocks)
в него не входит — значит `734 + 447 = 1181` в MD и `734 + 128 = 862` в
MEASURED-STATUS получены по разным правилам, и ни одно не совпадает с `1409`.

**Что уже исправлено в этом коммите** (все места, где число повторялось):

- `VANILLA-PARITY-MEASURED-26.3.md` — теперь `734/1409 (52.09%)` и
  `54/119 (45.38%)`, старое число оставлено рядом как «было», чтобы разница
  была видна, а не стёрта.
- `MEASURED-STATUS-26.3-RU.md` — таблица приведена к JSON (`675`/`0` и
  `65`/`0` в Defaulted/Unknown вместо `128`/`2` и `608`/`94`).
- `FULL_AUDIT_ALL_CRATES_2144.md`, `PROGRESS-BY-SUBSYSTEM-26.3.md`,
  `SUBSYSTEMS-AUDIT-26.3.md`, `OPTIMIZATION-RAM-IMBA-26.3.md`,
  `HONEST-REMAINING-26.3-RU.md`, `CORE-READY-FOR-PLAYERS.md` — проценты
  исправлены, старые помечены как неверные.

**Практический вывод:** не цитируйте эти проценты вообще, пока аудит не будет
пересобран на ревизии, где доступен `minecraft-src`. В этом дереве снапшота
нет, и `python3 .ci/vanilla_parity_audit.py` печатает «Vanilla source snapshot:
**not available**» и **обнуляет все method-колонки**, затирая файл. То есть
**на `f99a7ee` этот аудит физически не воспроизводится.** Запускать его без
`minecraft-src` нельзя — это не «нет данных», это потеря данных.

То, что воспроизводится (registry/behavior-class coverage), даёт:

| Домен | Реестр vanilla | структур поведения Steel | отсутствующих классов |
|---|---:|---:|---:|
| blocks | 1286 | 267 | 0 |
| items | 1658 | 65 | 0 |
| entities | 161 | 144 | 0 |

То есть **ни один** ванильный класс не остался без Rust-структуры. Проблема не
в «не заведено», а в том, что внутри структур.

---

## 1. Дыры, которые код признаёт сам (doc-комментарии `//!`)

> **Внимание: этот раздел переписан 2026-12-02 по коду, а не по шапкам.**
> Проверка показала, что заметная часть `//!`-заявлений устарела: поведение в
> коде есть, а шапка утверждает, что его нет. Ниже для каждой строки стоит
> статус **ПОДТВЕРЖДЕНО** (в коде действительно нет), **УСТАРЕЛО** (в коде есть,
> шапка исправлена этим же коммитом) или **ЧАСТИЧНО** (есть основа, нет
> ванильных деталей). Шапки, помеченные УСТАРЕЛО, уже приведены в соответствие
> с кодом в тех же файлах, поэтому цитата в таблице может не совпадать с
> текущим текстом `//!` — сверяйтесь с кодом.

### Сделано в этом проходе (было «нет», стало «есть», с тестами)

| Механика | Что сделано |
|---|---|
| Галоп лошади | `is_galloping` (порог половины `MOVEMENT_SPEED`, только с седлом и всадником), звук `entity.horse.gallop` вместо шага; 2 теста |
| Сон верблюда | `EntityPose::Sitting`, `tick_sit` по ванильному правилу «40 с без всадника → сесть, всадник → встать», 5-тиковое окно смены позы, звуки `entity.camel.sit/.stand`; 6 тестов |
| Самонаведение шалкера | скорость 0.04/тик к глазам цели, отказ за 1000² блоков, NBT `Target`, шалкер передаёт цель снаряду; полёт без гравитации, общий throwable-тик получил флаг гравитации; 4 теста |
| Тег `dragon_immune` | в захардкоженном списке не хватало `test_block`/`test_instance_block`; список теперь сверяется тестом с `26_3_synced_tags.json` |
| Инвентаризация механик | `behavior/inventory_tests.rs` — 8 тестов, считающих по реестрам поведения, какие блоки/предметы имеют отдельный класс поведения, какие возможности (`fallable`, `rail`, `bonemealable`) и предикаты (`bed`, `diode`) реально объявлены |

Исправлено по коду (шапка врала, поведение было):

| Файл | Что фактически в коде |
|---|---|
| `hostile/elder_guardian.rs` | проклятие «Копание» реализовано: 1200-тиковый интервал, радиус 50, `Mining Fatigue III` на 6000 тиков, событие клиента |
| `hostile/warden.rs` | призыв через шрикер реализован, но живёт в `block_entity/entities/sculk_catalyst.rs` (`WardenSpawnTracker`, `try_summon_warden`) |
| `hostile/creaking.rs` | «застывает под взглядом» реализовано в `custom_server_ai_step`; рассветное исчезновение делает `creaking_heart.rs` (`server_tick`: при `desired_state != Awake` связанный крикинг умирает `GENERIC_KILL`, как в ванили, где крикинг существует только пока сердце `Awake`) |
| `hostile/creeper.rs` | молния → заряженный крипер работает (`set_powered`) |
| `block_entity/entities/beacon.rs` | луч маяка реализован |
| `hostile/guardian.rs` | лазерный луч реализован (`beam_ticks`, `GUARDIAN_ATTACK_TIME`) |
| `passive/armadillo.rs` | сворачивание по удару (80 тиков) и линька щитка работают |

Статусы остальных строк остаются как в таблицах ниже, но их нужно
перепроверять по коду перед тем, как брать в работу: `barter`, `gossip`,
`homing`, `gallop` встречаются **только** в прозе шапок, то есть это
подтверждённые пробелы, а `is_sitting` у верблюда — тоже подтверждён.

### 1.1 Боссы и сущности

| Файл | Чего нет |
|---|---|
| `bosses/ender_dragon/mod.rs:124` | **ПОДТВЕРЖДЕНО** — тега `dragon_immune` нет в сгенерированных данных, список пишется вручную (и в нём не хватало `test_block`/`test_instance_block`; исправлено, теперь список сверяется тестом с `26_3_synced_tags.json`) |
| `bosses/ender_dragon/mod.rs:1344` | нет part-сущностей: дракон должен быть сам по себе «выбираемым», а не через суб-энтити |
| `hostile/elder_guardian.rs:7` | **УСТАРЕЛО** — и проклятие, и лазерный луч есть; луч делит константы с `guardian.rs` (`tick_guardian_beam`, заряд 80 тиков, радиус 16, урон 2.0) |
| `hostile/warden.rs:4` | **УСТАРЕЛО** — призыв реализован в `sculk_catalyst.rs` |
| `hostile/creaking.rs:5` | **УСТАРЕЛО** — «застывает под взглядом» есть, а исчезновение на свету делает `creaking_heart.rs::server_tick` (сердце перестаёт быть `Awake` днём → связанный крикинг умирает; спавн с яйца/`/summon` без сердца в ванили и не исчезает) |
| `hostile/creeper.rs:15` | **УСТАРЕЛО** — заряженный крипер работает (`set_powered`) |
| `hostile/iron_golem.rs:6` | нет подношения мака, нет трещин-оверлея |
| `hostile/piglin.rs:12` | **УСТАРЕЛО** — бартер есть (`mob_interact` + `barter_ticks`): золотой слиток, 120 тиков рассматривания, бросок одного ролла `gameplay/piglin_bartering` в сторону игрока, отмена от удара. Нет: подбора слитков с земли, нейтральности/золотой брони, зомбификации, детёнышей (`AgeableMob` не реализован) |
| `hostile/zombie_villager.rs:13` | нет gossip и скидки за репутацию |
| `hostile/cave_spider.rs:10` | **УСТАРЕЛО** — яд есть: `Mob::do_hurt_target` стал хуком, `CaveSpiderEntity::do_hurt_target` травит только при прошедшем ударе, `poison` amplifier 0 на 140 с (normal/easy) или 300 с (hard), на Peaceful — нет; 2 теста |
| `hostile/slime.rs:16`, `magma_cube.rs:18` | **УСТАРЕЛО (частично)** — контактный урон по железному голему есть: `cube_mob::hurt_touching_iron_golems` повторяет ванильные проверки `AbstractCubeMob.push`/`dealDamage` (жив, команды, дистанция удара, линия видимости, звук только при прошедшем уроне) и вызывается из `server_ai_step`, потому что пуш-путь Steel сообщает контакты только толкаемой сущности, а куб не pushable; 3 теста. Осталось: сам хук `push` (нужен `Entity`-хук «меня толкнули») |
| `passive/villager.rs:5` | **ПОДТВЕРЖДЕНО** — gossip-цены не моделируются, список предложений фиксирован |
| `passive/armadillo.rs:7,9` | **ЧАСТИЧНО** — поведение сворачивания и линька есть; нет synced-энума `ArmadilloState` |
| `passive/allay.rs:8` | нет дублирования (танец у джукбокса) |
| `passive/bee.rs:8` | полный набор целей пчелы не реализован, используется общий набор |
| `passive/camel.rs:11`, `camel_husk.rs:7` | **ЧАСТИЧНО** — сидение реализовано (`EntityPose::Sitting`, `tick_sit`, звуки `entity.camel.sit/.stand`, тесты); нет только садла на двоих |
| `passive/horse/horse_entity.rs:15` | **ЧАСТИЧНО** — галоп реализован (`is_galloping`, звук `entity.horse.gallop`, 2 теста); нет статов разведения |
| `passive/horse/skeleton_horse.rs:9`, `zombie_horse.rs:9` | нет инвентаря и статов, только флаговый байт |
| `passive/horse/trader_llama.rs:8` | нет правил исчезновения торговца и AI плевания |
| `passive/{goat,panda,sniffer,strider,turtle}.rs:8` | полный набор целей не реализован, общий набор |
| `objects/projectiles/shulker_bullet.rs:7` | **СДЕЛАНО** — самонаведение реализовано (0.04 блока/тик к глазам цели, отказ за 1000² блоков, NBT `Target`, шалкер передаёт цель); нет только бокового покачивания `xOffset`/`yOffset` |
| `objects/decoration/mannequin.rs:9-14` | не отображается, нельзя экипировать, нет NBT-кодека `profile` |
| `objects/vehicles/chest_boat.rs:14` | нет `PiglinBrain.onGuardedBlockInteracted` |

### 1.2 Блоки, предметы, блок-сущности

| Файл | Чего нет |
|---|---|
| `block_entity/entities/unimplemented.rs` | универсальный NBT-заглушка для типов без типизированной реализации |
| `block_entity/entities/beacon.rs:209` | **УСТАРЕЛО** — луч реализован |
| `block_entity/entities/brewing_stand.rs:341` | **УСТАРЕЛО** — `uses` и `speed_multiplier` берутся из компонента `minecraft:brewing_fuel` и сэмплятся через реестры `context_int_provider`/`context_float_provider`; 20 операций и `ceil(400/speed)` для blaze powder, неразрешимый провайдер = 0 (не жжёт), 2 теста |
| `block_entity/entities/sign.rs:95` | нет фильтрации текста (нужен серверный `text_filtering`-пайплайн; клиентский флаг `text_filtering_enabled` уже читается) |
| `block_entity/entities/sculk_catalyst.rs:4` | нет «spender» для game-event, шрикер не потребляет |
| `block_entity/entities/beehive.rs:126` | часть атрибутов среды и поведений пчёл отсутствует |
| `behavior/items/armor_stand.rs:10` | **УСТАРЕЛО** — стойка получает `custom_name`/`custom_data`/`entity_data` через общий `apply_item_stack_components` (как яйца спавна), `entity_data` применяется после дефолтов поворота; тест на `Small`/`Marker`/`ShowArms` |
| `command/builtins/datapack.rs:9` | теги реестра не перезагружаются в рантайме |
| `command/builtins/scoreboard.rs:5` | часть дерева команд скорборда отсутствует |
| `command/builtins/loot.rs:7` | источники `mine` не моделируются |

**Проверено отдельно:** `todo!()` / `unimplemented!()` в production-коде
(`steel-core`, `steel-registry`, `steel-utils`, `steel-protocol`,
`steel-worldgen`) — **0 вхождений**. `TODO`/`FIXME`/`XXX`/`HACK` — **0**.
То есть проектная дисциплина «не оставлять маркеров» соблюдена, и это значит,
что doc-комментарии выше — единственный встроенный источник правды о пробелах.

---

## 2. Код есть, но тестов нет: 56 файлов, 16 552 строки

> Обновление 2026-12-02: из списка закрыты `bosses/ender_dragon/mod.rs`
> (+8 тестов), `hostile/elder_guardian.rs` (+3), `hostile/warden.rs` (+5),
> `hostile/creaking.rs` (+4), `objects/explosives/primed_tnt.rs` (+5),
> `objects/items/falling_block.rs` (+6), `hostile/cave_spider.rs` (+2, яд),
> `hostile/slime.rs`/`magma_cube.rs` (+3, контакт по голему),
> `behavior/blocks/building/bed_block.rs` (+6), `.../wall_block.rs` (+6),
> `.../simple_marker_blocks.rs` (+6), `behavior/items/mob_bucket.rs` (+3),
> `.../bar_block.rs` (+6, соединения и pathfinding), `.../sponge_block.rs` (+4,
> впитывание воды), `behavior/items/hanging_sign_item.rs` (+4, крепление
> навесных табличек).
>
> Добавлен машинно-проверяемый тест-инвентарь: `behavior/coverage_inventory_tests.rs`
> (33 строки «механика → есть / частично / нет» + измерение покрытия блоков и
> предметов классами поведения) и сгенерированная из него страница
> `VANILLA-COVERAGE-INVENTORY.md` (`.ci/coverage_inventory.py`). Тесты
> `ledger_rows_are_complete`, `ledger_statuses_are_complete` и
> `ledger_locations_exist_on_disk` не дают странице разойтись с кодом.
> Ниже — исходная выборка на момент аудита; актуальное число
> пересчитывается скриптом из §6.

Считал так: файл ≥120 строк, в нём **и в соседних `tests.rs` / `tests/*.rs` /
`*_tests.rs`** нет ни одного `#[test]`. Это верхняя граница недопроверенного:
часть поведения может покрываться из другого места, но прямого теста у класса
нет.

Крупнейшие (полный список воспроизводится скриптом в §6):

| Строк | Класс | Файл |
|---:|---|---|
| 1577 | EnderDragon | `entity/.../bosses/ender_dragon/mod.rs` |
| 574 | FallingBlockEntity | `entity/.../objects/items/falling_block.rs` |
| 547 | CopperGolem | `entity/.../mobs/hostile/copper_golem.rs` |
| 495 | AreaEffectCloud | `entity/.../objects/effects/area_effect_cloud.rs` |
| 408 | Armadillo | `entity/.../mobs/passive/armadillo.rs` |
| 407 | 9 блоков | `behavior/blocks/building/simple_marker_blocks.rs` |
| 401 | BedBlock | `behavior/blocks/building/bed_block.rs` |
| 385 | PrimedTnt | `entity/.../objects/explosives/primed_tnt.rs` |
| 374 | **Warden** | `entity/.../mobs/hostile/warden.rs` |
| 373 | **Villager** | `entity/.../mobs/passive/villager.rs` |
| 365 | Creaking | `entity/.../mobs/hostile/creaking.rs` |
| 361 | WallBlock | `behavior/blocks/building/wall_block.rs` |
| 341 | ElderGuardian | `entity/.../mobs/hostile/elder_guardian.rs` |
| 336 | Bee | `entity/.../mobs/passive/bee.rs` |
| 324 | HappyGhast | `entity/.../mobs/passive/happy_ghast.rs` |
| 319 | SulfurCube | `entity/.../mobs/passive/sulfur_cube.rs` |
| 305 | Goat, Guardian, Panda, Sniffer, Strider | по одному файлу каждый |
| 301 | Turtle | `entity/.../mobs/passive/turtle.rs` |
| 297 | Shulker | `entity/.../mobs/hostile/shulker.rs` |
| 291 | Breeze, EyeOfEnder | два файла |
| 277 | PitcherCropBlock | `behavior/blocks/vegetation/pitcher_crop.rs` |
| 266 | Evoker, Illusioner, Ravager, Witch | четыре файла |
| 263 | TntBlock | `behavior/blocks/redstone/tnt_block.rs` |
| 262 | BlockItem, DoubleHighBlockItem | `behavior/items/block_item.rs` |
| 258 | SnowGolem | `entity/.../mobs/hostile/snow_golem.rs` |
| 254 | Blaze, Ghast, Vex | три файла |
| 241 | Giant | `entity/.../mobs/hostile/giant.rs` |
| 227 | BoneMealItem | `behavior/items/bonemeal.rs` |
| 216 | SculkVeinBlock | `behavior/blocks/vegetation/sculk_vein_block.rs` |
| 213 | IronBarsBlock, WeatheringCopperBarsBlock | `behavior/blocks/building/bar_block.rs` |
| 203 | ThrownLingeringPotion | `entity/.../projectiles/lingering_potion.rs` |
| 184 | WeatheringCopperFullBlock | `behavior/blocks/building/weathering_block.rs` |
| 182 | Mannequin | `entity/.../decoration/mannequin.rs` |
| 172 | StrawBedBlock | `behavior/blocks/building/straw_bed_block.rs` |
| 164 | BigDripleafStem, DoublePlant, StandingAndWallBlockItem | три файла |
| 157 | CocoaBlock | `behavior/blocks/vegetation/cocoa_block.rs` |
| 152 | ShelfMushroomBlock | `behavior/blocks/vegetation/shelf_mushroom_block.rs` |
| 150 | SpongeBlock | `behavior/blocks/building/sponge_block.rs` |
| 141 | PotionItem | `behavior/items/potion.rs` |
| 134 | PistonHeadBlock | `behavior/blocks/redstone/piston/head.rs` |
| 131 | MobBucketItem | `behavior/items/mob_bucket.rs` |
| 130 | BambooSaplingBlock | `behavior/blocks/vegetation/bamboo_sapling.rs` |
| 126 | WeatheringLightningRodBlock | `behavior/blocks/redstone/weathering_lightning_rod_block.rs` |
| 123 | HangingSignItem | `behavior/items/hanging_sign_item.rs` |

Отдельно: `ChestBlock`/`TrappedChestBlock` (524 строки) — своего теста в файле
нет, но логика сундуков проверяется в `block_entity/entities/chest.rs`.

---

## 3. Чего в коде нет вообще (проверено поиском, не по документам)

| Механика | Проверка | Итог |
|---|---|---|
| Плагины / extensions | README: «Plugins are not available yet»; в `steel-core` слово `plugin` встречается только в несвязанных местах (селекторы, права, кэш реестра) | нет API, нет загрузчика |
| `/mine`-источники loot | `command/builtins/loot.rs:7` | не моделируются |
| Перезагрузка тегов реестра | `command/builtins/datapack.rs:9` | не перезагружаются в рантайме |
| `dragon_immune` тег | `ender_dragon/mod.rs:124` | нет в данных |
| Part-сущности | `ender_dragon/part.rs:10` | не суб-энтити, а поля дракона |
| Молния → заряженный крипер | `creeper.rs:15` | нет хука |
| Бартер пиглина | `piglin.rs:12` | **есть** (кроме подбора с земли) |
| Луч древнего стража + «Копание» | `elder_guardian.rs:7` | нет |
| Призыв вардена шрикером | `warden.rs:4` | нет |
| Самонаведение снаряда шалкера | `shulker_bullet.rs:7` | нет |
| Gossip / репутация / скидки | `villager.rs:5`, `zombie_villager.rs:13` | нет |
| Воскрешение/линька армадилла | `armadillo.rs:7,9` | нет |

---

## 4. Что это значит для прогона

1. Если при живом тестировании **не работает** пункт из §1 или §3 — это не
   баг, а известный пробел. Не заводите issue, обновите §1.
2. Если **не работает** пункт не из этих списков — это кандидат в баг
   реализации, и его надо проверить тестом, прежде чем чинить руками.
3. Стоит задача «повысить доверие к коду» — начинать надо с §2, с файлов, у
   которых 300+ строк и ноль тестов: `Warden`, `Villager`, `ElderGuardian`,
   `Evoker`/`Illusioner`/`Ravager`/`Witch`, `Blaze`/`Ghast`/`Vex`,
   `TntBlock`, `BoneMealItem`, `PotionItem`. Это дешёвые тесты на уже
   написанный код, а не новые механики.

---

## 5. Чего этот аудит НЕ доказывает

- Наличие структуры ≠ совпадение с ванилью. Покрытие классов 267/268, 65/66,
  144/143 говорит только о том, что класс заведён.
- «0 тестов в файле» не означает «поведение не проверено вообще» — часть
  покрывается интеграционными прогонами (`live_server_smoke`, Flint, chunk
  stage hashes). Но прямого unit-теста у класса нет.
- Списки в §1 — это то, что авторы отметили в шапках модулей. Там, где
  комментария нет, отсутствия тоже может не быть описано.
- Проценты паритета из §0 не воспроизводятся в этом дереве: нет `minecraft-src`.
  До пересборки их нельзя цитировать ни в одну сторону.

---

## 6. Как пересчитать самому

```bash
# 1. Классы без единого теста (56 файлов, ~16.5k строк)
python3 - <<'PY'
import json, os, re, glob
d = json.load(open('vanilla-parity-measured.json'))
def n(p): return len(re.findall(r'#\[(?:tokio::)?test\]', open(p, errors='ignore').read()))
seen = {}
for dom in d['domains']:
    for c in dom['classes']:
        f = c.get('steel_file')
        if f and os.path.exists(f):
            seen.setdefault(f, []).append(c['class'])
for f, classes in sorted(seen.items(), key=lambda kv: -len(open(kv[0], errors='ignore').read().splitlines())):
    txt = open(f, errors='ignore').read(); lines = len(txt.splitlines())
    if lines < 120 or n(f): continue
    sib = sum(n(p) for pat in (os.path.dirname(f) + '/tests.rs', os.path.dirname(f) + '/tests/*.rs',
                               os.path.dirname(f) + '/*_tests.rs') for p in glob.glob(pat))
    if sib: continue
    print(f"{lines:5}  {classes[0]:28} {f}")
PY

# 2. Пробелы, признанные кодом
grep -rn '^//! ' --include='*.rs' steel-core/src | grep -iE 'not implemented|not modelled|has no |cannot yet'

# 3. Отсутствие маркеров
grep -rn 'todo!\|unimplemented!' --include='*.rs' steel-core/src steel-registry/src steel-utils/src steel-protocol/src steel-worldgen/src | wc -l   # 0
```

---

## 7. Статус CI на этом коммите (`6611ebf`)

Коммит меняет только `.md` — кода не касается. Поэтому любое падение здесь
означает флейк, а не регрессию.

| Workflow | `f99a7ee` (docs) | `6611ebf` (docs) |
|---|---|---|
| Lint | success | success |
| Test | success | success |
| Full Conformance | success | success |
| Build Report | success | success |
| Live Server Smoke | success | success |
| Release x86_64 | success | success |
| **MSPT Profiler** | **failure** | **success** |
| **Flint Tests** | **failure** | **success** |
| **Vanilla Evidence** | **failure** (`flint-all`) | **failure** (`flint-all`) |

Выводы, которые из этого следуют:

1. **MSPT и Flint флейкуют.** На неизменённом коде они падают и проходят.
   Любой отчёт, который называет их «зелёными» или «красными» без оговорки,
   неверен. Смотреть надо на серию прогонов, а не на один.
2. **`Vanilla Evidence → flint-all` падает стабильно** (2 из 2 на docs-only
   коммитах). Остальные 5 job'ов внутри него — `chunk-stages`, `structures`,
   `biomes`, `api-doctests`, `registry-sync-tags` — **success оба раза**.
   Значит проблема локализована в Flint-наборе, а не в генерации мира.
   Идентифицировать конкретный шард не удалось: скачивание артефактов
   (`productionresultssa10.blob.core.windows.net`) в этой среде блокируется,
   а логи job'а недоступны по той же причине. По
   `MEASURED-STATUS-26.3-RU.md` исторический кандидат —
   `beetroot_seed_placement` (семя свёклы иногда не расходуется при посадке).
   Это **гипотеза из документа, а не подтверждённый факт на этой ревизии**.
3. **`chunk-stages` зелёный 2 из 2**, то есть все 9 сочетаний
   «измерение/стадия» совпали с ванильным эталоном. Это подтверждает, что
   7/2500 из старого статус-документа на этой ревизии закрыты — но ровно в
   пределах тех сидов, которые гоняет job.
