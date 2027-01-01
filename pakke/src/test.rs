use super::{
    Encode, Pak, PakBytes, PakError, Reader, Weight, Writer, encode, encode::MOST_WRITES,
    encode_to_sign, shape::text, weigh::WEIGHED_LEVELS,
};
use alloc::{boxed::Box, collections::BTreeMap, string::String, vec, vec::Vec};
use core::cell::Cell;

std::thread_local! {
    pub static SEEN: Cell<usize> = const { Cell::new(0) };
    static WRITES: Cell<usize> = const { Cell::new(0) };
    static WEIGHED: Cell<usize> = const { Cell::new(0) };
}

type Kids<T> = Vec<([u8; 8], u8, T)>;

trait Nest: Encode + Sized {
    fn new(kids: Kids<Self>) -> Self;
}

fn kids<T: Nest>(count: usize, counts_up: bool) -> Kids<T> {
    let mut random = 85_u64;
    let mut next = || {
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        random
    };
    (0..count as u64)
        .map(|at| match counts_up {
            true => ((85_000 + at).to_le_bytes(), 7, T::new(Vec::new())),
            false => (next().to_le_bytes(), next() as u8, T::new(Vec::new())),
        })
        .collect()
}

fn deep<T: Nest>(levels: usize, wide: usize, counts_up: bool, bottom: T) -> T {
    (0..levels).fold(bottom, |inside, _| {
        let mut kids = kids(wide, counts_up);
        kids[0].2 = inside;
        T::new(kids)
    })
}

fn bushy<T: Nest>(levels: usize, wide: usize) -> T {
    let mut kids = kids(wide, false);
    for kid in kids.iter_mut().filter(|_| levels > 0) {
        kid.2 = bushy(levels - 1, wide);
    }
    T::new(kids)
}

#[derive(Pak)]
struct Derived(Kids<Derived>);
impl Nest for Derived {
    fn new(kids: Kids<Self>) -> Self {
        Self(kids)
    }
}

#[derive(Pak)]
enum Tree {
    List(Kids<Tree>),
    Map(BTreeMap<u32, ([u8; 8], Box<Tree>)>),
    Text(String),
}
impl Nest for Tree {
    fn new(kids: Kids<Self>) -> Self {
        match kids.len() {
            0 => Self::Text(String::from("hey")),
            1..50 => Self::List(kids),
            _ => Self::Map(
                (0..)
                    .zip(kids.into_iter().map(|(id, _, kid)| (id, Box::new(kid))))
                    .collect(),
            ),
        }
    }
}

struct Handwritten(Kids<Handwritten>);
impl Nest for Handwritten {
    fn new(kids: Kids<Self>) -> Self {
        Self(kids)
    }
}
impl Encode for Handwritten {
    type Bytes = Vec<u8>;

    fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError> {
        WRITES.set(WRITES.get() + 1);
        writer.write(&self.0)
    }
}

struct Nested(Kids<Nested>);
impl Nest for Nested {
    fn new(kids: Kids<Self>) -> Self {
        Self(kids)
    }
}
impl Encode for Nested {
    type Bytes = Vec<u8>;

    fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError> {
        WRITES.set(WRITES.get() + 1);
        writer.slice(&encode(&self.0).map_err(|(error, _)| error)?);
        Ok(())
    }
}

