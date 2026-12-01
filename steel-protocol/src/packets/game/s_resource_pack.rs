//! Resource pack response packet.

use steel_macros::{ReadFrom, ServerPacket};
use uuid::Uuid;

/// Vanilla `ServerboundResourcePackPacket.Action` ordinals.
///
/// Vanilla writes the enum with `writeEnum`, which is a `VarInt`; the order
/// below is the declaration order and therefore the wire order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourcePackAction {
    /// The client applied the pack.
    SuccessfullyLoaded = 0,
    /// The client refused the pack.
    Declined = 1,
    /// The download failed.
    FailedDownload = 2,
    /// The pack was accepted and the download started.
    Accepted = 3,
    /// The downloaded pack is being applied.
    Downloaded = 4,
    /// The pack was invalidated by `CResourcePackPop`.
    InvalidUrl = 5,
    /// The pack failed to reload.
    FailedReload = 6,
    /// The pack was discarded.
    Discarded = 7,
}

impl ResourcePackAction {
    /// Decodes a vanilla action ordinal.
    #[must_use]
    pub const fn from_ordinal(ordinal: i32) -> Option<Self> {
        Some(match ordinal {
            0 => Self::SuccessfullyLoaded,
            1 => Self::Declined,
            2 => Self::FailedDownload,
            3 => Self::Accepted,
            4 => Self::Downloaded,
            5 => Self::InvalidUrl,
            6 => Self::FailedReload,
            7 => Self::Discarded,
            _ => return None,
        })
    }
}

/// Serverbound packet that reports the result of a resource pack push.
#[derive(ReadFrom, ServerPacket, Clone, Debug)]
pub struct SResourcePack {
    /// `UUID` of the pack the result belongs to.
    pub id: Uuid,
    /// Vanilla `ServerboundResourcePackPacket.Action` ordinal.
    #[read(as = VarInt)]
    pub action: i32,
}

impl SResourcePack {
    /// Returns the decoded vanilla action, if the ordinal is known.
    #[must_use]
    pub const fn decoded_action(&self) -> Option<ResourcePackAction> {
        ResourcePackAction::from_ordinal(self.action)
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use steel_utils::codec::VarInt;
    use steel_utils::serial::{ReadFrom, WriteTo};
    use uuid::Uuid;

    use super::{ResourcePackAction, SResourcePack};

    #[test]
    fn decodes_all_vanilla_resource_pack_action_ordinals() {
        let cases = [
            (0, ResourcePackAction::SuccessfullyLoaded),
            (1, ResourcePackAction::Declined),
            (2, ResourcePackAction::FailedDownload),
            (3, ResourcePackAction::Accepted),
            (4, ResourcePackAction::Downloaded),
            (5, ResourcePackAction::InvalidUrl),
            (6, ResourcePackAction::FailedReload),
            (7, ResourcePackAction::Discarded),
        ];

        for (ordinal, expected) in cases {
            let uuid = Uuid::from_u64_pair(1, ordinal as u64);
            let mut bytes = Vec::new();
            uuid.write(&mut bytes).expect("uuid writes");
            VarInt(ordinal).write(&mut bytes).expect("ordinal writes");

            let pkt = SResourcePack::read(&mut Cursor::new(bytes.as_slice()))
                .expect("SResourcePack decodes");
            assert_eq!(pkt.id, uuid);
            assert_eq!(pkt.decoded_action(), Some(expected));
        }

        assert_eq!(ResourcePackAction::from_ordinal(-1), None);
        assert_eq!(ResourcePackAction::from_ordinal(8), None);
    }
}
