"""Small strict SNBT codec for command readback and generated fixtures.

It intentionally preserves NBT numeric/array kinds: silently turning every
number into a Python int would hide persistent-codec differences such as an
int-array becoming a bitmask int.
"""
from __future__ import annotations

from dataclasses import dataclass
import json
import math
import re
from typing import Any


@dataclass(frozen=True)
class Tag:
    kind: str
    value: Any

    def plain(self) -> Any:
        if self.kind == "compound":
            return {key: child.plain() for key, child in self.value.items()}
        if self.kind in {"list", "byte_array", "int_array", "long_array"}:
            return [child.plain() for child in self.value]
        if self.kind in {"byte", "short", "int", "long", "float", "double"}:
            return self.value
        return self.value

    def number(self) -> int | float:
        if self.kind not in NUMERIC_KINDS:
            raise TypeError(f"not numeric: {self.kind}")
        return self.value


NUMERIC_KINDS = {
    "byte": int, "short": int, "int": int, "long": int,
    "float": float, "double": float,
}
SUFFIXES = {
    "b": "byte", "s": "short", "l": "long", "f": "float", "d": "double",
}
ARRAY_KINDS = {"B": ("byte_array", "byte"), "I": ("int_array", "int"), "L": ("long_array", "long")}
UNQUOTED = re.compile(r"[A-Za-z0-9_.+:/-]+")
UNQUOTED_KEY = re.compile(r"[A-Za-z0-9_.+/-]+")
NUMBER = re.compile(r"[+-]?(?:\d+\.\d*|\.\d+|\d+)(?:[eE][+-]?\d+)?[bBsSlLfFdD]?")


def equivalent(left: Tag, right: Tag) -> bool:
    """Exact NBT-kind equality with IEEE NaN handling."""
    if left.kind != right.kind:
        return False
    if left.kind in {"float", "double"}:
        return (math.isnan(left.value) and math.isnan(right.value)) or left.value == right.value
    if left.kind == "compound":
        return left.value.keys() == right.value.keys() and all(
            equivalent(left.value[key], right.value[key]) for key in left.value
        )
    if left.kind in {"list", "byte_array", "int_array", "long_array"}:
        return len(left.value) == len(right.value) and all(
            equivalent(a, b) for a, b in zip(left.value, right.value)
        )
    return left.value == right.value


def difference(left: Tag, right: Tag, path: str = "$") -> str | None:
    if left.kind != right.kind:
        return f"{path}: kind {left.kind} != {right.kind}"
    if left.kind in {"float", "double"} and math.isnan(left.value) and math.isnan(right.value):
        return None
    if left.kind == "compound":
        if left.value.keys() != right.value.keys():
            return (
                f"{path}: keys differ; missing={sorted(left.value.keys() - right.value.keys())}, "
                f"extra={sorted(right.value.keys() - left.value.keys())}"
            )
        for key in sorted(left.value):
            found = difference(left.value[key], right.value[key], f"{path}.{key}")
            if found:
                return found
        return None
    if left.kind in {"list", "byte_array", "int_array", "long_array"}:
        if len(left.value) != len(right.value):
            return f"{path}: length {len(left.value)} != {len(right.value)}"
        for index, (a, b) in enumerate(zip(left.value, right.value)):
            found = difference(a, b, f"{path}[{index}]")
            if found:
                return found
        return None
    if left.value != right.value:
        return f"{path}: {left.value!r} != {right.value!r}"
    return None


class SnbtError(ValueError):
    pass


