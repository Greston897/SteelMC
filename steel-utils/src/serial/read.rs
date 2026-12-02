use std::{
    array,
    io::{Cursor, Error, Read, Result},
    str::FromStr,
};

use uuid::Uuid;

use crate::{
    Identifier,
    codec::VarInt,
    serial::{PrefixedRead, ReadFrom},
};

impl ReadFrom for bool {
    fn read(data: &mut Cursor<&[u8]>) -> Result<Self> {
        let byte = u8::read(data)?;
        Ok(byte != 0)
    }
}

impl ReadFrom for u8 {
    fn read(data: &mut Cursor<&[u8]>) -> Result<Self> {
        let mut buf = [0; size_of::<Self>()];
        data.read_exact(&mut buf)?;
        Ok(Self::from_be_bytes(buf))
    }
}

impl ReadFrom for u16 {
    fn read(data: &mut Cursor<&[u8]>) -> Result<Self> {
        let mut buf = [0; size_of::<Self>()];
        data.read_exact(&mut buf)?;
        Ok(Self::from_be_bytes(buf))
    }
}

impl ReadFrom for u32 {
    fn read(data: &mut Cursor<&[u8]>) -> Result<Self> {
        let mut buf = [0; size_of::<Self>()];
        data.read_exact(&mut buf)?;
        Ok(Self::from_be_bytes(buf))
    }
}

impl ReadFrom for u64 {
    fn read(data: &mut Cursor<&[u8]>) -> Result<Self> {
        let mut buf = [0; size_of::<Self>()];
        data.read_exact(&mut buf)?;
        Ok(Self::from_be_bytes(buf))
    }
}

impl ReadFrom for i8 {
    fn read(data: &mut Cursor<&[u8]>) -> Result<Self> {
        let mut buf = [0; size_of::<Self>()];
        data.read_exact(&mut buf)?;
        Ok(Self::from_be_bytes(buf))
    }
}

impl ReadFrom for i16 {
    fn read(data: &mut Cursor<&[u8]>) -> Result<Self> {
        let mut buf = [0; size_of::<Self>()];
        data.read_exact(&mut buf)?;
        Ok(Self::from_be_bytes(buf))
    }
}

impl ReadFrom for i32 {
    fn read(data: &mut Cursor<&[u8]>) -> Result<Self> {
        let mut buf = [0; size_of::<Self>()];
        data.read_exact(&mut buf)?;
        Ok(Self::from_be_bytes(buf))
    }
}

impl ReadFrom for i64 {
    fn read(data: &mut Cursor<&[u8]>) -> Result<Self> {
        let mut buf = [0; size_of::<Self>()];
        data.read_exact(&mut buf)?;
        Ok(Self::from_be_bytes(buf))
    }
}

impl ReadFrom for f32 {
    fn read(data: &mut Cursor<&[u8]>) -> Result<Self> {
        let mut buf = [0; size_of::<Self>()];
        data.read_exact(&mut buf)?;
        Ok(Self::from_be_bytes(buf))
    }
}

impl ReadFrom for f64 {
    fn read(data: &mut Cursor<&[u8]>) -> Result<Self> {
        let mut buf = [0; size_of::<Self>()];
        data.read_exact(&mut buf)?;
        Ok(Self::from_be_bytes(buf))
    }
}

impl<T: ReadFrom> ReadFrom for Option<T> {
    fn read(data: &mut Cursor<&[u8]>) -> Result<Self> {
        if bool::read(data)? {
            Ok(Some(T::read(data)?))
        } else {
            Ok(None)
        }
    }
}

impl<T: ReadFrom, const N: usize> ReadFrom for [T; N] {
    fn read(data: &mut Cursor<&[u8]>) -> Result<Self> {
        array::try_from_fn(|_| T::read(data))
    }
}

impl ReadFrom for Uuid {
    fn read(data: &mut Cursor<&[u8]>) -> Result<Self> {
        let most_significant_bits = u64::read(data)?;
        let least_significant_bits = u64::read(data)?;

        Ok(Uuid::from_u64_pair(
            most_significant_bits,
            least_significant_bits,
        ))
    }
}

impl ReadFrom for String {
    /// Reads a `VarInt`-length-prefixed UTF-8 string, vanilla's
    /// `FriendlyByteBuf.readUtf`.
    fn read(data: &mut Cursor<&[u8]>) -> Result<Self> {
        String::read_prefixed::<VarInt>(data)
    }
}

