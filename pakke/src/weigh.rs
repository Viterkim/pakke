use super::Encode;

const LARGE: usize = 1024;
const TIMES_THE_REST: usize = 8;
pub const WEIGHED_LEVELS: usize = 4;

pub struct Weight {
    pub items: usize,
    pub max_items: usize,
    pub has_more: bool,
    levels: usize,
    text: usize,
    rest: usize,
}
impl Weight {
    pub fn row<T>(max_items: usize) -> Self {
        Self {
            items: 0,
            max_items,
            has_more: false,
            levels: WEIGHED_LEVELS - 1,
            text: 0,
            rest: size_of::<T>(),
        }
    }

    pub fn is_done(&self) -> bool {
        self.items >= self.max_items
    }

    pub fn is_large(&self) -> bool {
        self.text >= LARGE && self.text / TIMES_THE_REST >= self.rest
    }

    pub fn text(&mut self, bytes: usize) {
        self.text += bytes;
    }

    pub fn list<'v, T: Encode + 'v>(&mut self, values: impl Iterator<Item = &'v T>, count: usize) {
        self.rest = self
            .rest
            .saturating_add(count.saturating_mul(size_of::<T>()));
        if T::BYTE {
            return;
        }
        self.items += count;
        if const { T::SLOTS.groups + T::SLOTS.texts == 0 } {
            return;
        }
        if self.levels == 0 {
            self.has_more = true;
            return;
        }

        self.levels -= 1;
        T::weigh_all(values, self);
        self.levels += 1;
    }
}

/// Call this in loops over rows, numbers, lists and tables so `test.rs` can catch repeated work.
#[inline(always)]
pub fn seen(_count: usize) {
    #[cfg(all(test, feature = "macros"))]
    crate::test::SEEN.with(|seen| seen.set(seen.get() + _count));
}
