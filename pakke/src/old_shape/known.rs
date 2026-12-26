use super::SharedWay;
use crate::Pak;
use alloc::{collections::VecDeque, vec::Vec};
use core::{any::TypeId, cell::RefCell};

const MOST: usize = 4;

const LONGEST: usize = 64 << 10;

struct Known {
    ty: TypeId,
    packed: Vec<u8>,
    way: Option<SharedWay>,
}

std::thread_local! {
    static KNOWN: RefCell<VecDeque<Known>> = const { RefCell::new(VecDeque::new()) };
}

pub fn get<T: Pak + 'static>(packed: &[u8]) -> Option<Option<SharedWay>> {
    let find = |known: &RefCell<VecDeque<Known>>| {
        let known = known.borrow();
        let mut known = known.iter();
        let found = known.find(|known| known.ty == TypeId::of::<T>() && known.packed == packed)?;
        Some(found.way.clone())
    };
    // `with` panics when somebody loads a file while the thread is ending.
    KNOWN.try_with(find).ok()?
}

pub fn keep<T: Pak + 'static>(packed: &[u8], expanded: usize, way: &Option<SharedWay>) {
    if packed.len().max(expanded) > LONGEST {
        return;
    }

    let new = Known {
        ty: TypeId::of::<T>(),
        packed: packed.into(),
        way: way.clone(),
    };
    let _ = KNOWN.try_with(|known| {
        let mut known = known.borrow_mut();
        known.truncate(MOST - 1);
        known.push_front(new);
    });
}
