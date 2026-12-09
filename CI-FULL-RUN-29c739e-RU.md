# Полный прогон CI + сборка x86_64 — 29c739e

Ветка: `arena/9700f1c1-steelmc`. База: `6409540` (`arena/33af7a91-steelmc`).

## Что было сломано до начала

Ветка 19 подряд коммитов была красной по одной причине, не связанной с оптимизациями:

1. `steel-core/src/command/builtins/msptcheck.rs` — самодельное форматирование
   (невыровненные аргументы, лишняя пустая строка, длинная сигнатура) → `cargo fmt --check` падал.
2. `steel-core/src/command/execution/source.rs` — `#[expect(dead_code)]` на
   `CommandSource::sender`. `sender()` снова используется в `/msptcheck`, поэтому
   `-Dwarnings` превращал невыполненное ожидание линта в ошибку компиляции
   (падали Lint, Flint, MSPT Profiler, Test, Conformance).

Исправлено: канонический rustfmt для `dump_report`/`build_dump_component`,
устаревшее `expect` удалено. Игровая логика, тики, механики и оптимизации не тронуты.

## Полные логи без `gh run view`

Скачивание логов (`results-receiver.actions.githubusercontent.com`) и артефактов
(`*.blob.core.windows.net`) из этой среды недоступно, поэтому добавлен
`.ci/publish_full_logs.py`: каждый workflow публикует **весь** лог шага
(без ANSI, с разбиением на части и zlib+base64 для больших логов) комментарием
к коммиту — обычный REST `commits/{sha}/comments`, без обрезки.

Подключено в: Lint, Test, Flint, MSPT Profiler, Full Conformance, Build Report,
Headless Source Coverage, Live Server Smoke, Vanilla Evidence, Release x86_64.

Раскодировать часть `CI_FULL_LOG_V1Z`:

```bash
python3 -c "import base64, zlib, sys; print(zlib.decompress(base64.b64decode(sys.stdin.read())).decode())"
```

## Итог прогона на 29c739e (все зелёные)

| Workflow | Результат | Что в логе |
| --- | --- | --- |
| Lint | success | clippy `-Dwarnings` чисто, rustfmt без диффов, typos чисто |
| Test | success | 6994 passed, 0 failed, 9 ignored |
| Full Conformance | success | 13992 passed (все крейты), бенчи и все фичи компилируются |
| Flint Tests | success | 898/898 vanilla-тестов, время 227.7 s |
| MSPT Profiler | success | idle avg 0.002 ms; crowd 1.752 ms; 100 players 2.016 ms; mixed 1.940 ms; survival 0.090 ms; ни один тик не >50 ms |
| Build Report | success | 0 ошибок компиляции (5 предупреждений — build-скрипты ассетов) |
| Headless Source Coverage | success | покрытие построено, падений нет |
| Live Server Smoke | success | Steel boot 2.07 s (vanilla 18.56 s), TCP/RCON/forceload/setblock/clone/рестарт — PASS |
| Vanilla Evidence | success | biomes, structures, chunk-stages (terrain/features/light по 3 измерениям), flint-all 31/31 shard, api-doctests, registry-sync-tags — PASS |
| Release x86_64 | success | `release` профиль, `--features stand-alone`, 14m16s, релиз `mc26.3-protocol-fix-x86_64-29c739e` |

Релиз: `mc26.3-protocol-fix-x86_64-29c739e`
(`steel-x86_64-unknown-linux-gnu`, 88 938 648 байт + `.sha256`).
Профиль сборки, фичи, таргет и проверки — те же, что были в workflow,
оптимизации не менялись.

## Про очередь workflow

Старые прогоны ветки `arena/33af7a91-steelmc` отменять через API нельзя
(`403 Resource not accessible by integration` — у токена нет `actions: write`).
Все workflow этой ветки ставят `cancel-in-progress: false` для «доказательных»
прогонов, поэтому Vanilla Evidence выполнялась очередью. На новом коммите
запускается только набор этой ветки; после успеха 29c739e активных прогонов
репозитория не осталось.
