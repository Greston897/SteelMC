//! # Steel Protocol Packet Traits
//!
//! This module contains the traits for the packets.
use std::{
    cell::RefCell,
    io::{Cursor, Write},
    num::NonZeroU32,
    sync::Arc,
};

use flate2::{Compress, Compression, FlushCompress, Status};
use serde::Deserialize;
use steel_utils::{
    FrontVec,
    codec::VarInt,
    serial::{ReadFrom, WriteTo},
};

use crate::utils::{ConnectionProtocol, MAX_PACKET_DATA_SIZE, MAX_PACKET_SIZE, PacketError};

// These are the network read/write traits
/// A trait for packets sent from the server to the client.
pub trait ServerPacket: ReadFrom {
    /// Reads a packet from the given data.
    fn read_packet(data: &mut Cursor<&[u8]>) -> Result<Self, PacketError> {
        Self::read(data).map_err(PacketError::from)
    }
}

/// A trait for packets sent from the client to the server.
pub trait ClientPacket: WriteTo {
    /// Writes the packet to the given writer.
    ///
    /// # Errors
    /// - If the packet fails to write.
    /// - If the protocol is invalid.
    fn write_packet(
        &self,
        writer: &mut impl Write,
        protocol: ConnectionProtocol,
    ) -> Result<(), PacketError> {
        let packet_id = self
            .get_id(protocol)
            .ok_or(PacketError::InvalidProtocol(format!(
                "Invalid protocol {protocol:?}"
            )))?;
        VarInt(packet_id).write(writer)?;
        self.write(writer).map_err(PacketError::from)
    }

    /// Gets the ID of the packet for the given protocol.
    fn get_id(&self, protocol: ConnectionProtocol) -> Option<i32>;
}

/// Information about compression.
#[derive(Copy, Clone, Debug, Deserialize, PartialEq, Eq, Hash)]
pub struct CompressionInfo {
    /// The compression threshold used when compression is enabled.
    /// Its an `NonZeroU32` to allow for nullptr optimization in `Option<Self>` cases
    pub threshold: NonZeroU32,
    /// A value between `0..9`.
    /// `1` = Optimize for the best speed of encoding.
    /// `9` = Optimize for the size of data being encoded.
    pub level: i32,
}

impl CompressionInfo {
    /// Vanilla default compression threshold in bytes.
    pub const DEFAULT_THRESHOLD: u32 = 256;
    /// Steel's default zlib compression level.
    pub const DEFAULT_LEVEL: i32 = 4;
}

impl Default for CompressionInfo {
    #[expect(
        clippy::unwrap_used,
        reason = "the default threshold is a known nonzero compression threshold"
    )]
    fn default() -> Self {
        Self {
            threshold: NonZeroU32::new(Self::DEFAULT_THRESHOLD).unwrap(),
            level: Self::DEFAULT_LEVEL,
        }
    }
}

/// Represents an encoded clientbound packet, optionally applying compression based on threshold and level.
///
/// # Packet Size Limits
/// - Maximum packet size: 2097151 bytes (2^21 - 1, max 3-byte `VarInt`)
/// - Maximum uncompressed size for compressed packets: 8388608 bytes (2^23)
/// - Length field must not exceed 3 bytes
///
/// # Packet Encoding Format
///
/// **Without Compression:**
/// ```text
/// [Length: VarInt]     Length of (Packet ID + Data)
/// [Packet ID: VarInt]  Protocol ID from packet report
/// [Data: Byte Array]   Packet payload
/// ```
///
/// **With Compression (size >= threshold):**
/// ```text
/// [Length: VarInt]     Length of (Data Length + compressed data)
/// [Data Length: VarInt] Length of uncompressed (Packet ID + Data)
/// [Compressed Data]    zlib compressed (Packet ID + Data)
/// ```
///
/// **With Compression (size < threshold):**
/// ```text
/// [Length: VarInt]     Length of (Data Length + uncompressed data)
/// [Data Length: VarInt] 0 to indicate uncompressed
/// [Packet ID: VarInt]  Protocol ID from packet report
/// [Data: Byte Array]   Uncompressed packet payload
/// ```
///
/// Compression is only applied when:
/// 1. Compression is enabled via Set Compression packet
/// 2. The uncompressed data length meets/exceeds the threshold
/// 3. The threshold is non-negative
#[derive(Clone)]
pub struct EncodedPacket {
    // This is optimized for reduces allocation
    /// The encoded data.
    pub encoded_data: Arc<FrontVec>,
}

