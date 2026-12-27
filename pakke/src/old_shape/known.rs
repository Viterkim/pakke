use super::SharedMigration;
use alloc::{collections::VecDeque, vec::Vec};
use core::{any::TypeId, cell::RefCell};

const MAX_ENTRIES: usize = 4;

const MAX_SHAPE_BYTES: usize = 64 << 10;

struct Known {
    ty: TypeId,
    packed: Vec<u8>,
    migration: Option<SharedMigration>,
}

std::thread_local! {
    static KNOWN: RefCell<VecDeque<Known>> = const { RefCell::new(VecDeque::new()) };
}

pub fn get(ty: TypeId, packed: &[u8]) -> Option<Option<SharedMigration>> {
    // `with` can panic during thread teardown.
    KNOWN
        .try_with(|known| {
            known
                .borrow()
                .iter()
                .find(|entry| entry.ty == ty && entry.packed == packed)
                .map(|entry| entry.migration.clone())
        })
        .ok()?
}

pub fn keep(ty: TypeId, packed: &[u8], expanded: usize, migration: &Option<SharedMigration>) {
    if packed.len().max(expanded) > MAX_SHAPE_BYTES {
        return;
    }

    let new = Known {
        ty,
        packed: packed.into(),
        migration: migration.clone(),
    };
    let _ = KNOWN.try_with(|known| {
        let mut known = known.borrow_mut();
        known.truncate(MAX_ENTRIES - 1);
        known.push_front(new);
    });
}
