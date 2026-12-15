//! Registry tags, with a runtime overlay for data-pack reloads.
//!
//! The baked registry holds the vanilla tag set. Vanilla `/reload` rebuilds
//! every tag from the selected data packs, so Steel keeps the baked set as the
//! permanent base layer and publishes a *complete replacement* for every tag a
//! data pack mentions into [`RegistryTagOverlay`].
//!
//! Two properties matter for the hot path:
//!
//! - Lookups stay lock-free. The overlay lives in an [`ArcSwap`], so a reader on
//!   the tick thread pays one atomic load, and only when an overlay exists.
//! - Overlay member lists are fully resolved (tag references expanded, `replace`
//!   applied, `required: false` honoured) while the reload runs off the tick
//!   thread, so `is_in_tag` is a single hash-set probe afterwards.
//!
//! Runtime entries own their [`Identifier`]s (or point to a compiled baked
//! entry), so retiring a generation releases every datapack-only key.

use std::borrow::Cow;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::vec;

use arc_swap::ArcSwap;
use rustc_hash::{FxHashMap, FxHashSet};
use steel_utils::Identifier;
use steel_utils::locks::SyncMutex;

/// The baked tag set of one registry plus its reloadable overlay.
///
/// Created by `RegistryTags::default()` inside each registry and frozen with it.
/// The baked map is immutable after freezing; only the overlay changes, and it
/// is replaced wholesale.
#[derive(Debug, Default)]
pub struct RegistryTags {
    tags: FxHashMap<Identifier, RegistryTag>,
    overlay: ArcSwap<RegistryTagOverlay>,
    /// Bumped on every overlay publication; lets callers detect a reload.
    generation: AtomicU64,
}

#[derive(Debug)]
struct RegistryTag {
    ordered_keys: Vec<&'static Identifier>,
    member_keys: FxHashSet<&'static Identifier>,
}

impl RegistryTag {
    fn new(ordered_keys: Vec<&'static Identifier>) -> Self {
        let member_keys = ordered_keys.iter().copied().collect();
        Self {
            ordered_keys,
            member_keys,
        }
    }
}

/// Fully resolved tag members published by a data-pack reload.
///
/// A tag present here *replaces* the baked tag with the same id; a tag absent
/// here keeps the baked members. Vanilla's `replace` flag, `#tag` references and
/// `required: false` entries are all folded in before publication.
#[derive(Debug, Default, Clone)]
pub struct RegistryTagOverlay {
    tags: FxHashMap<Identifier, RuntimeTag>,
}

/// Baked pointer or generation-owned identifier in a runtime tag.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TagKey {
    /// Process-lifetime compiled registry key.
    Baked(&'static Identifier),
    /// Identifier reclaimed with its overlay generation.
    Owned(Identifier),
}
impl From<&'static Identifier> for TagKey {
    fn from(key: &'static Identifier) -> Self {
        Self::Baked(key)
    }
}
impl From<Identifier> for TagKey {
    fn from(key: Identifier) -> Self {
        Self::Owned(key)
    }
}
impl std::borrow::Borrow<Identifier> for TagKey {
    fn borrow(&self) -> &Identifier {
        self
    }
}
impl std::ops::Deref for TagKey {
    type Target = Identifier;
    fn deref(&self) -> &Identifier {
        match self {
            Self::Baked(key) => key,
            Self::Owned(key) => key,
        }
    }
}
impl AsRef<Identifier> for TagKey {
    fn as_ref(&self) -> &Identifier {
        self
    }
}
impl PartialEq<&Identifier> for TagKey {
    fn eq(&self, other: &&Identifier) -> bool {
        self.as_ref() == *other
    }
}

#[derive(Debug, Clone)]
struct RuntimeTag {
    ordered_keys: Vec<TagKey>,
    member_keys: FxHashSet<TagKey>,
}

impl RegistryTagOverlay {
    /// Creates an empty overlay.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns whether the overlay replaces no tag at all.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tags.is_empty()
    }

    /// Number of replaced tags.
    #[must_use]
    pub fn len(&self) -> usize {
        self.tags.len()
    }

    /// Tag ids the overlay replaces.
    pub fn keys(&self) -> impl Iterator<Item = &Identifier> {
        self.tags.keys()
    }

    /// Whether the overlay replaces `tag`.
    #[must_use]
    pub fn contains_tag(&self, tag: &Identifier) -> bool {
        self.tags.contains_key(tag)
    }

    /// Publishes the final member list for `tag`.
    ///
    /// `members` must already be expanded and de-duplicated; the loader resolves
    /// tag references, `replace` and `required` before calling this.
    pub fn insert<K: Into<TagKey>>(&mut self, tag: Identifier, members: Vec<K>) {
        let members: Vec<TagKey> = members.into_iter().map(Into::into).collect();
        let member_keys = members.iter().cloned().collect();
        self.tags.insert(
            tag,
            RuntimeTag {
                ordered_keys: members,
                member_keys,
            },
        );
    }
}