/// Default tail capacity for packet serialization buffers.
/// Fits the vast majority of small play packets (entity motion, head rotation,
/// block updates, keep-alives) in a single allocation without growth copies.
const DEFAULT_PACKET_BUFFER_CAPACITY: usize = 64;

thread_local! {
    /// Reusable per-thread zlib compressor state.
    ///
    /// Reusing a warm `flate2::Compress` via `reset()` eliminates the ~260 KB
    /// deflate hash-table allocation and zeroing that `ZlibEncoder::new` incurs
    /// on every single compressed packet.
    static ZLIB_COMPRESSOR: RefCell<Option<(u32, Compress)>> = const { RefCell::new(None) };
}

fn compress_zlib_into(input: &[u8], level: u32, out: &mut FrontVec) -> Result<(), PacketError> {
    ZLIB_COMPRESSOR.with(|cell| {
        let mut slot = cell.borrow_mut();
        let compressor = match slot.as_mut() {
            Some((cached_level, compressor)) if *cached_level == level => {
                compressor.reset();
                compressor
            }
            _ => {
                let (_, compressor) =
                    slot.insert((level, Compress::new(Compression::new(level), true)));
                compressor
            }
        };

        let out_vec = out.inner_vec_mut();
        let mut consumed = 0usize;
        loop {
            let remaining = input.len().saturating_sub(consumed);
            if out_vec.len() == out_vec.capacity() {
                out_vec.reserve(remaining.max(256));
            }
            let status = compressor
                .compress_vec(&input[consumed..], out_vec, FlushCompress::Finish)
                .map_err(|err| PacketError::CompressionFailed(err.to_string()))?;
            consumed = compressor.total_in() as usize;
            match status {
                Status::StreamEnd => break,
                Status::Ok => {
                    if out_vec.len() == out_vec.capacity() {
                        out_vec.reserve(remaining.max(256));
                    }
                }
                Status::BufError => {
                    let spare = out_vec.capacity().saturating_sub(out_vec.len());
                    out_vec.reserve(spare.max(remaining).max(256) + 256);
                }
            }
        }
        Ok(())
    })
}

impl EncodedPacket {
    fn from_data_uncompressed(mut packet_data: FrontVec) -> Result<Self, PacketError> {
        let data_len = packet_data.len();
        let varint_size = VarInt::written_size(data_len as i32);

        let complete_len = varint_size + data_len;
        if complete_len > MAX_PACKET_SIZE {
            return Err(PacketError::TooLong(complete_len));
        }

        VarInt(data_len as i32).set_in_front(&mut packet_data, varint_size);

        Ok(Self {
            encoded_data: Arc::new(packet_data),
        })
    }

    fn from_packet_data(
        mut packet_data: FrontVec,
        compression: CompressionInfo,
    ) -> Result<Self, PacketError> {
        let data_len = packet_data.len();
        // We dont need any more size check to convert to i32 as MAX_PACKET_DATA_SIZE < i32::MAX
        if data_len + VarInt::MAX_SIZE * 2 > MAX_PACKET_DATA_SIZE {
            return Err(PacketError::TooLong(data_len));
        }

        if data_len >= compression.threshold.get() as _ {
            // Pre-size output buffer for typical Minecraft packet compression (~40-60%)
            // while bounding initial reservation for huge payloads.
            let estimated_compressed = if compression.level <= 0 {
                data_len.saturating_add(64)
            } else {
                (data_len / 2).clamp(256, 65_536)
            };
            let mut buf = FrontVec::capacity(10, estimated_compressed);
            let level = compression.level.clamp(0, 9).cast_unsigned();
            compress_zlib_into(&packet_data, level, &mut buf)?;

            // compressed data cant be larger so we dont need to check the size again
            let varint_size = VarInt::written_size(data_len as i32);
            let full_len = varint_size + buf.len();
            let full_varint_size = VarInt::written_size(full_len as i32);

            VarInt(data_len as i32).set_in_front(&mut buf, varint_size);
            VarInt(full_len as i32).set_in_front(&mut buf, full_varint_size);
            log::trace!(
                "data length: {data_len}, full length: {full_len}, varint size: {varint_size}, full varint size: {full_varint_size}"
            );

            Ok(Self {
                encoded_data: Arc::new(buf),
            })
        } else {
            // Pushed before data:
            // Length of (Data Length) + length of compressed (Packet ID + Data)
            // 0 to indicate uncompressed

            let data_len_with_header = data_len + 1;
            let varint_size = VarInt::written_size(data_len_with_header as i32);

            VarInt(0).set_in_front(&mut packet_data, 1);
            VarInt(data_len_with_header as i32).set_in_front(&mut packet_data, varint_size);

            Ok(Self {
                encoded_data: Arc::new(packet_data),
            })
        }
    }

