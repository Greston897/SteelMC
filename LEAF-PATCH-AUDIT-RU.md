# Реестр сверки патчей Leaf

Источник: `Winds-Studio/Leaf`, commit `dde98e918ab9338fde5c14467c7e0522e4bd9dae`, каталог `leaf-server/minecraft-patches/features`. Включены все файлы этого каталога, в том числе не относящиеся к оптимизации: наличие в таблице не означает применимость. Названия ниже — оригинальные имена файлов.

**Ожидает анализа** означает, что содержимое ещё не проверено; нельзя считать такие патчи перенесёнными или неприменимыми. «Частично» не означает полный перенос. Различия Java/Rust, побочные эффекты, требования лицензии и тесты проверяются отдельно.

## Что вообще переносимо из Java-ядер в Rust

Разбор 314 патчей Leaf (`Winds-Studio/Leaf`, `dde98e9`, каталог
`leaf-server/minecraft-patches/features`, лицензия совпадает с нашей:
AGPL-3.0) даёт три класса находок.

**1. Патчи, которых в Rust не существует.** Большая часть «оптимизаций»
Paper-семейства борется с ценой JVM: бокс `Integer`/`Long` в map, аллокация
`ArrayList`/`Optional` на горячем пути, виртуальные вызовы `isEmpty()`,
`HashMap` вместо primitive-specialized `Long2ObjectOpenHashMap`, `Stream`
вместо цикла. В Rust `Vec`/`SmallVec` лежит инлайн, `Option<f32>` — значение,
`BlockPos`/`DVec3` — `Copy`, хеш-таблицы без бокса. Переносить нечего: код уже
находится в том состоянии, к которому Java-патч только стремится. Примеры:
#0268 (сравнение с пустым списком по ссылке), #0101 (сравнение `Vec3`
по ссылке), #0167/#0202 (убрать итераторы/`ArrayList`), #0196 (fastutil map).

**2. Патчи, которые у нас уже сделаны в другой форме.** Их надо искать не по
названию, а по эффекту. #0247 (кэш списка коллизий) — у нас thread-local
`CollisionScratch` в `entity_move.rs`; #0296 (активация сущностей) — атомарные
EAR/DAB флаги вместо копирования списка сущностей; #0249 (пустые эффекты) —
уже ранний возврат; #0073 (VarInt) — быстрые пути 1–3 байта в
`steel-utils/src/codec/variable_integer.rs`.

**3. Патчи, которые меняют механику, и потому отклонены.** #0269 (фильтр
motion-пакетов по типу сущности), #0146 (выброс move-пакетов с нулевой
дельтой), #0262 (интервал обновления целей), #0198 (тик предметов только в
руке). Это не оптимизация обхода, а другое наблюдаемое поведение; в
vanilla-совместимом профиле такие вещи либо не включаются, либо выносятся в
явную настройку владельца сервера.

Отдельно: #0151/#0070 (FMA и порог «незначительного» движения) меняют
округление и пограничные игровые решения, поэтому остаются отложенными,
пока не появится измеренная необходимость.

## Обновление: стабилизация пиков и параллельный тик (ветка `arena/9700f1c1-steelmc`)

Измерения на одном и том же профиле до и после показывают, что «средний MSPT»
и «спайки» — разные задачи. Стабилизатор ниже не откладывает работу на потом
(отложенный путь уже есть в `server/tick_overload.rs` и требование «нулевых
задержек» он не выполняет), а меняет то, **в каком тике** работа выполняется и
устраняет случаи, где работа делалась зря.

| Что сделано | Эффект | Ссылка на Leaf |
|---|---|---|
| `MeleeAttackGoal::can_use` больше не выбрасывает найденный A*-путь: `start` его забирает | Убирает повторный поиск; моб идёт в тот же тик, а не стоит | 0294 (`shouldRecomputePath`) — родственная идея, реализация своя |
| Проверка «уже в радиусе удара» перед A* | Ближний бой стоит сравнение AABB вместо поиска | — |
| Фазовый сдвиг кулдауна `can_use` и интервала сканирования цели по UUID моба | Средний расход тот же, но пачка мобов перестаёт искать путь в одном тике | 0011/0012 (перенос random-тиков), 0262 — но у нас **не** меняется частота |
| `PathTypeCache` стал lock-free (атомарные слоты с поколением), `WalkNodeEvaluator` — пул | Снят глобальный мьютекс, сериализовавший **любые** два A* в мире | 0174 (параллельный тик миров) — предусловие для параллельного тика сущностей |
| `Goal::start_reach` + `MobBase::goal_start_reach` | Запрос кандидатов для `AvoidEntityGoal` сужается до реальной дистанции реакции | 0013 (родственная идея, другой механизм) |

Отдельно зафиксировано: `tick_spikes` в отчёте MSPT для Crowd/RandomTicks —
это 2 первых тика после старта мира (`uptime_s=0.2`), то есть одноразовая
инициализация, а не установившийся режим. Реальный установившийся спайк —
`chunk.broadcast_changes` (Block-light: 17/80 тиков выше 2x среднего, max
13.1 ms при p50 1.2 ms): один тик публикует и кодирует много чанков сразу.
Это следующий кандидат, и он требует бюджетирования публикации без откладывания
изменений блоков (свет обязан уходить в том же тике).