struct Kept(Kids<Converted>);
#[derive(Pak)]
struct Converted(#[pak(as = Vec<u8>)] Kept);
impl Nest for Converted {
    fn new(kids: Kids<Self>) -> Self {
        Self(Kept(kids))
    }
}
impl From<&Kept> for Vec<u8> {
    fn from(kept: &Kept) -> Self {
        WRITES.set(WRITES.get() + 1);
        encode(&kept.0).unwrap_or_default()
    }
}
impl From<Vec<u8>> for Kept {
    fn from(_: Vec<u8>) -> Self {
        Self(Vec::new())
    }
}

#[derive(Pak)]
struct Folder {
    files: Vec<(u32, u8)>,
    folders: Vec<Folder>,
}
impl Folder {
    fn new(files: u32, folders: Vec<Self>) -> Self {
        Self {
            files: (0..files).map(|at| (85_000 + at, 7)).collect(),
            folders,
        }
    }
}

struct Wrapped<T>(T);
impl<T: Encode> Encode for Wrapped<T> {
    type Bytes = Vec<u8>;

    fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError> {
        writer.write(&self.0)
    }
}

struct OnWeigh;
impl Encode for OnWeigh {
    type Bytes = Vec<u8>;

    fn weigh(&self, _: &mut Weight) {
        WEIGHED.set(WEIGHED.get() + 1);
    }

    fn encode_data(&self, _: &mut Writer) -> Result<(), PakError> {
        Ok(())
    }
}
impl Pak for OnWeigh {
    fn decode_data(_: &mut Reader<'_>) -> Result<Self, PakError> {
        Ok(Self)
    }
}
#[derive(Pak)]
struct Weighed(Kids<Weighed>, OnWeigh);
impl Nest for Weighed {
    fn new(kids: Kids<Self>) -> Self {
        Self(kids, OnWeigh)
    }
}

macro_rules! kinds {
    ($($kind:ident)*) => {
        #[derive(Pak)]
        enum Kind { $($kind(u32, Vec<Kind>)),* }

        fn kind(at: usize, inside: impl Fn(usize) -> Vec<Kind>) -> Kind {
            let kinds: &[fn(u32, Vec<Kind>) -> Kind] = &[$(Kind::$kind),*];
            kinds[at % kinds.len()](at as u32, inside(at))
        }
    };
}
kinds!(A B C D E F G H I J K L M N O P Q R S T U V W X Y Z
       Aa Ba Ca Da Ea Fa Ga Ha Ia Ja Ka La Ma Na Oa Pa Qa Ra Sa Ta Ua Va Wa Xa Ya Za);

fn kinds(count: usize) -> Vec<Kind> {
    (0..count).map(|at| kind(at, |_| Vec::new())).collect()
}

#[test]
fn visits() {
    fn check<T: Encode>(value: &T, most: usize, name: &str) {
        SEEN.set(0);
        let rows = encode_to_sign(value).unwrap();
        let in_rows = SEEN.replace(0);
        let packed = encode(value).unwrap();
        if cfg!(feature = "std") {
            assert!(
                packed.as_ref().len() <= rows.as_ref().len(),
                "{name} used more bytes with encode than with encode_to_sign"
            );
        }

        let seen = SEEN.get() / in_rows;
        assert!(seen <= most, "{name}: {seen} times");
    }

    fn check_deep<T: Nest>(levels: usize, most: usize, name: &str) {
        for wide in [1, 4, 33, 300] {
            for counts_up in [false, true] {
                for bottom in [T::new(kids(5000, counts_up)), bushy(3, 8)] {
                    let value = deep(levels, wide, counts_up, bottom);
                    check(
                        &value,
                        most,
                        &alloc::format!("{name} {levels} {wide} {counts_up}"),
                    );
                }
            }
        }
    }
    for levels in [1, 5, 30] {
        check_deep::<Derived>(levels, 35, "derived");
        check_deep::<Tree>(levels / 2, 50, "tree");
        check_deep::<Handwritten>(levels, 10, "handwritten");
        check_deep::<Nested>(levels, 10, "nested");
        check_deep::<Converted>(levels, 5, "converted");
    }

    let folder = (0..30).fold(Folder::new(300, Vec::new()), |inside, _| {
        let mut folders: Vec<_> = (0..40).map(|_| Folder::new(1, Vec::new())).collect();
        folders[0] = inside;
        Folder::new(300, folders)
    });
    check(&folder, 60, "folders");

    let numbers = || {
        let numbers = kids::<Derived>(40, false).into_iter();
        numbers.map(|(id, kind, _)| (id, kind)).collect::<Vec<_>>()
    };
    let lines = || (0..40).map(|_| Wrapped(numbers())).collect::<Vec<_>>();
    let pages: Vec<_> = (0..40).map(|_| Wrapped(lines())).collect();
    check(&pages, 10, "nested lists");

    let mut lists: Vec<_> = (0..5000).map(|_| kinds(3)).collect();
    lists[0] = kinds(60);
    check(&lists, 14, "short lists");

    let all = || (0..60).map(|at| kind(at, |_| kinds(60))).collect();
    check::<Vec<_>>(&all(), 20, "all kinds");

    let same = |at| (0..40).map(|_| kind(at, |_| Vec::new())).collect();
    let mut lists: [Vec<_>; 1500] = core::array::from_fn(|_| kinds(32));
    lists[0] = (0..1000).map(|at| kind(at / 50, |_| same(at))).collect();
    check(&lists, 25, "the same table");
}

#[test]
fn shape_without_cache() {
    #[derive(Pak)]
    #[pak(max_len = 512)]
    struct File {
        id: u64,
        name: String,
        bytes: Vec<u8>,
    }
    #[derive(Pak)]
    struct Wrap<T> {
        one: T,
        two: Option<T>,
        more: Vec<T>,
    }
    #[derive(Pak)]
    struct Page {
        file: File,
        wrap: Wrap<File>,
        pages: Vec<Page>,
        tree: Tree,
    }

    macro_rules! check {
        ($($message:ty),* $(,)?) => { $(
            assert_eq!(text::<$message>(true), text::<$message>(false));
        )* };
    }
    check!(
        (File, Page),
        (File, Wrap<PakBytes<File>>, Page),
        (Page, File, Page),
        (Page, File, Wrap<File>, Tree),
        (Result<File, Page>, Wrap<Wrap<File>>),
        Vec<Page>,
        Kind,
        Folder,
    );
}

#[test]
fn writes() {
    fn check<T: Nest>(levels: usize, wide: usize) {
        let value: T = deep(levels, wide, false, T::new(kids(wide, false)));
        WRITES.set(0);
        encode(&vec![value]).unwrap();
        let values = (levels + 1) * wide + 1;
        assert!(WRITES.get() <= MOST_WRITES * values, "{levels} levels");
    }

    for levels in [1, 5, 20, 40] {
        for wide in [4, 33, 300] {
            check::<Handwritten>(levels, wide);
            check::<Nested>(levels, wide);
            check::<Converted>(levels, wide);
        }
    }
}

#[test]
fn weighs() {
    let bottom: Weighed = bushy(11, 2);
    let value = deep(30, 4, false, bottom);
    encode(&value).unwrap();

    let values = 30 * 4 + (1 << 13);
    assert!(
        WEIGHED.get() <= WEIGHED_LEVELS * values,
        "{} of {values}",
        WEIGHED.get()
    );
}
