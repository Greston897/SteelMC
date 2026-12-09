#!/usr/bin/env python3
"""Publish complete CI job logs where they can always be read.

GitHub's log download endpoint (`results-receiver.actions.githubusercontent.com`)
and the artifact store (`*.blob.core.windows.net`) are unreachable from some
environments, and an annotated `run` step only surfaces the first ten lines.
Commit comments are served by the regular REST API, so the *whole* log goes
there: chunked, ANSI-stripped, and compressed when a log outgrows a comment.

Comment format::

    CI_FULL_LOG_V1 <digest> <part>/<total> <label>
    <content>

`CI_FULL_LOG_V1` is plain markdown; `CI_FULL_LOG_V1Z` is zlib+base64 of the same
markdown, used when the text is too large to post verbatim::

    python3 -c "import base64, zlib, sys; \
        print(zlib.decompress(base64.b64decode(sys.stdin.read())).decode())"

Usage::

    publish_full_logs.py LABEL [LOG_GLOB ...]

With no globs it publishes every `/tmp/*.log`, which is where the workflows tee
their cargo output.
"""

from __future__ import annotations

import base64
import glob
import hashlib
import json
import os
import re
import sys
import urllib.error
import urllib.request
import zlib
from pathlib import Path

ANSI = re.compile(r"\x1b\[[0-9;]*[A-Za-z]")

# GitHub rejects comment bodies over 65536 characters.
CHUNK = 52_000
# Above this, a verbatim comment chain would be dozens of comments: compress.
RAW_LIMIT = 400_000
# Safety net so a runaway log cannot burn the REST quota.
MAX_CHUNKS = 120
MAX_FILE_BYTES = 64 * 1024 * 1024

PLAIN_MARKER = "CI_FULL_LOG_V1"
PACKED_MARKER = "CI_FULL_LOG_V1Z"


def _dedup(names: list[str]) -> list[str]:
    found: list[str] = []
    seen: set[tuple[int, int]] = set()
    for name in names:
        try:
            stat = os.stat(name)
        except OSError:
            continue
        if stat.st_size == 0:
            continue
        # `cat a b > c` style compilations share inode+size; keep the first.
        key = (stat.st_ino, stat.st_size)
        if key in seen:
            continue
        seen.add(key)
        found.append(name)
    return found


def default_logs() -> list[str]:
    """Log well-known tee targets, ignoring deduplicated ones."""
    return _dedup(sorted(glob.glob("/tmp/*.log") + glob.glob("/tmp/*/*.log")))


def read_logs(paths: list[str]) -> tuple[str, list[str]]:
    """Return the readable report body and the labels that were included."""
    sections: list[str] = []
    labels: list[str] = []
    for path in paths:
        target = Path(path)
        try:
            if target.stat().st_size > MAX_FILE_BYTES:
                sections.append(f"### `{path}`\n\n*skipped: larger than 64 MiB*\n")
                continue
            text = target.read_text(encoding="utf-8", errors="replace")
        except OSError as error:
            sections.append(f"### `{path}`\n\n*unreadable: {error}*\n")
            continue
        text = ANSI.sub("", text).replace("\r\n", "\n").rstrip("\n")
        if not text:
            continue
        labels.append(path)
        sections.append(f"### `{path}`\n\n````text\n{text}\n````\n")
    return "\n".join(sections), labels


def pack(body: str) -> tuple[str, str]:
    """Return the marker and payload for a comment chain."""
    if len(body) <= RAW_LIMIT:
        return PLAIN_MARKER, body
    packed = base64.b64encode(zlib.compress(body.encode(), 9)).decode()
    return PACKED_MARKER, packed


def chunk_payload(payload: str, marker: str) -> list[str]:
    """Split a payload without breaking a code fence, escape, or packed blob."""
    if marker != PLAIN_MARKER or len(payload) <= CHUNK:
        return [payload[i : i + CHUNK] for i in range(0, len(payload), CHUNK)]

    chunks: list[str] = []
    current = ""
    for line in payload.splitlines(keepends=True):
        # A single huge line (minified JSON, one-line report) still has to split.
        while len(line) > CHUNK:
            room = CHUNK - len(current)
            current += line[:room]
            line = line[room:]
            chunks.append(current)
            current = ""
        if len(current) + len(line) > CHUNK:
            chunks.append(current)
            current = ""
        current += line
    if current:
        chunks.append(current)
    return chunks


def main(argv: list[str]) -> int:
    if len(argv) < 2:
        print("usage: publish_full_logs.py LABEL [LOG_GLOB ...]", file=sys.stderr)
        return 2

    label = argv[1]
    if len(argv) > 2:
        paths = _dedup(
            [path for pattern in argv[2:] for path in sorted(glob.glob(pattern))]
        )
    else:
        paths = default_logs()

    token = os.environ.get("GITHUB_TOKEN") or os.environ.get("GH_TOKEN")
    repo = os.environ.get("GITHUB_REPOSITORY")
    sha = os.environ.get("GITHUB_SHA")
    if not token or not repo or not sha:
        print("publish_full_logs.py: missing GitHub context, skipping", file=sys.stderr)
        return 0
    if not paths:
        print("publish_full_logs.py: no logs matched, nothing to publish")
        return 0

    body, labels = read_logs(paths)
    if not body.strip():
        print("publish_full_logs.py: every log was empty, nothing to publish")
        return 0

    marker, payload = pack(body)
    digest = hashlib.sha256(payload.encode()).hexdigest()[:16]
    chunks = chunk_payload(payload, marker)
    truncated = len(chunks) > MAX_CHUNKS
    chunks = chunks[:MAX_CHUNKS]

    print(f"publish_full_logs.py: {len(labels)} log(s), {len(body)} chars -> "
          f"{len(chunks)} {marker} comment(s)")

    failures = 0
    for index, chunk in enumerate(chunks, 1):
        note = " (truncated)" if truncated and index == len(chunks) else ""
        text = f"{marker} {digest} {index}/{len(chunks)} {label}{note}\n{chunk}"
        if marker == PLAIN_MARKER and chunk.count("````") % 2 == 1:
            # The split fell inside a log block: close it so the comment renders.
            text += "\n````"
        request = urllib.request.Request(
            f"https://api.github.com/repos/{repo}/commits/{sha}/comments",
            data=json.dumps({"body": text}).encode(),
            headers={
                "Authorization": f"Bearer {token}",
                "Accept": "application/vnd.github+json",
            },
            method="POST",
        )
        try:
            with urllib.request.urlopen(request) as response:
                response.read()
        except urllib.error.HTTPError as error:
            failures += 1
            print(f"publish_full_logs.py: part {index} rejected: {error.code} "
                  f"{error.read()[:200]!r}", file=sys.stderr)
            # A 403 after the first chunks is the actionable case: say so once.
            if error.code in (403, 422) and failures > 1:
                break
        except OSError as error:
            failures += 1
            print(f"publish_full_logs.py: part {index} failed: {error}", file=sys.stderr)
    # Reporting must never turn a green job red.
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
