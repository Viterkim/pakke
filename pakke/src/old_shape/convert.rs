use super::{
    Defaults, PakChanges,
    columns::Cols,
    plan::{Case, Cases, Fields, Hook, Limit, List, Plan, Skip, Step},
    shape::{Node, Number, Part, What},
};
use crate::{
    Kind, MAX_DEPTH, PakError, PakReason, Reader, Writer,
    table::{ARRAY_BYTES, CHUNK},
    types::Budget,
};
use alloc::{collections::BTreeSet, format, vec, vec::Vec};
use core::{mem, ops::Range, slice};

/// A level of a message can be a list with an enum with a struct with an Option in it, and here each
/// of those is a call.
pub const CALLS: usize = 6;
const MAX_CALLS: usize = CALLS * MAX_DEPTH;

/// Decode pays for the size of a value and here every step of the way costs 1, so it's a lot more
/// for the same message. This many of ours are one of theirs.
const CHEAPER: usize = 4;

/// The shape only says what a row takes at the least, so that counts for more.
const ROW: usize = 2;
const LEAST: usize = 8;

/// The program has to make one, and that can be a lot of work for a few bytes.
const DEFAULT: usize = 32;

/// A few KB can be a million rows, and what's new in each of them isn't something those bytes paid
/// for. So that can take this much on top.
pub const NEW_MEMORY: usize = 256 << 20;

/// Moving the fields of something small is cheaper than remembering where they go.
const SMALL: usize = 256;

/// Goes through the old bytes and writes the ones the type has now, always without tables.
pub struct Convert<'p, 'a> {
    /// The old type.
    pub nodes: &'p [Node<'p>],
    pub plan: &'p Plan,
    pub budget: &'a Budget,
    pub writer: Writer,
    /// Where decode would be with the same message.
    pub depth: usize,
    /// Our own depth, the stack has to survive this many.
    pub calls: usize,
    /// What the open tables charged.
    pub tables: usize,
    /// What isn't charged yet.
    pub owed: usize,
    /// What the new parts took from [`NEW_MEMORY`].
    pub added: usize,
    pub moves: Vec<Move>,
    /// The changes that really happened, as flags and in the order they came by.
    pub seen: Vec<bool>,
    pub happened: Vec<usize>,
    /// How many defaults around us can take over.
    pub defaults: usize,
    /// One of them has to. We still go through the rest of the old value, what comes after it needs that,
    /// but nobody gets to see what we make of it.
    pub stuck: bool,
    /// Where the keys of a map are that has to look if they're different.
    pub keys: Vec<Range<usize>>,
}

impl Drop for Convert<'_, '_> {
    fn drop(&mut self) {
        // An error or somebody's panic, and the tables are gone either way. Whoever tries again pays for the time.
        self.budget.refund(self.tables / 2);
    }
}

/// The same message for the type it is now.
pub struct Done {
    pub writer: Writer,
    pub changes: PakChanges,
    /// How much more memory it takes than the old one.
    pub added: usize,
}

/// Where we were before something that has a default.
struct Before {
    bytes: usize,
    moves: usize,
    happened: usize,
    keys: usize,
    stuck: bool,
}

/// A struct that's still in the old order. When something big is in a lot of them, moving it for each
/// one takes forever.
pub struct Move {
    bytes: Range<usize>,
    /// The first of the moves inside it, they come right before this one.
    inside: usize,
    /// Its fields in the order they have now.
    places: Vec<Range<usize>>,
}

/// Where the next value is, in the message or in the next row of its columns.
pub enum At<'c, 'a> {
    Message(&'c mut Reader<'a>),
    Row(&'c mut Cols<'a>),
}

/// The same for all the fields of a struct or a variant.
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

/// Says which half of a map it was, the way decode does.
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

