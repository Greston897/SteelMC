#!/usr/bin/env python3
"""Load-test a SteelMC server with 100 bots that walk around, then collect the
MSPT profiler report.

The bots speak the real MC 26.3 wire protocol (handshake -> login -> config ->
play). They are NOT a full client: no chunk decoding, no physics. That is
deliberate and is what makes them cheap enough to run 100 of them from one
Python process. What they DO exercise on the server is the expensive part of
being a player:

  * the login/config/play handshake, registry sync, code-of-conduct,
  * chunk tracking + scheduling around a moving player (the real cost),
  * per-tick entity ticking, player movement, collision and travel,
  * player-vs-player tracking (all 100 see each other),
  * inventory broadcast, keep-alive, entity tracking broadcast.

Usage (on the Linux host that runs the server):

    python3 scripts/loadtest_100_bots.py

By default it starts nothing: it expects a server already listening. Point it
elsewhere with --host/--port, or let it boot the shipped binary for you with
--start-server /path/to/steel.

Requires only the Python 3 standard library.
"""

from __future__ import annotations

import argparse
import json
import math
import os
import random
import socket
import struct
import subprocess
import sys
import threading
import time
import zlib
from pathlib import Path

# ---------------------------------------------------------------------------
# Protocol constants (MC 26.3, protocol 777)
# ---------------------------------------------------------------------------

PROTOCOL_VERSION = 777
MC_VERSION = "26.3"

STATE_STATUS = 1
STATE_LOGIN = 2
STATE_CONFIG = 3
STATE_PLAY = 4

# Serverbound packet ids, taken from steel-registry/build_assets/packets.json.
SB_LOGIN_HELLO = 0x00
SB_LOGIN_KEY = 0x01
SB_LOGIN_ACKNOWLEDGED = 0x03

SB_CONFIG_CLIENT_INFORMATION = 0x00
SB_CONFIG_KEEP_ALIVE = 0x04
SB_CONFIG_PONG = 0x05
SB_CONFIG_SELECT_KNOWN_PACKS = 0x07
SB_CONFIG_ACCEPT_CODE_OF_CONDUCT = 0x09
SB_CONFIG_FINISH_CONFIGURATION = 0x03

SB_PLAY_ACCEPT_TELEPORTATION = 0x00
SB_PLAY_CHAT_COMMAND = 0x07
SB_PLAY_CLIENT_TICK_END = 0x0D
SB_PLAY_KEEP_ALIVE = 0x1C
SB_PLAY_PONG = 0x2D
SB_PLAY_MOVE_PLAYER_POS_ROT = 0x1F
SB_PLAY_PLAYER_LOADED = 0x2C
SB_PLAY_MOVE_PLAYER_STATUS_ONLY = 0x21

# Clientbound packet ids we care about.
CB_LOGIN_DISCONNECT = 0x00
CB_LOGIN_HELLO = 0x01
CB_LOGIN_FINISHED = 0x02
CB_LOGIN_COMPRESSION = 0x03

CB_CONFIG_DISCONNECT = 0x02
CB_CONFIG_FINISH_CONFIGURATION = 0x03
CB_CONFIG_KEEP_ALIVE = 0x04
CB_CONFIG_PING = 0x05
CB_CONFIG_SELECT_KNOWN_PACKS = 0x0F
CB_CONFIG_CODE_OF_CONDUCT = 0x14

CB_PLAY_LOGIN = 0x32
CB_PLAY_PLAYER_POSITION = 0x49
CB_PLAY_KEEP_ALIVE = 0x2D
CB_PLAY_PING = 0x3E
CB_PLAY_DISCONNECT = 0x20


# ---------------------------------------------------------------------------
# Minimal RSA / AES so the bot can do the vanilla encryption handshake.
#
# The server only enters the "no encryption" path when `encryption = false`.
# Real servers ship `encryption = true`, so a bot that cannot answer
# `CHello`/`SKey` never gets past login. This implements exactly the pieces
# vanilla needs: RSA-1024 PKCS#1 v1.5 encrypt, then AES-128-CFB8.
# ---------------------------------------------------------------------------


def _der_read(data: bytes, offset: int) -> tuple[int, bytes, int]:
    """Read one DER TLV. Returns (tag, value, next_offset)."""
    tag = data[offset]
    length = data[offset + 1]
    offset += 2
    if length & 0x80:
        count = length & 0x7F
        length = int.from_bytes(data[offset : offset + count], "big")
        offset += count
    return tag, data[offset : offset + length], offset + length


def parse_rsa_public_key(der: bytes) -> tuple[int, int]:
    """Extract (n, e) from an X.509 SubjectPublicKeyInfo RSA key."""
    tag, spki, _ = _der_read(der, 0)
    if tag != 0x30:
        raise ValueError("not a DER SEQUENCE")
    _, bit_string, _ = _der_read(spki, 0)  # AlgorithmIdentifier then BIT STRING
    # Walk: SEQUENCE { SEQUENCE(alg), BIT STRING }
    _, _, off = _der_read(spki, 0)
    tag, bit_string, _ = _der_read(spki, off)
    if tag != 0x03:
        raise ValueError("expected BIT STRING")
    inner = bit_string[1:]  # drop unused-bits byte
    tag, rsa_seq, _ = _der_read(inner, 0)
    if tag != 0x30:
        raise ValueError("expected RSA SEQUENCE")
    tag, n_bytes, off = _der_read(rsa_seq, 0)
    tag_e, e_bytes, _ = _der_read(rsa_seq, off)
    return int.from_bytes(n_bytes, "big"), int.from_bytes(e_bytes, "big")


