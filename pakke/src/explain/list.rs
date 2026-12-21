use super::{
    Trace,
    packed::{Column, Packed},
    schema::{Kind, Schema},
};
use crate::{
    PakError, PakReason,
    impls::{hash_slots, tree_slots},
    nest, value_budget, within,
};
use std::fmt::Write;

impl Trace<'_> {
    pub fn list(&mut self, ty: &Schema, item: &Schema, max: usize) -> Result<(), PakError> {
        let array = ty
            .name
            .strip_prefix("[_; ")
            .and_then(|s| s.strip_suffix(']'))
            .and_then(|s| s.parse().ok());
        let max = ty
            .name
            .strip_prefix("ArrayVec<_, ")
            .and_then(|s| s.strip_suffix('>'))
            .and_then(|s| s.parse().ok())
            .unwrap_or(usize::MAX)
            .min(max);
        let queue = ty.name == "VecDeque";

        let count = if !queue
            && item.kind == Kind::Leaf
            && matches!(item.name.as_str(), "u8" | "i8" | "bool" | "f32" | "f64")
        {
            self.raw(&item.name, array, max)?
        } else {
            let count = match array {
                Some(n) => n,
                None => self.reader.length()?,
            };
            within(count, max, "values")?;
            self.line(format_args!("count = {count}"));
            self.indent += 1;
            if array.is_none() && !queue && item.row.packed && count >= 16 {
                self.headers(item)?;
            }

            self.rows(item, count, array.is_some())?;
            self.indent -= 1;
            count
        };

        if matches!(ty.name.as_str(), "Arc<[_]>" | "Rc<[_]>") {
            self.reader.charge(count.saturating_mul(item.size))?;
        }
        Ok(())
    }

    fn headers(&mut self, item: &Schema) -> Result<(), PakError> {
        self.expect("packed byte length");
        let length = self.reader.length()?;
        self.line(format_args!("packed bytes = {length}"));
        if length == 0 {
            return Ok(());
        }

        if item.row.numbers > 16 {
            self.reader.charge(item.row.numbers.saturating_mul(16))?;
        }
        let mut columns = Vec::new();
        self.header(item, "", &mut columns)?;

        self.expect("packed bits");
        self.block = self.start;
        let bytes = self.reader.take(length)?;
        self.line(format_args!("packed bits"));
        self.packed = Some(Packed::new(bytes, columns));
        Ok(())
    }

    fn header(
        &mut self,
        ty: &Schema,
        path: &str,
        columns: &mut Vec<Column>,
    ) -> Result<(), PakError> {
        if ty.row.numbers == 0 {
            return Ok(());
        }
        if ty.kind == Kind::Leaf {
            let name = if path.is_empty() { &ty.name } else { path };
            self.expect("column header");
            let _ = write!(self.label, "{name}: ");
            let column = Column::read(&mut self.reader)?;
            let width = column.width;
            let unit = if width == 1 { "bit" } else { "bits" };
            match column.start {
                Some(start) => self.line(format_args!("{width} {unit}, start = {start}")),
                None if width == 0 => self.line(format_args!("plain")),
                None => self.line(format_args!("{width} {unit}")),
            }
            columns.push(column);
        } else {
            for field in &ty.fields {
                let name = if path.is_empty() {
                    field.name.clone()
                } else {
                    format!("{path}.{}", field.name)
                };
                let child = field.ty(&mut self.schemas);
                self.header(&child, &name, columns)?;
            }
        }
        Ok(())
    }

    fn rows(&mut self, item: &Schema, count: usize, array: bool) -> Result<(), PakError> {
        if count == 0 {
            return Ok(());
        }
        self.expect(&item.name);
        let depth = self.reader.depth;
        self.reader.depth = nest(depth + 1, if array { 0 } else { item.size })?;
        let copy = array
            && item.kind == Kind::Leaf
            && !item.name.starts_with("NonZero")
            && (item.row.numbers > 0 && item.memory == 0
                || matches!(item.name.as_str(), "i128" | "u128"));
        if !copy {
            let limit = value_budget(self.reader.total);
            if count > limit.saturating_sub(self.reader.values.count) {
                return Err(PakReason::TooManyValues { max: limit }.into());
            }

            self.reader
                .charge(count.saturating_mul(item.memory.max(item.size)))?;
        }

        let hidden = self.hidden;
        for i in 0..count {
            if let Some(bits) = &mut self.packed {
                bits.index = 0;
            }
            if count > 10 && i == 8 {
                self.shortened = true;
                self.line(format_args!("… {} rows omitted", count - 10));
                self.hidden = true;
            }
            if count - i == 2 {
                self.hidden = hidden;
            }

            let _ = write!(self.label, "[{i}]: ");
            self.reader.values.enter(self.reader.position())?;
            let end = self.push_path(format_args!("[{i}]"));
            self.value(item, usize::MAX)?;
            self.pop_path(end);
        }

        if let Some(bits) = self.packed.take() {
            self.expect("zero padding");
            self.bit_at = Some(self.block + bits.offset());
            bits.finish()?;
            self.bit_at = None;
        }
        self.reader.depth = depth;
        Ok(())
    }

    pub fn table(&mut self, ty: &Schema) -> Result<(), PakError> {
        let count = self.reader.length()?;
        self.line(format_args!("count = {count}"));
        let slots = if ty.name.starts_with("Hash") {
            if count > 1
                && let Some(path) = &self.snapshot_path
            {
                let name = match path.trim_start_matches('.') {
                    "" => "the message",
                    name => name,
                };
                panic!(
                    "{name} is a {}, its entries come in a random order. Put at most one entry in the message for this test",
                    ty.name
                );
            }

            hash_slots(count)
        } else {
            tree_slots(count)
        };
        let mut size = 0usize;
        let mut align = 1;
        for field in &ty.fields {
            let item = field.ty(&mut self.schemas);
            size = size.saturating_add(item.size);
            align = align.max(item.align);
        }
        let slot = size
            .max(align)
            .checked_next_multiple_of(align)
            .unwrap_or(usize::MAX);
        self.reader
            .charge(slots.saturating_mul(slot.saturating_add(16)))?;

        self.indent += 1;
        for index in 0..count {
            for field in &ty.fields {
                let item = field.ty(&mut self.schemas);
                let _ = write!(self.label, "[{index}].{}: ", field.name);
                self.expect(&item.name);
                let depth = self.reader.depth;
                self.reader.depth = nest(depth + 1, item.size)?;
                self.reader.values.enter(self.reader.position())?;
                self.reader.charge(item.memory.saturating_sub(item.size))?;
                let end = self.push_path(format_args!("[{index}].{}", field.name));
                self.value(&item, usize::MAX)?;
                self.pop_path(end);
                self.reader.depth = depth;
            }
        }
        self.indent -= 1;
        Ok(())
    }
}
