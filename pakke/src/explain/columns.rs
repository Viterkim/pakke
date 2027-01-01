use super::{
    Stop, Trace,
    print::trimmed,
    schema::{Field, Form, Read, Schema},
    show::{self, PREVIEW, Show, size},
};
use crate::{
    Kind, PakError, Reader,
    encode::{Buffer, varint},
    table::{ARRAY_BYTES, BLOCK, CHUNK, LENGTH, Mode, VARIANT_MEMORY, column::Column},
};
use std::{fmt::Write, mem};

impl<'a> Trace<'a> {
    pub fn table(&mut self, ty: &Schema, rows: usize) -> Result<(), Stop> {
        let row_path_start = mem::replace(&mut self.row_path_start, self.path.len());
        let table = mem::replace(&mut self.table, true);
        self.indent += 1;

        let item = self.first(&ty.fields)?;
        let number = item.form == Form::Leaf && item.numbers.len() == 1 && !item.is_alias;
        let single_column = ty.form != Form::Map && (item.flat || number);
        if rows <= CHUNK || single_column {
            self.contents(ty, rows)?;
            self.finish_columns()?;
        } else {
            self.several(rows.div_ceil(CHUNK), "tables", |trace, index| {
                let start = index * CHUNK;
                let end = rows.min(start + CHUNK);
                trace.expect("rows");
                trace.line(format_args!("rows {start}..{end}"))?;

                trace.indent += 1;
                trace.contents(ty, end - start)?;
                trace.finish_columns()?;
                trace.indent -= 1;
                Ok(())
            })?;
        }

        self.indent -= 1;
        self.table = table;
        self.row_path_start = row_path_start;
        Ok(())
    }

    fn contents(&mut self, ty: &Schema, rows: usize) -> Result<(), Stop> {
        // Stop at empty lists to avoid infinite recursion for types like `struct Node(Vec<Node>)`.
        if rows == 0 {
            return Ok(());
        }
        if ty.form == Form::Map {
            return self.columns_of(&ty.fields, rows);
        }

        let item = self.first(&ty.fields)?;
        match item.form {
            Form::Array(count) if item.flat => self.inside(format_args!("[*]"), |trace| {
                trace.contents(&item, rows.saturating_mul(count))
            }),
            _ => self.columns(&item, rows),
        }
    }

    fn columns(&mut self, ty: &Schema, rows: usize) -> Result<(), Stop> {
        match ty.form {
            Form::Opaque | Form::Secret => self.stream(ty, rows),
            Form::Leaf if ty.text => self.text(ty, rows),
            Form::Leaf if ty.variants.is_empty() => self.numbers(ty, rows),
            Form::Enum if ty.variants.is_empty() => Ok(()),
            Form::Leaf | Form::Enum => self.variants(ty, rows),
            Form::Struct => self.columns_of(&ty.fields, rows),
            Form::Boxed => {
                let item = self.first(&ty.fields)?;
                let (slot, levels) = self.item_layout(ty);
                self.reader.budget.charge(slot.saturating_mul(rows))?;
                self.deeper(levels, |trace| trace.columns(&item, rows))
            }
            Form::Array(count) => {
                let item = self.first(&ty.fields)?;
                let cover = self.list_cover();
                self.covered(cover, |trace| trace.array(ty, &item, count, rows))
            }
            Form::List | Form::Set | Form::Map => self.list_column(ty, rows),
        }
    }

    fn array(&mut self, ty: &Schema, item: &Schema, count: usize, rows: usize) -> Result<(), Stop> {
        if item.byte && count <= ARRAY_BYTES {
            return self.numbers(ty, rows);
        }
        if !item.byte && item.slots.fits_row(count) {
            return self.several(count, "columns", |trace, index| {
                trace.inside(format_args!("[{index}]"), |trace| trace.columns(item, rows))
            });
        }
        self.inside(format_args!("[*]"), |trace| {
            trace.contents(ty, rows.saturating_mul(count))
        })
    }

    fn columns_of(&mut self, fields: &[Field], rows: usize) -> Result<(), Stop> {
        for field in fields {
            let ty = field.ty(&mut self.schemas);
            if field.name.is_empty() {
                self.columns(&ty, rows)?;
                continue;
            }

            self.inside(format_args!(".{}", field.name), |trace| {
                trace.columns(&ty, rows)
            })?;
        }
        Ok(())
    }

    fn lengths(&mut self, ty: &Schema, rows: usize) -> Result<(Column<'a>, usize), Stop> {
        let name = format!("{} length", ty.name);
        let column = self.column(&name, LENGTH, rows, Show::Length)?;
        let count = column.sum(rows)?;
        Ok((column, count))
    }