    /// Creates a new `EncodedPacket` from a bare packet.
    ///
    /// # Errors
    /// - If the packet fails to write.
    /// - If the packet fails to compress.
    pub fn from_bare<P: ClientPacket>(
        packet: P,
        compression: Option<CompressionInfo>,
        protocol: ConnectionProtocol,
    ) -> Result<Self, PacketError> {
        Self::from_bare_with_capacity(
            packet,
            DEFAULT_PACKET_BUFFER_CAPACITY,
            compression,
            protocol,
        )
    }

    /// Creates a new `EncodedPacket` from a bare packet, pre-reserving
    /// `payload_capacity_hint` bytes in the serialization buffer to avoid
    /// repeated reallocations on large packets such as chunks and light updates.
    ///
    /// # Errors
    /// - If the packet fails to write.
    /// - If the packet fails to compress.
    pub fn from_bare_with_capacity<P: ClientPacket>(
        packet: P,
        payload_capacity_hint: usize,
        compression: Option<CompressionInfo>,
        protocol: ConnectionProtocol,
    ) -> Result<Self, PacketError> {
        let buf = Self::write_vec_with_capacity(packet, payload_capacity_hint, protocol)?;
        Self::from_data(buf, compression)
    }

    /// Wraps an already-encoded payload (packet ID plus body) into a transport
    /// frame without compression.
    ///
    /// Used by tests that need to exercise the framing layer with arbitrary
    /// bytes instead of a real packet type.
    #[cfg(test)]
    pub(crate) fn from_raw_data(packet_data: &[u8]) -> Self {
        let mut buf = FrontVec::capacity(VarInt::MAX_SIZE, packet_data.len());
        buf.extend_from_slice(packet_data);
        Self::from_data_uncompressed(buf).expect("test payload fits in one packet")
    }

    fn write_vec_with_capacity<P: ClientPacket>(
        packet: P,
        payload_capacity_hint: usize,
        protocol: ConnectionProtocol,
    ) -> Result<FrontVec, PacketError> {
        let mut buf = FrontVec::capacity(6, payload_capacity_hint);
        packet.write_packet(&mut buf, protocol)?;
        Ok(buf)
    }

    fn from_data(buf: FrontVec, compression: Option<CompressionInfo>) -> Result<Self, PacketError> {
        if let Some(compression) = compression {
            Self::from_packet_data(buf, compression)
        } else {
            Self::from_data_uncompressed(buf)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Read};

    use flate2::read::ZlibDecoder;
    use steel_utils::{FrontVec, codec::VarInt, serial::ReadFrom};

    use super::{CompressionInfo, EncodedPacket};

    fn decode_compressed_frame(encoded: &EncodedPacket) -> Vec<u8> {
        let mut cursor = Cursor::new(encoded.encoded_data.as_slice());
        let frame_len = VarInt::read(&mut cursor).expect("frame length varint").0 as usize;
        let remaining_start = cursor.position() as usize;
        assert_eq!(
            encoded.encoded_data.len() - remaining_start,
            frame_len,
            "outer packet length prefix should match remaining payload bytes"
        );
        let data_len = VarInt::read(&mut cursor).expect("data length varint").0 as usize;
        let body = &encoded.encoded_data.as_slice()[cursor.position() as usize..];
        if data_len == 0 {
            return body.to_vec();
        }
        let mut decoder = ZlibDecoder::new(body);
        let mut out = Vec::with_capacity(data_len);
        decoder
            .read_to_end(&mut out)
            .expect("valid zlib stream from reusable compressor");
        assert_eq!(out.len(), data_len);
        out
    }

    #[test]
    fn thread_local_compressor_round_trips_across_levels_and_payload_shapes() {
        let repeatable = vec![0x5A_u8; 4096];
        let pseudo_random: Vec<u8> = (0_u32..2048)
            .map(|i| {
                let mixed = i.wrapping_mul(2_654_435_761) ^ (i >> 7);
                (mixed & 0xFF) as u8
            })
            .collect();
        let small = b"short".to_vec();

        for level in [0, 1, 4, 6, 9] {
            let compression = CompressionInfo {
                level,
                ..CompressionInfo::default()
            };
            for payload in [&small, &repeatable, &pseudo_random] {
                let mut front = FrontVec::capacity(6, payload.len());
                front.extend_from_slice(payload);
                let encoded =
                    EncodedPacket::from_data(front, Some(compression)).expect("encode succeeds");
                let decoded = decode_compressed_frame(&encoded);
                assert_eq!(&decoded, payload);
            }
        }
    }
}
