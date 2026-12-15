use crate::advancement::{Advancement, positioner};
use rustc_hash::{FxHashMap, FxHashSet};
use std::collections::BTreeMap;
use std::fmt::{Debug, Display};
use std::hash::{Hash, Hasher};
use std::io::Write;
use std::ops::Deref;
use std::sync::Arc;
use steel_utils::Identifier;
use steel_utils::serial::WriteTo;

pub type AdvancementRef = &'static Advancement;

/// Baked or reload-owned advancement value.
#[derive(Clone)]
pub enum AdvancementHandle {
    /// Process-lifetime compiled advancement.
    Static(AdvancementRef),
    /// Runtime generation reclaimed after its last reader/player drops it.
    Shared(Arc<Advancement>),
}

impl AdvancementHandle {
    /// Wraps a compiled advancement.
    #[must_use]
    pub const fn from_static(value: AdvancementRef) -> Self {
        Self::Static(value)
    }

    /// Wraps a validated runtime advancement without leaking it.
    #[must_use]
    pub fn shared(value: Advancement) -> Self {
        Self::Shared(Arc::new(value))
    }
}

impl From<AdvancementRef> for AdvancementHandle {
    fn from(value: AdvancementRef) -> Self {
        Self::Static(value)
    }
}

impl Deref for AdvancementHandle {
    type Target = Advancement;
    fn deref(&self) -> &Self::Target {
        match self {
            Self::Static(value) => value,
            Self::Shared(value) => value,
        }
    }
}

impl AsRef<Advancement> for AdvancementHandle {
    fn as_ref(&self) -> &Advancement {
        self
    }
}

impl Debug for AdvancementHandle {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(self.key(), formatter)
    }
}
impl PartialEq for AdvancementHandle {
    fn eq(&self, other: &Self) -> bool {
        self.key() == other.key()
    }
}
impl Eq for AdvancementHandle {}
impl Hash for AdvancementHandle {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.key().hash(state);
    }
}

#[derive(Debug, Clone)]
pub struct AdvancementNode {
    children: Vec<usize>,
    parent: Option<usize>,
    value: AdvancementHandle,
    x: f32,
    y: f32,
}

pub type AdvancementNodeRef = &'static AdvancementNode;

impl WriteTo for AdvancementNode {
    /// Serializes this node using MC 26.3's `PositionedAdvancement.STREAM_CODEC`:
    /// `AdvancementHolder` followed by `x: f32` and `y: f32`.
    fn write(&self, writer: &mut impl Write) -> std::io::Result<()> {
        self.value.write(writer)?;
        self.x.write(writer)?;
        self.y.write(writer)
    }
}

impl AdvancementNode {
    pub fn add_child(&mut self, child: usize) {
        self.children.push(child);
    }

    #[must_use]
    pub const fn new(value: AdvancementHandle, parent: Option<usize>) -> Self {
        Self {
            value,
            parent,
            children: Vec::new(),
            x: 0f32,
            y: 0f32,
        }
    }

    #[inline]
    #[must_use]
    pub fn has_display(&self) -> bool {
        self.value.display.is_some()
    }

    #[inline]
    pub const fn set_location(&mut self, x: f32, y: f32) {
        self.x = x;
        self.y = y;
    }

    #[inline]
    #[must_use]
    pub const fn get_location(&self) -> (f32, f32) {
        (self.x, self.y)
    }

    #[must_use]
    #[inline]
    pub fn value(&self) -> AdvancementHandle {
        self.value.clone()
    }

    #[must_use]
    pub fn value_ref(&self) -> &Advancement {
        &self.value
    }

    #[must_use]
    #[inline]
    pub fn children(&self) -> Vec<usize> {
        self.children.clone()
    }

    #[must_use]
    #[inline]
    pub const fn parent(&self) -> Option<usize> {
        self.parent
    }
}

impl PartialEq<Self> for AdvancementNode {
    fn eq(&self, other: &Self) -> bool {
        self.value == other.value
    }
}

impl Eq for AdvancementNode {}

impl Display for AdvancementNode {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.value.key)
    }
}
impl Hash for AdvancementNode {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.value.key.hash(state);
    }
}

/// Equivalent of the `AdvancementTree` of the Minecraft source code.
///
/// Owns one immutable tree generation. Runtime handles use `Arc`, so replacing a
/// reload generation never leaks and old in-flight readers remain valid.
#[derive(Default, Debug, Clone)]
pub struct AdvancementRegistry {
    pub(crate) advancements: Vec<AdvancementHandle>,
    pub(crate) adv_nodes: Vec<AdvancementNode>,
    pub(crate) unloaded_advancement: FxHashSet<AdvancementHandle>,
    pub(crate) by_key: FxHashMap<Identifier, usize>,
    pub(crate) roots: Vec<usize>,
    pub(crate) tasks: Vec<usize>,
}