| № | Патч | Результат |
|---:|---|---|
| 0001 | `0001-Purpur-Server-Minecraft-Changes.patch` | Ожидает анализа. |
| 0002 | `0002-Rebrand.patch` | Ожидает анализа. |
| 0003 | `0003-Gale-configuration.patch` | Ожидает анализа. |
| 0004 | `0004-Leaf-config.patch` | Ожидает анализа. |
| 0005 | `0005-Leaf-Commands.patch` | Ожидает анализа. |
| 0006 | `0006-Configurable-vanilla-profiler.patch` | Ожидает анализа. |
| 0007 | `0007-Faster-floating-point-positive-modulo.patch` | Ожидает анализа. |
| 0008 | `0008-Simpler-ShapelessRecipe-comparison-for-vanilla.patch` | Ожидает анализа. |
| 0009 | `0009-Reduce-projectile-chunk-loading.patch` | Ожидает анализа. |
| 0010 | `0010-Predict-Halloween.patch` | Ожидает анализа. |
| 0011 | `0011-Move-random-tick-random.patch` | Ожидает анализа. |
| 0012 | `0012-Optimize-random-calls-in-chunk-ticking.patch` | Ожидает анализа. |
| 0013 | `0013-Check-targeting-range-before-getting-visibility.patch` | **Перенесено** (`3bb0abb`). Проверен контракт: `get_visibility_percent` умножает только на множители из `(0.0, 1.0]`, поэтому `visibility <= 1.0`, а `visibility_distance = max(range * visibility, 2.0) <= max(range, 2.0)`. Любая цель дальше этой верхней границы отваливается при любой реализации, значит ранний отказ эквивалентен. Реализация именно такая (а не «проверка по 10», как в Leaf), плюс тест на граничные случаи. |
| 0014 | `0014-Make-EntityCollisionContext-a-live-representation.patch` | Ожидает анализа. |
| 0015 | `0015-Remove-lambda-from-ticking-guard.patch` | Ожидает анализа. |
| 0016 | `0016-SIMD-support.patch` | Ожидает анализа. |
| 0017 | `0017-Make-book-writing-configurable.patch` | Ожидает анализа. |
| 0018 | `0018-Reduce-in-wall-checks.patch` | Ожидает анализа. |
| 0019 | `0019-Make-chat-order-verification-configurable.patch` | Ожидает анализа. |
| 0020 | `0020-Make-ender-dragon-respawn-attempt-after-placing-end-.patch` | Ожидает анализа. |
| 0021 | `0021-Make-saving-fireworks-configurable.patch` | Ожидает анализа. |
| 0022 | `0022-Reduce-villager-item-re-pickup.patch` | Ожидает анализа. |
| 0023 | `0023-Variable-entity-wake-up-duration.patch` | Ожидает анализа. |
| 0024 | `0024-Do-not-process-chat-commands-before-player-has-joine.patch` | Ожидает анализа. |
| 0025 | `0025-Do-not-log-invalid-statistics.patch` | Ожидает анализа. |
| 0026 | `0026-Do-not-log-empty-message-warnings.patch` | Ожидает анализа. |
| 0027 | `0027-Do-not-log-ignored-advancements.patch` | Ожидает анализа. |
| 0028 | `0028-Do-not-log-setBlock-in-far-chunks.patch` | Ожидает анализа. |
| 0029 | `0029-Do-not-log-unrecognized-recipes.patch` | Ожидает анализа. |
| 0030 | `0030-Do-not-log-expired-message-warnings.patch` | Ожидает анализа. |
| 0031 | `0031-Do-not-log-Not-Secure-marker.patch` | Ожидает анализа. |
| 0032 | `0032-Do-not-log-disconnections-with-null-id.patch` | Ожидает анализа. |
| 0033 | `0033-Do-not-log-run-as-root-warning.patch` | Ожидает анализа. |
| 0034 | `0034-Do-not-log-offline-mode-warning.patch` | Ожидает анализа. |
| 0035 | `0035-Do-not-log-invalid-flatten-text-component-parse.patch` | Ожидает анализа. |
| 0036 | `0036-Fix-outdated-server-showing-in-ping-before-server-fu.patch` | Ожидает анализа. |
| 0037 | `0037-Fix-MC-238526.patch` | Ожидает анализа. |
| 0038 | `0038-Fix-MC-121706.patch` | Ожидает анализа. |
| 0039 | `0039-Make-logging-login-locations-configurable.patch` | Ожидает анализа. |
| 0040 | `0040-Reduce-array-allocations.patch` | Ожидает анализа. |
| 0041 | `0041-Optimize-sun-burn-tick.patch` | Частично: Steel вычисляет `eye_pos` один раз на вызов и имеет ранние проверки; межтиковый кеш требует проверки изменения высоты глаз и позы. |
| 0042 | `0042-Reduce-lambda-and-Optional-allocation-in-EntityBased.patch` | Исследован diff: Leaf избегает Java `Optional.map` и повторной упаковки при взрыве; Rust `Option<f32>` хранится как значение, Java-аллокация не переносится напрямую. Проверка остальных путей взрыва и измерение ещё нужны. |
| 0043 | `0043-Replace-throttle-tracker-map-with-optimized-collecti.patch` | Исследован diff: замена Java map адресов на primitive-long map для connection throttle; Rust не использует Java boxing. Наличие и реализация соответствующего throttling требуют отдельной проверки. |
| 0044 | `0044-Cache-ShapePairKey-hash.patch` | Исследован diff: Leaf кэширует identity hash пары форм; необходимо отдельно проверить устройство кэша форм Steel и профиль, прямого переноса Java key нет. |
| 0045 | `0045-Replace-division-by-multiplication-in-CubePointRange.patch` | Исследован diff: предварительно вычисленный обратный делитель для координат формы. Умножение может отличаться от деления округлением; отложено до проверки представления форм и точной эквивалентности. |
| 0046 | `0046-Replace-parts-by-size-in-CubePointRange.patch` | Ожидает анализа. |
| 0047 | `0047-Check-frozen-ticks-before-landing-block.patch` | Уже есть ранняя проверка `ticks_frozen` до чтения блока; `living_entity.rs::try_add_frost`. |
| 0048 | `0048-Update-boss-bar-within-tick.patch` | Ожидает анализа. |
| 0049 | `0049-Cache-world-generator-sea-level.patch` | Похожая стоимость отсутствует: `WorldGenContext::sea_level` возвращает сохранённое поле; сверить остальные генераторы отдельно. |
| 0050 | `0050-Skip-secondary-POI-sensor-if-absent.patch` | Исследован diff: пустой secondary POI у профессии пропускает поиск сенсора. Наличие и реализацию этого сенсора в Steel ещё нужно проверить. |
| 0051 | `0051-Skip-entity-move-if-movement-is-zero.patch` | Частичный аналог: нулевая дельта обрабатывается в `physics/entity_move.rs`; полный быстрый путь Entity имеет свои проверки состояния. |
| 0052 | `0052-Store-mob-counts-in-an-array.patch` | Ожидает анализа. |
| 0053 | `0053-Use-linked-map-for-entity-trackers.patch` | Исследован diff: Java linked primitive map ускоряет обход trackers; в Rust другая структура и сложность итерации, нужна проверка конкретного менеджера и замеры. |
| 0054 | `0054-Optimize-sheep-offspring-color.patch` | Исследован diff: таблица смешивания шерсти и fallback к рецептам. Steel ищет рецепт через реестр (`sheep/mod.rs`), включая изменяемые рецепты; подмена таблицей без проверки приоритета datapack изменит результат, отложено. |
| 0055 | `0055-Hide-flames-on-entities-with-fire-resistance.patch` | Ожидает анализа. |
| 0056 | `0056-Skip-cloning-advancement-criteria.patch` | Ожидает анализа. |
| 0057 | `0057-Reduce-block-destruction-packet-allocations.patch` | Ожидает анализа. |
| 0058 | `0058-Spread-out-sending-all-player-info.patch` | Ожидает анализа. |
| 0059 | `0059-Skip-PlayerCommandSendEvent-if-there-are-no-listener.patch` | Ожидает анализа. |
| 0060 | `0060-Send-multiple-keep-alive-packets.patch` | Ожидает анализа. |
| 0061 | `0061-Make-slow-login-timeout-configurable.patch` | Ожидает анализа. |
| 0062 | `0062-Don-t-load-chunks-to-spawn-phantoms.patch` | Ожидает анализа. |
| 0063 | `0063-Broadcast-crit-animations-as-the-entity-being-critte.patch` | Ожидает анализа. |
| 0064 | `0064-Prevent-entities-random-strolling-into-non-ticking-c.patch` | Ожидает анализа. |
| 0065 | `0065-Global-EULA-file.patch` | Ожидает анализа. |
| 0066 | `0066-5-second-TPS-average.patch` | Ожидает анализа. |
| 0067 | `0067-Measure-last-tick-time.patch` | Ожидает анализа. |
| 0068 | `0068-Increase-time-statistics-in-intervals.patch` | Ожидает анализа. |
| 0069 | `0069-For-collision-check-has-physics-before-same-vehicle.patch` | Ожидает анализа. |
| 0070 | `0070-Skip-negligible-planar-movement-multiplication.patch` | Leaf использует порог 1e-6; аналог отменён в Steel, поскольку менял малые ненулевые скорости и пропускал переопределяемый метод. Производительный эффект не доказан. |
| 0071 | `0071-Optimize-matching-item-checks.patch` | На рассмотрении: сравнение компонентов в Steel может не быть рефлексивным для всех значений; shortcut по адресу требует отдельной проверки. |
| 0072 | `0072-Pre-compute-VarLong-sizes.patch` | Ожидает анализа. |
| 0073 | `0073-Optimize-VarInt-write-and-VarLong-write.patch` | Аналог уже есть в `steel-utils/src/codec/variable_integer.rs`: быстрые пути 1–3 байта и упаковка VarInt/VarLong; дополнительные сравнительные тесты/замеры ещё нужны. |
| 0074 | `0074-Reduce-RandomSource-instances.patch` | Ожидает анализа. |
| 0075 | `0075-Initialize-line-of-sight-cache-with-low-capacity.patch` | Другой контейнер: `FxHashMap` создаётся пустым без выделения; фиксированная стартовая ёмкость Leaf не нужна до первой записи. |
| 0076 | `0076-Reduce-line-of-sight-updates-and-cache-lookups.patch` | Перенесён принцип одной таблицы видимости (`23aea27`), сброс по-прежнему каждый тик; увеличенный срок кеша Leaf не включён из-за изменения видимости. |
| 0077 | `0077-Pufferfish-Optimize-mob-spawning.patch` | Ожидает анализа. |
| 0078 | `0078-Pufferfish-Dynamic-Activation-of-Brain.patch` | **Проверено по конфигу.** Важнейший факт: в Leaf `perf.dab.enabled = false` и `perf.optimize-entity-activation.enabled = false` (`@Experimental`) — по умолчанию DAB/активация **выключены**. У нас EAR/DAB включены и настроены агрессивнее ванилы: животные 12 блоков, монстры 16, рейдеры 28, misc 10, спящие тикают раз в 40 тиков. То есть «мобы в далёких чанках не грузятся» уже реализовано — и строже, чем в Leaf. Дефолты Leaf: `start-distance=12`, `max-tick-freq=20`, `activation-dist-mod=8`, чёрный список (villager, axolotl, hoglin, zombified_piglin, goat) — у нас аналог шире. |
| 0079 | `0079-Fix-Pufferfish-and-Purpur-patches.patch` | Ожидает анализа. |
| 0080 | `0080-Purpur-Configurable-server-mod-name.patch` | Ожидает анализа. |
| 0081 | `0081-Configurable-server-GUI-name.patch` | Ожидает анализа. |
| 0082 | `0082-Configurable-vanilla-username-check.patch` | Ожидает анализа. |
| 0083 | `0083-Remove-Spigot-check-for-broken-BungeeCord-configurat.patch` | Ожидает анализа. |
| 0084 | `0084-Remove-UseItemOnPacket-Too-Far-check.patch` | Ожидает анализа. |
| 0085 | `0085-Remove-change-non-editable-sign-warning.patch` | Ожидает анализа. |
| 0086 | `0086-KeYi-Add-an-option-for-spigot-item-merging-mechanism.patch` | Ожидает анализа. |
| 0087 | `0087-Carpet-Fixes-Optimized-getBiome-method.patch` | Ожидает анализа. |
| 0088 | `0088-Carpet-Fixes-Use-optimized-RecipeManager.patch` | Ожидает анализа. |
| 0089 | `0089-Akarin-Save-Json-list-asynchronously.patch` | Ожидает анализа. |
| 0090 | `0090-Slice-Smooth-Teleports.patch` | Ожидает анализа. |
| 0091 | `0091-Parchment-Make-FixLight-use-action-bar.patch` | Ожидает анализа. |
| 0092 | `0092-Petal-Async-Pathfinding.patch` | **Реализовано (по мотивам Petal).** `entity/ai/path_jobs.rs`: A* выполняется на выделенном пуле `steel-pathfinding-N` (авто 1 воркер на 4 ядра, кламп 1..=4; `[server.performance] async_pathfinding_threads`). Задача несёт только владеемые данные (мир, снапшот `EntityContextFacts`, настройки, лимиты поиска) — воркер не заимствует моба и не берёт лок навигации; поиск — тот же ванильный A*. Заявки ставятся из `recompute_path` и `move_to_pos_with_reach`, результат кладётся в слот навигации и применяется на тике (задержка ≤2 тиков; цель не «отваливается» — `PathNavigation::is_done()` учитывает in-flight задачу, просроченные задачи истекают через 20 тиков). Синхронный путь — безусловный фолбэк. Ноб `[server.performance] async_pathfinding` (по умолчанию `true`, в пресете `vanilla()` — `false`). |
| 0093 | `0093-Petal-reduce-work-done-by-game-event-system.patch` | Ожидает анализа. |
| 0094 | `0094-Reduce-canSee-work.patch` | Ожидает анализа. |
| 0095 | `0095-Fix-sprint-glitch.patch` | Ожидает анализа. |
| 0096 | `0096-Configurable-movement-speed-of-more-entities.patch` | Ожидает анализа. |
| 0097 | `0097-Faster-sequencing-of-futures-for-chunk-structure-gen.patch` | Ожидает анализа. |
| 0098 | `0098-Luminol-Configurable-region-format-framework.patch` | Ожидает анализа. |
| 0099 | `0099-Plazma-Add-some-missing-Pufferfish-configurations.patch` | Ожидает анализа. |
| 0100 | `0100-Plazma-Add-missing-purpur-configuration-options.patch` | Ожидает анализа. |
| 0101 | `0101-SparklyPaper-Skip-distanceToSqr-call-in-ServerEntity.patch` | **Неприменимо как есть.** Пропуск `distanceToSqr`, если `Vec3` не изменился (сравнение по ссылке). В Steel `DVec3` — `Copy`-значение, сравнение стоит несколько инструкций, а не вызов; кэшировать нечего. |
| 0102 | `0102-SparklyPaper-Skip-MapItem-update-if-the-map-does-not.patch` | Ожидает анализа. |
| 0103 | `0103-SparklyPaper-Optimize-canSee-checks.patch` | Ожидает анализа. |
| 0104 | `0104-Polpot-Make-egg-and-snowball-can-knockback-player.patch` | Ожидает анализа. |
| 0105 | `0105-Remove-useless-creating-stats-json-bases-on-player-n.patch` | Ожидает анализа. |
| 0106 | `0106-Improve-Purpur-AFK-system.patch` | Ожидает анализа. |
| 0107 | `0107-Virtual-thread-support-for-chat-executor.patch` | Ожидает анализа. |
| 0108 | `0108-Virtual-thread-support-for-download-pool.patch` | Ожидает анализа. |
| 0109 | `0109-Mirai-Configurable-chat-message-signatures.patch` | Ожидает анализа. |
| 0110 | `0110-Matter-Secure-Seed.patch` | Ожидает анализа. |
| 0111 | `0111-Matter-Secure-Seed-command.patch` | Ожидает анализа. |
| 0112 | `0112-Faster-random-generator.patch` | Ожидает анализа. |
| 0113 | `0113-Don-t-save-primed-tnt-entity.patch` | Ожидает анализа. |
| 0114 | `0114-Don-t-save-falling-block-entity.patch` | Ожидает анализа. |
| 0115 | `0115-Configurable-connection-message.patch` | Ожидает анализа. |
| 0116 | `0116-Configurable-unknown-command-message.patch` | Ожидает анализа. |
| 0117 | `0117-Remove-stream-in-BlockBehaviour-cache-blockstate.patch` | Ожидает анализа. |
| 0118 | `0118-Remove-stream-in-entity-visible-effects-filter.patch` | Ожидает анализа. |
| 0119 | `0119-Remove-stream-and-double-iteration-in-enough-deep-sl.patch` | Ожидает анализа. |
| 0120 | `0120-Remove-stream-in-trial-spawner-ticking.patch` | Ожидает анализа. |
| 0121 | `0121-Remove-stream-in-BehaviorUtils.patch` | Ожидает анализа. |
| 0122 | `0122-Remove-stream-in-YieldJobSite.patch` | Ожидает анализа. |
| 0123 | `0123-Remove-stream-in-PlayerSensor.patch` | Ожидает анализа. |
| 0124 | `0124-Remove-stream-in-GolemSensor.patch` | Ожидает анализа. |
| 0125 | `0125-Remove-stream-in-GateBehavior.patch` | Ожидает анализа. |
| 0126 | `0126-Remove-stream-in-matchingSlot.patch` | Ожидает анализа. |
| 0127 | `0127-Remove-stream-in-villagers.patch` | Ожидает анализа. |
| 0128 | `0128-Remove-stream-on-updateConnectedPlayersWithinRange.patch` | Ожидает анализа. |
| 0129 | `0129-Remove-stream-on-PlayerDetector.patch` | Ожидает анализа. |
| 0130 | `0130-Remove-stream-in-MobSensor.patch` | Ожидает анализа. |
| 0131 | `0131-Remove-stream-in-TemptingSensor.patch` | Ожидает анализа. |
| 0132 | `0132-Remove-stream-in-CraftWorld-spawnParticle.patch` | Ожидает анализа. |
| 0133 | `0133-Replace-Entity-active-effects-map-with-optimized-col.patch` | Ожидает анализа. |
| 0134 | `0134-Replace-criterion-map-with-optimized-collection.patch` | Ожидает анализа. |
| 0135 | `0135-Replace-brain-with-optimized-collection.patch` | Ожидает анализа. |
| 0136 | `0136-Use-caffeine-cache-for-kickPermission-instead-of-usi.patch` | Ожидает анализа. |
| 0137 | `0137-Fix-MC-65198.patch` | Ожидает анализа. |
| 0138 | `0138-Fix-MC-200418.patch` | Ожидает анализа. |
| 0139 | `0139-Fix-MC-223153.patch` | Ожидает анализа. |
| 0140 | `0140-Fix-MC-270656.patch` | Ожидает анализа. |
| 0141 | `0141-Fix-MC-299642.patch` | Ожидает анализа. |
| 0142 | `0142-Fix-MC-152094.patch` | Ожидает анализа. |
| 0143 | `0143-Configurable-player-knockback-zombie.patch` | Ожидает анализа. |
| 0144 | `0144-Paper-PR-Prevent-zombie-reinforcements-loading-chunk.patch` | Ожидает анализа. |
| 0145 | `0145-Paper-PR-Fix-some-beacon-event-issues.patch` | Ожидает анализа. |
| 0146 | `0146-Dont-send-useless-entity-packets.patch` | **Отклонено по семантике.** Отбрасывает move-пакет с нулевой дельтой и без поворота. Клиент получает на один пакет меньше, но перестаёт подтверждать позицию; для античита и для восстановления после рассинхрона это наблюдаемое изменение. Настраиваемый вариант требует отдельного решения владельца сервера. |
| 0147 | `0147-optimize-attribute.patch` | Ожидает анализа. |
| 0148 | `0148-Nitori-Async-playerdata-saving.patch` | Ожидает анализа. |
| 0149 | `0149-Optimize-nearby-alive-players-for-spawning.patch` | Ожидает анализа. |
| 0150 | `0150-Cache-blockstate-cache-array.patch` | Ожидает анализа. |
| 0151 | `0151-Optimize-Entity-distanceToSqr.patch` | Отложен: FMA и переход float→double могут изменить округление и пограничные игровые решения; требуется отдельный opt-in/проверка. |
| 0152 | `0152-EMC-Don-t-use-snapshots-for-TileEntity-getOwner.patch` | Ожидает анализа. |
| 0153 | `0153-Cache-tile-entity-position.patch` | Ожидает анализа. |
| 0154 | `0154-C2ME-Reduce-Allocations.patch` | Ожидает анализа. |
| 0155 | `0155-Lithium-fast-util.patch` | Ожидает анализа. |
| 0156 | `0156-Lithium-cached-iterate-outwards.patch` | Ожидает анализа. |
| 0157 | `0157-Use-faster-and-thread-safe-ban-list-date-format-pars.patch` | Ожидает анализа. |
| 0158 | `0158-Cache-chunk-key.patch` | Ожидает анализа. |
| 0159 | `0159-Configurable-tripwire-dupe.patch` | Ожидает анализа. |
| 0160 | `0160-Paper-PR-Fix-MC-117075-Block-Entities-Unload-Lag-Spi.patch` | Ожидает анализа. |
| 0161 | `0161-Sepals-Rearrange-the-attackable-conditions.patch` | Ожидает анализа. |
| 0162 | `0162-SparklyPaper-Skip-dirty-stats-copy-when-requesting-p.patch` | Ожидает анализа. |
| 0163 | `0163-SparklyPaper-Reset-dirty-flag-when-loading-maps-from.patch` | Ожидает анализа. |
| 0164 | `0164-Optimize-checking-nearby-players-for-spawning.patch` | **Частично уже есть.** Leaf считает центр чанка один раз, пропускает спектаторов до событий и сравнивает квадраты расстояний. В Steel проверка идёт по уже посчитанным квадратам расстояний и без создания объектов; отдельный проход по спектаторам не нужен, потому что спектатор отсекается тем же предикатом. |
| 0165 | `0165-Optimize-baby-villager-sensor.patch` | Ожидает анализа. |
| 0166 | `0166-Only-player-pushable.patch` | Ожидает анализа. |
| 0167 | `0167-Remove-iterators-from-Inventory.patch` | Изучен: удаляет Java-итераторы Inventory; Rust-итераторы не эквивалентны Java heap allocation. Изолированный выигрыш для профиля не подтверждён. |
| 0168 | `0168-optimize-mob-despawn.patch` | Ожидает анализа. |
| 0169 | `0169-Slightly-optimise-getNearestPlayer.patch` | Ожидает анализа. |
| 0170 | `0170-Bulk-writes-to-writeLongArray-during-chunk-loading.patch` | Ожидает анализа. |
| 0171 | `0171-Improve-sorting-in-SortedArraySet.patch` | Ожидает анализа. |
| 0172 | `0172-Rewrite-ClientboundLightUpdatePacketData.patch` | Ожидает анализа. |
| 0173 | `0173-Spawner-Configurations.patch` | Ожидает анализа. |
| 0174 | `0174-SparklyPaper-Parallel-world-ticking.patch` | Ожидает анализа. |
| 0175 | `0175-SparklyPaper-Track-each-world-MSPT.patch` | Ожидает анализа. |
| 0176 | `0176-Paper-PR-Fix-cancelled-Projectile-Events-still-consu.patch` | Ожидает анализа. |
| 0177 | `0177-Optimize-SetLookAndInteract-and-NearestVisibleLiving.patch` | Ожидает анализа. |
| 0178 | `0178-rewrite-InsideBrownianWalk.patch` | Ожидает анализа. |
| 0179 | `0179-Use-BFS-on-getSlopeDistance.patch` | Ожидает анализа. |
| 0180 | `0180-Paper-PR-Throttle-failed-spawn-attempts.patch` | Ожидает анализа. |
| 0181 | `0181-Improve-BlockEntity-ticking-isRemoved-check.patch` | Изучен: ускоряет isRemoved через прямую ссылку; Steel уже проверяет `binding.entity.is_removed()` напрямую в `WorldBlockEntityTickers::tick_phase`. |
| 0182 | `0182-Raytrace-AntiXray-SDK-integration.patch` | Ожидает анализа. |
| 0183 | `0183-Optimize-ContextMap.create.patch` | Ожидает анализа. |
| 0184 | `0184-Use-direct-iteration-on-Sensing.tick.patch` | Зависит от многотикового истечения из 0076; в Steel кеш полностью очищается каждый тик. |
| 0185 | `0185-Optimise-non-flush-packet-sending.patch` | Ожидает анализа. |
| 0186 | `0186-Null-handling-on-MultifaceSpreader.patch` | Ожидает анализа. |
| 0187 | `0187-Optimize-ThreadedTicketLevelPropagator.patch` | Ожидает анализа. |
| 0188 | `0188-Optimise-MobEffectUtil-getDigSpeedAmplification.patch` | Ожидает анализа. |
| 0189 | `0189-Optimise-chunkUnloads.patch` | Ожидает анализа. |
| 0190 | `0190-Optimize-BlockEntityType-isValid.patch` | Ожидает анализа. |
| 0191 | `0191-Paper-PR-Add-ticket-on-player-join-to-avoid-chunk-lo.patch` | Ожидает анализа. |
| 0192 | `0192-Sakura-Optimise-check-inside-blocks-and-traverse-blo.patch` | Частично: `block_effects.rs` использует инлайн-набор посещений; геометрическое исключение областей Leaf пока не перенесено и требует тестов порядка. |
| 0193 | `0193-Sakura-copy-EntityList-implementation-to-BasicEntity.patch` | Ожидает анализа. |
| 0194 | `0194-Protocol-Core.patch` | Ожидает анализа. |
| 0195 | `0195-Async-switch-connection-state.patch` | Ожидает анализа. |
| 0196 | `0196-Optimize-BlockEntities-tickersInLevel.patch` | Изучен: заменяет Java map тикеров на fastutil; перенос Java-коллекции не применим напрямую к Rust, выигрыш не установлен. |
| 0197 | `0197-Pluto-Check-if-the-cactus-can-even-survive-being-pla.patch` | Ожидает анализа. |
| 0198 | `0198-Only-tick-items-at-hand.patch` | Изучен: ограничивает тики предметов в основном предметом в руке; это изменяет игровую механику, не переносится. |
| 0199 | `0199-Optimise-player-movement-checks.patch` | Ожидает анализа. |
| 0200 | `0200-Add-configurable-death-item-drop-knockback-settings.patch` | Ожидает анализа. |
| 0201 | `0201-Optimize-getScaledTrackingDistance.patch` | Ожидает анализа. |
| 0202 | `0202-Optimize-SynchedEntityData-packDirty.patch` | Изучен: предварительно считает dirty metadata, чтобы зарезервировать Java ArrayList; Steel генерирует `Vec::new()` и одно проходное наполнение, второй проход не оправдан без замеров. |
| 0203 | `0203-Cache-block-state-tags.patch` | Ожидает анализа. |
| 0204 | `0204-optimize-getEntityStatus.patch` | Ожидает анализа. |
| 0205 | `0205-Rail-Optimization-optimized-PoweredRailBlock-logic.patch` | Ожидает анализа. |
| 0206 | `0206-optimise-ChunkGenerator-getMobsAt.patch` | Ожидает анализа. |
| 0207 | `0207-cache-biome-for-mob-spawning-and-advancements.patch` | Ожидает анализа. |
| 0208 | `0208-optimize-mob-spawning.patch` | Ожидает анализа. |
| 0209 | `0209-optimize-structure-map.patch` | Ожидает анализа. |
| 0210 | `0210-throttle-mob-spawning.patch` | Ожидает анализа. |
| 0211 | `0211-Add-BlockExplosionHitEvent.patch` | Ожидает анализа. |
| 0212 | `0212-Old-Blast-Protection-explosion-knockback.patch` | Ожидает анализа. |
| 0213 | `0213-Use-UUID-for-cure-reputation.patch` | Ожидает анализа. |
| 0214 | `0214-Fix-crash-during-parsing-unknown-command-message.patch` | Ожидает анализа. |
| 0215 | `0215-optimize-random-tick.patch` | Ожидает анализа. |
| 0216 | `0216-cache-biome-zoom-seed.patch` | Ожидает анализа. |
| 0217 | `0217-Replace-EntitySelectorOptions-map-with-optimized-col.patch` | Ожидает анализа. |
| 0218 | `0218-optimize-no-action-time.patch` | Ожидает анализа. |
| 0219 | `0219-optimize-waypoint.patch` | Ожидает анализа. |
| 0220 | `0220-Paw-optimization.patch` | Ожидает анализа. |
| 0221 | `0221-Skip-inactive-entity-for-execute.patch` | Ожидает анализа. |
| 0222 | `0222-Optimise-getEntities.patch` | Ожидает анализа. |
| 0223 | `0223-Re-route-SetClosestHomeAsWalkTarget-s-poi-finding-to.patch` | Ожидает анализа. |
| 0224 | `0224-optimize-checkInsideBlocks-calls.patch` | Частично: локальный кеш чанков и массивы эффектов уже есть; дополнительно убраны выделения для стандартных эффектов (`4f96593`); остальную геометрию проверить отдельно. |
| 0225 | `0225-Do-not-create-fire-if-explosion-was-cancelled.patch` | Ожидает анализа. |
| 0226 | `0226-Skip-BlockPhysicsEvent-if-no-listeners.patch` | Ожидает анализа. |
| 0227 | `0227-Lithium-equipment-tracking.patch` | Ожидает анализа. |
| 0228 | `0228-Add-io_uring-support.patch` | Ожидает анализа. |
| 0229 | `0229-Paper-PR-Optimise-temptation-lookups.patch` | Ожидает анализа. |
| 0230 | `0230-Paper-PR-Optimise-temptation-lookups-changes.patch` | Ожидает анализа. |
| 0231 | `0231-Paper-PR-Fix-cancelled-rooted-dirt-drops-being-duped.patch` | Ожидает анализа. |
| 0232 | `0232-Lithium-combined-heightmap-update.patch` | Ожидает анализа. |
| 0233 | `0233-Skip-PreCreatureSpawnEvent-if-no-listeners.patch` | Ожидает анализа. |
| 0234 | `0234-optimize-goal-selector.patch` | Частично: кеш держателей флагов и обход установленных битов есть; остальное сравнить отдельно. |
| 0235 | `0235-thread-unsafe-chunk-map.patch` | Ожидает анализа. |
| 0236 | `0236-optimize-SimpleBitStorage-object-layout.patch` | Ожидает анализа. |
| 0237 | `0237-optimize-get-chunk.patch` | Ожидает анализа. |
| 0238 | `0238-remove-shouldTickBlocksAt-check.patch` | Ожидает анализа. |
| 0239 | `0239-optimize-PalettedContainer-get.patch` | Ожидает анализа. |
| 0240 | `0240-optimize-LevelChunk-getBlockStateFinal.patch` | Ожидает анализа. |
| 0241 | `0241-Pluto-don-t-load-chunks-to-spread-grass.patch` | Ожидает анализа. |
| 0242 | `0242-optimize-fluid-state-access.patch` | Ожидает анализа. |
| 0243 | `0243-optimize-applyMovementEmissionAndPlaySound.patch` | Отложен: Steel использует свою модель локального кеша и проверки состояния чанка; нужно доказать эквивалентность конкретного быстрого чтения. |
| 0244 | `0244-optimize-isStateClimbable.patch` | Проверено: Steel обращается к тегу и блоку напрямую; флаг Leaf специально не добавлен, нужна оценка стоимости и инвалидирования тегов. |
| 0245 | `0245-optimize-getOnPos.patch` | Отложен: различаются обработка незагруженного чанка и путь чтения; нужен тест доступности и повторная сверка. |
| 0246 | `0246-optimize-collision-shape.patch` | Ожидает анализа. |
| 0247 | `0247-cache-collision-list.patch` | **Проверено по исходнику.** Leaf убирает два `ArrayList` на каждый `move()` и переиспользует буферы мира. В Steel `entity_move.rs::CollisionScratch` уже thread-local пул (`COLLISION_SCRATCH`), а `StepUpHeightCandidates` — отдельный. То есть аллокаций, которые убирает патч, у нас нет. Дополнительно добавлен `CollisionWorld::for_each_pre_move_collision` — потоковый обход без материализации общего `Vec`. |
| 0248 | `0248-fast-bit-radix-sort.patch` | Ожидает анализа. |
| 0249 | `0249-optimize-tickEffects.patch` | Перенесён ранний возврат для пустых эффектов (`f685933`); атомарный индикатор в Steel уже исключал аллокацию пустого списка. |
| 0250 | `0250-Pluto-Expose-Direction-Plane-s-faces.patch` | Ожидает анализа. |
| 0251 | `0251-Pluto-reduce-allocation.patch` | Ожидает анализа. |
| 0252 | `0252-Only-update-frozen-ticks-if-changed.patch` | Отложен: setter Steel синхронизирует и огонь, и заморозку; простое пропускание может пропустить синхронизацию. |
| 0253 | `0253-Prevent-executing-commands-if-server-stopped.patch` | Ожидает анализа. |
| 0254 | `0254-optimize-canHoldAnyFluid.patch` | Ожидает анализа. |
| 0255 | `0255-Multithreaded-Tracker.patch` | Ожидает анализа. |
| 0256 | `0256-optimize-collidedAlongVector.patch` | Ожидает анализа. |
| 0257 | `0257-Rewrite-entity-despawn-time.patch` | Ожидает анализа. |
| 0258 | `0258-Cache-world-border.patch` | Ожидает анализа. |
| 0259 | `0259-Optimize-PatchedDataComponentMap-equals.patch` | Ожидает анализа. |
| 0260 | `0260-optimize-movement-vector-normalization.patch` | Ожидает анализа. |
| 0261 | `0261-Reduce-optimiseRandomTick-new-BlockPos-instance-crea.patch` | Ожидает анализа. |
| 0262 | `0262-configurable-goal-update-interval.patch` | Проверено и реализовано как настройка, **выключенная по умолчанию**: `[server.performance] goal_recheck_interval_ticks` (по умолчанию `1` = байт-в-байт ванильное поведение). При значении больше 1 сэмплируется только дорогой `can_use` у целей, которые сами объявили `Goal::samples_can_use()` (сейчас это `AvoidEntityGoal`); `can_continue_to_use` и `tick` у уже работающей цели по-прежнему вызывается каждый тик, порядок выбора целей не меняется, счётчик у каждой цели свой. Это единственный перенос, меняющий наблюдаемую частоту реакций, поэтому он не включён в vanilla-профиле — ровно как в Leaf (`perf.entity-goal.start-tick-chance.*` = `-1`). |
| 0263 | `0263-Prevent-entities-from-moving-into-weak-loaded-chunks.patch` | Ожидает анализа. |
| 0264 | `0264-Don-t-load-POI-for-competitor-scan.patch` | Ожидает анализа. |
| 0265 | `0265-optimize-PathNavigation-followThePath.patch` | Java-позиции выделяются в куче, Steel `BlockPos` — значение; дополнительно исключён ненужный расчёт поворота (`9cdac79`). |
| 0266 | `0266-reduce-enchantment-allocations.patch` | Ожидает анализа. |
| 0267 | `0267-Reduce-AbstractContainerMenu-allocations.patch` | Ожидает анализа. |
| 0268 | `0268-Optimize-map-lookups-with-isEmpty-check.patch` | **Неприменимо.** Патч сравнивает `passengers` с общей пустой `ImmutableList` по ссылке вместо `isEmpty()`. Это Java-трюк идентичности объекта; в Rust `Vec`/`SmallVec` имеет O(1) `is_empty()` без виртуального вызова. |
| 0269 | `0269-Filter-ClientboundSetEntityMotionPacket.patch` | **Отклонено по механике.** Фильтр по типу сущности (item/eye-of-ender/squid/shulker bullet/fishing hook) меняет то, какие пакеты получает клиент, то есть наблюдаемое поведение. Это не оптимизация обхода, а изменение сетевой семантики. |
| 0270 | `0270-Disable-Useless-Particles.patch` | Ожидает анализа. |
| 0271 | `0271-Optimize-pushable-selector.patch` | Bukkit-двойная проверка отличается от API Steel; нельзя переносить без анализа Steel push selector. |
| 0272 | `0272-Optimize-respawn-anchor-explosion.patch` | Ожидает анализа. |
| 0273 | `0273-Skip-VehicleEntityCollisionEvent-if-no-listeners.patch` | Ожидает анализа. |
| 0274 | `0274-Cache-identifier-toString-and-hash.patch` | Ожидает анализа. |
| 0275 | `0275-Fix-MC-301114-Combat-Tracker-memory-leak.patch` | Ожидает анализа. |
| 0276 | `0276-Improve-Purpur-JS-expression-evaluation.patch` | Ожидает анализа. |
| 0277 | `0277-configurable-ice-and-snow-tick-chance.patch` | Ожидает анализа. |
| 0278 | `0278-fix-skeleton-horse-trap-NPE.patch` | Ожидает анализа. |
| 0279 | `0279-Skip-item-merge-checks-for-full-stacks.patch` | Отложен: остановка на полном стеке требует проверки пустых стеков и сторонних изменений во время колбэков. |
| 0280 | `0280-disable-world-data-saving.patch` | Ожидает анализа. |
| 0281 | `0281-Replace-entity-equipment-items-to-array.patch` | Ожидает анализа. |
| 0282 | `0282-Leaves-Lithium-Sleeping-Block-Entity.patch` | Ожидает анализа. |
| 0283 | `0283-fixup-Leaves-Lithium-Sleeping-Block-Entity.patch` | Ожидает анализа. |
| 0284 | `0284-Leaves-Vanilla-hopper.patch` | Ожидает анализа. |
| 0285 | `0285-Reduce-debug-subscribers-overhead.patch` | Ожидает анализа. |
| 0286 | `0286-Pre-authenticate-event.patch` | Ожидает анализа. |
| 0287 | `0287-Optimize-getLeashHolder.patch` | Ожидает анализа. |
| 0288 | `0288-reduce-computeSpeed-Vec3-allocations.patch` | Ожидает анализа. |
| 0289 | `0289-Cache-XP-orb-merge-parameters.patch` | Ожидает анализа. |
| 0290 | `0290-Short-circuit-isOnFire-checks.patch` | Ожидает анализа. |
| 0291 | `0291-optimize-ClientboundCommandsPacket-enumerateNodes.patch` | Ожидает анализа. |
| 0292 | `0292-Replace-entity-tracker-by-fluid-map.patch` | Ожидает анализа. |
| 0293 | `0293-Short-circuit-InventoryChangeTrigger-without-listene.patch` | Изучен: пропускает inventory advancement scan при отсутствии слушателей. Steel пока использует pull-dispatch по baked registry, а не такой индекс слушателей; прямой перенос небезопасен без корректного учёта прогресса/revoke и reload. |
| 0294 | `0294-optimize-PathNavigation-shouldRecomputePath.patch` | Steel уже рассчитывает квадрат расстояния и хранит число узлов; сравнение условий и округления осталось проверить отдельно. |
| 0295 | `0295-Optimize-PoiAccess-visited-section-tracking.patch` | Ожидает анализа. |
| 0296 | `0296-optimize-entity-activation.patch` | **Уже есть в другой форме.** Leaf копирует сущности чанка в `ObjectArrayList` без промежуточных списков. В Steel активация (`activation_snapshot`, `is_ear_sleeping`, EAR/DAB) работает на атомарных флагах и одном снимке состояния под локом; копирования списка сущностей на тик нет. |
| 0297 | `0297-Leaves-Fork-cache-item-max-stack-size.patch` | Ожидает анализа. |
| 0298 | `0298-Replace-ServerClockManager-map-with-optimized-collec.patch` | Ожидает анализа. |
| 0299 | `0299-Avoid-registry-access-lookup-on-every-random-tick.patch` | Ожидает анализа. |
| 0300 | `0300-Skip-firing-GenericGameEvent-if-no-listeners.patch` | Ожидает анализа. |
| 0301 | `0301-Limit-pushable-entity-queries.patch` | Требуется отдельная проверка cramming, порядка колбэков и условий лицензии GPL-3.0-only с атрибуцией. |
| 0302 | `0302-Lithium-Cache-retracting-piston-collision-shapes.patch` | Ожидает анализа. |
| 0303 | `0303-Lithium-optimize-non-POI-block-searches.patch` | Ожидает анализа. |
| 0304 | `0304-Configurable-locator-bar-max-distance.patch` | Ожидает анализа. |
| 0305 | `0305-reduce-PalettedContainer-lookup-in-collisions.patch` | **Неприменимо.** Leaf берёт `PalettedContainer.Data` один раз на секцию и избегает повторного поиска палитры. В Steel `BlockStateId` — числовой id, а `visit_block_collision_candidates` читает состояние через `try_with_block_region` (лок секции один раз, далее прямой индекс). Палитры, которую можно было бы кэшировать, в этом пути нет. |
| 0306 | `0306-Move-ClientboundCommandsPacket-creation-off-the-main.patch` | Ожидает анализа. |
| 0307 | `0307-Lithium-Reduce-Brain-memories-lookup.patch` | Ожидает анализа. |
| 0308 | `0308-Optimize-SpreadingSnowyBlock-light-retrieval.patch` | Ожидает анализа. |
| 0309 | `0309-Use-legacy-tracker-ticking.patch` | Ожидает анализа. |
| 0310 | `0310-Optimize-chunk-packet-construction.patch` | Ожидает анализа. |
| 0311 | `0311-GUI-theme.patch` | Ожидает анализа. |
| 0312 | `0312-propagate-block-destruction-cancellation.patch` | Ожидает анализа. |
| 0313 | `0313-Fix-MC-157589.patch` | Ожидает анализа. |
| 0314 | `0314-allow-non-ascii-character-in-unquoted-string-of-comm.patch` | Ожидает анализа. |

