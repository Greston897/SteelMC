//! Debug subscription request packet.

use std::io::{Cursor, Error, ErrorKind, Result};

use steel_macros::ServerPacket;
use steel_utils::codec::VarInt;
use steel_utils::serial::ReadFrom;

/// Cap on initial pre-allocation so a truncated packet cannot trigger OOM.
const MAX_INITIAL_SUBSCRIPTIONS_CAPACITY: usize = 256;

/// Serverbound packet that (un)subscribes to debug data streams.
///
/// Vanilla `ServerboundDebugSubscriptionRequestPacket(Set<DebugSubscription<?>>)`:
/// the wire form is a VarInt-prefixed list of `minecraft:debug_subscription`
/// registry ids. It is not a `(kind, subscribe)` pair — that shape would desync
/// the packet stream because vanilla sends a length prefix first.
#[derive(ServerPacket, Clone, Debug, PartialEq, Eq)]
pub struct SDebugSubscriptionRequest {
    /// Registry ids of the subscriptions the client now wants.
    pub subscriptions: Vec<i32>,
}

impl ReadFrom for SDebugSubscriptionRequest {
    fn read(data: &mut Cursor<&[u8]>) -> Result<Self> {
        // `ByteBufCodecs.collection(ReferenceOpenHashSet::new)` — a VarInt
        // element count, then every `ByteBufCodecs.registry` id.
        let raw_len = VarInt::read(data)?.0;
        let len = usize::try_from(raw_len).map_err(|_| {
            Error::new(
                ErrorKind::InvalidData,
                "negative debug subscription list length",
            )
        })?;
        let remaining = data
            .get_ref()
            .len()
            .saturating_sub(usize::try_from(data.position()).unwrap_or(usize::MAX));
        if len > remaining {
            return Err(Error::new(
                ErrorKind::UnexpectedEof,
                "debug subscription count exceeds remaining packet bytes",
            ));
        }
        let mut subscriptions =
            Vec::with_capacity(len.min(MAX_INITIAL_SUBSCRIPTIONS_CAPACITY));
        for _ in 0..len {
            subscriptions.push(VarInt::read(data)?.0);
        }
        Ok(Self { subscriptions })
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, ErrorKind};

    use steel_utils::codec::VarInt;
    use steel_utils::serial::{ReadFrom, WriteTo};

    use super::SDebugSubscriptionRequest;

    #[test]
    fn reads_valid_subscription_ids() {
        let mut bytes = Vec::new();
        VarInt(3).write(&mut bytes).expect("len encodes");
        VarInt(0).write(&mut bytes).expect("id 0 encodes");
        VarInt(7).write(&mut bytes).expect("id 7 encodes");
        VarInt(128).write(&mut bytes).expect("id 128 encodes");

        let packet = SDebugSubscriptionRequest::read(&mut Cursor::new(bytes.as_slice()))
            .expect("valid subscription request decodes");
        assert_eq!(packet.subscriptions, vec![0, 7, 128]);
    }

    #[test]
    fn rejects_negative_length() {
        let mut bytes = Vec::new();
        VarInt(-1).write(&mut bytes).expect("negative len encodes");

        let err = SDebugSubscriptionRequest::read(&mut Cursor::new(bytes.as_slice()))
            .expect_err("negative length must fail");
        assert_eq!(err.kind(), ErrorKind::InvalidData);
    }

    #[test]
    fn rejects_huge_length_without_oom() {
        let mut bytes = Vec::new();
        VarInt(i32::MAX)
            .write(&mut bytes)
            .expect("max varint encodes");

        let err = SDebugSubscriptionRequest::read(&mut Cursor::new(bytes.as_slice()))
            .expect_err("truncated massive length must fail without OOM");
        assert_eq!(err.kind(), ErrorKind::UnexpectedEof);
    }
}