impl AdvancementRegistry {
    #[must_use]
    #[inline]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn advancements(&self) -> &[AdvancementHandle] {
        &self.advancements
    }

    #[must_use]
    pub fn nodes(&self) -> &[AdvancementNode] {
        &self.adv_nodes
    }

    fn register_with_parent(&mut self, advancement: AdvancementHandle, parent_idx: Option<usize>) {
        let id = advancement.key.clone();
        let node_idx = self.adv_nodes.len();
        self.adv_nodes
            .push(AdvancementNode::new(advancement.clone(), parent_idx));
        self.advancements.push(advancement);
        self.by_key.insert(id, node_idx);
        if let Some(parent) = parent_idx {
            let parent_node = self
                .adv_nodes
                .get_mut(parent)
                .expect("unable to get the parent node");
            parent_node.add_child(node_idx);
            self.tasks.push(node_idx);
        } else {
            self.roots.push(node_idx);
        }
    }

    fn try_register(&mut self, advancement: AdvancementHandle) -> Option<AdvancementHandle> {
        let parent_id = &advancement.parent;
        let parent_idx: Option<usize> = match parent_id {
            Some(id) => match self.by_key.get(id) {
                Some(node) => Some(*node),
                None => return Some(advancement),
            },
            None => None,
        };
        self.register_with_parent(advancement, parent_idx);
        None
    }

    fn register_all(&mut self, mut advancements_to_add: Vec<AdvancementHandle>) {
        while !advancements_to_add.is_empty() {
            let len_before = advancements_to_add.len();

            advancements_to_add = advancements_to_add
                .into_iter()
                .filter_map(|advancement| self.try_register(advancement))
                .collect();

            if advancements_to_add.len() == len_before && !advancements_to_add.is_empty() {
                // A datapack whose advancements reference a missing parent would
                // otherwise spin forever; report it through the logger instead of
                // writing straight to stderr, which bypasses the server's log.
                log::warn!(
                    "Couldn't load advancements: {:?}",
                    advancements_to_add
                        .iter()
                        .map(|a| &a.key)
                        .collect::<Vec<_>>()
                );
                break;
            }
        }
    }

    /// Registers a statically known advancement in the registry. Returns true if the advancement
    /// was added to the unloaded advancements set, false if it was already present.
    pub fn register(&mut self, advancement: AdvancementRef) -> bool {
        self.unloaded_advancement
            .insert(AdvancementHandle::Static(advancement))
    }

    /// Registers a runtime-built advancement without extending process lifetime.
    pub fn register_owned(&mut self, advancement: Advancement) -> bool {
        let key = advancement.key.clone();
        if self.by_key.contains_key(&key)
            || self
                .unloaded_advancement
                .iter()
                .any(|existing| existing.key() == &key)
        {
            return false;
        }
        self.unloaded_advancement
            .insert(AdvancementHandle::shared(advancement))
    }

    /// Rebuilds this tree from one prepared handle generation.
    pub fn reload(&mut self, advancements: Vec<AdvancementHandle>) {
        self.advancements.clear();
        self.adv_nodes.clear();
        self.by_key.clear();
        self.roots.clear();
        self.tasks.clear();
        self.unloaded_advancement.clear();
        self.unloaded_advancement.extend(advancements);
        self.update_tree();
    }

    /// Validates and builds an effective baked-plus-runtime tree.
    ///
    /// Every parent must resolve, cycles are rejected, and every root must have
    /// display data for client tab positioning. Failure returns the old tree
    /// untouched to the caller.
    pub fn try_with_overlay(&self, overlay: Vec<Advancement>) -> Result<Self, String> {
        let mut effective: BTreeMap<Identifier, AdvancementHandle> = self
            .advancements
            .iter()
            .filter(|advancement| matches!(advancement, AdvancementHandle::Static(_)))
            .cloned()
            .map(|advancement| (advancement.key().clone(), advancement))
            .collect();
        for advancement in overlay {
            if advancement.parent.is_none() && advancement.display.is_none() {
                return Err(format!(
                    "advancement {}: root requires display",
                    advancement.key
                ));
            }
            effective.insert(
                advancement.key.clone(),
                AdvancementHandle::shared(advancement),
            );
        }
        for key in effective.keys() {
            let mut cursor = Some(key);
            let mut visited = FxHashSet::default();
            while let Some(current) = cursor {
                if !visited.insert(current) {
                    return Err(format!("advancement {key}: cyclic parent chain"));
                }
                let node = &effective[current];
                cursor = match &node.parent {
                    Some(parent) => Some(
                        effective
                            .contains_key(parent)
                            .then_some(parent)
                            .ok_or_else(|| {
                                format!("advancement {current}: missing parent {parent}")
                            })?,
                    ),
                    None => None,
                };
            }
        }
        let expected = effective.len();
        let mut next = Self::default();
        next.reload(effective.into_values().collect());
        if next.advancements.len() != expected {
            return Err("advancement tree rejected one or more nodes".to_owned());
        }
        Ok(next)
    }

    /// Builds the effective baked-plus-runtime tree in deterministic key order.
    /// Missing-parent and cyclic subtrees are rejected without modifying `self`.
    #[must_use]
    pub fn with_overlay(&self, overlay: Vec<Advancement>) -> Self {
        self.try_with_overlay(overlay)
            .expect("validated advancement overlay")
    }

    #[cfg(test)]
    pub fn register_without_load(&mut self, advancements: &[AdvancementRef]) {
        self.register_all(
            advancements
                .iter()
                .copied()
                .map(AdvancementHandle::Static)
                .collect(),
        );
    }

    #[must_use]
    #[inline]
    pub fn value_by_key(&self, key: &Identifier) -> Option<&Advancement> {
        self.by_key
            .get(key)
            .and_then(|idx| self.adv_nodes.get(*idx))
            .map(AdvancementNode::value_ref)
    }

    /// Clones a handle for command arguments and other owned consumers.
    #[must_use]
    pub fn handle_by_key(&self, key: &Identifier) -> Option<AdvancementHandle> {
        self.by_key(key).map(AdvancementNode::value)
    }

    #[must_use]
    #[inline]
    pub fn by_key(&self, key: &Identifier) -> Option<&AdvancementNode> {
        self.by_key
            .get(key)
            .and_then(|idx| self.adv_nodes.get(*idx))
    }

    #[must_use]
    #[inline]
    pub fn get_by_idx(&self, idx: usize) -> Option<&AdvancementNode> {
        self.adv_nodes.get(idx)
    }

    /// Root nodes of this immutable tree generation.
    #[must_use]
    pub fn roots(&self) -> Vec<&AdvancementNode> {
        self.roots
            .iter()
            .filter_map(|&index| self.adv_nodes.get(index))
            .collect()
    }

    pub fn iter(&self) -> impl Iterator<Item = (usize, &AdvancementNode)> + '_ {
        self.adv_nodes.iter().enumerate()
    }

    /// Updates the advancement tree by loading and connecting all unloaded advancements.
    pub(crate) fn update_tree(&mut self) {
        let advancements = self.unloaded_advancement.drain().collect();
        self.register_all(advancements);
        for advancement_idx in self.roots.clone() {
            let node = self.adv_nodes.get(advancement_idx);
            let Some(node) = node else {
                log::warn!("unable to get the root node with index {advancement_idx}");
                return;
            };
            if node.has_display() {
                let res = positioner::run(self, advancement_idx);
                if let Err(e) = res {
                    log::warn!("{}", e.get_message());
                }
            }
        }
    }

    #[must_use]
    pub fn root(&self, advancement_node: &AdvancementNode) -> &AdvancementNode {
        let mut index = self
            .adv_nodes
            .iter()
            .position(|node| std::ptr::eq(node, advancement_node))
            .expect("advancement node must belong to this tree");
        while let Some(parent) = self.adv_nodes[index].parent {
            index = parent;
        }
        &self.adv_nodes[index]
    }

    /// Returns the root key for an advancement already present in this tree.
    #[must_use]
    pub fn root_key(&self, key: &Identifier) -> Option<Identifier> {
        self.by_key(key)
            .map(|node| self.root(node).value.key().clone())
    }

    pub fn remove_unloaded_advancement(&mut self, advancement: &Identifier) {
        self.unloaded_advancement
            .retain(|adv| adv.key() != advancement);
    }
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;
    use std::io::Cursor;

    use steel_utils::Identifier;
    use steel_utils::codec::VarInt;
    use steel_utils::serial::{PrefixedRead, ReadFrom, WriteTo};
    use text_components::TextComponent;

    use crate::advancement::display::{AdvancementType, DisplayInfo};
    use crate::advancement::{Advancement, AdvancementRequirement};
    use crate::{ItemStackTemplate, REGISTRY, init_vanilla_registry, vanilla_items};

    fn decode_vanilla_26_3_advancement_holder(
        cursor: &mut Cursor<&[u8]>,
    ) -> (Identifier, bool, bool) {
        let id = Identifier::read(cursor).expect("advancement id decodes");
        let _parent = Option::<Identifier>::read(cursor).expect("parent decodes");
        let has_display = bool::read(cursor).expect("display presence flag decodes");
        if has_display {
            let _title = TextComponent::read(cursor).expect("title decodes");
            let _description = TextComponent::read(cursor).expect("description decodes");
            let _icon = ItemStackTemplate::read(cursor).expect("icon decodes");
            let _frame = VarInt::read(cursor).expect("frame decodes");
            let flags = i32::read(cursor).expect("flags decode");
            if (flags & 1) != 0 {
                let _bg = Identifier::read(cursor).expect("background decodes");
            }
        }
        let req_groups = usize::try_from(VarInt::read(cursor).expect("req group len").0)
            .expect("non-negative requirement groups");
        for _ in 0..req_groups {
            let req_len = usize::try_from(VarInt::read(cursor).expect("req len").0)
                .expect("non-negative requirements");
            for _ in 0..req_len {
                let _criterion =
                    String::read_prefixed::<VarInt>(cursor).expect("criterion string decodes");
            }
        }
        let telemetry = bool::read(cursor).expect("telemetry bool decodes");
        (id, has_display, telemetry)
    }

    fn decode_vanilla_26_3_positioned_advancement(
        bytes: &[u8],
    ) -> (Identifier, bool, bool, f32, f32) {
        let mut cursor = Cursor::new(bytes);
        let (id, has_display, telemetry) = decode_vanilla_26_3_advancement_holder(&mut cursor);
        let x = f32::read(&mut cursor).expect("positioned x coordinate decodes after holder");
        let y = f32::read(&mut cursor).expect("positioned y coordinate decodes after holder");
        assert_eq!(
            cursor.position(),
            bytes.len() as u64,
            "no trailing bytes after PositionedAdvancement for {id}"
        );
        (id, has_display, telemetry, x, y)
    }

    #[test]
    fn advancement_holder_encodes_display_without_xy_in_26_3() {
        init_vanilla_registry();

        let adv = Advancement {
            key: Identifier::vanilla_static("story/test_display"),
            parent: Some(Identifier::vanilla_static("story/root")),
            display: Some(DisplayInfo {
                title: TextComponent::plain("Title"),
                description: TextComponent::plain("Desc"),
                icon: ItemStackTemplate::new(&vanilla_items::DIAMOND),
                background: Some(Identifier::vanilla_static(
                    "gui/advancements/backgrounds/stone",
                )),
                frame_type: AdvancementType::Challenge,
                show_toast: true,
                announce_chat: true,
                hidden: false,
            }),
            requirements: AdvancementRequirement {
                requirements: vec![vec![Cow::Borrowed("has_diamond")]],
            },
            send_telemetry_event: true,
            ..Advancement::default()
        };

        let mut encoded = Vec::new();
        adv.write(&mut encoded)
            .expect("advancement with display encodes");

        let mut cursor = Cursor::new(encoded.as_slice());
        let (id, has_display, telemetry) = decode_vanilla_26_3_advancement_holder(&mut cursor);
        assert_eq!(cursor.position(), encoded.len() as u64);
        assert_eq!(id, adv.key);
        assert!(has_display);
        assert!(telemetry);
    }

    #[test]
    fn advancement_holder_encodes_without_display_in_26_3() {
        init_vanilla_registry();

        let adv = Advancement {
            key: Identifier::vanilla_static("recipes/test_hidden"),
            parent: None,
            display: None,
            requirements: AdvancementRequirement {
                requirements: vec![vec![Cow::Borrowed("has_item")]],
            },
            send_telemetry_event: false,
            ..Advancement::default()
        };

        let mut encoded = Vec::new();
        adv.write(&mut encoded)
            .expect("displayless advancement encodes");

        let mut cursor = Cursor::new(encoded.as_slice());
        let (id, has_display, telemetry) = decode_vanilla_26_3_advancement_holder(&mut cursor);
        assert_eq!(cursor.position(), encoded.len() as u64);
        assert_eq!(id, adv.key);
        assert!(!has_display);
        assert!(!telemetry);
    }

    #[test]
    fn all_vanilla_advancement_nodes_encode_as_26_3_positioned_advancements() {
        init_vanilla_registry();

        let mut checked_with_display = 0usize;
        let mut checked_without_display = 0usize;
        let mut checked_end_root = false;
        for (_, node) in REGISTRY.advancements.iter() {
            let mut encoded = Vec::new();
            node.write(&mut encoded)
                .expect("vanilla advancement node encodes");
            let (id, has_display, _, x, y) = decode_vanilla_26_3_positioned_advancement(&encoded);
            let (expected_x, expected_y) = node.get_location();
            assert_eq!(&id, node.value().key());
            assert_eq!(has_display, node.has_display());
            assert_eq!(x.to_bits(), expected_x.to_bits());
            assert_eq!(y.to_bits(), expected_y.to_bits());
            if id == Identifier::vanilla_static("end/root") {
                checked_end_root = true;
            }
            if node.has_display() {
                checked_with_display += 1;
            } else {
                checked_without_display += 1;
            }
        }
        assert!(checked_end_root, "end/root must decode cleanly in 26.3");
        assert!(checked_with_display > 0);
        assert!(checked_without_display > 0);
    }
}
