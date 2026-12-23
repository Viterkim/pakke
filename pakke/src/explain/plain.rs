use super::{
    Stop, Trace,
    print::trimmed,
    schema::{Cover, Field, Form, Schema},
    show::{self, PREVIEW, size},
};
use crate::{Kind, PakError, deeper};
use std::{fmt::Write, rc::Rc};

impl Trace<'_> {
    pub fn message(&mut self, root: &Schema) -> Result<(), Stop> {
        self.value(root)?;

        self.expect("end of message");
        if self.refusal.is_some() {
            self.reader.end()?;
        }
        let count = self.reader.rest.len();
        if count == 0 {
            return Ok(());
        }

        self.reader.take(count)?;
        self.line(format_args!(
            "{count} bytes of padding, the value needs more memory than the bytes before them allow"
        ))
    }

    pub fn value(&mut self, ty: &Schema) -> Result<(), Stop> {
        self.expect(&ty.name);
        match ty.form {
            Form::Opaque => {
                self.read(ty)?;
                if self.covers(true) {
                    self.hide(self.start..self.reader.position());
                }
                self.line(format_args!("{} (handwritten)", ty.name))
            }
            Form::Secret => {
                let mut again = self.reader.inside(self.reader.rest, 0);
                self.read(ty)?;
                self.line(format_args!("secret ({})", size(again.length()?)))
            }
            Form::Leaf => self.leaf(ty),
            Form::Struct => {
                self.line(format_args!("{}", ty.name))?;
                self.fields(&ty.fields)
            }
            Form::Enum => self.variant(ty),
            Form::Boxed => {
                let item = self.first(&ty.fields)?;
                self.reader.budget.charge(item.slot)?;
                self.deeper(item.levels, |trace| trace.value(&item))
            }
            Form::Array(count) => {
                let item = self.first(&ty.fields)?;
                let cover = self.list_cover();
                self.covered(cover, |trace| {
                    if item.is_short() {
                        return trace.short(&item, count);
                    }

                    trace.line(format_args!("count = {count}"))?;
                    trace.rows(ty, count)
                })
            }
            Form::List | Form::Set | Form::Map => self.list(ty),
        }
    }

    /// Reads the real thing, so whatever's wrong with it comes out the way it does in decode.
    fn read(&mut self, ty: &Schema) -> Result<(), PakError> {
        let Some(read) = ty.read else {
            return self.skip(ty);
        };

        let budget = self.reader.budget;
        let start = self.reader.position();
        let (result, secrets) = budget.watch(|| read(&mut self.reader));

        let end = match result {
            Ok(()) => self.reader.position(),
            Err(_) => self.bytes.len(),
        };
        self.hide_secrets(secrets, start..end);
        result
    }

    /// The same for a value of our own that maybe nobody can read back.
    fn skip(&mut self, ty: &Schema) -> Result<(), PakError> {
        let start = self.reader.position();
        match ty.form {
            Form::Opaque => {
                let Some((range, secrets)) = self.notes.take(start) else {
                    return Err(PakError::invalid("nobody wrote down where this ends", None));
                };
                self.reader.take(range.len())?;
                secrets.into_iter().for_each(|secret| self.hide(secret));
            }
            Form::Secret => {
                let bytes = self.reader.slice()?;
                let end = self.reader.position();
                self.hide(end - bytes.len()..end);
            }
            _ if ty.text => {
                self.reader.slice()?;
            }
            _ if ty.numbers.is_empty() && ty.variants.is_empty() => {}
            _ => {
                show::read(&ty.name, &mut self.reader)?;
            }
        }
        Ok(())
    }

    pub fn first(&mut self, fields: &[Field]) -> Result<Rc<Schema>, PakError> {
        match fields.first() {
            Some(field) => Ok(field.ty(&mut self.schemas)),
            None => Err(PakError::invalid("a type without items", None)),
        }
    }

    pub fn deeper(
        &mut self,
        levels: usize,
        run: impl FnOnce(&mut Self) -> Result<(), Stop>,
    ) -> Result<(), Stop> {
        let outer = self.reader.depth;
        self.reader.depth = deeper(outer, levels)?;
        run(self)?;

        self.reader.depth = outer;
        Ok(())
    }

    fn leaf(&mut self, ty: &Schema) -> Result<(), Stop> {
        if ty.name == "SocketAddr" {
            return self.variant(ty);
        }

        let mut again = self.reader.inside(self.reader.rest, 0);
        self.read(ty)?;
        if ty.text {
            let bytes = again.slice()?;
            let text = show::text(str::from_utf8(bytes).map_err(PakError::from)?);
            if bytes.len() > 64 {
                self.shortened = true;
                let text = format!("{text} ({} bytes)", bytes.len());
                return self.value_line(&ty.name, &text, true);
            }
            return self.value_line(&ty.name, &text, true);
        }

        if ty.numbers.is_empty() && ty.variants.is_empty() {
            return self.line(format_args!("{}", ty.name));
        }
        let value = show::read(&ty.name, &mut again)?;
        self.value_line(&ty.name, &value, ty.is_long())
    }

    fn variant(&mut self, ty: &Schema) -> Result<(), Stop> {
        let tag = match ty.variants.len() {
            // Nothing reads as one of these, let it say so itself.
            0 => return Ok(self.read(ty)?),
            1..=128 => usize::from(self.reader.byte()?),
            _ => self.reader.length()?,
        };
        let Some(variant) = ty.variants.get(tag) else {
            return Err(Kind::tag(ty.variants.len()).refuse(tag as u64).into());
        };

        if ty.form == Form::Leaf {
            self.line(format_args!("{}", ty.name))?;
            self.indent += 1;
            let addr = self.first(&variant.fields)?;
            self.value(&addr)?;
            self.indent -= 1;
            return Ok(());
        }

        self.line(format_args!("{}", variant.label))?;
        let cover = self.variant_cover(ty, tag);
        self.covered(cover, |trace| trace.fields(&variant.fields))
    }

    /// The tags in a value of our own are right.
    pub fn variant_cover(&mut self, ty: &Schema, tag: usize) -> Cover {
        match ty.read {
            Some(_) if cfg!(feature = "zeroize") => ty.cover(tag, &mut self.schemas),
            Some(_) | None => Cover::Nothing,
        }
    }

    fn fields(&mut self, fields: &[Field]) -> Result<(), Stop> {
        self.indent += 1;
        for field in fields {
            let ty = field.ty(&mut self.schemas);
            if field.name.is_empty() {
                self.value(&ty)?;
                continue;
            }

            if !self.hidden {
                let _ = write!(self.label, "{}: ", field.name);
            }
            self.inside(format_args!(".{}", field.name), |trace| trace.value(&ty))?;
        }
        self.indent -= 1;
        Ok(())
    }

    fn list(&mut self, ty: &Schema) -> Result<(), Stop> {
        let (count, packed) = match self.reader.count(usize::MAX) {
            Ok(count) => count,
            Err(failed) => return Err(self.reader.why(failed).into()),
        };
        if count > 1 {
            self.refuse_random(ty);
        }

        let item = self.first(&ty.fields)?;
        let short = ty.form == Form::List && item.is_short();
        if count == 0 && !packed && !short {
            return self.value_line("count", "0", true);
        }

        let (slot, levels) = self.item(ty);
        self.reader.budget.charge(slot.saturating_mul(count))?;
        let cover = self.list_cover();
        let inside = |trace: &mut Self| {
            if packed {
                trace.reader.check_table(count)?;
                trace.line(format_args!("count = {count}, in columns"))?;
                return trace.table(ty, count);
            }
            if short {
                return trace.short(&item, count);
            }

            trace.value_line("count", &count.to_string(), true)?;
            trace.rows(ty, count)
        };
        self.covered(cover, |trace| trace.deeper(levels, inside))
    }

    /// What an item of a list takes, a bit less than that for a map.
    pub fn item(&mut self, ty: &Schema) -> (usize, usize) {
        let mut slot = 0usize;
        let mut levels = 0;
        for field in &ty.fields {
            let item = field.ty(&mut self.schemas);
            slot = slot.saturating_add(item.slot);
            levels = levels.max(item.levels);
        }
        if matches!(ty.name.as_str(), "Arc<[_]>" | "Rc<[_]>") {
            slot = slot.saturating_mul(2);
        }
        (slot, levels)
    }

    fn rows(&mut self, ty: &Schema, count: usize) -> Result<(), Stop> {
        let fields: Vec<_> = ty
            .fields
            .iter()
            .map(|field| match ty.form {
                Form::Map => (format!(".{}", field.name), field.ty(&mut self.schemas)),
                _ => (String::new(), field.ty(&mut self.schemas)),
            })
            .collect();

        self.indent += 1;
        self.several(count, "rows", |trace, index| {
            for (name, item) in &fields {
                if !trace.hidden {
                    let _ = write!(trace.label, "[{index}]{name}: ");
                }
                trace.inside(format_args!("[{index}]{name}"), |trace| trace.value(item))?;
            }
            Ok(())
        })?;
        self.indent -= 1;
        Ok(())
    }

    /// Bytes, bools and floats go after each other without anything in between.
    fn short(&mut self, item: &Schema, count: usize) -> Result<(), Stop> {
        let ty = item.name.as_str();
        let size = match ty {
            "f32" => 4,
            "f64" => 8,
            _ => 1,
        };
        let length = match ty {
            "bool" => count.div_ceil(8),
            _ => count.saturating_mul(size),
        };
        self.expected = format!("[{ty}; {count}]");
        let bytes = self.reader.take(length)?;

        let mut values = String::new();
        for index in 0..count.min(PREVIEW) {
            if index != 0 {
                values.push_str(", ");
            }

            let bits = if ty == "bool" {
                u64::from(bytes[index / 8] >> (index % 8) & 1)
            } else {
                let mut word = [0; 8];
                word[..size].copy_from_slice(&bytes[index * size..][..size]);
                u64::from_le_bytes(word)
            };
            values.push_str(&show::number(ty, bits));
        }
        if count > PREVIEW {
            self.shortened = true;
            values.push_str(", …");
        }

        self.value_line(&format!("[{ty}; {count}]"), &format!("[{values}]"), false)
    }

    pub fn refuse_random(&self, ty: &Schema) {
        if !self.snapshot || !ty.is_random() {
            return;
        }

        let name = match trimmed(&self.path) {
            "" => "the message",
            name => name,
        };
        panic!(
            "{name} is a {}, its entries come in a random order. Put at most one entry in the message for this test",
            ty.name
        );
    }
}
