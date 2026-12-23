//! Only a handwritten type knows how long its value is, so it gets read once to skip it and once for
//! real. With another old message in there that's four times, and eight with one in that. So the
//! ones that got converted while something was skipped are kept for when it's read again.

use super::convert::Done;
use crate::{PakError, encode::Buffer, types::Budget};
use alloc::{collections::BTreeMap, rc::Rc, string::String, sync::Arc, vec::Vec};
use core::{
    cell::Cell,
    cmp::Ordering::{self, Equal, Less},
    mem,
};

std::thread_local! {
    static AROUND: Cell<Around> = const { Cell::new(Around::Nothing) };
}

/// What a message is in.
#[derive(Default)]
enum Around {
    #[default]
    Nothing,
    /// A value that's skipped, it comes back later.
    Skipped(Vec<Rc<Converted>>),
    /// A value we had before.
    Again {
        message: Rc<Converted>,
        /// How many we took of the same one, by where the first of them is.
        taken: BTreeMap<usize, usize>,
    },
}

/// Everything besides the bytes that decides what comes out.
#[derive(Clone)]
pub struct Asked(Arc<(&'static str, String, String)>);
impl Asked {
    pub fn new(ty: &'static str, now: &str, shape: &str) -> Self {
        Self(Arc::new((ty, now.into(), shape.into())))
    }

    fn cmp(&self, other: &Self) -> Ordering {
        match Arc::ptr_eq(&self.0, &other.0) {
            true => Equal,
            false => self.0.cmp(&other.0),
        }
    }
}

pub struct Converted {
    asked: Asked,
    from: Buffer,
    pub done: Done,
    /// The messages in its handwritten types, in the order of [`Converted::cmp`].
    inside: Vec<Rc<Self>>,
}
impl Converted {
    /// Reads the new bytes, with the messages in its handwritten types ready.
    pub fn read<R>(self: &Rc<Self>, read: impl FnOnce(&[u8]) -> R) -> R {
        let again = Around::Again {
            message: self.clone(),
            taken: BTreeMap::new(),
        };
        let (result, _) = within(again, || read(&self.done.writer.bytes));
        result
    }

    fn cmp(&self, asked: &Asked, bytes: &[u8]) -> Ordering {
        let length = self.from.len().cmp(&bytes.len());
        length
            .then_with(|| self.asked.cmp(asked))
            .then_with(|| (*self.from).cmp(bytes))
    }
}

pub fn converted(
    budget: &Budget,
    asked: &Asked,
    bytes: &[u8],
    convert: impl FnOnce() -> Result<Done, PakError>,
) -> Result<Rc<Converted>, PakError> {
    let mut around = AROUND.take();
    let (keep, known) = match &mut around {
        Around::Nothing => (false, None),
        Around::Skipped(_) => (true, None),
        Around::Again { message, taken } => (false, take(&message.inside, taken, asked, bytes)),
    };
    AROUND.set(around);
    if let Some(known) = known {
        return Ok(known);
    }

    let (done, inside) = within(Around::Skipped(Vec::new()), convert);
    let mut converted = Converted {
        asked: asked.clone(),
        from: Buffer::default(),
        done: done?,
        inside: match inside {
            Around::Skipped(inside) => inside,
            Around::Nothing | Around::Again { .. } => Vec::new(),
        },
    };
    converted.inside.sort_by(|a, b| a.cmp(&b.asked, &b.from));
    if !keep {
        return Ok(Rc::new(converted));
    }

    // Only here, without a message around it there's nobody to pay.
    let written = &converted.done.writer.bytes;
    budget.charge(bytes.len().saturating_add(written.len()))?;
    #[cfg(feature = "zeroize")]
    if written.is_secret() {
        converted.from.mark_secret();
    }
    converted.from.extend_from_slice(bytes);
    let converted = Rc::new(converted);

    let mut around = AROUND.take();
    match &mut around {
        Around::Skipped(known) => known.push(converted.clone()),
        Around::Nothing | Around::Again { .. } => {}
    }
    AROUND.set(around);
    Ok(converted)
}

/// Two of the same message can have different defaults, so everyone gets their own.
fn take(
    known: &[Rc<Converted>],
    taken: &mut BTreeMap<usize, usize>,
    asked: &Asked,
    bytes: &[u8],
) -> Option<Rc<Converted>> {
    let first = known.partition_point(|known| known.cmp(asked, bytes) == Less);
    let taken = taken.entry(first).or_default();
    let next = known.get(first + *taken)?;
    if next.cmp(asked, bytes) != Equal {
        return None;
    }

    *taken += 1;
    Some(next.clone())
}

/// Also puts it back when somebody's code panics in there.
fn within<R>(around: Around, run: impl FnOnce() -> R) -> (R, Around) {
    struct Back(Around);
    impl Drop for Back {
        fn drop(&mut self) {
            AROUND.set(mem::take(&mut self.0));
        }
    }

    let _back = Back(AROUND.replace(around));
    let result = run();
    (result, AROUND.take())
}
