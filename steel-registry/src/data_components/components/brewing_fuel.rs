//! Vanilla `minecraft:brewing_fuel` item component.

use std::io::{Cursor, Result, Write};

use simdnbt::owned::{NbtCompound, NbtTag};
use simdnbt::{FromNbtTag, ToNbtTag};
use steel_utils::Identifier;
use steel_utils::hash::{ComponentHasher, HashComponent, HashEntry, sort_map_entries};
use steel_utils::serial::{ReadFrom, WriteTo};

use crate::context_provider::{ResolvableFloat, ResolvableInt};

/// Resolvable uses and brewing-speed multiplier for a brewing fuel item.
#[derive(Debug, Clone, PartialEq)]
pub struct BrewingFuel {
    pub uses: ResolvableInt,
    pub speed_multiplier: ResolvableFloat,
}

impl BrewingFuel {
    #[must_use]
    pub const fn new(uses: ResolvableInt, speed_multiplier: ResolvableFloat) -> Self {
        Self {
            uses,
            speed_multiplier,
        }
    }

    #[must_use]
    pub const fn from_keys(uses: Identifier, speed_multiplier: Identifier) -> Self {
        Self {
            uses: ResolvableInt::Reference(uses),
            speed_multiplier: ResolvableFloat::Reference(speed_multiplier),
        }
    }
}

impl WriteTo for BrewingFuel {
    fn write(&self, writer: &mut impl Write) -> Result<()> {
        self.uses.write(writer)?;
        self.speed_multiplier.write(writer)
    }
}

impl ReadFrom for BrewingFuel {
    fn read(data: &mut Cursor<&[u8]>) -> Result<Self> {
        Ok(Self {
            uses: ResolvableInt::read(data)?,
            speed_multiplier: ResolvableFloat::read(data)?,
        })
    }
}

impl ToNbtTag for BrewingFuel {
    fn to_nbt_tag(self) -> NbtTag {
        let mut compound = NbtCompound::new();
        compound.insert("uses", self.uses.to_nbt_tag());
        compound.insert("speed_multiplier", self.speed_multiplier.to_nbt_tag());
        NbtTag::Compound(compound)
    }
}

impl FromNbtTag for BrewingFuel {
    fn from_nbt_tag(tag: simdnbt::borrow::NbtTag) -> Option<Self> {
        let compound = tag.compound()?;
        let uses = ResolvableInt::from_nbt_tag(compound.get("uses")?)?;
        let speed_multiplier = ResolvableFloat::from_nbt_tag(compound.get("speed_multiplier")?)?;
        Some(Self {
            uses,
            speed_multiplier,
        })
    }
}

impl HashComponent for BrewingFuel {
    fn hash_component(&self, hasher: &mut ComponentHasher) {
        let mut entries = Vec::with_capacity(2);
        push_hash_entry(&mut entries, "uses", &self.uses);
        push_hash_entry(&mut entries, "speed_multiplier", &self.speed_multiplier);
        sort_map_entries(&mut entries);
        hasher.start_map();
        for entry in entries {
            hasher.put_raw_bytes(&entry.key_bytes);
            hasher.put_raw_bytes(&entry.value_bytes);
        }
        hasher.end_map();
    }
}

fn push_hash_entry<T: HashComponent + ?Sized>(entries: &mut Vec<HashEntry>, key: &str, value: &T) {
    let mut key_hasher = ComponentHasher::new();
    key_hasher.put_string(key);
    let mut value_hasher = ComponentHasher::new();
    value.hash_component(&mut value_hasher);
    entries.push(HashEntry::new(key_hasher, value_hasher));
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use simdnbt::FromNbtTag as _;
    use simdnbt::ToNbtTag as _;
    use simdnbt::borrow::read_tag;
    use simdnbt::owned::NbtTag;
    use steel_utils::Identifier;
    use steel_utils::hash::HashComponent as _;
    use steel_utils::serial::{ReadFrom as _, WriteTo as _};

    use super::BrewingFuel;
    use crate::context_provider::{ResolvableFloat, ResolvableInt};

    fn parse(tag: NbtTag) -> Option<BrewingFuel> {
        let mut bytes = Vec::new();
        tag.write(&mut bytes);
        let borrowed = read_tag(&mut Cursor::new(bytes.as_slice())).ok()?;
        BrewingFuel::from_nbt_tag(borrowed.as_tag())
    }

    #[test]
    fn round_trips_references_in_both_codecs() {
        let uses_key = Identifier::vanilla_static("brewing/uses_default");
        let speed_key = Identifier::vanilla_static("brewing/speed_default");
        let value = BrewingFuel::from_keys(uses_key.clone(), speed_key.clone());

        let nbt = value.clone().to_nbt_tag();
        assert_eq!(parse(nbt.clone()), Some(value.clone()));
        assert_eq!(value.compute_hash(), nbt.compute_hash());

        let mut network = Vec::new();
        value.write(&mut network).expect("fuel should encode");
        let mut expected = Vec::new();
        false.write(&mut expected).expect("uses either flag");
        uses_key.write(&mut expected).expect("uses key");
        false.write(&mut expected).expect("speed flag");
        speed_key.write(&mut expected).expect("speed key");
        assert_eq!(network, expected);
        assert_eq!(
            BrewingFuel::read(&mut Cursor::new(network.as_slice())).expect("fuel should decode"),
            value
        );
    }

    #[test]
    fn round_trips_constants_in_both_codecs() {
        let value = BrewingFuel::new(ResolvableInt::Constant(20), ResolvableFloat::Constant(2.0));

        let nbt = value.clone().to_nbt_tag();
        assert_eq!(parse(nbt.clone()), Some(value.clone()));
        assert_eq!(value.compute_hash(), nbt.compute_hash());

        let mut network = Vec::new();
        value.write(&mut network).expect("constant fuel encode");
        let mut expected = Vec::new();
        true.write(&mut expected).expect("uses either flag");
        20_i32.write(&mut expected).expect("uses constant");
        true.write(&mut expected).expect("speed flag");
        2.0_f32.write(&mut expected).expect("speed constant");
        assert_eq!(network, expected);
        assert_eq!(
            BrewingFuel::read(&mut Cursor::new(network.as_slice()))
                .expect("constant fuel should decode"),
            value
        );
    }
}
