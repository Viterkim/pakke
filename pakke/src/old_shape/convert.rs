use super::{
    Defaults,
    columns::Cols,
    plan::{Bits, Case, Cases, Fields, Hook, Limit, List, Plan, Step},
    shape::{Form, Node, Number, Part, What},
};
use crate::{
    Kind, MAX_DEPTH, PakChange, PakError, PakReason, Reader, Writer,
    decode::read_varint,
    encode::Buffer,
    table::{ARRAY_BYTES, CHUNK},
    types::Budget,
};
use alloc::{collections::BTreeSet, format, vec, vec::Vec};
use core::{mem, ops::Range, slice};

/// How many calls one level of a message can take here, like a list with an enum with a struct with an Option.
pub const CALLS: usize = 6;
const MAX_CALLS: usize = CALLS * MAX_DEPTH;

const CHEAPER: usize = 4;

const ROW: usize = 2;
const LEAST: usize = 8;

const NAME: usize = 32;

const DEFAULT: usize = 32;

/// A few KB can be a million rows and those bytes didn't pay for the new fields in them, so all the
/// defaults in a message share this much on top.
pub const NEW_MEMORY: usize = 256 << 20;

/// The lowest `MIN_ROWS` there is outside of arrays. From here `encode` can put a list in columns.
const PACKS: usize = 16;

const SMALL: usize = 256;

pub struct Convert<'p, 'a> {
    pub nodes: &'p [Node<'p>],
    pub plan: &'p Plan,
    pub budget: &'a Budget,
    pub writer: Writer,
    pub depth: usize,
    pub calls: usize,
    pub tables: usize,
    pub owed: usize,
    pub added: usize,
    pub packs: bool,
    pub moves: Vec<Move>,
    pub seen: Vec<bool>,
    pub happened: Vec<usize>,
    pub resets: usize,
    /// A `reset` has to happen. The rest of the old value still gets read, only its bytes say where the
    /// next field starts.
    pub stuck: bool,
    pub asks: bool,
    pub keys: Vec<Range<usize>>,
}

impl Drop for Convert<'_, '_> {
    fn drop(&mut self) {
        self.budget.refund(self.tables / 2);
    }
}

pub struct Done {
    pub writer: Writer,
    pub changes: Vec<PakChange>,
    pub packs: bool,
    pub added: usize,
}

struct Before {
    bytes: usize,
    moves: usize,
    happened: usize,
    keys: usize,
    stuck: bool,
}

pub struct Move {
    bytes: Range<usize>,
    /// Index of the first move inside this one, they're all right before it in the list.
    inside: usize,
    places: Vec<Range<usize>>,
}

pub enum At<'c, 'a> {
    Message(&'c mut Reader<'a>),
    Row(&'c mut Cols<'a>),
}

enum Within<'c, 'a> {
    Message(&'c mut Reader<'a>),
    Row(&'c mut [Cols<'a>]),
}
impl<'a> Within<'_, 'a> {
    fn part(&mut self, index: usize) -> Result<At<'_, 'a>, PakError> {
        match self {
            Self::Message(reader) => Ok(At::Message(reader)),
            Self::Row(cols) => cols.get_mut(index).map(At::Row).ok_or_else(misplaced),
        }
    }
}

#[cold]
pub fn in_map(items: &[usize], index: usize, error: PakError) -> PakError {
    match (items.len(), index) {
        (2, 0) => error.in_field("map", "key"),
        (2, _) => error.in_field("map", "value"),
        _ => error,
    }
}

#[cold]
pub fn misplaced() -> PakError {
    PakError::invalid("the shape doesn't match its columns", None)
}

fn put_moved(
    old: &[u8],
    all: &[Move],
    bytes: Range<usize>,
    moves: Range<usize>,
    into: &mut Buffer,
) {
    let mut left = vec![(bytes, moves)];
    while let Some((bytes, moves)) = left.pop() {
        let Some(last) = moves.clone().next_back() else {
            into.extend_from_slice(&old[bytes]);
            continue;
        };
        let outer = &all[last];
        left.push((outer.bytes.end..bytes.end, last..last));

        let inside = &all[outer.inside..last];
        for place in outer.places.iter().rev() {
            let from = inside.partition_point(|inner| inner.bytes.end <= place.start);
            let to = inside.partition_point(|inner| inner.bytes.end <= place.end);
            left.push((
                place.clone(),
                outer.inside + from..outer.inside + to.max(from),
            ));
        }
        left.push((bytes.start..outer.bytes.start, moves.start..outer.inside));
    }
}

