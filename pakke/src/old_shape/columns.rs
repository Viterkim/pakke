use super::{
    convert::{Convert, in_map, misplaced},
    shape::Form,
};
use crate::{
    PakError, Reader,
    table::{ARRAY_BYTES, ARRAY_COLUMNS, BLOCK, Kind, LENGTH, Unit, column::Column},
};
use alloc::{boxed::Box, collections::BTreeMap, vec, vec::Vec};
#[cfg(feature = "zeroize")]
use zeroize::Zeroize;

/// The columns of a type when all we have is its shape. Every read takes the next row.
///
/// The boxes keep it small, there's one of these on the stack for every level of a table in a table.
pub enum Cols<'a> {
    /// Also all the numbers of an array, when a list of it is one long column.
    Number(Box<Lanes<'a>>),
    /// The two halves of a u128.
    Wide([Box<Lanes<'a>>; 2]),
    /// One for each byte, or for every eight of them.
    Bytes(Vec<Lanes<'a>>),
    Text(Box<Lanes<'a>>, &'a str),
    Parts(Vec<Self>),
    /// The variants that are in there by their tag, each only has the rows that are that variant.
    Enum(Box<Lanes<'a>>, Vec<(u64, Vec<Self>)>),
    /// What's in a Box or a big array, that's a table with its own number of rows.
    Rows(Vec<Self>),
    List(Box<Lanes<'a>>, Vec<Self>),
    /// With how many rows are left in it.
    Stream(Box<Reader<'a>>, usize),
}

/// The variants that are in there, with how many rows each has.
type Groups = Vec<(usize, usize)>;

/// One column, 64 rows of it at a time.
#[derive(Clone)]
pub struct Lanes<'a> {
    column: Column<'a>,
    units: [Unit; 8],
    row: usize,
    /// Where the rows in `units` stop.
    end: usize,
    /// Rows that aren't in `units` yet.
    left: usize,
}
impl Lanes<'_> {
    #[inline(never)]
    fn refill(&mut self) -> Result<(), PakError> {
        let rows = self.left.min(BLOCK);
        if rows == 0 {
            return Err(misplaced());
        }

        if !self.column.done {
            let units = &mut self.units[..self.column.kind.units()];
            self.column.block(units, rows)?;
        }
        self.left -= rows;
        self.row = 0;
        self.end = rows;
        Ok(())
    }

    #[inline]
    pub fn next(&mut self) -> Result<u64, PakError> {
        if self.row == self.end {
            self.refill()?;
        }

        let row = self.row;
        self.row += 1;
        Ok(match self.column.kind.bytes {
            1 => bytemuck::cast_slice::<Unit, u8>(&self.units)[row].into(),
            2 => bytemuck::cast_slice::<Unit, u16>(&self.units)[row].into(),
            4 => bytemuck::cast_slice::<Unit, u32>(&self.units)[row].into(),
            _ => self.units.as_flattened()[row],
        })
    }

    /// The next rows of a column with one byte in each.
    pub fn next_bytes(&mut self, most: usize) -> Result<&[u8], PakError> {
        if self.row == self.end {
            self.refill()?;
        }

        let start = self.row;
        self.row = self.end.min(start.saturating_add(most));
        Ok(&bytemuck::cast_slice(&self.units)[start..self.row])
    }
}
#[cfg(feature = "zeroize")]
impl Drop for Lanes<'_> {
    fn drop(&mut self) {
        self.units.zeroize();
    }
}

impl<'a> Convert<'_, 'a> {
    /// The columns of what's in a list, a map or a set.
    pub fn open_items(
        &mut self,
        list: usize,
        steps: &[usize],
        rows: usize,
        reader: &mut Reader<'a>,
    ) -> Result<Vec<Cols<'a>>, PakError> {
        let mut cols = Vec::new();
        if rows == 0 {
            return Ok(cols);
        }

        let list = &self.nodes[list];
        for (index, part) in list.parts().iter().enumerate() {
            let step = steps.get(index).copied();
            let opened = self.open(part.node, step, rows, list.form != Form::Map, reader);
            cols.push(opened.map_err(|error| in_map(steps, index, error))?);
        }
        Ok(cols)
    }

    /// `list` for the items of a list or a big array, a flat one has all its numbers in one column there.
    ///
    /// An enum in a table can have the same enum in a table of its own, so this goes as deep as the
    /// message says and everything that opens more of them is in here.
    ///
    /// `step` knows what the fields are called, a type that's gone doesn't have one.
    #[inline(never)]
    fn open(
        &mut self,
        index: usize,
        step: Option<usize>,
        rows: usize,
        list: bool,
        reader: &mut Reader<'a>,
    ) -> Result<Cols<'a>, PakError> {
        let (nodes, plan) = (self.nodes, self.plan);
        let (mut node, mut index, mut rows) = (&nodes[index], index, rows);
        let mut step = plan.unwrapped(step);
        while let Form::Array(count) = node.form
            && list
            && node.flat
        {
            self.charge(1)?;
            index = node.parts()[0].node;
            node = &nodes[index];
            step = plan.unwrapped(plan.inside(step, 0, 0).0);
            rows = rows.saturating_mul(count);
        }

        let one = |rows| (None, vec![(0, rows)]);
        // How many times a row has its parts, and if those are in a table of their own.
        let (mut times, mut inside) = (1, false);
        let (tags, groups) = match node.form {
            Form::Number(_) | Form::Bytes(_) | Form::Text | Form::Secret | Form::Handwritten => {
                return self.open_leaf(node.form, rows, reader);
            }
            Form::List | Form::Set | Form::Map => {
                return self.open_list(index, step, rows, reader);
            }
            Form::Enum if node.variants.is_empty() => return Ok(Cols::Parts(Vec::new())),
            Form::Enum => {
                let (tags, groups) = self.open_tags(node.variants.len(), rows, reader)?;
                (Some(tags), groups)
            }
            Form::Struct => one(rows),
            Form::Boxed => {
                self.charge_rows(index, rows)?;
                inside = true;
                one(rows)
            }
            Form::Array(count) => {
                let item = node.parts()[0].node;
                let all = rows.saturating_mul(count);
                if nodes[item].is_byte() && count <= ARRAY_BYTES {
                    return self.byte_columns(count, rows, reader);
                }

                let columns = nodes[item].columns.unwrap_or(0);
                if columns == 0 {
                    // There can be a billion of them, so they all read from the same nothing.
                    inside = true;
                    one(rows)
                } else if columns.saturating_mul(count) > ARRAY_COLUMNS {
                    inside = true;
                    one(all)
                } else {
                    times = count;
                    one(rows)
                }
            }
        };

        let levels = usize::from(node.form == Form::Boxed);
        self.enter(levels)?;
        let mut variants = Vec::new();
        for (tag, rows) in groups {
            let parts = match node.variants.get(tag) {
                Some(variant) => variant.parts.as_slice(),
                None => &[],
            };
            self.charge(parts.len())?;
            if let Form::Enum = node.form {
                self.charge_variant(parts, rows)?;
            }

            let mut cols = Vec::new();
            for (index, part) in (0..times).flat_map(|_| parts.iter().enumerate()) {
                let list = inside && node.form != Form::Boxed;
                let (step, name) = plan.inside(step, tag, index);
                let opened = self.open(part.node, step, rows, list, reader);
                cols.push(opened.map_err(|error| match name {
                    Some((fields, place)) => fields.blame(place, error),
                    None => error,
                })?);
            }
            variants.push((tag as u64, cols));
        }
        self.leave(levels);

        if let Some(tags) = tags {
            return Ok(Cols::Enum(tags, variants));
        }
        let (_, cols) = variants.pop().unwrap_or_default();
        Ok(match inside {
            true => Cols::Rows(cols),
            false => Cols::Parts(cols),
        })
    }

    #[inline(never)]
    fn open_list(
        &mut self,
        index: usize,
        step: Option<usize>,
        rows: usize,
        reader: &mut Reader<'a>,
    ) -> Result<Cols<'a>, PakError> {
        let lengths = self.lanes(LENGTH, rows, reader)?;
        let count = lengths.column.sum(rows)?;
        if count == 0 {
            return Ok(Cols::List(lengths, Vec::new()));
        }

        self.charge_rows(index, count)?;
        self.enter(1)?;
        let items = self.open_items(index, self.plan.items(step), count, reader)?;
        self.leave(1);
        Ok(Cols::List(lengths, items))
    }

    /// The tag of every row, and which variants have how many of them.
    #[inline(never)]
    fn open_tags(
        &mut self,
        variants: usize,
        rows: usize,
        reader: &mut Reader<'a>,
    ) -> Result<(Box<Lanes<'a>>, Groups), PakError> {
        let tags = self.lanes(Kind::tag(variants), rows, reader)?;
        let groups = rows_of(&tags, variants, rows)?;
        Ok((tags, groups))
    }

    #[inline(never)]
    fn open_leaf(
        &mut self,
        form: Form,
        rows: usize,
        reader: &mut Reader<'a>,
    ) -> Result<Cols<'a>, PakError> {
        Ok(match form {
            Form::Number(number) if number.bits == 128 => Cols::Wide([
                self.lanes(Kind::unsigned(8), rows, reader)?,
                self.lanes(Kind::unsigned(8), rows, reader)?,
            ]),
            Form::Number(number) => Cols::Number(self.lanes(number.kind(), rows, reader)?),
            Form::Bytes(count) => self.byte_columns(count, rows, reader)?,
            Form::Text => {
                let lengths = self.lanes(LENGTH, rows, reader)?;
                let text = reader.take(lengths.column.sum(rows)?)?;
                Cols::Text(lengths, str::from_utf8(text)?)
            }
            _ => {
                let bytes = reader.slice()?;
                Cols::Stream(Box::new(reader.inside(bytes, 0)), rows)
            }
        })
    }

    #[inline(never)]
    fn byte_columns(
        &mut self,
        count: usize,
        rows: usize,
        reader: &mut Reader<'a>,
    ) -> Result<Cols<'a>, PakError> {
        let mut columns = Vec::new();
        if count <= 4 {
            for _ in 0..count {
                columns.push(*self.lanes(Kind::unsigned(1), rows, reader)?);
            }
            return Ok(Cols::Bytes(columns));
        }

        for left in (1..=count).rev().step_by(8) {
            let word = Kind {
                bytes: 8,
                ..Kind::unsigned(left.min(8) as u8)
            };
            columns.push(*self.lanes(word, rows, reader)?);
        }
        Ok(Cols::Bytes(columns))
    }

    #[inline(never)]
    fn lanes(
        &mut self,
        kind: Kind,
        rows: usize,
        reader: &mut Reader<'a>,
    ) -> Result<Box<Lanes<'a>>, PakError> {
        self.charge_table(size_of::<Lanes<'_>>())?;
        let mut lanes = Box::new(Lanes {
            column: Column::new(kind, 0),
            units: [[0; 8]; 8],
            row: 0,
            end: 0,
            left: rows,
        });
        lanes.column.open(reader, rows)?;
        Ok(lanes)
    }
}

#[inline(never)]
fn rows_of(tags: &Lanes<'_>, variants: usize, rows: usize) -> Result<Groups, PakError> {
    if variants <= rows {
        let mut counts = vec![0; variants];
        tags.column.count(rows, &mut counts)?;
        let counts = counts.into_iter().enumerate();
        return Ok(counts.filter(|&(_, rows)| rows > 0).collect());
    }

    // The shape can have a million variants, and there can be a table like this for every row.
    let mut tags = tags.clone();
    let mut counts = BTreeMap::new();
    for _ in 0..rows {
        *counts.entry(tags.next()? as usize).or_insert(0) += 1;
    }
    Ok(counts.into_iter().collect())
}