/// Iterator over final member keys without retaining a global interner.
pub enum TagKeyIter<'a> {
    /// Zero-copy iteration over the frozen baked tag.
    Baked(std::slice::Iter<'a, &'static Identifier>),
    /// Owned pointers/strings copied from one immutable overlay snapshot.
    Owned(vec::IntoIter<TagKey>),
}

impl<'a> Iterator for TagKeyIter<'a> {
    type Item = Cow<'a, Identifier>;
    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Self::Baked(iter) => iter.next().map(|key| Cow::Borrowed(*key)),
            Self::Owned(iter) => iter.next().map(|key| match key {
                TagKey::Baked(key) => Cow::Borrowed(key),
                TagKey::Owned(key) => Cow::Owned(key),
            }),
        }
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        match self {
            Self::Baked(iter) => iter.size_hint(),
            Self::Owned(iter) => iter.size_hint(),
        }
    }
}

impl RegistryTags {
    /// Installs a resolved overlay, replacing any previous one atomically.
    pub fn install_overlay(&self, overlay: RegistryTagOverlay) {
        let replaced = !overlay.is_empty();
        let had_overlay = !self.overlay.load().tags.is_empty();
        self.overlay.store(Arc::new(overlay));
        if replaced || had_overlay {
            self.generation.fetch_add(1, Ordering::AcqRel);
        }
    }

    /// Drops the overlay so every lookup uses the baked tag set again.
    pub fn clear_overlay(&self) {
        self.install_overlay(RegistryTagOverlay::default());
    }

    /// Publication counter of the overlay; it only moves when a reload actually
    /// replaced something, so callers can detect a no-op reload.
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// Returns whether an overlay currently replaces at least one tag.
    #[must_use]
    pub fn has_overlay(&self) -> bool {
        !self.overlay.load().tags.is_empty()
    }

    #[doc(hidden)]
    pub fn insert(&mut self, tag: Identifier, ordered_keys: Vec<&'static Identifier>) {
        self.tags.insert(tag, RegistryTag::new(ordered_keys));
    }