impl<'a> Convert<'_, 'a> {
    /// Charge for all the rows before going through them. A few bytes can say there's a billion, and
    /// even adding up their lengths takes seconds.
    #[inline]
    pub fn charge(&mut self, count: usize) -> Result<(), PakError> {
        self.owed = self.owed.saturating_add(count);
        if self.owed < 1024 {
            return Ok(());
        }
        self.pay()
    }

    #[inline(never)]
    pub fn pay(&mut self) -> Result<(), PakError> {
        self.budget.charge(self.owed / CHEAPER)?;
        self.owed = 0;
        Ok(())
    }

    pub fn charge_rows(&mut self, holder: usize, rows: usize) -> Result<(), PakError> {
        let size = self.size(self.nodes[holder].parts());
        self.charge(rows.saturating_mul(size.max(LEAST)).saturating_mul(ROW))
    }

    pub fn charge_variant(&mut self, parts: &[Part<'_>], rows: usize) -> Result<(), PakError> {
        let size = self.size(parts).saturating_sub(LEAST);
        self.charge(rows.saturating_mul(size).saturating_mul(ROW))
    }

    fn size(&self, parts: &[Part<'_>]) -> usize {
        let sizes = parts.iter().filter_map(|part| self.nodes[part.node].size);
        sizes.fold(0, usize::saturating_add)
    }

    pub fn charge_table(&mut self, memory: usize) -> Result<(), PakError> {
        self.budget.charge(memory)?;
        self.tables += memory;
        Ok(())
    }

    pub fn enter(&mut self, levels: usize) -> Result<(), PakError> {
        self.calls += 1;
        self.depth += levels;
        if self.calls > MAX_CALLS || self.depth > MAX_DEPTH {
            return Err(PakReason::TooDeep { max: MAX_DEPTH }.into());
        }
        Ok(())
    }

    pub fn leave(&mut self, levels: usize) {
        self.calls -= 1;
        self.depth -= levels;
    }

    // This calls itself for everything in the message, so big locals go in another function or a deep
    // message overflows the stack.
    #[inline(never)]
    pub fn value(&mut self, step: usize, at: At<'_, 'a>) -> Result<(), PakError> {
        let plan = self.plan;
        match &plan.steps[step] {
            Step::Struct(fields) => match at {
                At::Message(reader) => self.fields(fields, Within::Message(reader)),
                At::Row(Cols::Parts(cols)) => self.fields(fields, Within::Row(cols)),
                At::Row(_) => Err(misplaced()),
            },
            Step::Enum(cases) => self.cases(cases, at),
            &Step::Number(from, to) => self.number(from, to, at),
            &Step::Text { limit, .. } => self.text(limit, at),
            &Step::Bytes(count) => self.octets(count, at),
            &Step::Boxed { old, item, grows } => {
                self.adds(grows.unwrap_or(0));
                self.boxed(old, item, at)
            }
            &Step::Array {
                count,
                item,
                bits,
                list,
            } => {
                if let Some(each) = list {
                    self.counts(item, count);
                    self.adds(each.saturating_mul(count));
                    self.writer.unsigned((count as u64).saturating_mul(2));
                }
                let begin = self.writer.bytes.len();
                self.array(count, item, bits, at)?;
                match bits {
                    Bits::Join => self.join_bits(begin),
                    Bits::Plain | Bits::Packed | Bits::Split => Ok(()),
                }
            }
            Step::List(list) => match list.less {
                Some(less) => self.keyed_list(list, less, at),
                None => self.list(list, at),
            },
            &Step::Secret { value, keep, limit } => {
                let limit = limit.map(|limit| (limit, value));
                self.sized(keep, limit, at)
            }
            &Step::Handwritten { keep } => self.sized(keep, None, at),
            &Step::Wrapped { item, some, grows } => self.wrapped(item, some, grows, at),
            &Step::Hidden(item) => self.hidden(item, at),
            Step::Nothing => Ok(()),
            &Step::Problem { why, skip } => match skip {
                Some(skip) => {
                    self.stuck = true;
                    self.value(skip, at)
                }
                None => Err(PakError::type_changed(plan.problems[why].text())),
            },
            Step::Never => Err(misplaced()),
        }
    }

    /// A secret has its length in front, so the moves in it can't wait for `finish`.
    #[inline(never)]
    fn hidden(&mut self, item: usize, at: At<'_, 'a>) -> Result<(), PakError> {
        #[cfg(feature = "zeroize")]
        self.writer.mark_secret();
        let begin = self.writer.bytes.len();
        let moves = self.moves.len();
        self.enter(0)?;
        self.value(item, at)?;
        self.leave(0);

        let mut inside = Buffer::default();
        #[cfg(feature = "zeroize")]
        inside.mark_secret();
        let (all, waiting) = (begin..self.writer.bytes.len(), moves..self.moves.len());
        self.charge(all.len())?;
        put_moved(&self.writer.bytes, &self.moves, all, waiting, &mut inside);

        self.moves.truncate(moves);
        self.writer.bytes.truncate(begin);
        self.writer.slice(&inside);
        Ok(())
    }

    #[inline(never)]
    fn try_field(&mut self, hook: Hook, at: (usize, usize), before: &Before) {
        let (begin, moves) = (before.bytes, before.moves);
        let mut moved = Buffer::default();
        let bytes = match self.moves.len() == moves {
            true => &self.writer.bytes[begin..],
            false => {
                #[cfg(feature = "zeroize")]
                if self.writer.bytes.is_secret() {
                    moved.mark_secret();
                }
                let (all, waiting) = (begin..self.writer.bytes.len(), moves..self.moves.len());
                put_moved(&self.writer.bytes, &self.moves, all, waiting, &mut moved);
                &moved
            }
        };
        let left = self.budget.left.get();
        let mut reader = Reader {
            rest: bytes,
            total: bytes.len(),
            budget: self.budget,
            depth: self.depth,
            secret: self.budget.in_secret(),
        };
        let tried = (hook.try_field)(at, &mut reader);

        let used = left - self.budget.left.get();
        self.budget.left.set(left - used / 16);
        // Any other error comes back when the whole value is read.
        if let Err(error) = tried {
            self.stuck = error.said_no();
        }
    }

    #[inline(never)]
    fn cases(&mut self, cases: &Cases, at: At<'_, 'a>) -> Result<(), PakError> {
        let begin = self.writer.bytes.len();
        let (case, from) = self.variant(&cases.all, at)?;
        self.fields(&case.fields, from)?;

        let (Some(gone), Some(hook)) = (case.change, cases.default) else {
            return Ok(());
        };
        self.writer.bytes.truncate(begin);
        self.happens(gone);
        match self.ask_defaults(hook, Defaults::WHOLE.0, &mut [])? {
            Ok(()) => Ok(()),
            Err((_, error)) => Err(error),
        }
    }

    #[inline(never)]
    fn fields(&mut self, fields: &Fields, mut from: Within<'_, 'a>) -> Result<(), PakError> {
        self.enter(0)?;
        self.charge(1 + fields.old.len())?;
        let start = self.writer.bytes.len();
        let moves = self.moves.len();
        let added = self.added;
        let mut places = Vec::new();
        if !fields.same {
            let count = fields.old.len() + fields.new.len();
            places.resize(count, 0..0);
        }

        for (index, field) in fields.old.iter().enumerate() {
            let begin = self.writer.bytes.len();
            let reset = field.place.zip(field.change);
            let before = reset.map(|_| self.before());
            let done = match from.part(index) {
                Ok(at) => self.value(field.step, at),
                Err(error) => Err(error),
            };
            if let Err(error) = done {
                return Err(fields.blame(field.place, error));
            }

            if let (Some((place, _)), Some(hook), Some(before)) = (reset, fields.hook, &before)
                && self.asks
                && !self.stuck
            {
                self.try_field(hook, (fields.tag, place), before);
            }
            if let (Some((place, change)), Some(before)) = (reset, before)
                && self.has_to_reset(before)
            {
                self.happens(change);
                self.put_defaults(fields, &mut [(place, 0..0)])?;
            }
            match field.place {
                _ if fields.same => {}
                Some(place) => places[place] = begin..self.writer.bytes.len(),
                None => {
                    let is_none = field.is_option && self.writer.bytes[begin..] == [0];
                    self.writer.bytes.truncate(begin);
                    if let Some(change) = field.change
                        && !is_none
                    {
                        self.happens(change);
                    }
                }
            }
        }

        if !fields.same {
            self.reorder(fields, start, moves, added, places)?;
        }
        self.leave(0);
        Ok(())
    }

    #[inline(never)]
    fn wrapped(
        &mut self,
        item: usize,
        some: bool,
        grows: usize,
        at: At<'_, 'a>,
    ) -> Result<(), PakError> {
        self.enter(0)?;
        self.charge(1)?;
        self.adds(grows);
        if some {
            self.writer.length(1);
        }
        self.value(item, at)?;
        self.leave(0);
        Ok(())
    }

    /// Without a `reset` around it decode refuses the value itself.
    fn limited(&mut self, limit: Option<Limit>, count: usize) {
        if let Some(limit) = limit
            && count > limit.max
        {
            self.stuck |= self.resets > 0;
        }
    }

    fn before(&mut self) -> Before {
        self.resets += 1;
        Before {
            bytes: self.writer.bytes.len(),
            moves: self.moves.len(),
            happened: self.happened.len(),
            keys: self.keys.len(),
            stuck: mem::replace(&mut self.stuck, false),
        }
    }

    fn has_to_reset(&mut self, before: Before) -> bool {
        self.resets -= 1;
        if !mem::replace(&mut self.stuck, before.stuck) {
            return false;
        }

        self.writer.bytes.truncate(before.bytes);
        self.moves.truncate(before.moves);
        self.keys.truncate(before.keys);
        // Don't give `added` back, or a few bytes could make the defaults over and over.
        for change in self.happened.drain(before.happened..) {
            self.seen[change] = false;
        }
        true
    }

    fn happens(&mut self, change: usize) {
        if self.seen.is_empty() {
            self.seen.resize(self.plan.changes.len(), false);
        }
        if !mem::replace(&mut self.seen[change], true) {
            self.happened.push(change);
        }
    }

    #[inline(never)]
    fn put_defaults(
        &mut self,
        fields: &Fields,
        new: &mut [(usize, Range<usize>)],
    ) -> Result<(), PakError> {
        let Some(hook) = fields.hook else {
            return Ok(());
        };
        match self.ask_defaults(hook, fields.tag, new)? {
            Ok(()) => Ok(()),
            Err((field, error)) => Err(fields.blame(field, error)),
        }
    }

    fn ask_defaults(
        &mut self,
        hook: Hook,
        variant: usize,
        new: &mut [(usize, Range<usize>)],
    ) -> Result<Result<(), (Option<usize>, PakError)>, PakError> {
        if self.stuck {
            return Ok(Ok(()));
        }

        let begin = self.writer.bytes.len();
        self.writer.depth = self.depth;
        let mut defaults = Defaults {
            writer: &mut self.writer,
            variant,
            fields: new,
            failed: None,
        };
        if let Err(error) = (hook.defaults)(&mut defaults) {
            return Ok(Err((defaults.failed, error)));
        }

        let written = self.writer.bytes.len() - begin;
        let memory = usize::try_from(mem::take(&mut self.writer.memory)).unwrap_or(usize::MAX);
        let over = self.adds(memory.saturating_add(DEFAULT + written));
        self.charge(over)?;
        Ok(Ok(()))
    }

    fn counts(&mut self, item: usize, count: usize) {
        let mut item = item;
        while let Step::Boxed { item: inside, .. }
        | Step::Wrapped {
            item: inside,
            some: false,
            ..
        } = self.plan.steps[item]
        {
            item = inside;
        }

        let is_array = matches!(self.plan.steps[item], Step::Array { list: None, .. });
        self.packs |= count >= PACKS || is_array && count > 0;
    }

    fn adds(&mut self, memory: usize) -> usize {
        let paid = memory.min(NEW_MEMORY - self.added);
        self.added += paid;
        memory - paid
    }

    #[inline(never)]
    fn number(&mut self, from: Number, to: Number, at: At<'_, 'a>) -> Result<(), PakError> {
        let value = from.read(at)?;
        self.write_number(from, to, value);
        Ok(())
    }

    #[inline(never)]
    fn octets(&mut self, count: usize, at: At<'_, 'a>) -> Result<(), PakError> {
        match at {
            At::Message(reader) => self.writer.bytes.extend_from_slice(reader.take(count)?),
            At::Row(cols) => {
                let mut bytes = [0; 16];
                let bytes = bytes.get_mut(..count).ok_or_else(misplaced)?;
                cols.bytes(bytes)?;
                self.writer.bytes.extend_from_slice(bytes);
            }
        }
        Ok(())
    }

    #[inline(never)]
    fn sized(
        &mut self,
        keep: bool,
        limit: Option<(Limit, usize)>,
        at: At<'_, 'a>,
    ) -> Result<(), PakError> {
        let bytes = match at {
            At::Message(reader) => reader.slice()?,
            At::Row(Cols::Stream(lengths, bytes)) => {
                let length = lengths.next()? as usize;
                let (mine, later) = bytes.split_at_checked(length).ok_or_else(misplaced)?;
                *bytes = later;
                mine
            }
            At::Row(_) => return Err(misplaced()),
        };

        if let Some((limit, value)) = limit {
            self.limited(Some(limit), self.count_in(value, bytes)?);
        }
        // Also when we drop the secret, this is how `Way::convert` knows the old bytes had one.
        #[cfg(feature = "zeroize")]
        self.writer.mark_secret();
        if keep {
            self.writer.slice(bytes);
        }
        Ok(())
    }

    fn count_in(&self, value: usize, bytes: &[u8]) -> Result<usize, PakError> {
        let mut node = &self.nodes[value];
        let mut bytes = bytes;
        while node.is_option() || node.form == Form::Secret {
            // A secret starts with its length and an Option with its tag, so 0 is empty for both.
            if read_varint(&mut bytes)? == 0 {
                return Ok(0);
            }
            let inside = node.variants.last().and_then(|inside| inside.parts.first());
            node = &self.nodes[inside.ok_or_else(misplaced)?.node];
        }

        let count = read_varint(&mut bytes)?;
        let count = match node.form {
            Form::Text => count,
            _ => count / 2,
        };
        Ok(usize::try_from(count).unwrap_or(usize::MAX))
    }

    #[inline(never)]
    fn text(&mut self, limit: Option<Limit>, at: At<'_, 'a>) -> Result<(), PakError> {
        let text = match at {
            At::Message(reader) => reader.slice()?,
            At::Row(Cols::Text(lengths, text)) => {
                let length = lengths.next()? as usize;
                let Some((mine, later)) = text.split_at_checked(length) else {
                    return Err(PakError::invalid(
                        "a text this long ends in the middle of a letter",
                        Some(length as u64),
                    ));
                };
                *text = later;
                mine.as_bytes()
            }
            At::Row(_) => return Err(misplaced()),
        };

        self.limited(limit, text.len());
        self.writer.slice(text);
        Ok(())
    }

    #[inline(never)]
    fn variant<'s, 'c>(
        &mut self,
        cases: &'s [Case],
        at: At<'c, 'a>,
    ) -> Result<(&'s Case, Within<'c, 'a>), PakError> {
        let (tag, from) = match at {
            At::Message(reader) => (reader.unsigned()?, Within::Message(reader)),
            At::Row(Cols::Enum(tags, variants)) => {
                let tag = tags.next()?;
                let mine = variants.binary_search_by_key(&tag, |&(tag, _)| tag);
                let cols = match mine {
                    Ok(index) => variants[index].1.as_mut_slice(),
                    Err(_) => &mut [],
                };
                (tag, Within::Row(cols))
            }
            At::Row(_) => return Err(misplaced()),
        };

        let index = usize::try_from(tag).unwrap_or(usize::MAX);
        let Some(case) = cases.get(index) else {
            return Err(Kind::tag(cases.len()).refuse(tag));
        };
        if let Some(problem) = case.gone {
            if self.resets == 0 {
                return Err(PakError::type_changed(self.plan.problems[problem].text()));
            }
            self.stuck = true;
        }

        self.writer.length(case.fields.tag);
        Ok((case, from))
    }

    #[inline(never)]
    fn reorder(
        &mut self,
        fields: &Fields,
        start: usize,
        moves: usize,
        added: usize,
        mut places: Vec<Range<usize>>,
    ) -> Result<(), PakError> {
        if !fields.new.is_empty() {
            let new = fields.new.iter();
            let mut new: Vec<_> = new.map(|&(field, _)| (field, 0..0)).collect();
            self.put_defaults(fields, &mut new)?;

            for (field, bytes) in new {
                places[field] = bytes;
            }
            for &(_, change) in &fields.new {
                self.happens(change);
            }
        }

        let end = self.writer.bytes.len();
        let mut next = start;
        let ordered = places.iter().all(|place| {
            let ordered = place.is_empty() || place.start == next;
            next += place.len();
            ordered
        });
        if ordered && next == end {
            return Ok(());
        }

        if end - start > SMALL || self.moves.len() > moves {
            let memory = size_of::<Move>() + size_of_val(places.as_slice());
            let left = match self.added == added {
                true => memory,
                false => self.adds(memory),
            };
            self.budget.charge(left)?;
            self.moves.push(Move {
                bytes: start..end,
                inside: moves,
                places,
            });
            return Ok(());
        }

        for place in places {
            let to = self.writer.bytes.len();
            self.writer.bytes.resize(to + place.len(), 0);
            self.writer.bytes.copy_within(place, to);
        }
        let all = self.writer.bytes.len();
        self.writer.bytes.copy_within(end..all, start);
        self.writer.bytes.truncate(start + all - end);
        Ok(())
    }

    pub fn finish(mut self) -> Result<Done, PakError> {
        let mut changes: Vec<PakChange> = Vec::new();
        // The Ok and the Err of a Result have the same path, so a change can be in there twice.
        let mut said = BTreeSet::new();
        self.happened.sort_unstable();
        for change in mem::take(&mut self.happened) {
            let change = &self.plan.changes[change];
            if said.insert((change.kind, &change.path)) {
                self.charge(size_of::<PakChange>() + change.path.steps.len() * NAME)?;
                changes.push(change.clone());
            }
        }
        self.pay()?;

        let mut writer = mem::replace(&mut self.writer, Writer::inside(0));
        if !self.moves.is_empty() {
            let old = mem::take(&mut writer.bytes);
            #[cfg(feature = "zeroize")]
            if old.is_secret() {
                writer.mark_secret();
            }
            writer.bytes.reserve(old.len());

            let (all, moves) = (0..old.len(), 0..self.moves.len());
            put_moved(&old, &self.moves, all, moves, &mut writer.bytes);
        }
        Ok(Done {
            writer,
            changes,
            packs: self.packs,
            added: self.added,
        })
    }

    #[inline(never)]
    fn boxed(&mut self, old: usize, item: usize, at: At<'_, 'a>) -> Result<(), PakError> {
        self.enter(1)?;
        match at {
            At::Message(reader) => {
                self.charge_rows(old, 1)?;
                self.value(item, At::Message(reader))?;
            }
            At::Row(Cols::Rows(cols)) => self.rows(&[item], Bits::Plain, 1, false, cols)?,
            At::Row(_) => return Err(misplaced()),
        }
        self.leave(1);
        Ok(())
    }

    #[inline(never)]
    fn array(
        &mut self,
        count: usize,
        item: usize,
        bits: Bits,
        at: At<'_, 'a>,
    ) -> Result<(), PakError> {
        self.enter(0)?;
        match at {
            At::Message(reader) => self.items(&[item], bits, count, false, reader),
            At::Row(cols @ Cols::Number(_)) => {
                self.rows(&[item], bits, count, false, slice::from_mut(cols))
            }
            At::Row(Cols::Rows(cols)) => self.rows(&[item], bits, count, false, cols),
            At::Row(cols @ Cols::Bytes(_)) => self.byte_array(count, item, cols),
            At::Row(Cols::Parts(cols)) if bits == Bits::Packed && self.is_number(item) => {
                let mut cols = cols.iter_mut();
                self.bits(count, || match cols.next() {
                    Some(Cols::Number(lanes)) => lanes.next(),
                    _ => Err(misplaced()),
                })
            }
            At::Row(Cols::Parts(cols)) => {
                self.charge(cols.len())?;
                cols.iter_mut()
                    .try_for_each(|col| self.value(item, At::Row(col)))
            }
            At::Row(_) => Err(misplaced()),
        }?;

        self.leave(0);
        Ok(())
    }

    #[inline(never)]
    fn byte_array(
        &mut self,
        count: usize,
        item: usize,
        cols: &mut Cols<'a>,
    ) -> Result<(), PakError> {
        let mut bytes = [0; ARRAY_BYTES];
        let bytes = bytes.get_mut(..count).ok_or_else(misplaced)?;
        cols.bytes(bytes)?;

        for &byte in &*bytes {
            self.put_number(item, byte.into())?;
        }
        Ok(())
    }

    /// Two keys can be the same without the field that's gone, and one would quietly replace the other.
    #[inline(never)]
    fn keyed_list(&mut self, list: &List, less: usize, at: At<'_, 'a>) -> Result<(), PakError> {
        let first = self.keys.len();
        self.list(list, at)?;
        if self.stuck {
            self.keys.truncate(first);
            return Ok(());
        }

        let bytes = &self.writer.bytes;
        let keys = &mut self.keys[first..];
        self.budget.charge(size_of_val(keys))?;
        keys.sort_unstable_by(|a, b| bytes[a.clone()].cmp(&bytes[b.clone()]));
        let mut pairs = keys.windows(2);
        let same = pairs.any(|two| bytes[two[0].clone()] == bytes[two[1].clone()]);
        self.keys.truncate(first);
        if !same {
            return Ok(());
        }

        let less = &self.plan.less[less];
        Err(PakError::type_changed(format!(
            "two {} in {} are the same without {}",
            less.what, less.path, less.without
        )))
    }

    #[inline(never)]
    fn list(&mut self, list: &List, at: At<'_, 'a>) -> Result<(), PakError> {
        let (count, packed, from) = match at {
            At::Message(reader) => {
                let count = reader.count(usize::MAX);
                let (count, packed) = count.map_err(|failed| reader.why(failed))?;
                (count, packed, Within::Message(reader))
            }
            At::Row(Cols::List(lengths, cols)) => {
                (lengths.next()? as usize, false, Within::Row(cols))
            }
            At::Row(_) => return Err(misplaced()),
        };

        self.limited(list.limit, count);
        self.writer.unsigned(count as u64 * 2);
        if count == 0 && !packed {
            return Ok(());
        }

        self.enter(1)?;
        // `open_list` already charged for all the rows in a column.
        if let Within::Message(_) = from {
            self.charge_rows(list.old, count)?;
        }
        self.counts(list.items[0], count);
        self.adds(list.grows.saturating_mul(count));

        let keyed = list.less.is_some();
        let begin = self.writer.bytes.len();
        match from {
            Within::Message(reader) if packed => self.table(list, count, reader)?,
            Within::Message(reader) => self.items(&list.items, list.bits, count, keyed, reader)?,
            Within::Row(cols) => self.rows(&list.items, list.bits, count, keyed, cols)?,
        }
        if list.bits == Bits::Join {
            self.join_bits(begin)?;
        }
        self.leave(1);
        Ok(())
    }

    #[inline(never)]
    fn table(
        &mut self,
        list: &List,
        count: usize,
        reader: &mut Reader<'a>,
    ) -> Result<(), PakError> {
        reader.check_table(count)?;
        let chunk = match self.nodes[list.old].parts() {
            [item] if self.nodes[item.node].is_long() => usize::MAX,
            _ => CHUNK,
        };

        let mut left = count;
        while left > 0 {
            let rows = left.min(chunk);
            let tables = self.tables;
            let mut cols = self.open_items(list.old, &list.items, rows, reader)?;
            self.rows(&list.items, list.bits, rows, list.less.is_some(), &mut cols)?;

            let opened = self.tables - tables;
            self.budget.refund(opened - opened / 4);
            self.tables = tables;
            left -= rows;
        }
        Ok(())
    }

    fn items(
        &mut self,
        items: &[usize],
        bits: Bits,
        count: usize,
        keyed: bool,
        reader: &mut Reader<'a>,
    ) -> Result<(), PakError> {
        let length = match items {
            [item] if bits == Bits::Split => return self.split_bits(*item, count, reader),
            _ if bits == Bits::Packed => Some(count.div_ceil(8)),
            [item] => match &self.plan.steps[*item] {
                Step::Number(from, to) if from == to => {
                    from.raw().map(|size| size.saturating_mul(count))
                }
                Step::Nothing => Some(0),
                _ => None,
            },
            _ => None,
        };
        if let Some(length) = length {
            self.writer.bytes.extend_from_slice(reader.take(length)?);
            return Ok(());
        }

        self.charge(count.saturating_mul(items.len()))?;
        for _ in 0..count {
            for (index, &item) in items.iter().enumerate() {
                let begin = self.writer.bytes.len();
                if let Err(error) = self.value(item, At::Message(reader)) {
                    return Err(in_map(items, index, error));
                }
                if keyed && index == 0 {
                    self.keys.push(begin..self.writer.bytes.len());
                }
            }
        }
        Ok(())
    }

    #[inline(never)]
    fn split_bits(
        &mut self,
        item: usize,
        count: usize,
        reader: &mut Reader<'a>,
    ) -> Result<(), PakError> {
        let bytes = reader.take(count.div_ceil(8))?;
        self.charge(count)?;

        let mut left = count;
        for &byte in bytes {
            let used = left.min(8);
            if u32::from(byte) >> used != 0 {
                let got = Some(byte.into());
                return Err(PakError::invalid("unused bits aren't zero", got));
            }
            for bit in 0..used {
                self.put_number(item, (byte >> bit & 1).into())?;
            }
            left -= used;
        }
        Ok(())
    }

    fn rows(
        &mut self,
        items: &[usize],
        bits: Bits,
        count: usize,
        keyed: bool,
        cols: &mut [Cols<'a>],
    ) -> Result<(), PakError> {
        if let [item] = items
            && let Step::Nothing = self.plan.steps[*item]
        {
            return Ok(());
        }

        self.charge(count.saturating_mul(items.len()))?;
        if let ([item], [Cols::Number(lanes)]) = (items, &mut *cols)
            && let &Step::Number(from, to) = &self.plan.steps[*item]
        {
            if bits == Bits::Packed {
                return self.bits(count, || lanes.next());
            }
            if from == to && from.bits == 8 {
                let mut left = count;
                while left > 0 {
                    let bytes = lanes.next_bytes(left)?;
                    self.writer.bytes.extend_from_slice(bytes);
                    left -= bytes.len();
                }
                return Ok(());
            }
        }

        for _ in 0..count {
            for (index, (&item, col)) in items.iter().zip(&mut *cols).enumerate() {
                let begin = self.writer.bytes.len();
                if let Err(error) = self.value(item, At::Row(col)) {
                    return Err(in_map(items, index, error));
                }
                if keyed && index == 0 {
                    self.keys.push(begin..self.writer.bytes.len());
                }
            }
        }
        Ok(())
    }

    #[inline(never)]
    fn join_bits(&mut self, begin: usize) -> Result<(), PakError> {
        if self.stuck {
            return Ok(());
        }

        let bytes = &mut self.writer.bytes;
        let count = bytes.len() - begin;
        for index in 0..count {
            let bit = bytes[begin + index];
            if bit > 1 {
                return Err(PakError::invalid("a bool is 0 or 1", Some(bit.into())));
            }

            let into = &mut bytes[begin + index / 8];
            let before = if index % 8 == 0 { 0 } else { *into };
            *into = before | bit << (index % 8);
        }

        bytes.truncate(begin + count.div_ceil(8));
        Ok(())
    }

    fn is_number(&self, item: usize) -> bool {
        matches!(self.plan.steps[item], Step::Number(..))
    }

    fn put_number(&mut self, mut step: usize, value: u128) -> Result<(), PakError> {
        loop {
            match self.plan.steps[step] {
                Step::Hidden(item) => {
                    #[cfg(feature = "zeroize")]
                    self.writer.mark_secret();
                    let start = self.writer.bytes.len();
                    self.writer.bytes.push(0);
                    self.put_number(item, value)?;

                    // A number is always under 128 bytes, so its length is one byte.
                    let length = self.writer.bytes.len() - start - 1;
                    self.writer.bytes[start] = length as u8;
                    return Ok(());
                }
                Step::Wrapped { item, some, grows } => {
                    self.adds(grows);
                    if some {
                        self.writer.length(1);
                    }
                    step = item;
                }
                Step::Number(from, to) => {
                    self.write_number(from, to, value);
                    return Ok(());
                }
                Step::Problem { .. } => {
                    self.stuck = true;
                    return Ok(());
                }
                _ => return Err(misplaced()),
            }
        }
    }

    fn bits(
        &mut self,
        count: usize,
        mut next: impl FnMut() -> Result<u64, PakError>,
    ) -> Result<(), PakError> {
        let mut left = count;
        while left > 0 {
            let mut byte = 0;
            for bit in 0..left.min(8) {
                byte |= (next()? as u8) << bit;
            }
            self.writer.bytes.push(byte);
            left = left.saturating_sub(8);
        }
        Ok(())
    }

    fn write_number(&mut self, from: Number, to: Number, value: u128) {
        let writer = &mut self.writer;
        match (to.what, to.bits) {
            (What::Float, 32) => writer
                .bytes
                .extend_from_slice(&(value as u32).to_le_bytes()),
            (What::Float, _) => {
                let bits = match from.bits {
                    32 => f64::from(f32::from_bits(value as u32)).to_bits(),
                    _ => value as u64,
                };
                writer.bytes.extend_from_slice(&bits.to_le_bytes());
            }
            (_, 8) => writer.bytes.push(value as u8),
            (What::Signed, 128) => writer.signed_wide(value as i128),
            (What::Signed, _) => writer.signed(value as i64),
            (_, 128) => writer.unsigned_wide(value),
            (What::Unsigned | What::Bool | What::Char, _) => writer.unsigned(value as u64),
        }
    }
}

impl Cols<'_> {
    fn bytes(&mut self, bytes: &mut [u8]) -> Result<(), PakError> {
        let Self::Bytes(lanes) = self else {
            return Err(misplaced());
        };
        let each = if bytes.len() <= 4 { 1 } else { 8 };
        for (bytes, lanes) in bytes.chunks_mut(each).zip(lanes) {
            let word = lanes.next()?.to_le_bytes();
            bytes.copy_from_slice(&word[..bytes.len()]);
        }
        Ok(())
    }
}

impl Number {
    fn raw(self) -> Option<usize> {
        match (self.what, self.bits) {
            (What::Float, bits) => Some(bits as usize / 8),
            (_, 8) => Some(1),
            _ => None,
        }
    }

    /// Signed ones are sign extended to all 128 bits.
    fn read(self, at: At<'_, '_>) -> Result<u128, PakError> {
        let value = match at {
            At::Message(reader) => self.read_plain(reader)?,
            At::Row(Cols::Number(lanes)) => {
                let lane = lanes.next()?;
                match self.what {
                    What::Signed => {
                        let unused = 64 - self.bits;
                        ((lane << unused) as i64 >> unused) as u128
                    }
                    What::Unsigned | What::Float | What::Bool | What::Char => lane.into(),
                }
            }
            At::Row(Cols::Wide([low, high])) => {
                let bits = u128::from(low.next()?) | u128::from(high.next()?) << 64;
                match self.what {
                    What::Signed => bits >> 1 ^ (bits & 1).wrapping_neg(),
                    What::Unsigned | What::Float | What::Bool | What::Char => bits,
                }
            }
            At::Row(_) => return Err(misplaced()),
        };

        if self.nonzero && value == 0 {
            return Err(PakError::invalid("a NonZero can't be 0", Some(0)));
        }
        Ok(value)
    }

    fn read_plain(self, reader: &mut Reader<'_>) -> Result<u128, PakError> {
        let unused = 128 - self.bits;
        let value = match (self.what, self.bits) {
            (What::Float, 32) => u32::from_le_bytes(reader.array()?).into(),
            (What::Float, _) => u64::from_le_bytes(reader.array()?).into(),
            (What::Signed, 8) => return Ok(reader.byte()? as i8 as u128),
            (_, 8) => reader.byte()?.into(),
            (What::Signed, _) => {
                let value = match self.bits {
                    128 => reader.signed_wide()?,
                    _ => reader.signed()?.into(),
                };
                if value << unused >> unused != value {
                    return Err(PakError::invalid("number out of range", Some(value as u64)));
                }
                return Ok(value as u128);
            }
            (_, 128) => reader.unsigned_wide()?,
            (What::Unsigned | What::Bool | What::Char, _) => reader.unsigned()?.into(),
        };
        if value << unused >> unused != value {
            return Err(PakError::invalid("number out of range", Some(value as u64)));
        }
        Ok(value)
    }
}