def rsa_encrypt_pkcs1v15(n: int, e: int, message: bytes) -> bytes:
    """PKCS#1 v1.5 type-2 padding, then the raw RSA operation."""
    k = (n.bit_length() + 7) // 8
    if len(message) > k - 11:
        raise ValueError("message too long for RSA key")
    padding = bytearray()
    while len(padding) < k - len(message) - 3:
        byte = os.urandom(1)[0]
        if byte:
            padding.append(byte)
    block = b"\x00\x02" + bytes(padding) + b"\x00" + message
    return pow(int.from_bytes(block, "big"), e, n).to_bytes(k, "big")


# --- AES-128 core (encrypt-only; CFB needs nothing else) ---

_SBOX = bytes.fromhex(
    "637c777bf26b6fc53001672bfed7ab76ca82c97dfa5947f0add4a2af9ca472c0"
    "b7fd9326363ff7cc34a5e5f171d8311504c723c31896059a071280e2eb27b275"
    "09832c1a1b6e5aa0523bd6b329e32f8453d100ed20fcb15b6acbbe394a4c58cf"
    "d0efaafb434d338545f9027f503c9fa851a3408f929d38f5bcb6da2110fff3d2"
    "cd0c13ec5f974417c4a77e3d645d197360814fdc222a908846eeb814de5e0bdb"
    "e0323a0a4906245cc2d3ac629195e479e7c8376d8dd54ea96c56f4ea657aae08"
    "ba78252e1ca6b4c6e8dd741f4bbd8b8a703eb5664803f60e613557b986c11d9e"
    "e1f8981169d98e949b1e87e9ce5528df8ca1890dbfe6426841992d0fb054bb16"
)
_RCON = (0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80, 0x1B, 0x36)


