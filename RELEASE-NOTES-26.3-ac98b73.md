# SteelMC 26.3 — геймплейные фиксы (сборка `ac98b73`)

Сборка: `mc26.3-protocol-fix-x86_64-77d7c62` (`x86_64-unknown-linux-gnu`); код идентичен `ac98b73`, отличается только этот файл заметок.
Все проверки GitHub Actions зелёные: Lint, Test (5774 теста), MSPT Profiler,
Full Conformance, Live Server Smoke, Vanilla Evidence, Headless Source Coverage,
Release.

## Что исправлено

### Лук наконец стреляет
Главная причина «лук не стреляет»: у `BowItem` не было своего `use_item`, а
общий `ItemBehavior::use_item` запускает таймер использования только для
`blocks_attacks` / `kinetic_weapon` / `consumable` / `equippable`. Лук не
попадал ни в одну категорию, поэтому состояние «натягивание» никогда не
включалось и `release_using` не вызывался.

Теперь `BowItem::use_item` повторяет ванильный `BowItem.use`:
- без подходящей стрелы в инвентаре — `Fail`, натягивание не начинается;
- со стрелой — `start_using_item(hand)` и `Consume`, дальше работает ванильная
  кривая силы `clamp(((t/20)^2 + 2*(t/20)) / 3, 0, 1)`, крит при `power >= 1.0`,
  расход стрелы и единицы прочности, звук `entity.arrow.shoot`, статистика
  `ITEM_USED`.

### Скелет снова ведёт себя как скелет
- В `new_with_base` лук кладётся в `MainHand` (ванильный `AbstractSkeleton`
  спавнится с луком; раньше скелет стрелял с пустыми руками).
- `perform_ranged_attack` выходит, если лук не в руке — обезоруженный скелет
  больше не «пулемёт».
- Интервал стрельбы остаётся ванильным: `RangedAttackGoal(1.0, 20 тиков, 15
  блоков)`, скорость стрелы 1.6, дуга `horizontal * 0.2`, неточность
  `14 - 4 * difficulty`, урон 2.0.

### Варден ослаблен до ванильного
Sonic boom больше не стреляет по свободному таймеру: сначала 35 тиков заряда
(`SONIC_CHARGE_TICKS`), затем выстрел, и только после выстрела начинается
100-тиковый кулдаун. Заряд сбрасывается, если цель выходит из конуса
(горизонталь <= 15, |dy| <= 20) или подходит ближе 4 блоков, то есть ближний
бой варден не «лучит». Урон 10, отбрасывание 2.5/0.5 с учётом knockback
resistance, тьма: интервал 6 тиков, радиус 20, длительность 260.

### Absorption больше не списывается дважды
`LivingEntity::actually_hurt` списывал поглощение дважды: сначала через
`set_absorption_amount(absorption - (f - amount))`, а затем ещё раз на `damage`.
Из-за этого каждое попадание съедало вдвое больше щитов поглощения, чем в
ваниле. Вторая строка убрана, поведение совпадает с ванильным `actuallyHurt`.

### Броня
Добавлен тест `every_armour_set_contributes_its_vanilla_armour_points`,
который проверяет все комплекты: leather `1/3/2/1`, copper `2/4/3/1`,
golden `2/5/3/1`, chainmail `2/5/4/1`, iron `2/6/5/2`, diamond `3/8/6/3`,
netherite `3/8/6/3` (плюс toughness и knockback resistance), а также
turtle helmet `2` и wolf armour `11`. Тест проверяет и модификаторы предметов,
и суммарное значение, доходящее до атрибута `minecraft:armor` игрока.

## Тесты
- `behavior::items::bow::tests` — натягивание со стрелой, отказ без стрелы,
  принимаемые типы стрел.
- `entity::entities::mobs::hostile::skeleton::tests` — лук в руке при спавне,
  обезоруженный скелет.
- `entity::entities::mobs::hostile::warden::tests` — заряд перед выстрелом,
  стартовые значения таймеров, ванильные константы.
- `entity::tests::a_hit_spends_absorption_only_once` — одно списание.
- `player::tests::every_armour_set_contributes_its_vanilla_armour_points`.
- `vanilla_26_3_mega_parity` — сценарий sonic boom теперь ждёт окно заряда.

MSPT не вырос: профилировщик остаётся зелёным на всех четырёх сценариях,
все новые тесты под `#[cfg(test)]` и не попадают в рабочий путь сервера.
