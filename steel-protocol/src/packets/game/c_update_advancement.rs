use steel_macros::{ClientPacket, WriteTo};
use steel_registry::advancement::AdvancementProgressData;
use steel_registry::advancement::registry::AdvancementNode;
use steel_registry::packets::play::C_UPDATE_ADVANCEMENTS;
use steel_utils::Identifier;

/// Updates the client advancement tree and progress.
#[derive(ClientPacket, WriteTo, Clone, Debug)]
#[packet_id(Play = C_UPDATE_ADVANCEMENTS)]
pub struct CUpdateAdvancements {
    /// Whether the client should clear its existing advancement tree before applying this update.
    pub reset: bool,
    /// Newly visible advancement nodes to add.
    pub added: Vec<AdvancementNode>,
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
    pub fn new(
        reset: bool,
        added: Vec<AdvancementNode>,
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
    use steel_registry::{ItemStackTemplate, REGISTRY, init_vanilla_registry};
    use steel_utils::Identifier;
    use steel_utils::codec::VarInt;
    use steel_utils::serial::{PrefixedRead, ReadFrom, WriteTo};
    use text_components::TextComponent;

    use super::CUpdateAdvancements;
    use crate::packet_traits::ClientPacket;
    use crate::utils::ConnectionProtocol;

    fn decode_positioned_advancement_26_3(cursor: &mut Cursor<&[u8]>) -> (Identifier, f32, f32) {
        let id = Identifier::read(cursor).expect("advancement id");
        let _parent = Option::<Identifier>::read(cursor).expect("parent");
        if bool::read(cursor).expect("has display") {
            let _title = TextComponent::read(cursor).expect("title");
            let _desc = TextComponent::read(cursor).expect("description");
            let _icon = ItemStackTemplate::read(cursor).expect("icon");
            let _frame = VarInt::read(cursor).expect("frame");
            let flags = i32::read(cursor).expect("flags");
            if (flags & 1) != 0 {
                let _bg = Identifier::read(cursor).expect("background");
            }
        }
        let req_groups = usize::try_from(VarInt::read(cursor).expect("req groups").0)
            .expect("non-negative groups");
        for _ in 0..req_groups {
            let req_len = usize::try_from(VarInt::read(cursor).expect("req len").0)
                .expect("non-negative reqs");
            for _ in 0..req_len {
                let _criterion = String::read_prefixed::<VarInt>(cursor).expect("criterion");
            }
        }
        let _telemetry = bool::read(cursor).expect("telemetry");
        let x = f32::read(cursor).expect("positioned x");
        let y = f32::read(cursor).expect("positioned y");
        (id, x, y)
    }

    #[test]
    fn packet_id_and_wire_payload_match_vanilla_26_3_protocol() {
        init_vanilla_registry();

        let end_root_node = REGISTRY
            .advancements
            .by_key(&Identifier::vanilla_static("end/root"))
            .expect("end/root exists");
        let hidden_node = REGISTRY
            .advancements
            .iter()
            .find_map(|(_, node)| (!node.has_display()).then_some(node))
            .expect("at least one displayless advancement exists");

        let packet = CUpdateAdvancements::new(
            true,
            vec![end_root_node.clone(), hidden_node.clone()],
            vec![AdvancementProgressData {
                id: Identifier::vanilla_static("end/root"),
                progress: vec![Criteria {
                    criterion_id: Cow::Borrowed("entered_end"),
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

        // Decode both added nodes directly using MC 26.3 PositionedAdvancement.STREAM_CODEC.
        let (end_root_id, end_root_x, end_root_y) = decode_positioned_advancement_26_3(&mut cursor);
        let end_root_location = end_root_node.get_location();
        assert_eq!(end_root_id, Identifier::vanilla_static("end/root"));
        assert_eq!(end_root_x.to_bits(), end_root_location.0.to_bits());
        assert_eq!(end_root_y.to_bits(), end_root_location.1.to_bits());

        let (hidden_id, hidden_x, hidden_y) = decode_positioned_advancement_26_3(&mut cursor);
        let hidden_location = hidden_node.get_location();
        assert_eq!(&hidden_id, hidden_node.value().key());
        assert_eq!(hidden_x.to_bits(), hidden_location.0.to_bits());
        assert_eq!(hidden_y.to_bits(), hidden_location.1.to_bits());

        assert_eq!(VarInt::read(&mut cursor).expect("removed len").0, 1);
        assert_eq!(
            Identifier::read(&mut cursor).expect("removed id"),
            Identifier::vanilla_static("story/removed_example")
        );

        assert_eq!(VarInt::read(&mut cursor).expect("progress len").0, 1);
        assert_eq!(
            Identifier::read(&mut cursor).expect("progress id"),
            Identifier::vanilla_static("end/root")
        );
        assert_eq!(VarInt::read(&mut cursor).expect("criteria len").0, 1);
        assert_eq!(
            String::read_prefixed::<VarInt>(&mut cursor).expect("criterion id"),
            "entered_end"
        );
        assert_eq!(
            Option::<i64>::read(&mut cursor).expect("achieve date"),
            Some(1_700_000_000_000)
        );
        assert!(bool::read(&mut cursor).expect("show_advancements"));
        assert_eq!(cursor.position(), encoded.len() as u64);
    }
}
