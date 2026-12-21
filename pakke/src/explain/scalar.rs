use super::{Trace, schema::Schema};
use crate::{PakError, PakReason, within};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddrV4, SocketAddrV6};

impl Trace<'_> {
    pub fn boolean(&mut self) -> Result<bool, PakError> {
        if let Some(bits) = &mut self.packed {
            self.bit_at = Some(self.block + bits.offset());
            return Ok(bits.bits(1)? != 0);
        }

        match self.reader.byte()? {
            0 => Ok(false),
            1 => Ok(true),
            byte => Err(PakReason::InvalidBool(byte).into()),
        }
    }

    fn number(&mut self) -> Result<Option<u64>, PakError> {
        let Some(bits) = &mut self.packed else {
            return Ok(None);
        };
        self.bit_at = Some(self.block + bits.offset());
        let value = bits.number()?;
        if value.is_none() {
            self.bit_at = None;
        }
        Ok(value)
    }

    pub fn leaf(&mut self, name: &str, max: usize) -> Result<(), PakError> {
        let nonzero = name
            .strip_prefix("NonZero<")
            .and_then(|s| s.strip_suffix('>'));
        let kind = nonzero.unwrap_or(name);

        macro_rules! integer {
            ($ty:ty, $wide:ty, $plain:expr) => {{
                let value = match self.number()? {
                    Some(bits) => <$ty>::try_from(bits as $wide)?,
                    None => <$ty>::try_from($plain)?,
                };
                if value == 0 && nonzero.is_some() {
                    return Err(PakError::new("zero"));
                }
                if self.tracking {
                    self.times.push(value as i128);
                }
                self.scalar(name, value);
            }};
        }

        match kind {
            "u8" => integer!(u8, u64, self.reader.byte()?),
            "i8" => integer!(i8, i64, self.reader.byte()? as i8),
            "u16" => integer!(u16, u64, self.reader.unsigned()?),
            "u32" => integer!(u32, u64, self.reader.unsigned()?),
            "u64" => integer!(u64, u64, self.reader.unsigned()?),
            "usize" => integer!(usize, u64, self.reader.unsigned()?),
            "u128" => integer!(u128, u64, self.reader.unsigned_wide()?),
            "i16" => integer!(i16, i64, self.reader.signed()?),
            "i32" => integer!(i32, i64, self.reader.signed()?),
            "i64" => integer!(i64, i64, self.reader.signed()?),
            "isize" => integer!(isize, i64, self.reader.signed()?),
            "i128" => integer!(i128, i64, self.reader.signed_wide()?),
            "char" => {
                let code = match self.number()? {
                    Some(code) => code,
                    None => self.reader.unsigned()?,
                };
                let ch = char::from_u32(code.try_into()?).ok_or(PakReason::InvalidChar(code))?;
                self.scalar(name, ch);
            }
            "bool" => {
                let value = self.boolean()?;
                if self.tracking {
                    self.times.push(value.into());
                }
                self.scalar(name, value);
            }
            "f32" => {
                let value = f32::from_le_bytes(self.reader.array()?);
                self.scalar(name, value);
            }
            "f64" => {
                let value = f64::from_le_bytes(self.reader.array()?);
                self.scalar(name, value);
            }
            "()" | "PhantomData" => self.line(format_args!("{name}")),
            "Infallible" => return Err(PakReason::Infallible.into()),
            "SocketAddr" => {
                let addr = match self.reader.length()? {
                    0 => Schema::of::<SocketAddrV4>(),
                    1 => Schema::of::<SocketAddrV6>(),
                    tag => {
                        return Err(PakReason::Variant {
                            ty: "SocketAddr",
                            tag,
                        }
                        .into());
                    }
                };
                self.line(format_args!("SocketAddr"));
                self.indent += 1;
                self.read(&addr, usize::MAX)?;
                self.indent -= 1;
            }
            "Ipv4Addr" | "Ipv6Addr" | "IpAddr" => {
                let v4 = match kind {
                    "Ipv4Addr" => true,
                    "Ipv6Addr" => false,
                    _ => !self.boolean()?,
                };
                if v4 {
                    let ip = Ipv4Addr::from(self.reader.array::<4>()?);
                    self.scalar(name, ip);
                } else {
                    let ip = Ipv6Addr::from(self.reader.array::<16>()?);
                    self.scalar(name, ip);
                }
            }
            #[cfg(feature = "uuid")]
            "Uuid" => {
                let id = uuid::Uuid::from_bytes(self.reader.array()?);
                self.scalar(name, id);
            }
            _ => {
                let max = name
                    .strip_prefix("ArrayString<")
                    .and_then(|s| s.strip_suffix('>'))
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(usize::MAX)
                    .min(max);
                let length = match self.number()? {
                    Some(n) => usize::try_from(n)?,
                    None => self.reader.length()?,
                };
                within(length, max, "bytes")?;
                let bits = self.bit_at.take();
                if bits.is_some() {
                    self.start = self.reader.position();
                }
                let text = std::str::from_utf8(self.reader.take(length)?)?;
                self.bit_at = bits;

                if text.len() > 64 {
                    let prefix = &text[..text.floor_char_boundary(64)];
                    self.line(format_args!("{name} = {prefix:?} … ({length} bytes)"));
                } else {
                    self.scalar(name, text);
                }
            }
        }
        Ok(())
    }
}