## Топ-20 профайлера (замеры 2026-12-11, `dedfc31`/`7351455`) — состояние

Средние значения per-tick (мс) из MSPT-проб. Статус: **готово** (оптимизировано),
**ванильно** (сохраняем поведение; экономить нечем без отклонений), **отклонено**
(решение «не брать» из таблицы выше), **кандидат** (оставлено на будущее).

| Процесс | Сценарий | avg | статус и решение |
|---|---|---|---|
| `entity:player` (`inventory_pose`/`inventory_broadcast`) | 100-Player | 1.32 / 0.43 / 0.32 | **готово** — fast-path `components_equal` (пустые патчи + тот же предмет): слот-сравнение без обхода ключей прототипа (`7351455`) |
| `mob_tick.ai.goals.running` | погоня/crowd | 0.07–0.13 | **готово** — async pathfinding + кеш авто-размера пула + offload-гейт 12 блоков; парный A/B: p99 −30%, max −53% |
| `mob_tick.travel` / `travel.move` | crowd | 0.54 / 0.46 | **ванильно** — ходьба по пути: коллизии AABB уже через scratch и squared-расстояния; остаток — сама механика движения |
| `mob_tick.ai.goals.select` / `can_use` | crowd | 0.32 / 0.28 | **ванильно** — `goal_recheck_interval_ticks` уже есть в конфиге (по умолчанию 1 = ваниль); быстрее = изменение реакции мобов |
| `goal.can_use:avoid_entity` + `avoid.search` | crowd | 0.19+0.15 | **ванильно** — shrink-бокс по `start_reach`, grid-запрос; отдельный recheck-interval в конфиге |
| `mob_tick.block_effects` (+ sweep) | crowd | 0.31 | **готово** — ранние выходы + lockedPriorities (0234-аналог) |
| `mob_tick.push` | crowd | 0.14 | **ванильно** — snapshot+scratch уже; limit-запросы (0301) требуют проверки cramming-порядка |
| `entity:creeper` (max 4.5) | crowd | 0.49 | **кандидат** — разовый подскок на свелл/взрыв; требует отдельного кейса |
| `chunk.random_ticks` | 100-Player | 0.31 | **готово** — RNG-цепь LCG через `BlockRandomPositionGenerator`, пропуск неактивных чанков |
| `world.chunk_map_total` / `broadcast_changes` | SP-2209 | 0.20 (p95 1.7) | **готово** — параллельное кодирование секций, scratch-очередь; остаток — световой конвейер (уже 4-цветные волны в пуле) |
| `server.waypoints_raids_scoreboards` | 100-Player | 0.18 | **готово** — digest-skip + round-robin наблюдателей (2 Гц при 100 игроках) |
| `chunk.exec_scheduled_fluids_total` | Mixed | 0.64 (p95 8.1) | **кандидат** — синтетический стресс-сценарий; кап `MAX_SCHEDULED_TICKS_PER_TICK` уже стоит, holder-кэши есть; остаток — сама логика растекания |
| `scheduled_fluid:flowing_water` | Mixed | 0.56 | **кандидат** — см. выше; `set_block(UPDATE_ALL)` каскады — ядро цены |
| `entity_mgr.snapshot_candidates` | 100-Player | 0.11 | **готово** — слот-хранилище `EntityEntries`, grid `query_distances`, ранние выходы EAR |
| `entity_move.world_collisions` | crowd | 0.08 | **готово** — thread-local `CollisionScratch` (0247-аналог) |
| `world.entity_tracker_total` | crowd | 0.09 | **готово** — scratch-буферы `SendChangesScratch`, EAR-skip, lazy movement sync |
| `entity:oak_boat` / `entity:blaze` (max) | Mixed | 0.19/0.19 | **кандидат** — единичные сущности в синтетике; требуют профилирования отдельно |
| `player.tick.ai_step` | 100-Player | 0.47 | **ванильно** — vanilla player tick; отдельные `menu_sync`/`vitals_sync` уже вынесены |
| `world.set_block.*` | SP-2209 | ~0.005 | **готово** — shape/neighbor-кэши; доля пренебрежима |
| `chunk.precipitation` | SP-2209 | ~0.001 | **готово** — short-circuit погоды |

Вывод: оставшиеся «кандидаты» либо синтетические стресс-сценарии (fluids, boat),
либо крутятся вокруг ванильной механики (движение, select-goals), где ускорение
равно изменению поведения. Лист-патчи с соответствующими номерами отклонены в
таблице выше; всё переносимое из топ-20 перенесено.
