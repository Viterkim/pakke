mod list;
mod packed;
mod raw;
mod scalar;
mod schema;
mod time;

use crate::{
    Pak, PakError, PakReason, Reader, encode, memory_budget, nest, types::Budget, wire_memory,
};
use packed::Packed;
use schema::{Field, Kind, Schema, Schemas};
use std::fmt::{Arguments, Debug, Write};

/// Shows which bytes of `value` belong to which field.
#[track_caller]
pub fn explain<T: Pak>(value: &T) -> Result<String, (PakError, String)> {
    Ok(explain_bytes::<T>(&encode(value)?))
}

/// Shows which bytes belong to which field of `T`, as far as it can read them and where it got stuck.
pub fn explain_bytes<T: Pak>(bytes: &[u8]) -> String {
    render::<T>(bytes, false).0
}

pub fn render<T: Pak>(bytes: &[u8], snapshot: bool) -> (String, bool) {
    let budget = Budget::default();
    let limit = memory_budget(bytes.len());
    budget.left.set(limit);
    let reader = Reader {
        memory_limit: limit,
        budget: &budget,
        rest: bytes,
        total: bytes.len(),
        depth: 0,
        values: Default::default(),
    };

    let mut trace = Trace {
        reader,
        schemas: Schemas::new(),
        snapshot_path: snapshot.then(String::new),
        bytes,
        start: 0,
        packed: None,
        block: 0,
        bit_at: None,
        output: String::new(),
        label: String::new(),
        expected: String::new(),
        indent: 0,
        hidden: false,
        shortened: false,
        opaque: false,
        times: Vec::new(),
        tracking: false,
    };

    let result = trace
        .reader
        .charge(wire_memory(bytes.len()))
        .and_then(|_| trace.read(&Schema::of::<T>(), usize::MAX));
    if let Err(error) = result {
        if !trace.opaque {
            trace.failure(error);
        }
    } else if !trace.reader.rest.is_empty() {
        trace.expect("end of message");
        trace.failure(PakReason::ExtraBytes(trace.reader.rest.len()).into());
    }

    (trace.output, trace.shortened)
}

