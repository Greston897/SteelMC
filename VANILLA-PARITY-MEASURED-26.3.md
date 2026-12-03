# Measured implementation audit against vanilla 26.3

This report is recomputed from source files. It measures **implementation presence**, not correctness: a Rust method existing does not prove it matches vanilla. It never prints a global parity percentage, because no complete weighted list of vanilla mechanics exists. Unknowns stay unknown.

Vanilla source snapshot: `minecraft-src` (commit referenced by the audit that produced this file).

> **Reproducibility notice.** `minecraft-src/` is git-ignored and is **not**
> present in a fresh checkout. Running `python3 .ci/vanilla_parity_audit.py`
> without it rewrites this file with zeros in every method column and
> **erases** the numbers below. Either restore the vanilla source snapshot
> first (`./update-minecraft-src.sh`), or treat this file as a historical
> record and do not regenerate it. The registry and behaviour-class columns
> *are* reproducible without the snapshot; the method columns are not.

| Domain | Registry entries | Vanilla classes | Steel behavior classes | Missing classes | Explicit methods | Defaulted | Not explicit | Unknown | Client-only |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| blocks | 1286 | 268 | 267 | 0 | 734 | 447 | 0 | 289 | 346 |
| items | 1658 | 66 | 65 | 0 | 54 | 30 | 0 | 66 | 7 |
| entities | 161 | 143 | 144 | 0 | 273 | 0 | 2429 | 2 | 28 |
- **blocks**: 734 mapped server-relevant vanilla overrides are explicitly overridden in Steel; 447 rely on a trait default body. The tool's computed denominator is `explicit + defaulted + required_not_overridden` = **1409**, i.e. **734/1409 = 52.09%** explicit. The `1181` used in earlier revisions of this sentence was `734 + 447` and does not match the tool's own denominator; both numbers are kept here so the difference is visible instead of silent.
- **items**: 54 explicit, 30 defaulted, tool denominator **119**, i.e. **54/119 = 45.38%** explicit. The earlier `84` was `54 + 30` and again did not match the denominator.
- **entities**: no method percentage (entity trait hierarchy; see JSON for per-class counts). `273` explicit, `2429` not explicit, `30` client-only, `3` vanilla-source-missing.

> **Two documents, three numbers.** `MEASURED-STATUS-26.3-RU.md` reports
> `734/862 (85.15%)` for blocks and `54/56 (96.43%)` for items, while this file
> previously reported `734/1181 (62.15%)` and `54/84 (64.29%)`, and the JSON
> says `734/1409 (52.09%)` and `54/119 (45.38%)`. They cannot all be right.
> The JSON value is the one the tool actually computes, so it is the only one
> quoted anywhere now. `MEASURED-STATUS-26.3-RU.md` has been corrected to match.
> Do not reintroduce the old percentages into other documents.

### Most common unmapped vanilla methods

These have no Steel trait method with the mapped name. They are excluded from the denominator; many are client-only or handled by generic world/registry code, but each one is unverified by this audit.

- **blocks**: `get_fluid_state` (40), `get_menu_provider` (10), `get_block_support_shape` (9), `get_shade_brightness` (7), `skip_rendering` (6), `get_shape` (5), `get_dust_color` (4), `get_base_seed_id` (4), `get_type` (4), `get_blocks_to_grow_when_bonemealed` (4), `can_grow_into` (4), `get_body_block` (4)
- **items**: `use` (26), `try_apply_to_sign` (4), `get_name` (2), `as_projectile` (2), `check_extra_content` (2), `append_hover_text` (2), `shoot` (2), `get_placement_state` (2), `override_stacked_on_other` (1), `override_other_stacked_on_me` (1), `is_bar_visible` (1), `get_bar_width` (1)
- **entities**: `ride_height` (2)

## Reading the numbers

- `Missing classes` are vanilla classes with no Steel behavior struct at all. This is a real gap in the registered behavior map, not a guess.
- `Explicit methods` are vanilla `@Override` methods whose mapped Steel trait method is overridden by the struct.
- `Defaulted` means the Steel trait supplies a default body. That default may be correct, but the struct does not handle the vanilla override explicitly.
- `Not explicit` (entity domain) means no same-named method exists in the Steel struct's impl blocks. Steel implements an entity trait hierarchy, so a generic default may still handle it; this is not counted as done or as missing.
- `Unknown` methods have no name mapping; they are excluded from the denominator and are neither counted as done nor as missing.
- `Client-only` methods are excluded because Steel's server has no server-side work for them.

## Per-class method detail

Only classes whose mapped Steel trait method is required (no default body) and not overridden are listed. `defaulted` and entity `not_explicit` lists are in the JSON report.