def _aes_expand_key(key: bytes) -> list[list[int]]:
    """AES key schedule, returned as packed big-endian int32 words per round.

    Packing once here (instead of shifting four bytes together inside every
    round of every block) removes 16 shifts per round from the hot path.
    """
    nk = len(key) // 4
    nr = nk + 6
    words = [list(key[4 * i : 4 * i + 4]) for i in range(nk)]
    for i in range(nk, 4 * (nr + 1)):
        temp = words[i - 1][:]
        if i % nk == 0:
            temp = temp[1:] + temp[:1]
            temp = [_SBOX[b] for b in temp]
            temp[0] ^= _RCON[i // nk - 1]
        elif nk > 6 and i % nk == 4:
            temp = [_SBOX[b] for b in temp]
        words.append([words[i - nk][j] ^ temp[j] for j in range(4)])

    rounds = []
    for r in range(nr + 1):
        base = 4 * r
        rounds.append(
            [(words[base][0] << 24) | (words[base][1] << 16) | (words[base][2] << 8) | words[base][3],
             (words[base + 1][0] << 24) | (words[base + 1][1] << 16) | (words[base + 1][2] << 8) | words[base + 1][3],
             (words[base + 2][0] << 24) | (words[base + 2][1] << 16) | (words[base + 2][2] << 8) | words[base + 2][3],
             (words[base + 3][0] << 24) | (words[base + 3][1] << 16) | (words[base + 3][2] << 8) | words[base + 3][3]]
        )
    return rounds


def _xtime(a: int) -> int:
    return ((a << 1) ^ 0x1B) & 0xFF if a & 0x80 else a << 1


def _build_tables() -> tuple[list[int], list[int], list[int], list[int]]:
    """Precompute the four T-boxes: Te0[b] packs S[b]*{2,1,1,3} as one int32.

    Using them turns a round into 16 table lookups plus xors, and lets the
    byte extractions stay as shifts instead of per-byte SBOX indexing.
    """
    te0, te1, te2, te3 = [], [], [], []
    for b in range(256):
        s = _SBOX[b]
        s2 = _xtime(s)
        s3 = s2 ^ s
        word = (s2 << 24) | (s << 16) | (s << 8) | s3
        te0.append(word)
        te1.append(((word >> 8) | (word << 24)) & 0xFFFFFFFF)
        te2.append(((word >> 16) | (word << 16)) & 0xFFFFFFFF)
        te3.append(((word >> 24) | (word << 8)) & 0xFFFFFFFF)
    return te0, te1, te2, te3


_TE0, _TE1, _TE2, _TE3 = _build_tables()


def _aes_encrypt_block(round_keys: list[list[int]], block: bytes) -> bytes:
    """T-table AES-128 encrypt of exactly one block.

    Round keys arrive packed as int32 words, and the state stays in four
    packed int32 words for the whole cipher, so a round is 16 table lookups
    plus four XORs and no per-byte array indexing.
    """
    rk = round_keys[0]
    s0 = int.from_bytes(block[0:4], "big") ^ rk[0]
    s1 = int.from_bytes(block[4:8], "big") ^ rk[1]
    s2 = int.from_bytes(block[8:12], "big") ^ rk[2]
    s3 = int.from_bytes(block[12:16], "big") ^ rk[3]

    te0 = _TE0
    te1 = _TE1
    te2 = _TE2
    te3 = _TE3
    last = len(round_keys) - 1
    for rnd in range(1, last):
        rk = round_keys[rnd]
        s0, s1, s2, s3 = (
            te0[s0 >> 24] ^ te1[(s1 >> 16) & 0xFF] ^ te2[(s2 >> 8) & 0xFF] ^ te3[s3 & 0xFF] ^ rk[0],
            te0[s1 >> 24] ^ te1[(s2 >> 16) & 0xFF] ^ te2[(s3 >> 8) & 0xFF] ^ te3[s0 & 0xFF] ^ rk[1],
            te0[s2 >> 24] ^ te1[(s3 >> 16) & 0xFF] ^ te2[(s0 >> 8) & 0xFF] ^ te3[s1 & 0xFF] ^ rk[2],
            te0[s3 >> 24] ^ te1[(s0 >> 16) & 0xFF] ^ te2[(s1 >> 8) & 0xFF] ^ te3[s2 & 0xFF] ^ rk[3],
        )

    rk = round_keys[last]
    sb = _SBOX
    o0 = ((sb[s0 >> 24] << 24) | (sb[(s1 >> 16) & 0xFF] << 16) | (sb[(s2 >> 8) & 0xFF] << 8) | sb[s3 & 0xFF]) ^ rk[0]
    o1 = ((sb[s1 >> 24] << 24) | (sb[(s2 >> 16) & 0xFF] << 16) | (sb[(s3 >> 8) & 0xFF] << 8) | sb[s0 & 0xFF]) ^ rk[1]
    o2 = ((sb[s2 >> 24] << 24) | (sb[(s3 >> 16) & 0xFF] << 16) | (sb[(s0 >> 8) & 0xFF] << 8) | sb[s1 & 0xFF]) ^ rk[2]
    o3 = ((sb[s3 >> 24] << 24) | (sb[(s0 >> 16) & 0xFF] << 16) | (sb[(s1 >> 8) & 0xFF] << 8) | sb[s2 & 0xFF]) ^ rk[3]
    return (o0.to_bytes(4, "big") + o1.to_bytes(4, "big")
            + o2.to_bytes(4, "big") + o3.to_bytes(4, "big"))


class AesCfb8:
    """AES-128-CFB8 for the vanilla play stream.

    The textbook form calls AES once per byte, which is ~620 us for a 37-byte
    packet in pure Python and would burn 1.2 cores for 100 bots at 20 Hz.

    `encrypt` has an exact shortcut: CFB8's keystream depends *only* on past
    ciphertext, never on the plaintext being encrypted now. So the whole
    frame's keystream can be produced up front, and producing it is just
    "AES(shift) first byte, shift one byte in, repeat" — which is what the
    loop does anyway. The win is that `encrypt` no longer has to touch the
    shift register per byte; it builds the keystream with a tight local loop
    and then XORs the whole frame in one C-level operation via int.from_bytes.

    `decrypt` cannot use that trick (its inputs are the ciphertext bytes, which
    are exactly what advances the register), so it stays per byte. Bots mostly
    send, and inbound packets are tiny, so this is the right side to speed up.
    """

    def __init__(self, key: bytes, iv: bytes):
        self._round_keys = _aes_expand_key(key)
        self._shift = bytearray(iv)

    def encrypt(self, data: bytes) -> bytes:
        if not data:
            return b""
        rk = self._round_keys
        enc = _aes_encrypt_block
        shift = int.from_bytes(self._shift, "big")
        mask = (1 << 128) - 1

        keystream = bytearray(len(data))
        for i in range(len(data)):
            keystream[i] = enc(rk, shift.to_bytes(16, "big"))[0]
            # Advance the register with the *ciphertext* byte. The ciphertext
            # byte is plaintext[i] ^ keystream[i], and plaintext is known here
            # because this is encryption.
            shift = ((shift << 8) & mask) | (data[i] ^ keystream[i])

        self._shift = bytearray(shift.to_bytes(16, "big"))
        value = int.from_bytes(data, "big") ^ int.from_bytes(bytes(keystream), "big")
        return value.to_bytes(len(data), "big")

    def decrypt(self, data: bytes) -> bytes:
        if not data:
            return b""
        rk = self._round_keys
        enc = _aes_encrypt_block
        shift = int.from_bytes(self._shift, "big")
        mask = (1 << 128) - 1
        out = bytearray(len(data))
        for i, byte in enumerate(data):
            plain = byte ^ enc(rk, shift.to_bytes(16, "big"))[0]
            out[i] = plain
            shift = ((shift << 8) & mask) | byte
        self._shift = bytearray(shift.to_bytes(16, "big"))
        return bytes(out)


# ---------------------------------------------------------------------------
# VarInt / framing helpers
# ---------------------------------------------------------------------------


def write_varint(value: int) -> bytes:
    value &= 0xFFFFFFFF
    out = bytearray()
    while True:
        byte = value & 0x7F
        value >>= 7
        out.append(byte | (0x80 if value else 0))
        if not value:
            return bytes(out)


def read_varint(buf: bytes, offset: int) -> tuple[int, int]:
    result = 0
    for shift in range(0, 35, 7):
        if offset >= len(buf):
            raise EOFError("truncated VarInt")
        byte = buf[offset]
        offset += 1
        result |= (byte & 0x7F) << shift
        if byte < 0x80:
            if result >= 0x80000000:
                result -= 0x100000000
            return result, offset
    raise ValueError("oversized VarInt")


def write_string(text: str) -> bytes:
    raw = text.encode()
    return write_varint(len(raw)) + raw


class Buffer:
    """Tiny cursor over a packet body."""

    def __init__(self, data: bytes):
        self.data = data
        self.pos = 0

    def varint(self) -> int:
        value, self.pos = read_varint(self.data, self.pos)
        return value

    def string(self) -> str:
        length = self.varint()
        raw = self.data[self.pos : self.pos + length]
        self.pos += length
        return raw.decode("utf-8", "replace")

    def take(self, count: int) -> bytes:
        raw = self.data[self.pos : self.pos + count]
        self.pos += count
        return raw

    def f64(self) -> float:
        return struct.unpack(">d", self.take(8))[0]

    def f32(self) -> float:
        return struct.unpack(">f", self.take(4))[0]

    def i64(self) -> int:
        return struct.unpack(">q", self.take(8))[0]

    def u8(self) -> int:
        return self.take(1)[0]

    def u16(self) -> int:
        return struct.unpack(">H", self.take(2))[0]

    def remaining(self) -> int:
        return len(self.data) - self.pos


# ---------------------------------------------------------------------------
# RCON
# ---------------------------------------------------------------------------


class Rcon:
    def __init__(self, host: str, port: int, password: str, timeout: float = 20.0):
        self.stream = socket.create_connection((host, port), timeout=timeout)
        self.ident = 0
        self.stream.settimeout(timeout)
        ident, kind, _ = self.exchange(3, password)
        if ident == -1 or kind != 2:
            self.close()
            raise PermissionError("RCON authentication rejected")

    def exchange(self, kind: int, body: str) -> tuple[int, int, str]:
        self.ident += 1
        data = struct.pack("<ii", self.ident, kind) + body.encode() + b"\0\0"
        self.stream.sendall(struct.pack("<i", len(data)) + data)
        header = self._exact(4)
        (length,) = struct.unpack("<i", header)
        if not 10 <= length <= 8 * 1024 * 1024:
            raise ValueError(f"invalid RCON frame length {length}")
        payload = self._exact(length)
        ident, kind = struct.unpack("<ii", payload[:8])
        return ident, kind, payload[8:-2].decode("utf-8", "replace")

    def _exact(self, size: int) -> bytes:
        result = bytearray()
        while len(result) < size:
            chunk = self.stream.recv(size - len(result))
            if not chunk:
                raise EOFError("RCON connection closed")
            result.extend(chunk)
        return bytes(result)

    def command(self, text: str) -> str:
        ident, kind, body = self.exchange(2, text)
        if kind != 0:
            raise RuntimeError(f"RCON command failed: {text!r} -> {kind}")
        return body

    def close(self) -> None:
        try:
            self.stream.close()
        except OSError:
            pass


# ---------------------------------------------------------------------------
# Bot
# ---------------------------------------------------------------------------


class Bot(threading.Thread):
    """One fake player.

    Movement model: random-walk around a per-bot anchor, 20 position updates a
    second. No physics, so the bot never falls out of the world; the server
    still runs collision, travel, chunk tracking and entity tracking for it.
    """

    def __init__(
        self,
        index: int,
        host: str,
        port: int,
        anchor: tuple[float, float, float],
        *,
        roam_radius: float,
        stop: threading.Event,
        verbose: bool = False,
    ):
        super().__init__(daemon=True, name=f"bot-{index}")
        self.index = index
        self.host = host
        self.port = port
        self.anchor = anchor
        self.roam_radius = roam_radius
        self.stop = stop
        self.verbose = verbose

        self.sock: socket.socket | None = None
        self.compression = -1
        self.cipher: AesCfb8 | None = None
        self._buf = bytearray()
        self.state = STATE_LOGIN
        self.loaded = False
        # Stage the bot has reached, for diagnostics: 0=connect 1=login
        # 2=config 3=play-waiting 4=in-world. Reported when a run ends with
        # nobody in, which is otherwise indistinguishable from "never connected".
        self.stage = 0
        self.stage_note = ""

        self.x, self.y, self.z = anchor
        self.yaw = 0.0
        self.pitch = 0.0

        self.teleport_id: int | None = None
        self.last_teleport_answer = 0.0
        self.angle = random.random() * math.tau
        self.leg = 0
        self.leg_frames = 0

        self.error: str | None = None
        self.packets_in = 0
        self.disconnected = False
        self._lock = threading.Lock()

    # -- framing ----------------------------------------------------------

    def _send(self, state: int, packet_id: int, body: bytes) -> None:
        if self.sock is None:
            return
        # Inner payload of the length-prefixed frame.
        data = write_varint(packet_id) + body
        if self.compression > 0 and len(data) >= self.compression:
            data = write_varint(len(data)) + zlib.compress(data)
        elif self.compression >= 0:
            data = write_varint(0) + data
        packet = write_varint(len(data)) + data
        if self.cipher is not None:
            packet = self.cipher.encrypt(packet)
        with self._lock:
            self.sock.sendall(packet)

    def _fill(self) -> None:
        """Pull one chunk off the socket and decrypt it into the plaintext buffer.

        Decryption has to happen once per received chunk and the result has to
        be kept, because CFB8 is a stream cipher: decrypting the same bytes
        twice, or decrypting a short read separately from the rest of its
        chunk, knocks the shift register out of step and every later packet is
        garbage. The plaintext buffer is what `_read_exact` consumes.
        """
        chunk = self.sock.recv(8192)
        if not chunk:
            raise EOFError("connection closed by server")
        if self.cipher is not None:
            chunk = self.cipher.decrypt(chunk)
        self._buf.extend(chunk)

    def _read_exact(self, size: int) -> bytes:
        while len(self._buf) < size:
            self._fill()
        out = bytes(self._buf[:size])
        del self._buf[:size]
        return out

    def _recv(self) -> tuple[int, Buffer]:
        """Read one packet and return (id, body). Handles compression."""
        length, _ = read_varint(self._read_exact_varint_bytes(), 0)
        payload = self._read_exact(length)
        if self.compression >= 0:
            data_len, offset = read_varint(payload, 0)
            if data_len != 0:
                payload = zlib.decompress(payload[offset:])
            else:
                payload = payload[offset:]
        packet_id, offset = read_varint(payload, 0)
        self.packets_in += 1
        return packet_id, Buffer(payload[offset:])

    def _read_exact_varint_bytes(self, count: int = 5) -> bytes:
        """Read up to `count` bytes but stop at the VarInt terminator."""
        raw = bytearray()
        for _ in range(count):
            raw += self._read_exact(1)
            if raw[-1] < 0x80:
                break
        return bytes(raw)

    # -- login ------------------------------------------------------------

    def _handshake(self) -> None:
        host = "localhost"
        body = (
            write_varint(PROTOCOL_VERSION)
            + write_string(host)
            + struct.pack(">H", self.port)
            + write_varint(STATE_LOGIN)
        )
        self.sock.sendall(write_varint(len(write_varint(0x00) + body)) + write_varint(0x00) + body)

        # Offline mode: hello with an all-zero UUID, the server assigns one.
        name = f"LoadBot{self.index:03d}"
        hello = write_string(name) + bytes(16)
        self._send(STATE_LOGIN, SB_LOGIN_HELLO, hello)

    def _run_login(self) -> None:
        while True:
            packet_id, body = self._recv()
            if packet_id == CB_LOGIN_DISCONNECT:
                raise RuntimeError(f"login disconnect: {body.string()}")
            if packet_id == CB_LOGIN_COMPRESSION:
                self.compression = body.varint()
                continue
            if packet_id == CB_LOGIN_FINISHED:
                self.state = STATE_CONFIG
                self._send(STATE_LOGIN, SB_LOGIN_ACKNOWLEDGED, b"")
                return
            if packet_id == CB_LOGIN_HELLO:
                self._answer_encryption_request(body)
                continue

    def _answer_encryption_request(self, body: Buffer) -> None:
        """Vanilla `ClientHandshakePacketListenerImpl.handleHello`.

        RSA-encrypt a fresh 16-byte secret and the server's 4-byte challenge,
        send them back as `SKey`, then switch the whole stream to AES-128-CFB8
        using the shared secret.
        """
        server_id = body.string()
        public_key = body.take(body.varint())
        challenge = body.take(body.varint())
        online = body.u8()

        n, e = parse_rsa_public_key(public_key)
        secret = os.urandom(16)
        enc_secret = rsa_encrypt_pkcs1v15(n, e, secret)
        enc_challenge = rsa_encrypt_pkcs1v15(n, e, challenge)

        reply = write_varint(len(enc_secret)) + enc_secret
        reply += write_varint(len(enc_challenge)) + enc_challenge
        self._send(STATE_LOGIN, SB_LOGIN_KEY, reply)

        # Steel flips its *write* cipher as soon as the SKey handler sends
        # `ConnectionUpdate::EnableEncryption` (`tcp_client.rs`, the writer task
        # calls `writer.set_encryption` right then), so `login_finished` is
        # already encrypted on the wire. The bot must switch here, before it
        # reads anything else.
        self.cipher = AesCfb8(secret, secret)

        if online:
            raise RuntimeError(
                "server is in online mode; bots cannot complete Mojang authentication "
                "(set online_mode = false for the load test)"
            )

    # -- configuration ----------------------------------------------------

    def _run_config(self) -> None:
        while True:
            packet_id, body = self._recv()
            if packet_id == CB_CONFIG_DISCONNECT:
                raise RuntimeError(f"config disconnect: {body.string()}")
            if packet_id == CB_CONFIG_KEEP_ALIVE:
                keep = body.i64()
                self._send(STATE_CONFIG, SB_CONFIG_KEEP_ALIVE, struct.pack(">q", keep))
                continue
            if packet_id == CB_CONFIG_PING:
                ping = struct.unpack(">i", body.take(4))[0]
                self._send(STATE_CONFIG, SB_CONFIG_PONG, struct.pack(">i", ping))
                continue
            if packet_id == CB_CONFIG_SELECT_KNOWN_PACKS:
                count = body.varint()
                packs = []
                for _ in range(count):
                    packs.append((body.string(), body.string(), body.string()))
                # Echo the exact list: that negotiates the elided registry form.
                out = bytearray(write_varint(len(packs)))
                for namespace, ident, version in packs:
                    out += write_string(namespace) + write_string(ident) + write_string(version)
                self._send(STATE_CONFIG, SB_CONFIG_SELECT_KNOWN_PACKS, bytes(out))
                self._send_client_information()
                continue
            if packet_id == CB_CONFIG_CODE_OF_CONDUCT:
                self._send(STATE_CONFIG, SB_CONFIG_ACCEPT_CODE_OF_CONDUCT, b"")
                continue
            if packet_id == CB_CONFIG_FINISH_CONFIGURATION:
                self._send(STATE_CONFIG, SB_CONFIG_FINISH_CONFIGURATION, b"")
                self.state = STATE_PLAY
                return

    def _send_client_information(self) -> None:
        body = (
            write_string("en_us")
            + struct.pack(">b", 12)  # view distance
            + write_varint(0)  # full chat
            + b"\x01"  # chat colors
            + b"\x00"  # model customization
            + write_varint(1)  # main hand = right
            + b"\x00"  # text filtering
            + b"\x01"  # allows listing
            + write_varint(0)  # all particles
        )
        self._send(STATE_CONFIG, SB_CONFIG_CLIENT_INFORMATION, body)

    # -- play -------------------------------------------------------------

    def _handle_play(self, packet_id: int, body: Buffer) -> None:
        if packet_id == CB_PLAY_LOGIN:
            self._on_joined()
        elif packet_id == CB_PLAY_PLAYER_POSITION:
            teleport_id = body.varint()
            x = body.f64()
            y = body.f64()
            z = body.f64()
            body.f64()  # vx
            body.f64()  # vy
            body.f64()  # vz
            yaw = body.f32()
            pitch = body.f32()
            body.varint()  # relatives
            self.x, self.y, self.z = x, y, z
            self.yaw, self.pitch = yaw, pitch
            self.teleport_id = teleport_id
            self._answer_teleport()
        elif packet_id == CB_PLAY_KEEP_ALIVE:
            keep = body.i64()
            self._send(STATE_PLAY, SB_PLAY_KEEP_ALIVE, struct.pack(">q", keep))
        elif packet_id == CB_PLAY_PING:
            # Play-state ping carries an i64; config-state ping carries an i32.
            self._send(STATE_PLAY, SB_PLAY_PONG, struct.pack(">q", body.i64()))
        elif packet_id == CB_PLAY_DISCONNECT:
            self.disconnected = True
            raise RuntimeError(f"play disconnect: {body.string()[:200]}")

    def _on_joined(self) -> None:
        if self.loaded:
            return
        self.loaded = True
        self.stage = 4
        self._send(STATE_PLAY, SB_PLAY_PLAYER_LOADED, b"")

    def _answer_teleport(self) -> None:
        if self.teleport_id is None:
            return
        self._send(STATE_PLAY, SB_PLAY_ACCEPT_TELEPORTATION, write_varint(self.teleport_id))
        self.teleport_id = None
        self.last_teleport_answer = time.monotonic()

    def _step(self) -> None:
        """One 50 ms of the bot's own life: pick a direction, send a move."""
        now = time.monotonic()
        self.leg_frames -= 1
        if self.leg_frames <= 0:
            self.leg = random.randint(10, 40)
            self.leg_frames = self.leg
            self.angle += random.uniform(-1.2, 1.2)

        # Keep the walk inside the roam radius around the anchor.
        dist = math.hypot(self.x - self.anchor[0], self.z - self.anchor[2])
        if dist > self.roam_radius:
            self.angle = math.atan2(self.anchor[0] - self.x, self.anchor[2] - self.z) + random.uniform(-0.3, 0.3)

        speed = random.uniform(0.15, 0.32)
        self.x += math.sin(self.angle) * speed
        self.z += math.cos(self.angle) * speed
        # Small vertical wobble so the server keeps re-evaluating on_ground.
        self.y += random.uniform(-0.02, 0.02)

        body = (
            struct.pack(">ddd", self.x, self.y, self.z)
            + struct.pack(">ff", self.yaw, self.pitch)
            + b"\x01"  # on ground
        )
        self._send(STATE_PLAY, SB_PLAY_MOVE_PLAYER_POS_ROT, body)
        self._send(STATE_PLAY, SB_PLAY_CLIENT_TICK_END, b"")

    def run(self) -> None:
        try:
            self.sock = socket.create_connection((self.host, self.port), timeout=30)
            self.sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
            self.sock.settimeout(60)
            self._handshake()
            self.stage = 1
            self._run_login()
            self.stage = 2
            self._run_config()
            self.stage = 3

            # Pump packets and move on a 50 ms cadence, in one thread.
            while not self.stop.is_set():
                deadline = time.monotonic() + 0.05
                while time.monotonic() < deadline:
                    self.sock.settimeout(max(0.005, deadline - time.monotonic()))
                    try:
                        packet_id, body = self._recv()
                    except socket.timeout:
                        break
                    self._handle_play(packet_id, body)
                self.sock.settimeout(5)
                self._step()

                # Accept the spawn teleport even if we never saw the packet
                # (it can arrive before the play-state join packet).
                if self.teleport_id is not None:
                    self._answer_teleport()
        except Exception as error:  # noqa: BLE001 - surfaced in the summary
            self.stage_note = f"failed at stage {self.stage}"
            self.error = f"{type(error).__name__}: {error} (stage {self.stage})"
            if self.verbose:
                print(f"[bot {self.index}] {self.error}", file=sys.stderr)
        finally:
            try:
                if self.sock is not None:
                    self.sock.close()
            except OSError:
                pass


# ---------------------------------------------------------------------------
# Orchestration
# ---------------------------------------------------------------------------


def grid_anchor(index: int, spacing: float, columns: int) -> tuple[float, float, float]:
    row, column = divmod(index, columns)
    return (column * spacing, 64.0, row * spacing)


def wait_for_port(host: str, port: int, timeout: float) -> bool:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            with socket.create_connection((host, port), timeout=2):
                return True
        except OSError:
            time.sleep(0.5)
    return False


def collect_report(rcon: Rcon, outdir: Path, label: str) -> Path | None:
    """Pull the /msptcheck console dump and save it verbatim."""
    try:
        report = rcon.command("msptcheck")
    except Exception as error:  # noqa: BLE001
        print(f"  ! msptcheck failed: {error}", file=sys.stderr)
        return None
    if not report.strip():
        print("  ! msptcheck returned nothing (profiler disabled?)", file=sys.stderr)
        return None
    outdir.mkdir(parents=True, exist_ok=True)
    path = outdir / f"mspt-{label}.txt"
    path.write_text(report, encoding="utf-8")
    return path


def summarize_report(path: Path) -> dict:
    """Parse the header and every TOP row of a `/msptcheck` console dump.

    Column order matches `append_table_and_hints` in
    steel-core/src/server/mspt_profiler/mod.rs:
    rank | cat | scope | process | avg_ms/t | p95 | max | max_call | share% |
    calls/t | ticks | total | code_location
    """
    text = path.read_text(encoding="utf-8")
    header: dict[str, str] = {}
    rows: list[dict] = []

    for line in text.splitlines():
        if line.startswith("status="):
            for field in line.split():
                if "=" in field:
                    key, value = field.split("=", 1)
                    header[key] = value
        elif line.startswith("#") and "|" in line:
            parts = [part.strip() for part in line.split("|")]
            if len(parts) < 12:
                continue
            try:
                rows.append(
                    {
                        "rank": int(parts[0].lstrip("#").strip()),
                        "category": parts[1],
                        "scope": parts[2],
                        "process": parts[3],
                        "avg_ms_per_tick": float(parts[4]),
                        "p95_ms": float(parts[5]),
                        "max_ms": float(parts[6]),
                        "max_call_ms": float(parts[7]),
                        "share_percent": float(parts[8].rstrip("%")),
                        "calls_per_tick": float(parts[9]),
                        "ticks": int(parts[10]),
                        "total_ms": float(parts[11]),
                        "code_location": parts[12] if len(parts) > 12 else "",
                    }
                )
            except ValueError:
                continue

    return {"header": header, "rows": rows}


def print_top(rows: list[dict], limit: int = 20) -> None:
    print(f"  {'rank':>4}  {'process':<28} {'avg_ms/t':>9} {'p95':>8} {'max':>9} {'share':>7}")
    for row in rows[:limit]:
        print(
            f"  {row['rank']:>4}  {row['process'][:28]:<28} "
            f"{row['avg_ms_per_tick']:>9.4f} {row['p95_ms']:>8.4f} "
            f"{row['max_ms']:>9.4f} {row['share_percent']:>6.1f}%"
        )


def run_diagnose(args) -> int:
    """Connect one bot and narrate every step.

    This exists because "the connection was accepted but no player appeared"
    has a dozen possible causes (online mode, encryption, compression,
    server-full, duplicate UUID, a config kick) and the server log does not say
    which. One traced bot does.
    """
    print(f"diagnose: {args.host}:{args.port} (rcon {args.rcon_port})")
    stop = threading.Event()
    bot = Bot(0, args.host, args.port, (0.0, 64.0, 0.0), roam_radius=0.0, stop=stop, verbose=True)

    original_recv = bot._recv
    original_send = bot._send

    def traced_recv() -> tuple[int, Buffer]:
        packet_id, body = original_recv()
        print(
            f"  <- cb {hex(packet_id)} ({len(body.data)} bytes) "
            f"[stage {bot.stage} comp={bot.compression} enc={bot.cipher is not None}]",
            flush=True,
        )
        return packet_id, body

    def traced_send(state: int, packet_id: int, body: bytes) -> None:
        print(
            f"  -> sb {hex(packet_id)} ({len(body)} bytes) "
            f"[comp={bot.compression} enc={bot.cipher is not None}]",
            flush=True,
        )
        original_send(state, packet_id, body)

    bot._recv = traced_recv
    bot._send = traced_send

    bot.start()
    deadline = time.monotonic() + 45.0
    while time.monotonic() < deadline:
        if bot.loaded or bot.error or not bot.is_alive():
            break
        time.sleep(0.5)
    stop.set()

    print()
    if bot.loaded:
        print(f"RESULT: joined the world (stage {bot.stage}, {bot.packets_in} packets in)")
        print("The protocol path works; if a 100-bot run still shows nobody in,")
        print("the server is refusing or dropping them (max_players, whitelist,")
        print("duplicate names, or the server log will say).")
        return 0

    print(f"RESULT: did NOT join (stage {bot.stage})")
    if bot.error:
        print(f"  error: {bot.error}")
    else:
        print("  no error: the server stopped answering")
    print()
    print("stage meaning: 0=connecting 1=login 2=configuration 3=waiting for play login 4=in world")
    print("Look at loadtest-run/server.log for the same moment.")
    return 1


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Load-test SteelMC with 100 walking bots and dump the MSPT profiler report."
    )
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--port", type=int, default=25565)
    parser.add_argument("--rcon-port", type=int, default=25575)
    parser.add_argument("--rcon-password", default=os.environ.get("STEEL_RCON_PASSWORD", ""))
    parser.add_argument("--bots", type=int, default=100)
    parser.add_argument("--duration", type=float, default=120.0, help="seconds of walking")
    parser.add_argument("--ramp", type=float, default=25.0, help="seconds to spread the logins over")
    parser.add_argument("--spacing", type=float, default=4.0, help="blocks between bot anchors")
    parser.add_argument("--columns", type=int, default=10)
    parser.add_argument("--roam-radius", type=float, default=8.0)
    parser.add_argument("--out", default="loadtest-out")
    parser.add_argument("--start-server", metavar="BINARY", default=None,
                        help="boot this server binary first and stop it afterwards")
    parser.add_argument("--start-args", default="", help="extra args for --start-server")
    parser.add_argument("--boot-timeout", type=float, default=180.0)
    parser.add_argument("--verbose", action="store_true")
    parser.add_argument(
        "--diagnose",
        action="store_true",
        help="connect a single bot and trace every packet/stage, then exit",
    )
    args = parser.parse_args()

    outdir = Path(args.out)
    outdir.mkdir(parents=True, exist_ok=True)

    if args.diagnose:
        return run_diagnose(args)

    server: subprocess.Popen | None = None
    if args.start_server:
        log = (outdir / "server.log").open("wb")
        server = subprocess.Popen(
            [args.start_server, *args.start_args.split()],
            stdout=log,
            stderr=subprocess.STDOUT,
            stdin=subprocess.DEVNULL,
        )
        print(f"started server pid={server.pid}, waiting for port {args.port} ...")
        if not wait_for_port(args.host, args.port, args.boot_timeout):
            print("server did not open its port in time; see", outdir / "server.log", file=sys.stderr)
            server.terminate()
            return 1

    stop = threading.Event()
    bots = [
        Bot(
            index,
            args.host,
            args.port,
            grid_anchor(index, args.spacing, args.columns),
            roam_radius=args.roam_radius,
            stop=stop,
            verbose=args.verbose,
        )
        for index in range(args.bots)
    ]

    print(f"spawning {args.bots} bots over {args.ramp:.0f}s ...")
    for position, bot in enumerate(bots):
        bot.start()
        if args.ramp > 0 and position < len(bots) - 1:
            time.sleep(args.ramp / max(1, len(bots) - 1))

    join_deadline = time.monotonic() + args.boot_timeout
    last_report = 0.0
    while time.monotonic() < join_deadline:
        joined = sum(1 for bot in bots if bot.loaded)
        if joined >= args.bots:
            break
        # A silent wait is impossible to diagnose: show which stage the bots
        # are stuck on, once a second, so a stalled run says why it stalled.
        if time.monotonic() - last_report >= 2.0:
            last_report = time.monotonic()
            stages = [0, 0, 0, 0, 0]
            for bot in bots:
                if bot.stage < len(stages):
                    stages[bot.stage] += 1
            print(
                f"  joining: {joined}/{args.bots} in world | "
                f"connecting={stages[0]} login={stages[1]} config={stages[2]} "
                f"play-wait={stages[3]} | failed={sum(1 for b in bots if b.error)}",
                flush=True,
            )
        time.sleep(1.0)
    joined = sum(1 for bot in bots if bot.loaded)
    failed = [bot for bot in bots if bot.error]

    print(f"joined: {joined}/{args.bots}")
    if failed:
        print(f"failed: {len(failed)} (first: {failed[0].error})", file=sys.stderr)

    if joined == 0:
        # Nothing got in. Print every distinct failure so the next step is
        # obvious instead of "accepted a connection and nothing happened".
        seen: dict[str, int] = {}
        for bot in failed:
            key = bot.error.split(" (stage")[0] if bot.error else "no error, stalled"
            seen[key] = seen.get(key, 0) + 1
        still = [bot for bot in bots if not bot.error and not bot.loaded]
        stages = {stage: sum(1 for b in still if b.stage == stage) for stage in range(5)}
        print(
            "no bot reached the world.\n"
            f"  stalled (no error): {len(still)} by stage {dict(sorted(stages.items()))}\n"
            "  (stage 0=connect 1=login 2=config 3=waiting-for-play-login 4=in world)",
            file=sys.stderr,
        )
        for reason, count in sorted(seen.items(), key=lambda kv: -kv[1]):
            print(f"  {count:>3}x {reason}", file=sys.stderr)
        print(
            "\n  Check loadtest-run/server.log for the matching server-side reason.",
            file=sys.stderr,
        )
        stop.set()
        _stop_server(server)
        return 1

    # Warm-up so the profiler samples a steady state, not the login storm.
    print("warming up 15s ...")
    time.sleep(15.0)

    rcon: Rcon | None = None
    if args.rcon_password:
        try:
            rcon = Rcon(args.host, args.rcon_port, args.rcon_password)
            print(f"RCON ok, online players: {rcon.command('list').strip()}")
        except Exception as error:  # noqa: BLE001
            print(f"RCON unavailable ({error}); skipping pre-run report", file=sys.stderr)

    if rcon is not None:
        collect_report(rcon, outdir, "warmup")

    print(f"walking for {args.duration:.0f}s ...")
    started = time.monotonic()
    sample_path = outdir / "samples.jsonl"
    with sample_path.open("w", encoding="utf-8") as samples:
        while time.monotonic() - started < args.duration:
            time.sleep(10.0)
            alive = sum(1 for bot in bots if not bot.error and not bot.disconnected)
            elapsed = round(time.monotonic() - started, 1)
            entry = {
                "t": elapsed,
                "alive": alive,
                "packets_in": sum(bot.packets_in for bot in bots),
            }
            if rcon is not None:
                try:
                    entry["list"] = rcon.command("list").strip()
                except Exception:  # noqa: BLE001
                    entry["list"] = None
            samples.write(json.dumps(entry) + "\n")
            samples.flush()
            print(f"  t={elapsed}s alive={alive}/{args.bots}")

    report_path = None
    if rcon is not None:
        report_path = collect_report(rcon, outdir, "under-load")
        if report_path is not None:
            print(f"report: {report_path}")

    stop.set()
    for bot in bots:
        bot.join(timeout=5.0)
    if rcon is not None:
        rcon.close()

    survivors = sum(1 for bot in bots if not bot.error)
    print(f"survived: {survivors}/{args.bots}")

    summary = {
        "bots_requested": args.bots,
        "bots_joined": joined,
        "bots_survived": survivors,
        "duration_s": args.duration,
        "errors": [{"bot": bot.index, "error": bot.error} for bot in bots if bot.error][:20],
    }
    if report_path is not None:
        report = summarize_report(report_path)
        summary["report"] = report
        header = report["header"]
        print(
            f"  ticks={header.get('ticks', '?')} "
            f"overloaded_gt_50ms={header.get('overloaded_gt_50ms', '?')} "
            f"tracked={header.get('tracked_processes', '?')}"
        )
        print_top(report["rows"])
    (outdir / "summary.json").write_text(json.dumps(summary, indent=2), encoding="utf-8")
    print(f"summary: {outdir / 'summary.json'}")

    _stop_server(server)
    return 0 if survivors == args.bots else 2


def _stop_server(server: subprocess.Popen | None) -> None:
    if server is None:
        return
    server.terminate()
    try:
        server.wait(timeout=30)
    except subprocess.TimeoutExpired:
        server.kill()


if __name__ == "__main__":
    sys.exit(main())