class Parser:
    def __init__(self, text: str):
        self.text = text
        self.pos = 0

    def ws(self) -> None:
        while self.pos < len(self.text) and self.text[self.pos].isspace():
            self.pos += 1

    def parse(self) -> Tag:
        value = self.value()
        self.ws()
        if self.pos != len(self.text):
            raise SnbtError(f"trailing SNBT at offset {self.pos}")
        return value

    def value(self) -> Tag:
        self.ws()
        if self.pos >= len(self.text):
            raise SnbtError("unexpected end of SNBT")
        char = self.text[self.pos]
        if char == "{":
            return self.compound()
        if char == "[":
            return self.list_or_array()
        if char in {'"', "'"}:
            return Tag("string", self.string())
        return self.scalar()

    def string(self) -> str:
        quote = self.text[self.pos]
        self.pos += 1
        result: list[str] = []
        while self.pos < len(self.text):
            char = self.text[self.pos]
            self.pos += 1
            if char == quote:
                return "".join(result)
            if char != "\\":
                result.append(char)
                continue
            if self.pos >= len(self.text):
                raise SnbtError("dangling string escape")
            escaped = self.text[self.pos]
            self.pos += 1
            if escaped == "u":
                digits = self.text[self.pos:self.pos + 4]
                if len(digits) != 4 or any(c not in "0123456789abcdefABCDEF" for c in digits):
                    raise SnbtError("invalid unicode escape")
                self.pos += 4
                result.append(chr(int(digits, 16)))
            else:
                escapes = {"n": "\n", "r": "\r", "t": "\t", "b": "\b", "f": "\f"}
                result.append(escapes.get(escaped, escaped))
        raise SnbtError("unterminated string")

    def key(self) -> str:
        self.ws()
        if self.pos < len(self.text) and self.text[self.pos] in {'"', "'"}:
            return self.string()
        match = UNQUOTED_KEY.match(self.text, self.pos)
        if not match:
            raise SnbtError(f"invalid compound key at {self.pos}")
        self.pos = match.end()
        return match.group(0)

    def compound(self) -> Tag:
        self.pos += 1
        result: dict[str, Tag] = {}
        self.ws()
        if self.pos < len(self.text) and self.text[self.pos] == "}":
            self.pos += 1
            return Tag("compound", result)
        while True:
            key = self.key()
            self.ws()
            if self.pos >= len(self.text) or self.text[self.pos] != ":":
                raise SnbtError(f"missing ':' after key {key!r}")
            self.pos += 1
            if key in result:
                raise SnbtError(f"duplicate compound key {key!r}")
            result[key] = self.value()
            self.ws()
            if self.pos >= len(self.text):
                raise SnbtError("unterminated compound")
            char = self.text[self.pos]
            self.pos += 1
            if char == "}":
                return Tag("compound", result)
            if char != ",":
                raise SnbtError(f"expected ',' or '}}' at {self.pos - 1}")

    def list_or_array(self) -> Tag:
        self.pos += 1
        self.ws()
        if self.pos + 1 < len(self.text) and self.text[self.pos] in ARRAY_KINDS and self.text[self.pos + 1] == ";":
            array_kind, element_kind = ARRAY_KINDS[self.text[self.pos]]
            self.pos += 2
            values: list[Tag] = []
            self.ws()
            if self.pos < len(self.text) and self.text[self.pos] == "]":
                self.pos += 1
                return Tag(array_kind, values)
            while True:
                element = self.value()
                if element.kind not in NUMERIC_KINDS or not isinstance(element.value, int):
                    raise SnbtError(f"non-integer in {array_kind}")
                values.append(Tag(element_kind, element.value))
                self.ws()
                if self.pos >= len(self.text):
                    raise SnbtError("unterminated array")
                char = self.text[self.pos]
                self.pos += 1
                if char == "]":
                    return Tag(array_kind, values)
                if char != ",":
                    raise SnbtError("expected array separator")
        values = []
        self.ws()
        if self.pos < len(self.text) and self.text[self.pos] == "]":
            self.pos += 1
            return Tag("list", values)
        while True:
            values.append(self.value())
            self.ws()
            if self.pos >= len(self.text):
                raise SnbtError("unterminated list")
            char = self.text[self.pos]
            self.pos += 1
            if char == "]":
                return Tag("list", values)
            if char != ",":
                raise SnbtError("expected list separator")

    def scalar(self) -> Tag:
        match = NUMBER.match(self.text, self.pos)
        if match:
            raw = match.group(0)
            # A numeric prefix must consume the complete unquoted token.
            following = self.text[match.end():match.end() + 1]
            if not following or following in ",]} \t\r\n":
                self.pos = match.end()
                suffix = raw[-1] if raw[-1] in SUFFIXES or raw[-1] in "BSLFD" else ""
                if suffix:
                    body = raw[:-1]
                    kind = SUFFIXES.get(suffix.lower())
                    if kind is None:
                        raise SnbtError(f"invalid numeric suffix {raw}")
                else:
                    body = raw
                    kind = "double" if any(char in body for char in ".eE") else "int"
                try:
                    value = float(body) if kind in {"float", "double"} else int(body)
                except ValueError as error:
                    raise SnbtError(f"invalid number {raw}") from error
                if not math.isfinite(value):
                    raise SnbtError("non-finite numbers are not canonical SNBT")
                return Tag(kind, value)
        match = UNQUOTED.match(self.text, self.pos)
        if not match:
            raise SnbtError(f"invalid scalar at {self.pos}")
        self.pos = match.end()
        raw = match.group(0)
        if raw == "true":
            return Tag("byte", 1)
        if raw == "false":
            return Tag("byte", 0)
        return Tag("string", raw)


def parse(text: str) -> Tag:
    return Parser(text).parse()


def from_reply(reply: str) -> Tag:
    """Extract exactly one complete SNBT value from an RCON `/data get` reply.

    Entity display names and Steel's RCON prefix may themselves contain `[...]`.
    Prefer the value after a message delimiter and scan candidates from the
    right so a bracketed name can never masquerade as the returned NBT list.
    """
    starts = [index + 2 for index in range(len(reply) - 1) if reply[index:index + 2] == ": "]
    starts.append(0)
    for start in reversed(starts):
        try:
            return Parser(reply[start:]).parse()
        except SnbtError:
            continue
    starts = [index for index, char in enumerate(reply) if char in "{["]
    for start in reversed(starts[-48:]):
        try:
            value = Parser(reply[start:]).parse()
        except SnbtError:
            continue
        if value.kind in {"compound", "list", "byte_array", "int_array", "long_array"}:
            return value
    raise SnbtError(f"no complete SNBT value in reply: {reply[:240]!r}")


def encode(value: Any) -> str:
    """Encode manifest JSON (plus explicit $nbt_array wrappers) as input SNBT."""
    if value is None:
        raise ValueError("null is not an NBT tag")
    if isinstance(value, bool):
        return "1b" if value else "0b"
    if isinstance(value, int):
        return str(value)
    if isinstance(value, float):
        if not math.isfinite(value):
            raise ValueError("non-finite SNBT input")
        return repr(value)
    if isinstance(value, str):
        return json.dumps(value, ensure_ascii=False)
    if isinstance(value, list):
        return "[" + ",".join(encode(child) for child in value) + "]"
    if isinstance(value, dict):
        if set(value) == {"$nbt_array", "values"}:
            kind = value["$nbt_array"]
            if kind not in ARRAY_KINDS:
                raise ValueError(f"unknown array kind {kind}")
            return f"[{kind};" + ",".join(str(int(child)) for child in value["values"]) + "]"
        return "{" + ",".join(f"{json.dumps(str(key))}:{encode(child)}" for key, child in value.items()) + "}"
    raise TypeError(type(value))