    fn list_column(&mut self, ty: &Schema, rows: usize) -> Result<(), Stop> {
        let (column, count) = self.lengths(ty, rows)?;
        if count > 1 && self.snapshot && ty.is_random() {
            each_block(&column, rows, |lengths| {
                if lengths.iter().any(|&length| length > 1) {
                    self.reject_random_order(ty);
                }
                true
            })?;
        }

        let (slot, levels) = self.item_layout(ty);
        self.reader.budget.charge(slot.saturating_mul(count))?;
        if count == 0 {
            return Ok(());
        }
        let cover = self.list_cover();
        self.covered(cover, |trace| {
            trace.deeper(levels, |trace| {
                trace.inside(format_args!("[*]"), |trace| trace.contents(ty, count))
            })
        })
    }

    fn variants(&mut self, ty: &Schema, rows: usize) -> Result<(), Stop> {
        let kind = Kind::tag(ty.variants.len());
        let column = self.column(&ty.name, kind, rows, Show::Tag(&ty.variants))?;
        if ty.variants.iter().all(|variant| variant.fields.is_empty()) {
            return Ok(());
        }

        let mut counts = vec![0; ty.variants.len()];
        column.count(rows, &mut counts)?;
        for (tag, (variant, rows)) in ty.variants.iter().zip(counts).enumerate() {
            if rows == 0 || variant.fields.is_empty() {
                continue;
            }
            self.reader
                .budget
                .charge(rows.saturating_mul(VARIANT_MEMORY))?;

            let end = self.path.len();
            if variant.label != "Some" {
                let _ = write!(self.path, "::{}", variant.name());
            }
            let cover = self.variant_cover(ty, tag);
            self.covered(cover, |trace| trace.columns_of(&variant.fields, rows))?;
            self.path.truncate(end);
        }
        Ok(())
    }

    fn numbers(&mut self, ty: &Schema, rows: usize) -> Result<(), Stop> {
        if let (Form::Leaf, &[kind]) = (ty.form, ty.numbers.as_slice()) {
            self.column(&ty.name, kind, rows, Show::Number(&ty.name))?;
            return Ok(());
        }

        let wide = ty.form == Form::Leaf && ty.name.contains("128");
        let item = match ty.form {
            Form::Array(count) => format!("[u8; {count}]"),
            _ if ty.name.contains("i128") => format!("{} zigzag", ty.name),
            _ => ty.name.clone(),
        };
        let columns = |trace: &mut Self, index: usize| {
            let kind = ty.numbers[index];
            let bytes = (64 - kind.span.leading_zeros() as usize).div_ceil(8);
            let (part, show) = match (wide, kind.bytes) {
                (true, _) if index == 0 => (" low half".into(), Show::Number("u64")),
                (true, _) => (" high half".into(), Show::Number("u64")),
                (false, 8) => {
                    let start = 8 * index;
                    (format!("[{start}..{}]", start + bytes), Show::Word(bytes))
                }
                (false, _) => (format!("[{index}]"), Show::Number("u8")),
            };

            trace.inside(format_args!("{part}"), |trace| {
                trace.column(&item, kind, rows, show).map(drop)
            })
        };
        self.several(ty.numbers.len(), "columns", columns)
    }

    fn text(&mut self, ty: &Schema, rows: usize) -> Result<(), Stop> {
        let (_, length) = self.lengths(ty, rows)?;
        if length == 0 {
            return Ok(());
        }

        self.name_column();
        self.expect("text");
        let bytes = self.reader.take(length)?;
        let text = show::text(str::from_utf8(bytes).map_err(PakError::from)?);
        self.shortened |= length > show::TEXT_PREVIEW;
        self.value_line(&format!("text, {}", size(length)), &text, true)
    }

    fn stream(&mut self, ty: &Schema, rows: usize) -> Result<(), Stop> {
        let (column, length) = self.lengths(ty, rows)?;

        self.name_column();
        self.expect(&ty.name);
        let mut bytes = self.reader.take(length)?;
        let end = self.reader.position();
        let all = end - length..end;
        let Some(read) = ty.read else {
            self.hide_encoded_secrets(all);
            return self.stream_line(ty);
        };

        let mut lengths = Vec::new();
        each_block(&column, rows, |block| {
            lengths.extend_from_slice(block);
            true
        })?;

        let (result, secrets) = self.reader.budget.watch(|| {
            lengths.iter().try_for_each(|&length| {
                let (row, rest) = bytes.split_at(length as usize);
                bytes = rest;
                self.read_row(row, read)
            })
        });
        self.hide_decoded_secrets(secrets, all.clone());
        if self.covers(true) {
            self.hide(all);
        }
        if let Err(error) = result {
            // A failed read can shift secret bytes into later columns.
            if self.may_have_secret && self.decode_error.is_some() {
                self.hide(self.start..self.bytes.len());
                return Err(Stop::DecodeFailed);
            }
            self.defer_column_error(error)?;
        }

        self.stream_line(ty)
    }

