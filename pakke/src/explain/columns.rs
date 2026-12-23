use super::{
    Stop, Trace,
    print::trimmed,
    schema::{Field, Form, Schema},
    show::{self, PREVIEW, Show, size},
};
use crate::{
    Kind, PakError,
    table::{ARRAY_BYTES, BLOCK, CHUNK, LENGTH, Mode, Unit, VARIANT_MEMORY, column::Column},
};
use std::{fmt::Write, mem, ops::Range};

impl<'a> Trace<'a> {
    /// The columns of everything in a list.
    pub fn table(&mut self, ty: &Schema, rows: usize) -> Result<(), Stop> {
        let row = mem::replace(&mut self.row, self.path.len());
        let table = mem::replace(&mut self.table, true);
        self.indent += 1;

        // Numbers are one long column, everything else gets a new table every so many rows.
        let item = self.first(&ty.fields)?;
        let number = item.flat || item.form == Form::Leaf && item.numbers.len() == 1;
        if rows <= CHUNK || number && ty.form != Form::Map {
            self.contents(ty, rows)?;
            self.blame_suspect()?;
        } else {
            self.several(rows.div_ceil(CHUNK), "tables", |trace, index| {
                let start = index * CHUNK;
                let end = rows.min(start + CHUNK);
                trace.expect("rows");
                trace.line(format_args!("rows {start}..{end}"))?;

                trace.indent += 1;
                trace.contents(ty, end - start)?;
                trace.blame_suspect()?;
                trace.indent -= 1;
                Ok(())
            })?;
        }

        self.indent -= 1;
        self.table = table;
        self.row = row;
        Ok(())
    }

    fn contents(&mut self, ty: &Schema, rows: usize) -> Result<(), Stop> {
        // It stops here, or a type with a list of itself would go on forever.
        if rows == 0 {
            return Ok(());
        }
        if ty.form == Form::Map {
            return self.columns_of(&ty.fields, rows);
        }

        let item = self.first(&ty.fields)?;
        self.items(&item, rows)
    }

    fn items(&mut self, ty: &Schema, rows: usize) -> Result<(), Stop> {
        match ty.form {
            Form::Array(count) if ty.flat => self.inside(format_args!("[*]"), |trace| {
                trace.contents(ty, rows.saturating_mul(count))
            }),
            _ => self.columns(ty, rows),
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
                if rows == 0 {
                    return Ok(());
                }

                let item = self.first(&ty.fields)?;
                let (slot, levels) = self.item(ty);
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

    fn list_column(&mut self, ty: &Schema, rows: usize) -> Result<(), Stop> {
        let name = format!("{} length", ty.name);
        let column = self.column(&name, LENGTH, rows, Show::Length)?;
        let count = column.sum(rows)?;

        if self.snapshot {
            let mut most = 0;
            each_block(&column, rows, |lengths| {
                most = lengths.iter().copied().fold(most, u64::max);
                true
            })?;
            if most > 1 {
                self.refuse_random(ty);
            }
        }

        let (slot, levels) = self.item(ty);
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
        let name = format!("{} length", ty.name);
        let column = self.column(&name, LENGTH, rows, Show::Length)?;
        let length = column.sum(rows)?;
        if length == 0 {
            return Ok(());
        }

        self.name_column();
        self.expect("text");
        let bytes = self.reader.take(length)?;
        let text = show::text(str::from_utf8(bytes).map_err(PakError::from)?);
        self.shortened |= length > 64;
        self.value_line(&format!("text, {}", size(length)), &text, true)
    }

    /// The bytes of every row after each other, only the type itself knows where the next one starts.
    fn stream(&mut self, ty: &Schema, rows: usize) -> Result<(), Stop> {
        self.name_column();
        self.expect(&ty.name);
        let bytes = self.reader.slice()?;
        let end = self.reader.position();
        let all = end - bytes.len()..end;
        let Some(read) = ty.read else {
            return self.own_stream(ty, rows, all);
        };

        let mut stream = self.reader.inside(bytes, self.reader.depth);
        let (result, secrets) = self.reader.budget.watch(|| {
            (0..rows)
                .try_for_each(|_| read(&mut stream))
                .and_then(|_| stream.end())
        });
        self.hide_secrets(secrets, all.clone());
        if self.covers(true) {
            self.hide(all);
        }
        if let Err(error) = result {
            // Nobody looked at the rows after this one, and every column after it can be a piece of a
            // secret now.
            if self.secret && self.refusal.is_some() {
                self.hide(self.start..self.bytes.len());
                return Err(Stop::Passed);
            }
            self.suspect(error)?;
        }

        self.stream_line(ty, rows)
    }

    fn own_stream(&mut self, ty: &Schema, rows: usize, all: Range<usize>) -> Result<(), Stop> {
        let secrets = self.notes.tables.iter();
        let secrets = secrets.map(|secret| secret.start.max(all.start)..secret.end.min(all.end));
        for secret in secrets.collect::<Vec<_>>() {
            self.hide(secret);
        }
        self.stream_line(ty, rows)
    }

    fn stream_line(&mut self, ty: &Schema, rows: usize) -> Result<(), Stop> {
        let size = size(self.reader.position() - self.start);
        match ty.form {
            Form::Secret => self.line(format_args!("secret, {rows} rows, {size}")),
            _ => self.line(format_args!(
                "{} (handwritten), {rows} rows, {size}",
                ty.name
            )),
        }
    }

    fn name_column(&mut self) {
        self.label.clear();
        let path = trimmed(&self.path[self.row..]);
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

        // Only a message that decode refused has to be read all the way, to find out which column did it.
        let mut values = Vec::new();
        let refused = self.refusal.is_some();
        let read = each_block(&column, rows, |block| {
            if values.is_empty() {
                values.extend_from_slice(&block[..block.len().min(PREVIEW)]);
            }
            refused
        });
        if let Err(error) = read {
            // Decode reads this many right away.
            if rows <= BLOCK {
                return Err(error.into());
            }
            self.suspect(error)?;
        }

        let size = size(self.reader.position() - self.start);
        if self.hides(show) {
            self.value_line(&format!("{what}, {rows} rows, {size}"), "", false)?;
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

/// What the start of a column says about the rest of it.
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
            let step = column.step as i64;
            format!("{rows} x {width} {bits}, start = {start}, step = {step}")
        }
        Mode::Digits { radix: _, each } => format!("{rows} with {each} in a byte{from}"),
        Mode::Patched { extra: _ } => {
            let patches = column.patches.as_ref().map_or(0, |patches| patches.count());
            format!("{rows} x {width} {bits}{from}, {patches} patched")
        }
    }
}

/// Goes through the numbers of a column, for as long as `each` wants more of them.
fn each_block(
    column: &Column<'_>,
    rows: usize,
    mut each: impl FnMut(&[u64]) -> bool,
) -> Result<(), PakError> {
    let mut column = column.clone();
    let mut left = rows;

    while left > 0 {
        let now = left.min(BLOCK);
        left -= now;

        let mut units: [Unit; 8] = [[0; 8]; 8];
        column.block(&mut units[..column.kind.units()], now)?;
        let mut values = [0; BLOCK];
        for (row, value) in values[..now].iter_mut().enumerate() {
            *value = match column.kind.bytes {
                1 => bytemuck::cast_slice::<Unit, u8>(&units)[row].into(),
                2 => bytemuck::cast_slice::<Unit, u16>(&units)[row].into(),
                4 => bytemuck::cast_slice::<Unit, u32>(&units)[row].into(),
                _ => units.as_flattened()[row],
            };
        }

        if !each(&values[..now]) {
            return Ok(());
        }
    }
    Ok(())
}
