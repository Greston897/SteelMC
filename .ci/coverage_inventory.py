#!/usr/bin/env python3
"""Render VANILLA-COVERAGE-INVENTORY.md from the compiled coverage ledger.

The ledger lives in `steel-core/src/behavior/coverage_inventory_tests.rs` so the
page and the test cannot drift: the test asserts every row is complete and that
every `location` exists, this script only formats the same rows.

Usage: python3 .ci/coverage_inventory.py > VANILLA-COVERAGE-INVENTORY.md
"""
import re
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
LEDGER = ROOT / "steel-core/src/behavior/coverage_inventory_tests.rs"
ROW = re.compile(
    r"Entry \{\s*"
    r'name: "([^"]+)",\s*'
    r'location: "([^"]+)",\s*'
    r"status: Status::(\w+),\s*"
    r'note: "([^"]+)",\s*'
    r"\}",
    re.S,
)
BADGE = {"Implemented": "есть", "Partial": "частично", "Missing": "нет"}


def main():
    sha = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip()
    rows = ROW.findall(LEDGER.read_text())
    assert rows, "no ledger rows parsed from coverage_inventory_tests.rs"

    print("# Vanilla coverage inventory (MC 26.3)\n")
    print(f"Сгенерировано из `steel-core/src/behavior/coverage_inventory_tests.rs` "
          f"на коммите `{sha}` скриптом `.ci/coverage_inventory.py`.\n")
    print("Таблица — это **ledger, собранный по коду**, а не по шапкам файлов. "
          "Статусы проверяются тестами `ledger_rows_are_complete`, "
          "`ledger_statuses_are_complete` и `ledger_locations_exist_on_disk`: "
          "пустая ячейка или переименованный файл ломают сборку. "
          "«есть» значит «есть живой путь в коде и тест в этом крейте», "
          "«частично» — часть ванильного поведения отсутствует (что именно — в примечании), "
          "«нет» — пути в коде нет вообще.\n")

    counts = {"Implemented": 0, "Partial": 0, "Missing": 0}
    for _, _, status, _ in rows:
        counts[status] += 1

    print("## Сводка\n")
    print("| Статус | Механик |\n|---|---:|")
    for status in ("Implemented", "Partial", "Missing"):
        print(f"| {BADGE[status]} | {counts[status]} |")
    print(f"| **всего** | **{len(rows)}** |\n")

    print("## Механики\n")
    print("| Механика | Статус | Где | Примечание |\n|---|---|---|---|")
    for name, location, status, note in rows:
        print(f"| {name} | {BADGE[status]} | `{location}` | {note} |")

    print("\n## Блоки и предметы: покрытие классами поведения\n")
    print("Числа ниже измеряет тест `block_and_item_behaviour_coverage_is_measured`: "
          "он проходит по всему реестру блоков и предметов и считает, у кого есть "
          "отдельный класс поведения, а кто остаётся на дефолтном no-op. "
          "Отдельный класс — это доказательство, что механику портировали, "
          "но не доказательство паритета: детали пинятся тестами в самих файлах.\n")
    print("Точные значения печатает `cargo test -p steel-core "
          "block_and_item_behaviour_coverage_is_measured -- --nocapture`; "
          "пороговые значения (портированных блоков > 500, предметов > 1000) "
          "зафиксированы в тесте, поэтому просадка покрытия ломает сборку.\n")
    print("| Что | Как считается |\n|---|---|")
    print("| Блок с портированным поведением | `!BLOCK_BEHAVIORS.is_default_behavior(block)` |")
    print("| Блок на дефолтном поведении | `BLOCK_BEHAVIORS.is_default_behavior(block)` |")
    print("| Предмет с отдельным классом | тип поведения не `DefaultItemBehavior` |")
    print("| Сумма блоков | `ported + default == REGISTRY.blocks.iter().count()` |")

    print("\n## Как пересчитать\n")
    print("```bash")
    print("python3 .ci/coverage_inventory.py > VANILLA-COVERAGE-INVENTORY.md")
    print("cargo test -p steel-core --lib behavior::coverage_inventory_tests")
    print("```")
    print("\nЕсли механика закрыта — поменяйте строку в ledger (статус и примечание). "
          "Если строка удалена, а механики нет, тест `ledger_statuses_are_complete` "
          "напомнит, что пробелы нельзя просто вычищать из отчёта.")


if __name__ == "__main__":
    main()