    #[doc(hidden)]
    pub fn remove(&mut self, tag: &Identifier) -> Option<Vec<&'static Identifier>> {
        self.tags.remove(tag).map(|tag| tag.ordered_keys)
    }

    #[doc(hidden)]
    #[must_use]
    pub fn contains(&self, tag: &Identifier, entry_key: &Identifier) -> bool {
        let overlay = self.overlay.load();
        if let Some(runtime) = overlay.tags.get(tag) {
            return runtime.member_keys.contains(entry_key);
        }
        drop(overlay);
        self.tags
            .get(tag)
            .is_some_and(|entries| entries.member_keys.contains(entry_key))
    }

    /// Baked member list for `tag`, ignoring any overlay.
    #[must_use]
    pub fn baked(&self, tag: &Identifier) -> Option<&[&'static Identifier]> {
        self.tags
            .get(tag)
            .map(|entries| entries.ordered_keys.as_slice())
    }

    /// Final member keys for `tag`, overlaid when a reload replaced it.
    #[must_use]
    pub fn iter_keys(&self, tag: &Identifier) -> Option<TagKeyIter<'_>> {
        let overlay = self.overlay.load();
        if let Some(runtime) = overlay.tags.get(tag) {
            return Some(TagKeyIter::Owned(runtime.ordered_keys.clone().into_iter()));
        }
        drop(overlay);
        self.baked(tag).map(|keys| TagKeyIter::Baked(keys.iter()))
    }

    /// Whether `tag` exists either in the baked set or in the overlay.
    #[must_use]
    pub fn exists(&self, tag: &Identifier) -> bool {
        let overlay = self.overlay.load();
        overlay.tags.contains_key(tag) || self.tags.contains_key(tag)
    }

    /// Baked tag ids, sorted. This is the vanilla tag set and never changes.
    #[must_use]
    pub fn baked_tag_ids(&self) -> Vec<Identifier> {
        let mut keys: Vec<Identifier> = self.tags.keys().cloned().collect();
        keys.sort_unstable();
        keys
    }

    /// Baked member keys of `tag`, ignoring any overlay.
    #[must_use]
    pub fn baked_tag_keys(&self, tag: &Identifier) -> Option<&[&'static Identifier]> {
        self.baked(tag)
    }

    /// Snapshot of the installed overlay, used by the reload bookkeeping.
    #[must_use]
    pub fn overlay_summary(&self) -> Vec<(Identifier, Vec<u8>)> {
        let overlay = self.overlay.load();
        let mut summary = Vec::with_capacity(overlay.tags.len());
        for (tag, runtime) in &overlay.tags {
            let mut bytes = Vec::new();
            for key in &runtime.ordered_keys {
                bytes.extend_from_slice(key.to_string().as_bytes());
                bytes.push(b'\n');
            }
            summary.push((tag.clone(), bytes));
        }
        summary
    }

    /// Baked tag ids, in hash-map order. Use [`Self::merged_keys`] when the
    /// overlay must be taken into account.
    pub fn keys(&self) -> impl Iterator<Item = &Identifier> + '_ {
        self.tags.keys()
    }

    /// Baked and overlaid tag ids, sorted for deterministic packet payloads and
    /// command suggestions.
    #[must_use]
    pub fn merged_keys(&self) -> Vec<Identifier> {
        let overlay = self.overlay.load();
        let mut keys = Vec::with_capacity(self.tags.len() + overlay.tags.len());
        keys.extend(self.tags.keys().cloned());
        for key in overlay.tags.keys() {
            if !self.tags.contains_key(key) {
                keys.push(key.clone());
            }
        }
        keys.sort_unstable();
        keys
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(name: &str) -> Identifier {
        Identifier::new("test", name.to_owned())
    }

    fn static_key(name: &str) -> &'static Identifier {
        Box::leak(Box::new(key(name)))
    }

    fn registry_with_baked_tag() -> RegistryTags {
        let mut tags = RegistryTags::default();
        tags.insert(key("baked"), vec![static_key("a"), static_key("b")]);
        tags
    }

    #[test]
    fn overlay_replaces_baked_members() {
        let tags = registry_with_baked_tag();
        assert!(tags.contains(&key("baked"), &key("a")));

        let mut overlay = RegistryTagOverlay::new();
        overlay.insert(key("baked"), vec![static_key("c")]);
        tags.install_overlay(overlay);

        assert!(!tags.contains(&key("baked"), &key("a")));
        assert!(tags.contains(&key("baked"), &key("c")));
        assert_eq!(tags.generation(), 1);
        assert_eq!(
            tags.iter_keys(&key("baked"))
                .expect("overlaid tag exists")
                .map(|key| key.into_owned())
                .collect::<Vec<_>>(),
            vec![key("c")]
        );
    }

    #[test]
    fn tags_missing_from_overlay_keep_baked_members() {
        let tags = registry_with_baked_tag();
        let mut overlay = RegistryTagOverlay::new();
        overlay.insert(key("added"), vec![static_key("z")]);
        tags.install_overlay(overlay);

        assert!(tags.contains(&key("baked"), &key("b")));
        assert!(tags.contains(&key("added"), &key("z")));
        assert_eq!(
            tags.merged_keys(),
            vec![key("added"), key("baked")],
            "merged keys must include baked and overlaid tags in sorted order"
        );
    }

    #[test]
    fn clearing_the_overlay_restores_baked_members() {
        let tags = registry_with_baked_tag();
        let mut overlay = RegistryTagOverlay::new();
        overlay.insert(key("baked"), Vec::new());
        tags.install_overlay(overlay);
        assert!(!tags.contains(&key("baked"), &key("a")));

        tags.clear_overlay();
        assert!(tags.contains(&key("baked"), &key("a")));
        assert!(!tags.has_overlay());
    }

    #[test]
    fn runtime_tag_keys_are_owned_and_do_not_require_interning() {
        let mut overlay = RegistryTagOverlay::new();
        overlay.insert(key("runtime"), vec![key("owned_member")]);
        let keys = overlay.tags.get(&key("runtime")).expect("runtime tag");
        assert!(matches!(keys.ordered_keys[0], TagKey::Owned(_)));
        drop(overlay);
    }
}
