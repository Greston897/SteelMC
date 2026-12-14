#!/usr/bin/env python3
"""Backport only the 26.3 ItemStackTemplate wire codecs onto pinned Azalea b18059bd.

Vanilla 26.3 PotDecorations and ItemContainerContents encode optional
ItemStackTemplate values (bool, item id, count, component patch). b18059bd
already defines ItemStackTemplate but mistakenly uses ItemStack in these two
components (count/item order differs). Upstream fixed PotDecorations and the
template Codec in 79090af4 (#407), and Container in 39822ca0 (#410). This
strictly anchored patch backports only those changes; it does not upgrade the
client to 26.4 or change any server observation/normalization rule.
"""
from pathlib import Path
import sys


def replace_once(text: str, old: str, new: str) -> str:
    count = text.count(old)
    if count != 1:
        raise RuntimeError(f'expected one Azalea backport anchor, found {count}: {old[:100]!r}')
    return text.replace(old, new)


def instrument(root: Path) -> None:
    components_path = root / 'azalea-registry/src/item/components/mod.rs'
    components = components_path.read_text()
    components = replace_once(
        components,
        '    item::{\n        ItemStack,\n        checksum::{Checksum, ChecksumOps, get_checksum},',
        '    item::{\n        ItemStack, ItemStackTemplate,\n        checksum::{Checksum, ChecksumOps, get_checksum},',
    )
    components = replace_once(
        components,
        '''#[derive(AzBuf, Clone, Debug, PartialEq, Codec)]
pub struct PotDecorations {
    pub back: Option<ItemStack>,
    pub left: Option<ItemStack>,
    pub right: Option<ItemStack>,
    pub front: Option<ItemStack>,
}''',
        '''#[derive(AzBuf, Clone, Debug, PartialEq, Codec)]
pub struct PotDecorations {
    #[codec(optional)]
    pub back: Option<ItemStackTemplate>,
    #[codec(optional)]
    pub left: Option<ItemStackTemplate>,
    #[codec(optional)]
    pub right: Option<ItemStackTemplate>,
    #[codec(optional)]
    pub front: Option<ItemStackTemplate>,
}''',
    )
    components = replace_once(
        components,
        '''#[derive(AzBuf, Clone, Debug, PartialEq, Codec)]
#[codec(transparent)]
pub struct Container {
    pub items: Vec<ItemStack>,
}''',
        '''#[derive(AzBuf, Clone, Debug, PartialEq, Codec)]
#[codec(transparent)]
pub struct Container {
    #[limit(256)]
    pub items: Vec<Option<ItemStackTemplate>>,
}''',
    )
    components_path.write_text(components)

    item_path = root / 'azalea-registry/src/item/mod.rs'
    item = item_path.read_text()
    old_template = '''#[derive(Clone, Debug, PartialEq, AzBuf)]
pub struct ItemStackTemplate {
    pub kind: ItemKind,
    #[var]
    pub count: i32,
    pub component_patch: DataComponentPatch,
}'''
    # Same MAP_CODEC-first / item-id-alternative behavior as Vanilla
    # ItemStackTemplate.CODEC, expressed through b18059bd's two-argument macro.
    new_template = old_template + '''
impl From<ItemKind> for ItemStackTemplate {
    fn from(kind: ItemKind) -> Self {
        Self {
            kind,
            count: 1,
            component_patch: Default::default(),
        }
    }
}

#[derive(Codec)]
enum ItemStackTemplateCodec {
    Item(ItemKind),
    Map {
        id: ItemKind,
        #[codec(optional, default = 1)]
        count: i32,
        #[codec(optional)]
        components: DataComponentPatch,
    },
}
azalea_codec::impl_codec_from!(ItemStackTemplate, ItemStackTemplateCodec);
impl From<ItemStackTemplate> for ItemStackTemplateCodec {
    fn from(value: ItemStackTemplate) -> Self {
        Self::Map {
            id: value.kind,
            count: value.count,
            components: value.component_patch,
        }
    }
}
impl From<ItemStackTemplateCodec> for ItemStackTemplate {
    fn from(value: ItemStackTemplateCodec) -> Self {
        match value {
            ItemStackTemplateCodec::Item(kind) => kind.into(),
            ItemStackTemplateCodec::Map {
                id,
                count,
                components,
            } => Self {
                kind: id,
                count,
                component_patch: components,
            },
        }
    }
}'''
    item = replace_once(item, old_template, new_template)
    item_path.write_text(item)

    defaults_path = root / 'azalea-registry/src/item/default_components/generated.rs'
    defaults = defaults_path.read_text()
    defaults = replace_once(
        defaults,
        '        ItemStack, components::*, consume_effect::ConsumeEffect,',
        '        ItemStack, ItemStackTemplate, components::*, consume_effect::ConsumeEffect,',
    )
    old_default = '''            ItemKind::DecoratedPot => PotDecorations {
                back: Some(ItemStack::from(ItemKind::Brick)),
                front: Some(ItemStack::from(ItemKind::Brick)),
                left: Some(ItemStack::from(ItemKind::Brick)),
                right: Some(ItemStack::from(ItemKind::Brick)),
            },'''
    new_default = '''            ItemKind::DecoratedPot => PotDecorations {
                back: Some(ItemStackTemplate::from(ItemKind::Brick)),
                front: Some(ItemStackTemplate::from(ItemKind::Brick)),
                left: Some(ItemStackTemplate::from(ItemKind::Brick)),
                right: Some(ItemStackTemplate::from(ItemKind::Brick)),
            },'''
    defaults = replace_once(defaults, old_default, new_default)
    defaults_path.write_text(defaults)


if __name__ == '__main__':
    instrument(Path(sys.argv[1]).resolve())