impl ReadFrom for Identifier {
    fn read(data: &mut Cursor<&[u8]>) -> Result<Self> {
        Identifier::from_str(&String::read_prefixed::<VarInt>(data)?).map_err(Error::other)
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, ErrorKind};

    use uuid::Uuid;

    use crate::Identifier;
    use crate::serial::{ReadFrom, WriteTo};

    #[test]
    fn primitives_and_compounds_roundtrip_big_endian() {
        let mut buf = Vec::new();
        true.write(&mut buf).expect("bool writes");
        false.write(&mut buf).expect("bool writes");
        0xAB_u8.write(&mut buf).expect("u8 writes");
        0x1234_u16.write(&mut buf).expect("u16 writes");
        0xDEAD_BEEF_u32.write(&mut buf).expect("u32 writes");
        let unsigned_wide = 0x0102_0304_0506_0708_u64;
        unsigned_wide.write(&mut buf).expect("u64 writes");
        (-42_i8).write(&mut buf).expect("i8 writes");
        (-12_345_i16).write(&mut buf).expect("i16 writes");
        (-987_654_321_i32).write(&mut buf).expect("i32 writes");
        let signed_wide = -1_234_567_890_123_i64;
        signed_wide.write(&mut buf).expect("i64 writes");
        1.5_f32.write(&mut buf).expect("f32 writes");
        (-2.25_f64).write(&mut buf).expect("f64 writes");
        Some(99_u16).write(&mut buf).expect("Some writes");
        None::<u16>.write(&mut buf).expect("None writes");
        [1_u8, 2, 3, 4].write(&mut buf).expect("array writes");
        let uuid = Uuid::from_u64_pair(0x1122_3344_5566_7788, 0x99AA_BBCC_DDEE_FF00);
        uuid.write(&mut buf).expect("uuid writes");
        "hello steel".write(&mut buf).expect("string writes");
        let id = Identifier::vanilla_static("diamond_sword");
        id.write(&mut buf).expect("identifier writes");

        let mut cursor = Cursor::new(buf.as_slice());
        assert!(bool::read(&mut cursor).expect("bool reads"));
        assert!(!bool::read(&mut cursor).expect("bool reads"));
        assert_eq!(u8::read(&mut cursor).expect("u8 reads"), 0xAB);
        assert_eq!(u16::read(&mut cursor).expect("u16 reads"), 0x1234);
        assert_eq!(u32::read(&mut cursor).expect("u32 reads"), 0xDEAD_BEEF);
        assert_eq!(
            u64::read(&mut cursor).expect("u64 reads"),
            0x0102_0304_0506_0708
        );
        assert_eq!(i8::read(&mut cursor).expect("i8 reads"), -42);
        assert_eq!(i16::read(&mut cursor).expect("i16 reads"), -12_345);
        assert_eq!(i32::read(&mut cursor).expect("i32 reads"), -987_654_321);
        assert_eq!(
            i64::read(&mut cursor).expect("i64 reads"),
            -1_234_567_890_123
        );
        assert_eq!(
            f32::read(&mut cursor).expect("f32 reads").to_bits(),
            1.5_f32.to_bits()
        );
        assert_eq!(
            f64::read(&mut cursor).expect("f64 reads").to_bits(),
            (-2.25_f64).to_bits()
        );
        assert_eq!(
            Option::<u16>::read(&mut cursor).expect("Some reads"),
            Some(99)
        );
        assert_eq!(Option::<u16>::read(&mut cursor).expect("None reads"), None);
        assert_eq!(
            <[u8; 4]>::read(&mut cursor).expect("array reads"),
            [1, 2, 3, 4]
        );
        assert_eq!(Uuid::read(&mut cursor).expect("uuid reads"), uuid);
        assert_eq!(
            String::read(&mut cursor).expect("string reads"),
            "hello steel"
        );
        assert_eq!(Identifier::read(&mut cursor).expect("identifier reads"), id);
        assert_eq!(cursor.position(), buf.len() as u64);
    }

    #[test]
    fn truncated_inputs_return_unexpected_eof() {
        let short = [0x01_u8, 0x02];
        assert_eq!(
            u32::read(&mut Cursor::new(short.as_slice()))
                .expect_err("short u32 fails")
                .kind(),
            ErrorKind::UnexpectedEof
        );
        assert_eq!(
            Uuid::read(&mut Cursor::new(short.as_slice()))
                .expect_err("short uuid fails")
                .kind(),
            ErrorKind::UnexpectedEof
        );
    }
}
