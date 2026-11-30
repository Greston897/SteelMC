use crate::advancement::{Advancement, positioner};
use rustc_hash::{FxHashMap, FxHashSet};
use std::fmt::{Debug, Display};
use std::hash::{Hash, Hasher};
use std::io::Write;
use steel_utils::Identifier;
use steel_utils::serial::WriteTo;

pub type AdvancementRef = &'static Advancement;

#[derive(Debug)]
pub struct AdvancementNode {
    children: Vec<usize>,
    parent: Option<usize>,
    value: AdvancementRef,
    x: f32,
    y: f32,
}

pub type AdvancementNodeRef = &'static AdvancementNode;

impl WriteTo for AdvancementNodeRef {
    fn write(&self, writer: &mut impl Write) -> std::io::Result<()> {
        self.value.write_with_position(writer, self.x, self.y)
    }
}

impl AdvancementNode {
    pub fn add_child(&mut self, child: usize) {
        self.children.push(child);
    }

    #[must_use]
    pub const fn new(value: AdvancementRef, parent: Option<usize>) -> Self {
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
    pub const fn has_display(&self) -> bool {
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
    pub const fn value(&self) -> AdvancementRef {
        self.value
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
/// Holds `'static` handles, so runtime-registered advancements are leaked once by
/// [`AdvancementRegistry::register_owned`]. Vanilla never unloads an advancement
/// tree either: `/reload` builds a fresh `ServerAdvancementManager` and swaps it in,
/// which this registry models with [`AdvancementRegistry::reload`].
#[derive(Default, Debug)]
pub struct AdvancementRegistry {
    pub(crate) advancements: Vec<AdvancementRef>,
    pub(crate) adv_nodes: Vec<AdvancementNode>,
    pub(crate) unloaded_advancement: FxHashSet<AdvancementRef>,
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
    pub fn advancements(&self) -> &[AdvancementRef] {
        &self.advancements
    }

    #[must_use]
    pub fn nodes(&self) -> &[AdvancementNode] {
        &self.adv_nodes
    }

    fn register_with_parent(&mut self, advancement: AdvancementRef, parent_idx: Option<usize>) {
        let id = advancement.key.clone();
        let node_idx = self.adv_nodes.len();
        self.adv_nodes
            .push(AdvancementNode::new(advancement, parent_idx));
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

    fn try_register(&mut self, advancement: AdvancementRef) -> Option<AdvancementRef> {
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

    fn register_all(&mut self, mut advancements_to_add: Vec<AdvancementRef>) {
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
        self.unloaded_advancement.insert(advancement)
    }

    /// Registers a runtime-built advancement (a data pack loaded at run time).
    ///
    /// `AdvancementRef` is `&'static`, so the value is leaked exactly once, which is
    /// what vanilla does implicitly by keeping the manager alive for the server's
    /// lifetime. Returns `true` when the key was previously unknown.
    pub fn register_owned(&mut self, advancement: Advancement) -> bool {
        let key = advancement.key.clone();
        if self.by_key.contains_key(&key)
            || self
                .unloaded_advancement
                .iter()
                .any(|existing| existing.key == key)
        {
            return false;
        }
        let leaked: AdvancementRef = Box::leak(Box::new(advancement));
        self.unloaded_advancement.insert(leaked)
    }

    /// Drops every tree and re-registers the supplied set, mirroring the
    /// `ServerAdvancementManager` rebuild that `/reload` performs.
    ///
    /// Earlier `'static` handles stay valid (they are leaked by construction), so
    /// player progress that references them keeps working.
    pub fn reload(&mut self, advancements: Vec<AdvancementRef>) {
        self.advancements.clear();
        self.adv_nodes.clear();
        self.by_key.clear();
        self.roots.clear();
        self.tasks.clear();
        self.unloaded_advancement.clear();
        for advancement in advancements {
            self.unloaded_advancement.insert(advancement);
        }
        self.update_tree();
    }

    #[cfg(test)]
    pub fn register_without_load(&mut self, advancements: &[AdvancementRef]) {
        self.register_all(advancements.to_vec());
    }

    #[must_use]
    #[inline]
    pub fn value_by_key(&self, key: &Identifier) -> Option<AdvancementRef> {
        self.by_key.get(key).map(|idx| self.advancements[*idx])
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
    pub fn root(&'static self, advancement_node: AdvancementNodeRef) -> AdvancementNodeRef {
        let mut advancement_node = advancement_node;
        while let Some(parent) = &advancement_node.parent {
            advancement_node = &self.adv_nodes[*parent];
        }
        advancement_node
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

    fn decode_vanilla_advancement_holder(bytes: &[u8]) -> (Identifier, Option<(f32, f32)>, bool) {
        let mut cursor = Cursor::new(bytes);
        let id = Identifier::read(&mut cursor).expect("advancement id decodes");
        let _parent = Option::<Identifier>::read(&mut cursor).expect("parent decodes");
        let has_display = bool::read(&mut cursor).expect("display presence flag decodes");
        let coords = if has_display {
            let _title = TextComponent::read(&mut cursor).expect("title decodes");
            let _description = TextComponent::read(&mut cursor).expect("description decodes");
            let _icon = ItemStackTemplate::read(&mut cursor).expect("icon decodes");
            let _frame = VarInt::read(&mut cursor).expect("frame decodes");
            let flags = i32::read(&mut cursor).expect("flags decode");
            if (flags & 1) != 0 {
                let _bg = Identifier::read(&mut cursor).expect("background decodes");
            }
            let x = f32::read(&mut cursor).expect("x coordinate decodes inside DisplayInfo");
            let y = f32::read(&mut cursor).expect("y coordinate decodes inside DisplayInfo");
            Some((x, y))
        } else {
            None
        };
        let req_groups = usize::try_from(VarInt::read(&mut cursor).expect("req group len").0)
            .expect("non-negative requirement groups");
        for _ in 0..req_groups {
            let req_len = usize::try_from(VarInt::read(&mut cursor).expect("req len").0)
                .expect("non-negative requirements");
            for _ in 0..req_len {
                let _criterion =
                    String::read_prefixed::<VarInt>(&mut cursor).expect("criterion string decodes");
            }
        }
        let telemetry = bool::read(&mut cursor).expect("telemetry bool decodes");
        assert_eq!(
            cursor.position(),
            bytes.len() as u64,
            "no trailing bytes after AdvancementHolder for {id}"
        );
        (id, coords, telemetry)
    }

    #[test]
    fn write_with_position_embeds_xy_inside_display_info() {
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
        adv.write_with_position(&mut encoded, 3.5, -2.25)
            .expect("advancement with display encodes");

        let (id, coords, telemetry) = decode_vanilla_advancement_holder(&encoded);
        assert_eq!(id, adv.key);
        assert_eq!(
            coords.map(|(x, y)| (x.to_bits(), y.to_bits())),
            Some((3.5_f32.to_bits(), (-2.25_f32).to_bits()))
        );
        assert!(telemetry);
    }

    #[test]
    fn write_with_position_omits_xy_when_display_is_none() {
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
        adv.write_with_position(&mut encoded, 9.0, 4.0)
            .expect("displayless advancement encodes");

        let (id, coords, telemetry) = decode_vanilla_advancement_holder(&encoded);
        assert_eq!(id, adv.key);
        assert_eq!(coords, None);
        assert!(!telemetry);
    }

    #[test]
    fn all_vanilla_advancement_nodes_encode_in_vanilla_wire_order() {
        init_vanilla_registry();

        let mut checked_with_display = 0usize;
        let mut checked_without_display = 0usize;
        for (_, node) in REGISTRY.advancements.iter() {
            let mut encoded = Vec::new();
            node.write(&mut encoded)
                .expect("vanilla advancement node encodes");
            let (id, coords, _) = decode_vanilla_advancement_holder(&encoded);
            assert_eq!(&id, node.value().key());
            if node.has_display() {
                assert!(coords.is_some(), "display node {id} must carry x/y");
                checked_with_display += 1;
            } else {
                assert!(coords.is_none(), "non-display node {id} must omit x/y");
                checked_without_display += 1;
            }
        }
        assert!(checked_with_display > 0);
        assert!(checked_without_display > 0);
    }
}
