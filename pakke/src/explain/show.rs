use super::schema::Variant;
use crate::{PakError, Reader};
use std::{
    fmt::Write,
    net::{Ipv4Addr, Ipv6Addr},
};

pub const PREVIEW: usize = 10;

/// What the numbers of a column stand for.
#[derive(Clone, Copy)]
pub enum Show<'a> {
    Number(&'a str),
    /// How long a text or a list is.
    Length,
    /// This many bytes of an array.
    Word(usize),
    Tag(&'a [Variant]),
}
impl Show<'_> {
    pub fn value(self, bits: u64) -> String {
        match self {
            Self::Number(ty) => number(ty, bits),
            Self::Length => bits.to_string(),
            Self::Word(count) => {
                let mut text = String::new();
                for byte in bits.to_le_bytes().iter().take(count) {
                    let _ = write!(text, "{byte:02x}");
                }
                text
            }
            Self::Tag(variants) => match variants.get(bits as usize) {
                Some(variant) => variant.name().into(),
                None => bits.to_string(),
            },
        }
    }

    /// What gets added to all of them.
    pub fn base(self, bits: u64) -> String {
        match self {
            Self::Number("f32" | "f64") | Self::Word(_) => format!("{bits:#x}"),
            Self::Number("char" | "bool") | Self::Length | Self::Tag(_) => bits.to_string(),
            Self::Number(ty) => number(ty, bits),
        }
    }
}

/// How you'd write a number in Rust, from the bits a column has for it.
pub fn number(ty: &str, bits: u64) -> String {
    match plain_type(ty) {
        "i8" => (bits as i8).to_string(),
        "i16" => (bits as i16).to_string(),
        "i32" => (bits as i32).to_string(),
        "i64" | "isize" => (bits as i64).to_string(),
        "f32" => format!("{:?}", f32::from_bits(bits as u32)),
        "f64" => format!("{:?}", f64::from_bits(bits)),
        "bool" => (bits != 0).to_string(),
        "char" => match char::from_u32(bits as u32) {
            Some(char) => format!("{char:?}"),
            None => format!("{bits:#x}"),
        },
        _ => bits.to_string(),
    }
}

/// The same from a value that's not in a table.
pub fn read(ty: &str, reader: &mut Reader<'_>) -> Result<String, PakError> {
    let ty = plain_type(ty);
    let bits = match ty {
        "u8" | "i8" | "bool" => reader.byte()?.into(),
        "f32" => u32::from_le_bytes(reader.array()?).into(),
        "f64" => u64::from_le_bytes(reader.array()?),
        "i16" | "i32" | "i64" | "isize" => reader.signed()? as u64,
        "u128" => return Ok(reader.unsigned_wide()?.to_string()),
        "i128" => return Ok(reader.signed_wide()?.to_string()),
        "Ipv4Addr" => return Ok(Ipv4Addr::from(reader.array::<4>()?).to_string()),
        "Ipv6Addr" => return Ok(Ipv6Addr::from(reader.array::<16>()?).to_string()),
        "IpAddr" => {
            let ty = if reader.byte()? == 0 {
                "Ipv4Addr"
            } else {
                "Ipv6Addr"
            };
            return read(ty, reader);
        }
        #[cfg(feature = "uuid")]
        "Uuid" => return Ok(uuid::Uuid::from_bytes(reader.array()?).to_string()),
        _ => reader.unsigned()?,
    };
    Ok(number(ty, bits))
}

fn plain_type(ty: &str) -> &str {
    let inside = ty.strip_prefix("NonZero<");
    inside.and_then(|ty| ty.strip_suffix('>')).unwrap_or(ty)
}

pub fn size(bytes: usize) -> String {
    match bytes {
        1 => "1 byte".into(),
        _ => format!("{bytes} bytes"),
    }
}

pub fn text(text: &str) -> String {
    if text.len() <= 64 {
        return format!("{text:?}");
    }

    let start = &text[..text.floor_char_boundary(64)];
    format!("{start:?} …")
}