impl<'a> Convert<'_, 'a> {
    /// Whoever goes through a lot of something pays for all of it first. A few bytes can say
    /// there's a billion, and even just adding up their lengths takes seconds.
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

    /// The same for what's in a list, a map or a Box.
    pub fn charge_rows(&mut self, holder: usize, rows: usize) -> Result<(), PakError> {
        let size = self.size(self.nodes[holder].parts());
        self.charge(rows.saturating_mul(size.max(LEAST)).saturating_mul(ROW))
    }

    /// And for the rows that are this variant, on top of what every row pays.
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

    /// `levels` for the ones decode counts too.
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

    // This one calls itself for everything in the message, so whatever needs room is a function of its own.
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
                joins,
                list,
            } => {
                if let Some(each) = list {
                    self.adds(each.saturating_mul(count));
                    self.writer.unsigned((count as u64).saturating_mul(2));
                }
                let begin = self.writer.bytes.len();
                self.array(count, item, bits, at)?;
                match joins {
                    true => self.join_bits(begin),
                    false => Ok(()),
                }
            }
            Step::List(list) => match list.less {
                Some(less) => self.keyed_list(list, less, at),
                None => self.list(list, at),
            },
            &Step::Secret { keep } => self.secret(keep, at),
            &Step::Handwritten(skip) => self.handwritten(skip, at),
            &Step::Wrapped { item, some, grows } => self.wrapped(item, some, grows, at),
            Step::Nothing => Ok(()),
            &Step::Problem { why, skip } => self.problem(why, skip, at),
            Step::Never => Err(misplaced()),
        }
    }

    #[inline(never)]
    fn cases(&mut self, cases: &Cases, at: At<'_, 'a>) -> Result<(), PakError> {
        let before = cases.default.as_ref().map(|_| self.before());
        let (case, from) = self.variant(&cases.all, at)?;
        self.fields(&case.fields, from)?;

        if let Some(before) = before
            && self.takes_over(before)
        {
            return self.enum_default(cases, case);
        }
        Ok(())
    }

    #[inline(never)]
    fn fields(&mut self, fields: &Fields, mut from: Within<'_, 'a>) -> Result<(), PakError> {
        for &(place, problem) in &fields.missing {
            self.gets_stuck(problem)
                .map_err(|error| fields.blame(place, error))?;
        }

        self.enter(0)?;
        self.charge(1 + fields.old.len())?;
        let start = self.writer.bytes.len();
        let moves = self.moves.len();
        let added = self.added;
        let mut places = Vec::new();
        if !fields.same {
            let count = fields.old.len() + fields.new.len() + fields.missing.len();
            places.resize(count, 0..0);
        }

        for (index, field) in fields.old.iter().enumerate() {
            let begin = self.writer.bytes.len();
            let default = field.place.zip(field.change);
            let before = default.map(|_| self.before());
            let done = match from.part(index) {
                Ok(at) => self.value(field.step, at),
                Err(error) => Err(error),
            };
            if let Err(error) = done {
                return Err(fields.blame(field.place, error));
            }

            if let (Some((place, change)), Some(before)) = (default, before)
                && self.takes_over(before)
            {
                self.field_default(fields, place, change)?;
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

    /// The type has no place for this one. It still gets read when a default takes over, only its
    /// bytes say where the next one starts.
    #[inline(never)]
    fn problem(&mut self, why: usize, skip: Option<usize>, at: At<'_, 'a>) -> Result<(), PakError> {
        self.gets_stuck(why)?;
        match skip {
            Some(skip) => self.value(skip, at),
            None => Ok(()),
        }
    }

    fn gets_stuck(&mut self, why: usize) -> Result<(), PakError> {
        let problem = &self.plan.problems[why];
        if self.defaults == 0 || problem.hopeless {
            return Err(problem.here());
        }

        self.stuck = true;
        Ok(())
    }

    /// Without a default decode says what's too long.
    fn limited(&mut self, limit: Option<Limit>, count: usize) {
        if let Some(limit) = limit
            && count > limit.max
            && !self.plan.problems[limit.why].hopeless
        {
            self.stuck |= self.defaults > 0;
        }
    }

    fn before(&mut self) -> Before {
        self.defaults += 1;
        Before {
            bytes: self.writer.bytes.len(),
            moves: self.moves.len(),
            happened: self.happened.len(),
            keys: self.keys.len(),
            stuck: mem::replace(&mut self.stuck, false),
        }
    }

    /// If the default has to, then everything is back to how it was before the old value.
    fn takes_over(&mut self, before: Before) -> bool {
        self.defaults -= 1;
        if !mem::replace(&mut self.stuck, before.stuck) {
            return false;
        }

        self.writer.bytes.truncate(before.bytes);
        self.moves.truncate(before.moves);
        self.keys.truncate(before.keys);
        // What the defaults in there took stays, or a few bytes could make this do it over and over.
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
    fn field_default(
        &mut self,
        fields: &Fields,
        place: usize,
        change: usize,
    ) -> Result<(), PakError> {
        self.happens(change);
        self.happens(change + 1);
        self.put_defaults(fields, &mut [(place, 0..0)])
    }

    #[inline(never)]
    fn enum_default(&mut self, cases: &Cases, case: &Case) -> Result<(), PakError> {
        if let Some(change) = case.change {
            self.happens(change);
        }
        let Some((hook, change)) = cases.default else {
            return Ok(());
        };

        self.happens(change);
        match self.ask_defaults(hook, Defaults::WHOLE.0, &mut [])? {
            Ok(()) => Ok(()),
            Err((_, error)) => Err(error),
        }
    }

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

    /// The error inside is from the default itself, with the field it was for.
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

    /// The part that doesn't fit in there comes back.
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
    fn secret(&mut self, keep: bool, at: At<'_, 'a>) -> Result<(), PakError> {
        at.stream(|reader| {
            let bytes = reader.slice()?;
            // Also when it's gone, `again` can keep a copy of the message and has to know if it wipes that.
            #[cfg(feature = "zeroize")]
            self.writer.mark_secret();
            if keep {
                self.writer.slice(bytes);
            }
            Ok(())
        })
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
    fn handwritten(&mut self, skip: Skip, at: At<'_, 'a>) -> Result<(), PakError> {
        at.stream(|reader| {
            // Both of us together shouldn't need more stack than one of us can.
            reader.depth = self.depth.max(self.calls / CALLS);
            let all = reader.rest;
            let (skipped, secrets) = self.budget.watch(|| skip(reader));
            skipped?;

            #[cfg(feature = "zeroize")]
            if !secrets.is_empty() {
                self.writer.mark_secret();
            }
            #[cfg(not(feature = "zeroize"))]
            let _ = secrets;
            let used = all.len() - reader.rest.len();
            self.writer.bytes.extend_from_slice(&all[..used]);
            Ok(())
        })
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
            self.gets_stuck(problem)?;
        }

        self.writer.length(case.fields.tag);
        Ok((case, from))
    }

    /// The old fields are all there, so now they get the new ones and the order the type has now.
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
            // It can be this big because of a default in there, and then the message didn't pay for it.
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

    /// Everything that's written, with the big structs in their new order too.
    pub fn finish(mut self) -> Result<Done, PakError> {
        let mut changes = PakChanges::default();
        // What's in the Ok and in the Err of a Result has the same path.
        let mut said = BTreeSet::new();
        self.happened.sort_unstable();
        for change in mem::take(&mut self.happened) {
            let change = &self.plan.changes[change];
            if !said.insert((change.is_new, change.path.as_str())) {
                continue;
            }
            self.charge(change.path.len())?;
            let paths = match change.is_new {
                true => &mut changes.new,
                false => &mut changes.gone,
            };
            paths.push(change.path.clone());
        }
        self.pay()?;

        let mut writer = mem::replace(&mut self.writer, Writer::inside(0));
        let added = self.added;
        if self.moves.is_empty() {
            return Ok(Done {
                writer,
                changes,
                added,
            });
        }

        let old = mem::take(&mut writer.bytes);
        #[cfg(feature = "zeroize")]
        if old.is_secret() {
            writer.mark_secret();
        }
        writer.bytes.reserve(old.len());

        // The bytes that still have to go, with the moves in them. The next ones are last.
        let mut left = vec![(0..old.len(), 0..self.moves.len())];
        while let Some((bytes, moves)) = left.pop() {
            let Some(last) = moves.clone().next_back() else {
                writer.bytes.extend_from_slice(&old[bytes]);
                continue;
            };
            let outer = &self.moves[last];
            left.push((outer.bytes.end..bytes.end, last..last));

            let inside = &self.moves[outer.inside..last];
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
        Ok(Done {
            writer,
            changes,
            added,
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
            At::Row(Cols::Rows(cols)) => self.rows(&[item], false, 1, false, cols)?,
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
        bits: bool,
        at: At<'_, 'a>,
    ) -> Result<(), PakError> {
        self.enter(0)?;
        match at {
            At::Message(reader) => self.items(&[item], bits, count, false, reader),
            // One column for the whole list, so the ones of this array are next.
            At::Row(cols @ Cols::Number(_)) => {
                self.rows(&[item], bits, count, false, slice::from_mut(cols))
            }
            At::Row(Cols::Rows(cols)) => self.rows(&[item], bits, count, false, cols),
            At::Row(cols @ Cols::Bytes(_)) => self.byte_array(count, item, cols),
            At::Row(Cols::Parts(cols)) if bits && self.is_number(item) => {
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

    /// With a field less two keys can be the same, and one of them would quietly take the place of
    /// the other.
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
        Err(PakError::new(format!(
            "two {} in {} are the same without {}",
            less.what, less.path, less.without
        )))
    }

    #[inline(never)]
    fn list(&mut self, list: &List, at: At<'_, 'a>) -> Result<(), PakError> {
        let (items, bits, keyed) = (&list.items, list.bits, list.less.is_some());
        let reader = match at {
            At::Message(reader) => reader,
            At::Row(Cols::List(lengths, cols)) => {
                let count = lengths.next()? as usize;
                self.limited(list.limit, count);
                self.writer.unsigned(count as u64 * 2);
                if count == 0 {
                    return Ok(());
                }

                self.enter(1)?;
                self.adds(list.grows.saturating_mul(count));
                let begin = self.writer.bytes.len();
                self.rows(items, bits, count, keyed, cols)?;
                if list.joins {
                    self.join_bits(begin)?;
                }
                self.leave(1);
                return Ok(());
            }
            At::Row(_) => return Err(misplaced()),
        };

        let count = reader.count(usize::MAX);
        let (count, packed) = count.map_err(|failed| reader.why(failed))?;
        self.limited(list.limit, count);
        self.writer.unsigned(count as u64 * 2);
        if count == 0 && !packed {
            return Ok(());
        }

        self.enter(1)?;
        self.charge_rows(list.old, count)?;
        self.adds(list.grows.saturating_mul(count));
        let begin = self.writer.bytes.len();
        match packed {
            true => self.table(list, count, reader)?,
            false => self.items(items, bits, count, keyed, reader)?,
        }
        if list.joins {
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

            self.budget.refund(self.tables - tables);
            self.tables = tables;
            left -= rows;
        }
        Ok(())
    }

    /// The items of a list or an array that isn't in a table.
    fn items(
        &mut self,
        items: &[usize],
        bits: bool,
        count: usize,
        keyed: bool,
        reader: &mut Reader<'a>,
    ) -> Result<(), PakError> {
        let length = match items {
            [item] if bits && !self.is_number(*item) => {
                return self.split_bits(*item, count, reader);
            }
            _ if bits => Some(count.div_ceil(8)),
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

    /// Bools are bits in a list of them, and one with an Option around it isn't anymore.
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

    /// The same from their columns, one for each of `items`.
    fn rows(
        &mut self,
        items: &[usize],
        bits: bool,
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
            if bits {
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

    /// And the other way round, they each have a byte since `begin`.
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

    /// Without an Option or a Box around it.
    fn is_number(&self, item: usize) -> bool {
        matches!(self.plan.steps[item], Step::Number(..))
    }

    /// For the ones that don't have bytes or a column of their own.
    fn put_number(&mut self, mut step: usize, value: u128) -> Result<(), PakError> {
        loop {
            match self.plan.steps[step] {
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
                Step::Problem { why, .. } => return self.gets_stuck(why),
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

impl<'a> At<'_, 'a> {
    /// The bytes of a handwritten type or a secret, all the rows of a table have them in one piece.
    fn stream(
        self,
        read: impl FnOnce(&mut Reader<'a>) -> Result<(), PakError>,
    ) -> Result<(), PakError> {
        match self {
            At::Message(reader) => read(reader),
            At::Row(Cols::Stream(reader, left)) => {
                read(reader)?;
                *left = left.saturating_sub(1);
                match left {
                    0 => reader.end(),
                    _ => Ok(()),
                }
            }
            At::Row(_) => Err(misplaced()),
        }
    }
}

impl Cols<'_> {
    /// An array of bytes, or something that looks like one.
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
    /// How many bytes it always takes, for the ones that aren't LEB128.
    fn raw(self) -> Option<usize> {
        match (self.what, self.bits) {
            (What::Float, bits) => Some(bits as usize / 8),
            (_, 8) => Some(1),
            _ => None,
        }
    }

    /// Signed ones come out with their sign all the way up.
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
