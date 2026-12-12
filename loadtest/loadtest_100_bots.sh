#!/usr/bin/env bash
# Load-test SteelMC on Linux with 100 walking bots and collect the MSPT report.
#
#   ./loadtest/loadtest_100_bots.sh                  # uses ./steel in this dir
#   STEEL_BIN=/opt/steel/steel ./loadtest/loadtest_100_bots.sh
#   ./loadtest/loadtest_100_bots.sh --duration 300   # extra args go to the python bot runner
#
# What it does:
#   1. creates a throwaway server root under ./loadtest-run
#   2. writes a config.toml tuned for the test (offline mode, 100 slots, RCON on)
#   3. boots the server, waits for it
#   4. connects 100 protocol-level bots that walk around for --duration
#   5. dumps /msptcheck (TOP-100 profiler report) to loadtest-run/
#   6. shuts the server down
#
# Everything the profiler reports is left in ./loadtest-run/ for you to attach.

set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO="$(cd "$HERE/.." && pwd)"
RUN_DIR="${RUN_DIR:-$REPO/loadtest-run}"
STEEL_BIN="${STEEL_BIN:-$RUN_DIR/steel}"
PORT="${STEEL_PORT:-25565}"
RCON_PORT="${STEEL_RCON_PORT:-25575}"
PASSWORD="${STEEL_RCON_PASSWORD:-loadtest$(date +%s)}"
DURATION="${STEEL_LOADTEST_DURATION:-120}"

# The server binary is a release build of this workspace. Look in the usual
# places if the caller did not point at one.
if [[ ! -x "$STEEL_BIN" ]]; then
  for candidate in \
    "$REPO/target/release/steel" \
    "$REPO/target/x86_64-unknown-linux-gnu/release/steel" \
    "$REPO/steel"; do
    if [[ -x "$candidate" ]]; then STEEL_BIN="$candidate"; break; fi
  done
fi
if [[ ! -x "$STEEL_BIN" ]]; then
  echo "error: no steel binary found." >&2
  echo "  build one:  cargo build --release -p steel --features stand-alone" >&2
  echo "  or set:     STEEL_BIN=/path/to/steel $0" >&2
  exit 1
fi
echo "server binary: $STEEL_BIN"

mkdir -p "$RUN_DIR/config"
echo "run dir: $RUN_DIR"

# A dedicated config so the test never touches the real server's world.
cat > "$RUN_DIR/config/config.toml" <<TOML
[server]
server_port = $PORT
max_players = 200
view_distance = 8
simulation_distance = 8
online_mode = false
encryption = false
allow_flight = false
enforce_secure_chat = false
motd = "SteelMC load test"
use_favicon = false
rate_limit = 0

[server.rcon]
port = $RCON_PORT
password = "$PASSWORD"

[server.performance]
smart_ticking = true
auto_scale_for_player_count = true
TOML

# Copy the shipped world layout (overworld + nether + end) and only pin the
# seed, so the load test exercises the same generation path as production.
if [[ -f "$REPO/package-content/worlds.toml" ]]; then
  sed 's|^seed = ""|seed = "steel-loadtest"|' "$REPO/package-content/worlds.toml" > "$RUN_DIR/config/worlds.toml"
else
  cat > "$RUN_DIR/config/worlds.toml" <<'TOML'
save_path = "saves"
seed = "steel-loadtest"

[storage]
type = "steel:disk"

[player_storage]
type = "steel:disk"

[domains.minecraft]
default = true

[[domains.minecraft.worlds]]
name = "overworld"
generator = "minecraft:overworld"
default = true
TOML
fi

echo "port: $PORT   rcon: $RCON_PORT   duration: ${DURATION}s"

exec python3 "$HERE/loadtest_100_bots.py" \
  --start-server "$STEEL_BIN" \
  --host 127.0.0.1 \
  --port "$PORT" \
  --rcon-port "$RCON_PORT" \
  --rcon-password "$PASSWORD" \
  --bots "${STEEL_LOADTEST_BOTS:-100}" \
  --duration "$DURATION" \
  --out "$RUN_DIR" \
  "$@"