    fn read_row(&self, row: &[u8], read: Read) -> Result<(), PakError> {
        let mut message = Buffer::with_capacity(row.len() + 10);
        #[cfg(feature = "zeroize")]
        message.mark_secret();
        varint(&mut message, row.len() as u64);
        message.extend_from_slice(row);

        read(&mut Reader {
            rest: &message,
            total: message.len(),
            budget: self.reader.budget,
            depth: self.reader.depth,
            secret: false,
            limits: None,
        })
    }

    fn stream_line(&mut self, ty: &Schema) -> Result<(), Stop> {
        let size = size(self.reader.position() - self.start);
        match ty.form {
            Form::Secret => self.line(format_args!("secret, {size}")),
            _ => self.line(format_args!("{} (handwritten), {size}", ty.name)),
        }
    }

    fn name_column(&mut self) {
        self.label.clear();
        let path = trimmed(&self.path[self.row_path_start..]);
        if !path.is_empty() {
            let _ = write!(self.label, "{path}: ");
        }
    }

    fn column(
        &mut self,
        what: &str,
        kind: Kind,
        rows: usize,
        show: Show<'_>,
    ) -> Result<Column<'a>, Stop> {
        self.name_column();
        self.expect(what);
        let mut column = Column::new(kind, 0);
        column.open(&mut self.reader, rows)?;

        let mut values = Vec::new();
        let check_all = self.decode_error.is_some();
        let read = each_block(&column, rows, |block| {
            if values.is_empty() {
                values.extend_from_slice(&block[..block.len().min(PREVIEW)]);
            }
            check_all
        });
        if let Err(error) = read {
            if rows <= BLOCK {
                return Err(error.into());
            }
            self.defer_column_error(error)?;
        }

        let size = size(self.reader.position() - self.start);
        if self.hides(show) {
            self.value_line(&format!("{what}, {rows} rows, {size}"), "", true)?;
            return Ok(column);
        }

        let layout = layout(&column, rows, show);
        if column.width == 0 && column.mode == Mode::Bits {
            self.line(format_args!("{what}, {layout}, {size}"))?;
            return Ok(column);
        }

        let mut text = String::new();
        let mut shown = 0;
        for &value in &values {
            if text.len() > 60 {
                break;
            }
            if shown != 0 {
                text.push_str(", ");
            }
            text.push_str(&show.value(value));
            shown += 1;
        }
        if shown < rows {
            self.shortened = true;
            text.push_str(", …");
        }

        self.line(format_args!("{what}, {layout}, {size} = [{text}]"))?;
        Ok(column)
    }
}

fn layout(column: &Column<'_>, rows: usize, show: Show<'_>) -> String {
    let width = column.width;
    let bits = if width == 1 { "bit" } else { "bits" };
    let from = match column.base {
        0 => String::new(),
        base => format!(", from = {}", show.base(base)),
    };

    match column.mode {
        Mode::Bits if width == 0 => format!("all {rows} are {}", show.value(column.base)),
        Mode::Bits => format!("{rows} x {width} {bits}{from}"),
        Mode::Steps => {
            let start = show.base(column.base.wrapping_add(column.step));
            let step = show.step(column.step);
            format!("{rows} x {width} {bits}, start = {start}, step = {step}")
        }
        Mode::Digits { radix: _, each } => format!("{rows} values, {each} per byte{from}"),
        Mode::Patched { extra: _ } => {
            let patches = column.patches.as_ref().map_or(0, |patches| patches.count());
            format!("{rows} x {width} {bits}{from}, {patches} patched")
        }
        Mode::Varints => format!("{rows} varints"),
        Mode::Scaled { divisor } => {
            let whole = column.inside.as_ref().map_or_else(String::new, |inside| {
                layout(&inside.column, rows, Show::Number("i64"))
            });
            let patches = column.patches.as_ref().map_or(0, |patches| patches.count());
            match patches {
                0 => format!("{whole}, divided by {divisor}"),
                _ => format!("{whole}, divided by {divisor}, {patches} patched"),
            }
        }
        Mode::Repeats => column.inside.as_ref().map_or_else(String::new, |inside| {
            let index = layout(&inside.column, rows, Show::Number("u8"));
            format!("{} different, {index}", inside.different.len())
        }),
    }
}

fn each_block(
    column: &Column<'_>,
    rows: usize,
    mut each: impl FnMut(&[u64]) -> bool,
) -> Result<(), PakError> {
    let mut column = column.clone();
    let mut remaining = rows;

    while remaining > 0 {
        let count = remaining.min(BLOCK);
        remaining -= count;

        let mut values = [0; BLOCK];
        column.wide(&mut values[..count])?;
        if !each(&values[..count]) {
            return Ok(());
        }
    }
    Ok(())
}
