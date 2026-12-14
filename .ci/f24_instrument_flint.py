#!/usr/bin/env python3
"""Instrument only the ephemeral, commit-pinned FlintCLI F-24 checkout.

Every edit is strictly anchored and counted. A changed upstream API fails the
build instead of silently dropping packet evidence or using a stale codec.
"""
from pathlib import Path
import sys


def replace_once(text: str, old: str, new: str) -> str:
    count = text.count(old)
    if count != 1:
        raise RuntimeError(f"expected one instrumentation anchor, found {count}: {old[:80]!r}")
    return text.replace(old, new)


def instrument_bot(path: Path) -> None:
    text = path.read_text()
    # Azalea b18059 returns a borrowed trait object from BlockState.
    text = replace_once(
        text,
        "            let block = Box::<dyn azalea::block::BlockTrait>::from(state);\n",
        "            let block = state.to_trait();\n",
    )
    text = replace_once(
        text,
        "    pub fn connect(&mut self, server: &str) -> Result<()> {\n"
        "        let account = Account::offline(\"flintmc_testbot\");\n",
        "    pub fn connect(&mut self, server: &str) -> Result<()> {\n"
        "        self.connect_inner(server, \"flintmc_testbot\", true)\n"
        "    }\n\n"
        "    /// Connect an observer without resetting the primary test origin.\n"
        "    pub fn connect_as(&mut self, server: &str, player_name: &str) -> Result<()> {\n"
        "        self.connect_inner(server, player_name, false)\n"
        "    }\n\n"
        "    fn connect_inner(\n"
        "        &mut self,\n"
        "        server: &str,\n"
        "        player_name: &str,\n"
        "        reset_origin: bool,\n"
        "    ) -> Result<()> {\n"
        "        let account = Account::offline(player_name);\n",
    )
    text = replace_once(
        text,
        "        self.reset_to_test_origin()?;\n\n        Ok(())\n    }\n\n    pub fn reset_to_test_origin",
        "        if reset_origin {\n            self.reset_to_test_origin()?;\n        }\n\n"
        "        Ok(())\n    }\n\n    pub fn reset_to_test_origin",
    )
    text = replace_once(
        text,
        "    simulation_distance: Arc<AtomicU32>,\n}\n\nimpl Default for State",
        "    simulation_distance: Arc<AtomicU32>,\n"
        "    packet_tx: Option<std::sync::mpsc::Sender<String>>,\n}\n\nimpl Default for State",
    )
    text = replace_once(
        text,
        "            simulation_distance: Arc::new(AtomicU32::new(0)),\n        }\n    }\n}\n\n#[derive(Clone)]\npub struct TestBot",
        "            simulation_distance: Arc::new(AtomicU32::new(0)),\n"
        "            packet_tx: None,\n        }\n    }\n}\n\n#[derive(Clone)]\npub struct TestBot",
    )
    text = replace_once(
        text,
        "    simulation_distance: Arc<AtomicU32>,\n}\n\nimpl Default for TestBot",
        "    simulation_distance: Arc<AtomicU32>,\n"
        "    packet_rx: Option<Arc<parking_lot::Mutex<std::sync::mpsc::Receiver<String>>>>,\n}\n\nimpl Default for TestBot",
    )
    text = replace_once(
        text,
        "            simulation_distance: Arc::new(AtomicU32::new(0)),\n        }\n    }\n}\n\nimpl TestBot",
        "            simulation_distance: Arc::new(AtomicU32::new(0)),\n"
        "            packet_rx: None,\n        }\n    }\n}\n\nimpl TestBot",
    )
    text = replace_once(
        text,
        "        let (world_ready_tx, world_ready_rx) = std::sync::mpsc::sync_channel(1);\n",
        "        let (world_ready_tx, world_ready_rx) = std::sync::mpsc::sync_channel(1);\n"
        "        let (packet_tx, packet_rx) = std::sync::mpsc::channel();\n",
    )
    text = replace_once(
        text,
        "        let state = State {\n            chat_tx: Some(chat_tx),",
        "        let state = State {\n            packet_tx: Some(packet_tx),\n            chat_tx: Some(chat_tx),",
    )
    text = replace_once(
        text,
        "                        Event::Packet(packet) => {\n"
        "                            use azalea::protocol::packets::game::ClientboundGamePacket;\n",
        "                        Event::Packet(packet) => {\n"
        "                            use azalea::protocol::packets::game::ClientboundGamePacket;\n"
        "                            if let Some(tx) = &state.packet_tx\n"
        "                                && let Some(line) = crate::f24_packet_line(packet.as_ref(), &bot)?\n"
        "                            {\n"
        "                                let _ = tx.send(line);\n"
        "                            }\n",
    )
    text = replace_once(
        text,
        "        self.simulation_distance = simulation_distance;\n"
        "        tracing::info!(\"Connected successfully and in game state\");",
        "        self.simulation_distance = simulation_distance;\n"
        "        self.packet_rx = Some(Arc::new(parking_lot::Mutex::new(packet_rx)));\n"
        "        tracing::info!(\"Connected successfully and in game state\");",
    )
    text = replace_once(
        text,
        "    /// Get the bot's current position\n",
        "    /// Clone the asynchronous client handle without holding its lock across an await.\n"
        "    pub fn client(&self) -> Result<Client> {\n"
        "        self.get_client()?\n"
        "            .as_ref()\n"
        "            .cloned()\n"
        "            .ok_or_else(|| anyhow::anyhow!(\"Bot not initialized\"))\n"
        "    }\n\n"
        "    /// Drain observed clientbound packets at a scenario phase boundary.\n"
        "    pub fn take_packet_lines(&self) -> Vec<String> {\n"
        "        let Some(rx) = &self.packet_rx else {\n"
        "            return Vec::new();\n"
        "        };\n"
        "        let rx = rx.lock();\n"
        "        std::iter::from_fn(|| rx.try_recv().ok()).collect()\n"
        "    }\n\n"
        "    /// Get the bot's current position\n",
    )
    path.write_text(text)


def instrument_manifest(path: Path, azalea_root: Path) -> None:
    text = path.read_text()
    azalea_root = azalea_root.resolve()
    text = replace_once(
        text,
        'azalea = { git = "https://github.com/azalea-rs/azalea", rev = "a8959f62" }',
        f'azalea = {{ path = "{azalea_root / "azalea"}" }}\n'
        f'azalea-buf = {{ path = "{azalea_root / "azalea-buf"}" }}',
    )
    # f24_client decodes simdnbt types exposed by Azalea's packet/component API.
    text = replace_once(text, "[dependencies]\n", '[dependencies]\nsimdnbt = "=0.10.0"\n')
    path.write_text(text)


if __name__ == '__main__':
    instrument_bot(Path(sys.argv[1]))
    instrument_manifest(Path(sys.argv[2]), Path(sys.argv[3]))
