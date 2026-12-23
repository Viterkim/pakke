//! Somebody reads a thousand rows with `decode_from`, or a handwritten type calls it for each of its values. It's
//! the same shape every time and comparing it takes ten times longer than reading a small row.

use super::{OldShape, SharedWay};
use crate::Pak;
use alloc::{collections::VecDeque, string::String};
use core::{any::TypeId, cell::RefCell, marker::PhantomData};

const MOST: usize = 4;

/// These stay as long as the thread does.
const LONGEST: usize = 64 << 10;

struct Known {
    ty: TypeId,
    shape: String,
    way: Option<SharedWay>,
}

std::thread_local! {
    static KNOWN: RefCell<VecDeque<Known>> = const { RefCell::new(VecDeque::new()) };
}

pub fn get<T: Pak + 'static>(shape: &str) -> Option<OldShape<T>> {
    let find = |known: &RefCell<VecDeque<Known>>| {
        let known = known.borrow();
        let mut known = known.iter();
        let found = known.find(|known| known.ty == TypeId::of::<T>() && known.shape == shape)?;
        Some(OldShape {
            way: found.way.clone(),
            ty: PhantomData,
        })
    };
    // A thread that's ending doesn't have these anymore.
    KNOWN.try_with(find).ok()?
}

pub fn keep<T: Pak + 'static>(shape: &str, old: &OldShape<T>) {
    if shape.len() > LONGEST {
        return;
    }

    let new = Known {
        ty: TypeId::of::<T>(),
        shape: shape.into(),
        way: old.way.clone(),
    };
    let _ = KNOWN.try_with(|known| {
        let mut known = known.borrow_mut();
        known.truncate(MOST - 1);
        known.push_front(new);
    });
}
