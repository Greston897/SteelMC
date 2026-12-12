# Load test: 100 walking bots + MSPT profiler report

Two files:

| File | What it is |
| --- | --- |
| `loadtest_100_bots.sh` | Linux launcher: writes a throwaway server config, boots the server, runs the bots, collects the report, shuts down |
| `loadtest_100_bots.py` | The bots themselves: raw MC 26.3 (protocol 777) clients, stdlib only |

## Quick start

```bash
# build the server once
cargo build --release -p steel --features stand-alone

# run the test (2 minutes of walking by default)
./loadtest/loadtest_100_bots.sh
```

Point it at an installed binary or an already-running server:

```bash
STEEL_BIN=/opt/steel/steel ./loadtest/loadtest_100_bots.sh     # your own build
./loadtest/loadtest_100_bots.py --rcon-password secret         # attach to a live server
```

## What it actually tests

The bots are not full clients — no chunk decoding, no physics. That is what
makes 100 of them fit in one Python process (~1.7 ms/s of one core for all
100). What they *do* drive on the server is the expensive part of being a
player:

- handshake → login → configuration → play, registry sync, known-pack
  negotiation, code of conduct
- chunk tracking and generation scheduling around 100 players spread over a
  10×10 grid, all walking
- per-tick entity ticking, player movement, travel and collision
- player-vs-player tracking (every bot sees the other 99)
- inventory broadcast, keep-alive, entity tracking broadcast

Each bot random-walks inside `--roam-radius` blocks of its anchor and sends a
position + rotation update and `client_tick_end` at 20 Hz, so the server sees
a realistic stream of movement packets.

## Output (`loadtest-run/` by default)

| File | Content |
| --- | --- |
| `mspt-warmup.txt` | `/msptcheck` dump right after everyone joined (steady state) |
| `mspt-under-load.txt` | `/msptcheck` dump at the end of the walk — the one to look at |
| `summary.json` | join/survival counts, errors, and the parsed TOP-100 rows |
| `samples.jsonl` | one line every 10 s: alive bots, packets, `/list` |
| `server.log` | full server output |

`/msptcheck` on the console prints the plain-text TOP-100 report (the
clickable version is only for in-game players), which is exactly the format
`summary.json` parses.

The run prints the top of the report when it finishes:

```
  ticks=2605 overloaded_gt_50ms=3 tracked=812
  rank  process                       avg_ms/t      p95       max   share
     1  worlds_tick_total               0.9401   1.2000  127.8500   95.7%
     2  bee                             0.1290   0.3400    1.2000    6.2%
```

## Options

```
--bots 100              number of bots
--duration 120          seconds of walking after everyone joined
--ramp 25               seconds to spread the logins over
--spacing 4 --columns 10   grid layout of bot anchors (blocks)
--roam-radius 8         how far each bot wanders from its anchor
--start-server BINARY   boot and stop a server for the test
```

Environment variables for the shell launcher: `STEEL_BIN`, `STEEL_PORT`
(25565), `STEEL_RCON_PORT` (25575), `STEEL_RCON_PASSWORD`, `RUN_DIR`,
`STEEL_LOADTEST_BOTS`, `STEEL_LOADTEST_DURATION`.

## Notes

- The server config the launcher writes is **throwaway**: `online_mode = false`
  plus RCON so the report can be pulled. It lives in `loadtest-run/`, not next
  to your real setup.
- `online_mode = true` makes the bots abort with a clear message instead of
  hanging: they implement the AES handshake but not Mojang authentication.
- Encryption is implemented (RSA-1024 PKCS#1 v1.5 + AES-128-CFB8, pure
  stdlib), so the launcher can also run against a server that has
  `encryption = true`. It is left off in the throwaway config only because it
  costs ~0.6 CPU cores for 100 bots in pure Python.
- Run it against a dedicated test world. 100 players trampling a survival
  world at once is not something you want to do to a world you care about.
