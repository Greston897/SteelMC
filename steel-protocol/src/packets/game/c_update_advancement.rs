use steel_macros::{ClientPacket, WriteTo};
use steel_registry::advancement::AdvancementProgressData;
use steel_registry::advancement::registry::AdvancementNodeRef;
use steel_registry::packets::play::C_UPDATE_ADVANCEMENTS;
use steel_utils::Identifier;

/// Updates the client advancement tree and progress.
#[derive(ClientPacket, WriteTo, Clone, Debug)]
#[packet_id(Play = C_UPDATE_ADVANCEMENTS)]
pub struct CUpdateAdvancements {
    /// Whether the client should clear its existing advancement tree before applying this update.
    pub reset: bool,
    /// Newly visible advancement nodes to add.
    pub added: Vec<AdvancementNodeRef>,
    /// Advancement identifiers to remove from the client.
    pub removed: Vec<Identifier>,
    /// Updated criterion progress entries.
    pub progress: Vec<AdvancementProgressData>,
    /// Whether newly completed advancements should trigger toast notifications.
    pub show_advancements: bool,
}

impl CUpdateAdvancements {
    /// Creates a new update advancement packet.
    #[must_use]
    pub const fn new(
        reset: bool,
        added: Vec<AdvancementNodeRef>,
        progress: Vec<AdvancementProgressData>,
        removed: Vec<Identifier>,
        show_advancements: bool,
    ) -> Self {
        Self {
            reset,
            added,
            removed,
            progress,
            show_advancements,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;
    use std::io::Cursor;

    use steel_registry::advancement::{AdvancementProgressData, Criteria};
    use steel_registry::packets::play::C_UPDATE_ADVANCEMENTS;
    use steel_registry::{REGISTRY, init_vanilla_registry};
    use steel_utils::Identifier;
    use steel_utils::codec::VarInt;
    use steel_utils::serial::{PrefixedRead, ReadFrom, WriteTo};

    use super::CUpdateAdvancements;
    use crate::packet_traits::ClientPacket;
    use crate::utils::ConnectionProtocol;

    #[test]
    fn packet_id_and_wire_payload_match_vanilla_protocol() {
        init_vanilla_registry();

        let root_node = REGISTRY
            .advancements
            .by_key(&Identifier::vanilla_static("story/root"))
            .expect("story/root exists");
        let hidden_node = REGISTRY
            .advancements
            .iter()
            .find_map(|(_, node)| (!node.has_display()).then_some(node))
            .expect("at least one displayless advancement exists");

        let packet = CUpdateAdvancements::new(
            true,
            vec![root_node, hidden_node],
            vec![AdvancementProgressData {
                id: Identifier::vanilla_static("story/root"),
                progress: vec![Criteria {
                    criterion_id: Cow::Borrowed("crafting_table"),
                    achieve_date: Some(1_700_000_000_000),
                }],
            }],
            vec![Identifier::vanilla_static("story/removed_example")],
            true,
        );

        assert_eq!(
            packet.get_id(ConnectionProtocol::Play),
            Some(C_UPDATE_ADVANCEMENTS)
        );
        assert_eq!(packet.get_id(ConnectionProtocol::Config), None);

        let mut encoded = Vec::new();
        packet.write(&mut encoded).expect("packet writes");

        let mut cursor = Cursor::new(encoded.as_slice());
        assert!(bool::read(&mut cursor).expect("reset bool"));
        let added_count = VarInt::read(&mut cursor).expect("added len").0;
        assert_eq!(added_count, 2);

        // Verify both added nodes decode cleanly in vanilla order before removed/progress.
        let mut expected_added = Vec::new();
        root_node
            .write(&mut expected_added)
            .expect("root node writes");
        hidden_node
            .write(&mut expected_added)
            .expect("hidden node writes");
        let start = usize::try_from(cursor.position()).expect("cursor fits usize");
        assert_eq!(
            &encoded[start..start + expected_added.len()],
            expected_added.as_slice()
        );
        cursor.set_position((start + expected_added.len()) as u64);

        assert_eq!(VarInt::read(&mut cursor).expect("removed len").0, 1);
        assert_eq!(
            Identifier::read(&mut cursor).expect("removed id"),
            Identifier::vanilla_static("story/removed_example")
        );

        assert_eq!(VarInt::read(&mut cursor).expect("progress len").0, 1);
        assert_eq!(
            Identifier::read(&mut cursor).expect("progress id"),
            Identifier::vanilla_static("story/root")
        );
        assert_eq!(VarInt::read(&mut cursor).expect("criteria len").0, 1);
        assert_eq!(
            String::read_prefixed::<VarInt>(&mut cursor).expect("criterion id"),
            "crafting_table"
        );
        assert_eq!(
            Option::<i64>::read(&mut cursor).expect("achieve date"),
            Some(1_700_000_000_000)
        );
        assert!(bool::read(&mut cursor).expect("show_advancements"));
        assert_eq!(cursor.position(), encoded.len() as u64);
    }
}