struct Trace<'a> {
    reader: Reader<'a>,
    schemas: Schemas,
    snapshot_path: Option<String>,
    bytes: &'a [u8],
    start: usize,
    packed: Option<Packed<'a>>,
    block: usize,
    bit_at: Option<usize>,
    output: String,
    label: String,
    expected: String,
    indent: usize,
    hidden: bool,
    shortened: bool,
    opaque: bool,
    times: Vec<i128>,
    tracking: bool,
}
impl Trace<'_> {
    fn expect(&mut self, name: &str) {
        self.expected.clear();
        self.expected.push_str(name);
        self.start = self.reader.position();
        self.bit_at = None;
    }

    fn failure(&mut self, error: PakError) {
        let at = self.bit_at.unwrap_or(self.start);
        let reason = match *error.reason {
            PakReason::Truncated => "truncated".into(),
            PakReason::InvalidNumber => "invalid LEB128".into(),
            PakReason::Variant { tag, .. } => format!("unknown variant {tag}"),
            PakReason::InvalidBool(byte) => format!("got {byte}, need 0 or 1"),
            PakReason::Integer(_) => "out of range".into(),
            PakReason::Utf8(error) => error.to_string(),
            PakReason::TooManyValues { max: limit } => format!("more than {limit} values"),
            PakReason::TooDeep { max: limit } => format!("deeper than {limit} levels"),
            PakReason::TooMuchMemory { max: limit } => format!("over {limit} bytes of memory"),
            PakReason::MaxLen { count, max, unit } => format!("{count} {unit}, max {max}"),
            PakReason::ExtraBytes(count) => format!("{count} extra bytes"),
            PakReason::External { error, .. } => error.to_string(),
            reason => format!("{reason:?}"),
        };
        let rest = if at == self.bytes.len() {
            "empty".into()
        } else {
            self.hex(&self.bytes[at..])
        };
        let _ = writeln!(
            self.output,
            "offset {at}: expected {}{} ({reason}), rest: {rest}",
            self.label, self.expected
        );
    }

    fn hex(&mut self, bytes: &[u8]) -> String {
        let mut hex = String::new();
        for byte in bytes.iter().take(32) {
            if !hex.is_empty() {
                hex.push(' ');
            }
            let _ = write!(hex, "{byte:02x}");
        }
        if bytes.len() > 32 {
            self.shortened = true;
            let _ = write!(hex, " … ({} bytes)", bytes.len());
        }
        hex
    }

    fn line(&mut self, text: Arguments<'_>) {
        let end = self.reader.position();
        if !self.hidden && self.output.len() < 256 * 1024 {
            let mut hex = self.hex(&self.bytes[self.start..end]);
            if self.bit_at.is_some() {
                hex.insert_str(0, if hex.is_empty() { "bits" } else { "bits + " });
            }

            let pad = 9usize.saturating_sub(hex.len()).max(2) + 2 * self.indent;
            let _ = writeln!(self.output, "{hex}{:pad$}{}{text}", "", self.label);
            if self.output.len() >= 256 * 1024 {
                self.output.push_str("… output truncated\n");
                self.shortened = true;
            }
        }

        self.label.clear();
        self.start = end;
        self.bit_at = None;
    }

    fn scalar(&mut self, name: &str, value: impl Debug) {
        self.line(format_args!("{name} = {value:?}"));
    }

    fn read(&mut self, ty: &Schema, max: usize) -> Result<(), PakError> {
        self.expect(&ty.name);
        if self.packed.is_some() && ty.row.packed {
            self.reader.charge(ty.extra)?;
            return self.value(ty, max);
        }

        let outer = self.packed.take();
        let block = self.block;
        self.reader.depth = nest(self.reader.depth + 1, 0)?;
        self.reader.values.enter(self.reader.position())?;
        self.reader.charge(ty.memory)?;
        self.value(ty, max)?;
        self.reader.depth -= 1;
        self.packed = outer;
        self.block = block;
        Ok(())
    }

    fn value(&mut self, ty: &Schema, max: usize) -> Result<(), PakError> {
        self.expect(&ty.name);
        match ty.kind {
            Kind::Opaque => {
                self.hidden = false;
                self.opaque = true;
                self.reader.rest = &[];
                self.line(format_args!("{} (opaque, remaining bytes)", ty.name));
                Err(PakError::new("opaque"))
            }
            Kind::Leaf => self.leaf(&ty.name, max),
            Kind::Container => self.container(ty, max),
            Kind::Enum => {
                let tag = if let Some(bits) = &mut self.packed {
                    self.bit_at = Some(self.block + bits.offset());
                    bits.bits(usize::BITS - ty.variants.len().saturating_sub(1).leading_zeros())?
                        as usize
                } else {
                    self.reader.length()?
                };

                let variant = ty
                    .variants
                    .get(tag)
                    .ok_or(PakReason::Variant { ty: ty.ty, tag })?;
                self.line(format_args!("{}::{}", ty.name, variant.name));
                self.fields(&variant.fields)
            }
            Kind::Struct => {
                self.line(format_args!("{}", ty.name));
                if !time::tracked(ty.ty) {
                    return self.fields(&ty.fields);
                }

                let offset = self.start;
                let outer = self.tracking;
                let start = self.times.len();
                self.tracking = true;
                self.fields(&ty.fields)?;
                self.expected.clone_from(&ty.name);
                if let Err(error) = time::validate(ty.ty, &self.times[start..]) {
                    self.start = offset;
                    return Err(error);
                }
                self.tracking = outer;
                if !outer {
                    self.times.clear();
                }
                Ok(())
            }
        }
    }

    fn push_path(&mut self, name: Arguments<'_>) -> usize {
        let Some(path) = &mut self.snapshot_path else {
            return 0;
        };

        let end = path.len();
        let _ = path.write_fmt(name);
        end
    }

    fn pop_path(&mut self, end: usize) {
        if let Some(path) = &mut self.snapshot_path {
            path.truncate(end);
        }
    }

    fn fields(&mut self, fields: &[Field]) -> Result<(), PakError> {
        self.indent += 1;
        for field in fields {
            let _ = write!(self.label, "{}: ", field.name);
            let ty = field.ty(&mut self.schemas);
            let end = self.push_path(format_args!(".{}", field.name));
            self.read(&ty, field.max)?;
            self.pop_path(end);
        }
        self.indent -= 1;
        Ok(())
    }

    fn container(&mut self, ty: &Schema, max: usize) -> Result<(), PakError> {
        let item = ty
            .fields
            .first()
            .ok_or(PakReason::WrongArrayLength)?
            .ty(&mut self.schemas);
        match ty.name.as_str() {
            "tuple" => {
                self.line(format_args!("tuple"));
                self.fields(&ty.fields)
            }
            "Box" | "Arc" | "Rc" => {
                self.reader.charge(item.memory.max(item.size))?;
                let depth = self.reader.depth;
                self.reader.depth = nest(depth, item.size)?;
                self.value(&item, usize::MAX)?;
                self.reader.depth = depth;
                Ok(())
            }
            "Option" | "Result" => {
                let tag = self.boolean()?;
                let (name, value) = match (ty.name.as_str(), tag) {
                    ("Option", false) => ("None", None),
                    ("Option", true) => ("Some", Some(item.clone())),
                    (_, false) => ("Ok", Some(item.clone())),
                    (_, true) => (
                        "Err",
                        ty.fields.get(1).map(|field| field.ty(&mut self.schemas)),
                    ),
                };

                self.line(format_args!("{name}"));
                if let Some(value) = value {
                    self.indent += 1;
                    self.read(&value, usize::MAX)?;
                    self.indent -= 1;
                } else if let Some(bits) = &mut self.packed {
                    bits.index += item.row.numbers;
                }
                Ok(())
            }
            "BTreeMap" | "HashMap" | "BTreeSet" | "HashSet" => self.table(ty),
            _ => self.list(ty, &item, max),
        }
    }
}
