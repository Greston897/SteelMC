use steel_macros::{ClientPacket, WriteTo};
use steel_registry::packets::config::C_CUSTOM_PAYLOAD;
use steel_registry::packets::play::C_CUSTOM_PAYLOAD as PLAY_C_CUSTOM_PAYLOAD;
use steel_utils::Identifier;

#[derive(WriteTo, ClientPacket, Clone, Debug)]
#[packet_id(Config = C_CUSTOM_PAYLOAD, Play = PLAY_C_CUSTOM_PAYLOAD)]
pub struct CCustomPayload {
    pub identifier: Identifier,
    #[write(as = Prefixed(VarInt))]
    pub payload: Box<[u8]>,
}

impl CCustomPayload {
    #[must_use]
    pub const fn new(identifier: Identifier, payload: Box<[u8]>) -> Self {
        Self {
            identifier,
            payload,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use steel_registry::packets::config::C_CUSTOM_PAYLOAD as CONFIG_ID;
    use steel_registry::packets::play::C_CUSTOM_PAYLOAD as PLAY_ID;
    use steel_utils::Identifier;
    use steel_utils::codec::VarInt;
    use steel_utils::serial::{PrefixedRead, ReadFrom, WriteTo};

    use super::CCustomPayload;
    use crate::packet_traits::ClientPacket;
    use crate::utils::ConnectionProtocol;

    #[test]
    fn custom_payload_encodes_identifier_and_prefixed_bytes_for_config_and_play() {
        let packet = CCustomPayload::new(
            Identifier::vanilla_static("brand"),
            b"SteelMC".to_vec().into_boxed_slice(),
        );

        assert_eq!(packet.get_id(ConnectionProtocol::Config), Some(CONFIG_ID));
        assert_eq!(packet.get_id(ConnectionProtocol::Play), Some(PLAY_ID));
        assert_eq!(packet.get_id(ConnectionProtocol::Login), None);

        let mut encoded = Vec::new();
        packet.write(&mut encoded).expect("custom payload encodes");

        let mut cursor = Cursor::new(encoded.as_slice());
        assert_eq!(
            Identifier::read(&mut cursor).expect("id reads"),
            Identifier::vanilla_static("brand")
        );
        assert_eq!(
            Vec::<u8>::read_prefixed::<VarInt>(&mut cursor).expect("payload reads"),
            b"SteelMC"
        );
        assert_eq!(cursor.position(), encoded.len() as u64);
    }
}
