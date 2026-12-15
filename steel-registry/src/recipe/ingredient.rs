//! Ingredient matching for recipes.

use std::sync::Arc;

use steel_utils::Identifier;

use crate::{REGISTRY, TaggedRegistryExt, item_stack::ItemStack, items::ItemRef};

/// Represents what items can satisfy a recipe slot.
/// Matches Java's `Ingredient` class.
#[derive(Debug, Clone)]
pub enum Ingredient {
    /// Matches nothing (empty slot required).
    Empty,
    /// Matches a single specific item.
    Item(ItemRef),
    /// Matches any item in a tag through the process-wide baked/tag-overlay view.
    Tag(Identifier),
    /// A data-pack tag resolved while preparing one coherent resource snapshot.
    ResolvedTag {
        /// Protocol identity retained for `HolderSet` encoding.
        tag: Identifier,
        /// Immutable members from the same reload generation as the recipe.
        items: Arc<[ItemRef]>,
    },
    /// Matches any of the listed items (OR).
    Choice(Box<[ItemRef]>),
}

impl Ingredient {
    /// Tests if the given item stack satisfies this ingredient.
    #[must_use]
    pub fn test(&self, stack: &ItemStack) -> bool {
        match self {
            Self::Empty => stack.is_empty(),
            Self::Item(item) => !stack.is_empty() && *item == stack.item,
            Self::Tag(tag) => {
                if stack.is_empty() {
                    return false;
                }
                REGISTRY.items.is_in_tag(stack.item, tag)
            }
            Self::ResolvedTag { items, .. } => {
                !stack.is_empty() && items.contains(&stack.item)
            }
            Self::Choice(items) => {
                if stack.is_empty() {
                    return false;
                }
                items.contains(&stack.item)
            }
        }
    }

    /// Returns true if this ingredient matches an empty slot.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        matches!(self, Self::Empty)
    }

    /// Returns all items that could satisfy this ingredient (for recipe book display).
    #[must_use]
    pub fn get_items(&self) -> Vec<ItemRef> {
        match self {
            Self::Empty => Vec::new(),
            Self::Item(item) => vec![*item],
            Self::Tag(tag) => REGISTRY.items.get_tag(tag).unwrap_or_default(),
            Self::ResolvedTag { items, .. } => items.to_vec(),
            Self::Choice(items) => items.to_vec(),
        }
    }

    /// Returns true when `item` satisfies this ingredient.
    ///
    /// This is vanilla `Ingredient.test(Tag)`: an item entry matches by
    /// identity, a tag entry matches through the tag's member list, and a choice
    /// matches when any alternative matches.
    #[must_use]
    pub fn test_item(&self, item: ItemRef) -> bool {
        match self {
            Self::Empty => false,
            Self::Item(entry) => *entry == item,
            Self::Tag(tag) => REGISTRY
                .items
                .get_tag(tag)
                .is_some_and(|items| items.contains(&item)),
            Self::ResolvedTag { items, .. } => items.contains(&item),
            Self::Choice(items) => items.contains(&item),
        }
    }

    /// Compares two ingredients for equality (used for symmetry detection).
    #[must_use]
    pub fn eq_ingredient(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Empty, Self::Empty) => true,
            (Self::Item(a), Self::Item(b)) => a == b,
            (Self::Tag(a), Self::Tag(b)) => a == b,
            (
                Self::ResolvedTag { tag: a, items: ai },
                Self::ResolvedTag { tag: b, items: bi },
            ) => a == b && (Arc::ptr_eq(ai, bi) || ai == bi),
            (Self::Choice(a), Self::Choice(b)) => {
                a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| x == y)
            }
            _ => false,
        }
    }
}

/// Looks up an item's registry ID, failing instead of panicking before startup.
fn item_id(item: ItemRef) -> std::io::Result<i32> {
    let Some(id) = crate::RegistryEntry::try_id(item) else {
        return Err(std::io::Error::other(
            "item used in a recipe ingredient is not registered yet",
        ));
    };
    i32::try_from(id).map_err(|_| std::io::Error::other("item ID does not fit in a VarInt"))
}

impl steel_utils::serial::WriteTo for Ingredient {
    /// Encodes the ingredient as a `HolderSet<Item>`.
    ///
    /// Vanilla uses zero to refer to a tag by name and `count + 1` for an inline
    /// item list, so an empty inline list writes `1` and a single item writes `2`.
    fn write(&self, writer: &mut impl std::io::Write) -> std::io::Result<()> {
        use steel_utils::codec::VarInt;
        match self {
            Self::Empty => VarInt(1).write(writer),
            Self::Tag(tag) | Self::ResolvedTag { tag, .. } => {
                VarInt(0).write(writer)?;
                tag.write(writer)
            }
            Self::Item(item) => {
                VarInt(2).write(writer)?;
                VarInt(item_id(item)?).write(writer)
            }
            Self::Choice(items) => {
                let len = i32::try_from(items.len())
                    .map_err(|_| std::io::Error::other("ingredient is too large"))?;
                VarInt(
                    len.checked_add(1)
                        .ok_or_else(|| std::io::Error::other("ingredient is too large"))?,
                )
                .write(writer)?;
                for item in &**items {
                    VarInt(item_id(item)?).write(writer)?;
                }
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use steel_utils::Identifier;
    use steel_utils::codec::VarInt;
    use steel_utils::serial::{ReadFrom as _, WriteTo as _};

    use super::Ingredient;
    use crate::{RegistryEntry as _, init_vanilla_registry, vanilla_items};

    #[test]
    fn ingredient_writes_valid_holder_sets() {
        init_vanilla_registry();

        let mut empty = Vec::new();
        Ingredient::Empty
            .write(&mut empty)
            .expect("empty ingredient should encode");
        assert_eq!(empty, [1], "empty inline HolderSet has length prefix 0 + 1");

        let mut tag_bytes = Vec::new();
        let planks = Identifier::vanilla_static("planks");
        Ingredient::Tag(planks.clone())
            .write(&mut tag_bytes)
            .expect("tag ingredient should encode");
        let mut cursor = Cursor::new(tag_bytes.as_slice());
        assert_eq!(VarInt::read(&mut cursor).expect("tag discriminator").0, 0);
        assert_eq!(
            Identifier::read(&mut cursor).expect("tag identifier"),
            planks
        );
        assert_eq!(cursor.position() as usize, tag_bytes.len());

        let mut item_bytes = Vec::new();
        Ingredient::Item(&vanilla_items::STONE)
            .write(&mut item_bytes)
            .expect("item ingredient should encode");
        let mut cursor = Cursor::new(item_bytes.as_slice());
        assert_eq!(VarInt::read(&mut cursor).expect("inline length").0, 2);
        assert_eq!(
            usize::try_from(VarInt::read(&mut cursor).expect("item id").0).expect("non-negative"),
            vanilla_items::STONE.id()
        );
        assert_eq!(cursor.position() as usize, item_bytes.len());
    }
}
