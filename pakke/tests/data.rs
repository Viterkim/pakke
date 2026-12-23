#![cfg(all(feature = "macros", feature = "std"))]
#[cfg(feature = "arrayvec")]
use arrayvec::{ArrayString, ArrayVec};
use er::*;
use pakke::{self as data, Encode, Pak};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Pak, Debug, PartialEq)]
struct Row {
    id: u64,
    name: String,
    bytes: Vec<u8>,
}
#[derive(Pak, Debug, PartialEq)]
struct Nested<r#T> {
    rows: Vec<Result<T, Choice>>,
    pair: (u32, Option<String>),
}
#[derive(Pak, Debug, PartialEq)]
enum Choice {
    Empty,
    Text(String),
    Count(u64),
    Named { value: u8 },
}
#[derive(Pak, Debug, PartialEq)]
struct Pair(u64, String);
#[derive(Pak, Debug, PartialEq)]
struct Unit;
#[derive(Pak, Debug, PartialEq)]
struct Array<const N: usize> {
    values: [u64; N],
}
#[derive(Pak, Debug, PartialEq)]
enum Tree<r#T> {
    Leaf(r#T),
    Branch(Vec<Tree<r#T>>),
}
#[derive(Pak)]
struct Node {
    next: Option<Box<Node>>,
}
#[derive(Pak, Debug, PartialEq)]
struct SelfNode {
    value: u32,
    next: Option<Box<Self>>,
    bytes: [u8; Self::WIDTH],
}
impl SelfNode {
    const WIDTH: usize = 3;
}
#[derive(Pak, Debug, PartialEq)]
enum SelfTree<T> {
    Leaf(T),
    Branch(Vec<Self>),
}
trait Value {
    type Item;
}
#[derive(Pak, Debug, PartialEq)]
struct Qualified<T: Pak>
where
    Self: Value<Item = T>,
{
    value: <Self as Value>::Item,
}
impl<T: Pak> Value for Qualified<T> {
    type Item = T;
}
#[derive(Default)]
struct Cache {
    hits: usize,
}
#[derive(Pak)]
struct Cached<T> {
    value: u64,
    #[pak(skip)]
    cache: T,
}
#[derive(Pak)]
struct Local<T> {
    #[pak(skip)]
    _cache: T,
}
#[derive(Pak, Debug, PartialEq)]
struct Receipt {
    id: u64,
    provenance: Option<String>,
}
#[derive(Pak)]
enum WithCache<T> {
    Named {
        value: u64,
        #[pak(skip)]
        cache: T,
    },
    Tuple(u64, #[pak(skip)] T),
    Empty,
}
#[derive(Pak)]
struct BorrowedCache<'de> {
    value: u64,
    #[pak(skip)]
    cache: &'de str,
}

#[test]
fn wire_fields() {
    mod original {
        #[derive(pakke::Pak)]
        pub struct Item {
            pub value: Vec<u32>,
        }
    }
    mod renamed {
        #[derive(pakke::Pak)]
        pub struct Item {
            pub number: Vec<u32>,
        }
    }
    mod retyped {
        #[derive(pakke::Pak)]
        pub struct Item {
            pub value: Vec<u64>,
        }
    }

    let original = data::shape::<original::Item>();
    assert_ne!(original, data::shape::<renamed::Item>());
    assert_ne!(original, data::shape::<retyped::Item>());
}

#[test]
fn recursive_shape() {
    mod list {
        #[derive(pakke::Pak)]
        pub struct Tree {
            pub leaves: Vec<Tree>,
        }
    }
    mod shared {
        #[derive(pakke::Pak)]
        pub struct Tree {
            pub leaves: std::rc::Rc<[Tree]>,
        }
    }

    assert_eq!(
        data::shape::<Vec<list::Tree>>(),
        data::shape::<Vec<shared::Tree>>()
    );
}

#[cfg(feature = "zeroize")]
#[test]
fn recursive_secret_shape() {
    mod on_type {
        #[derive(pakke::Pak, zeroize::Zeroize)]
        #[pak(secret)]
        pub struct Tree {
            pub leaves: Vec<Tree>,
        }
        #[derive(pakke::Pak)]
        pub struct Note {
            pub tree: Tree,
        }
    }
    mod on_field {
        #[derive(pakke::Pak, zeroize::Zeroize)]
        pub struct Tree {
            pub leaves: Vec<Tree>,
        }
        #[derive(pakke::Pak)]
        pub struct Note {
            #[pak(secret)]
            pub tree: Tree,
        }
    }

    assert_ne!(
        data::shape::<on_type::Note>(),
        data::shape::<on_field::Note>()
    );
}

#[test]
fn borrowed_field() -> ErTest {
    struct Port(u16);
    impl From<&Port> for u32 {
        fn from(port: &Port) -> Self {
            port.0.into()
        }
    }
    impl TryFrom<u32> for Port {
        type Error = std::num::TryFromIntError;

        fn try_from(value: u32) -> Result<Self, Self::Error> {
            u16::try_from(value).map(Self)
        }
    }

    #[derive(Pak)]
    struct Server {
        #[pak(as = u32)]
        listen_port: Port,
    }

    let servers: Vec<_> = (8000..8032)
        .map(|port| Server {
            listen_port: Port(port),
        })
        .collect();
    let ports: Vec<u32> = (8000..8032).collect();
    assert_eq!(
        data::encode(&servers).er_test()?,
        data::encode(&ports).er_test()?
    );

    let invalid = data::encode(&65536u32).er_test()?;
    let (error, report) = er_assert_err!(data::decode::<Server>(&invalid));
    assert!(report.contains("listen_port"), "{report}");
    assert!(er_new!(error).er_contains::<std::num::TryFromIntError>());

    Ok(())
}

#[test]
fn slices() -> ErTest {
    let flags = vec![true; 100];
    assert_eq!(
        data::encode(&flags[..]).er_test()?,
        data::encode(&flags).er_test()?
    );
    assert_eq!(
        data::encode("hej").er_test()?,
        data::encode(&"hej".to_owned()).er_test()?
    );

    Ok(())
}

#[test]
fn borrowed_message() -> ErTest {
    mod sent {
        #[derive(super::Pak)]
        pub struct Message<'a> {
            pub name: &'a str,
            pub ids: &'a [&'a u64],
        }
    }
    #[derive(Pak)]
    struct Message {
        name: String,
        ids: Vec<u64>,
    }

    let ids: Vec<u64> = (0..40).collect();
    let borrowed = sent::Message {
        name: "hej",
        ids: &ids.iter().collect::<Vec<_>>(),
    };
    let bytes = data::encode(&borrowed).er_test()?;
    let owned = Message {
        name: "hej".into(),
        ids,
    };

    assert_eq!(bytes, data::encode(&owned).er_test()?);
    assert_eq!(data::shape::<sent::Message>(), data::shape::<Message>());
    Ok(())
}

#[test]
fn reused_buffer() -> ErTest {
    #[derive(Pak)]
    struct Name(#[pak(max_len = 3)] String);

    let mut bytes = b"tag".to_vec();
    assert_reason(
        data::encode_into(&mut bytes, &Name("too long".into())),
        "PakReason::MaxLen",
    );
    data::encode_into(&mut bytes, &Name("hej".into())).er_test()?;

    assert_eq!(bytes, b"tag\x03hej");
    Ok(())
}

#[test]
fn older_version() -> ErTest {
    mod old {
        #[derive(super::Pak, Clone)]
        pub struct Save {
            pub theme: String,
            pub level: u16,
            pub names: Vec<String>,
        }
    }
    #[derive(Pak, Debug, PartialEq)]
    struct Save {
        names: Vec<String>,
        #[pak(default = 80)]
        volume: u8,
        level: Option<u32>,
    }

    let save = old::Save {
        theme: "dark".into(),
        level: 300,
        names: vec!["hej".into()],
    };
    // Tables have their own way of reading, so both.
    let saves = vec![save; 40];
    let bytes = data::encode(&(&saves[..1], &saves)).er_test()?;
    let shape = data::shape::<(Vec<old::Save>, Vec<old::Save>)>();
    let ((one, all), changes) =
        data::decode_from::<(Vec<Save>, Vec<Save>)>(&shape, &bytes).er_test()?;

    let new = Save {
        names: vec!["hej".into()],
        volume: 80,
        level: Some(300),
    };
    assert_eq!(one, [new]);
    assert!(all.iter().all(|save| *save == one[0]));
    assert_eq!(changes.gone, ["tuple.0.theme", "tuple.1.theme"]);
    Ok(())
}

#[test]
fn typed_id() -> ErTest {
    struct Channel;
    struct Server;

    #[derive(Pak)]
    struct Id<T> {
        value: u64,
        #[pak(skip)]
        of: std::marker::PhantomData<T>,
    }

    let id = Id::<Channel> {
        value: 7,
        of: std::marker::PhantomData,
    };
    let (shape, bytes) = (data::shape::<Id<Channel>>(), data::encode(&id).er_test()?);
    let other = data::decode_from::<Id<Server>>(&shape, &bytes);
    assert!(other.is_err());

    Ok(())
}

#[test]
fn was_another_name() -> ErTest {
    mod old {
        #[derive(super::Pak)]
        pub struct Save {
            pub volume: u8,
            pub speed: Kmh,
            pub theme: Theme,
        }
        #[derive(super::Pak)]
        pub struct Kmh(pub u8);
        #[derive(super::Pak)]
        pub enum Theme {
            Dark,
            Neon,
        }
    }
    #[derive(Pak, Debug, PartialEq)]
    struct Save {
        speed: Speed,
        #[pak(was = "volume")]
        loudness: u8,
        theme: Theme,
    }
    #[derive(Pak, Debug, PartialEq)]
    #[pak(was = "Kmh")]
    struct Speed(u8);
    #[derive(Pak, Debug, PartialEq)]
    enum Theme {
        #[pak(was = "Neon")]
        Pink,
        Dark,
    }

    let old = old::Save {
        volume: 80,
        speed: old::Kmh(30),
        theme: old::Theme::Neon,
    };
    let bytes = data::encode(&old).er_test()?;
    let (save, changes) =
        data::decode_from::<Save>(&data::shape::<old::Save>(), &bytes).er_test()?;

    let same = Save {
        speed: Speed(30),
        loudness: 80,
        theme: Theme::Pink,
    };
    assert_eq!(save, same);
    assert!(changes.new.is_empty() && changes.gone.is_empty());

    Ok(())
}

#[test]
fn only_the_name_changed() -> ErTest {
    #[derive(Pak)]
    struct Kmh(f32);
    #[derive(Pak)]
    struct Mph(f32);

    let bytes = data::encode(&[Kmh(30.0)]).er_test()?;
    let read = data::decode_from::<[Mph; 1]>(&data::shape::<[Kmh; 1]>(), &bytes);
    assert!(read.is_err());

    Ok(())
}

#[test]
fn shorter_tuple() -> ErTest {
    mod old {
        #[derive(super::Pak)]
        pub struct Stats(pub u8, pub u8, pub u8);
    }
    #[derive(Pak)]
    struct Stats(u8, u8);

    let bytes = data::encode(&old::Stats(100, 50, 25)).er_test()?;
    let read = data::decode_from::<Stats>(&data::shape::<old::Stats>(), &bytes);
    assert!(read.is_err());

    Ok(())
}

#[test]
fn same_last_name() -> ErTest {
    macro_rules! id {
        ($module:ident: $ty:ty) => {
            mod $module {
                use pakke::{Encode, Pak, PakError, Reader, Writer};

                pub struct Id(pub $ty);
                impl Encode for Id {
                    fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError> {
                        writer.write(&self.0)
                    }
                }
                impl Pak for Id {
                    fn decode_data(reader: &mut Reader<'_>) -> Result<Self, PakError> {
                        reader.read().map(Self)
                    }
                }
            }
        };
    }
    id!(user: (u8, u8));
    id!(host: u8);

    #[derive(Pak)]
    struct Old {
        user: user::Id,
        name: String,
        host: host::Id,
    }
    #[derive(Pak)]
    struct New {
        name: String,
        host: host::Id,
    }

    let old = Old {
        user: user::Id((3, 3)),
        name: "ab".into(),
        host: host::Id(7),
    };
    let bytes = data::encode(&old).er_test()?;
    // Skipping the user the way a host gets read would leave a byte of it for the name.
    let read = data::decode_from::<New>(&data::shape::<Old>(), &bytes);
    assert!(read.is_err());

    Ok(())
}

#[test]
fn gone_variant() -> ErTest {
    mod old {
        #[derive(super::Pak, PartialEq, Eq, PartialOrd, Ord)]
        pub enum Theme {
            Dark,
            Neon,
        }
    }
    #[derive(Pak, Default, Debug, PartialEq, Eq, PartialOrd, Ord)]
    #[pak(default)]
    enum Theme {
        #[default]
        Light,
        Dark,
    }
    fn shared<T: Send + Sync>(value: T) -> T {
        value
    }

    let shape = data::shape::<Vec<old::Theme>>();
    let list = shared(data::old_shape::<Vec<Theme>>(&shape).er_test()?);
    let bytes = data::encode(&vec![old::Theme::Dark, old::Theme::Neon]).er_test()?;
    let (themes, changes) = list.decode(&bytes).er_test()?;
    assert_eq!(themes, [Theme::Dark, Theme::Light]);
    assert_eq!(changes.gone, ["Theme::Neon"]);

    #[derive(Pak)]
    enum Dark {
        Dark,
    }
    let one = data::old_shape::<Dark>(&data::shape::<old::Theme>()).er_test()?;
    let dark = data::encode(&old::Theme::Dark).er_test()?;
    let neon = data::encode(&old::Theme::Neon).er_test()?;
    assert!(one.decode(&dark).is_ok());
    assert!(one.decode(&neon).is_err());

    // Light could already be in there, so it's no use in a key.
    let shape = data::shape::<BTreeSet<old::Theme>>();
    let set = data::old_shape::<BTreeSet<Theme>>(&shape).er_test()?;
    let dark = data::encode(&BTreeSet::from([old::Theme::Dark])).er_test()?;
    let neon = data::encode(&BTreeSet::from([old::Theme::Neon])).er_test()?;
    assert!(set.decode(&dark).is_ok());
    assert!(set.decode(&neon).is_err());
    Ok(())
}

#[test]
fn text_field() {
    #[derive(Debug, PartialEq)]
    struct Id(u32);
    impl std::fmt::Display for Id {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            self.0.fmt(f)
        }
    }
    impl std::str::FromStr for Id {
        type Err = std::num::ParseIntError;

        fn from_str(text: &str) -> Result<Self, Self::Err> {
            text.parse().map(Self)
        }
    }

    #[derive(Pak, Debug, PartialEq)]
    enum Message<T> {
        User(#[pak(as = String, max_len = 2)] T),
    }

    roundtrip(Message::User(Id(42)));
    assert_reason(data::encode(&Message::User(Id(100))), "PakReason::MaxLen");
}

#[test]
fn conditional_fields() {
    #[derive(Pak, PartialEq, Debug)]
    struct Limited<T>(#[pak(max_len = 2)] T);

    #[derive(Debug, PartialEq)]
    struct Word<const N: usize>(u8);
    impl Encode for Word<2> {
        fn encode_data(&self, writer: &mut data::Writer) -> Result<(), data::PakError> {
            writer.write(&self.0)
        }
    }
    impl Pak for Word<2> {
        fn decode_data(reader: &mut data::Reader<'_>) -> Result<Self, data::PakError> {
            reader.read().map(Self)
        }
    }

    #[derive(Pak, PartialEq, Debug)]
    struct Packet<const N: usize>(Word<N>);

    roundtrip(Limited(vec![1u8, 2]));
    roundtrip(Packet(Word::<2>(7)));
}

#[test]
fn recursive_field_bounds() -> ErTest {
    struct Device;
    impl Value for Device {
        type Item = u8;
    }

    #[derive(Pak)]
    struct Node<C: Value> {
        entry: (C::Item, Option<Box<Self>>),
    }
    let node = Node::<Device> { entry: (19, None) };
    let bytes = data::encode(&node).er_test()?;
    assert_eq!(data::decode::<Node<Device>>(&bytes).er_test()?.entry.0, 19);

    Ok(())
}

#[test]
fn same_named_wire_type() -> ErTest {
    mod wire {
        #[derive(pakke::Pak)]
        pub struct Packet<T>(pub T);
    }

    #[derive(Pak)]
    struct Packet<T>(Option<wire::Packet<T>>);

    let bytes = data::encode(&Packet(Some(wire::Packet(5u8)))).er_test()?;
    assert_eq!(
        data::decode::<Packet<u8>>(&bytes).er_test()?.0.er_test()?.0,
        5
    );

    Ok(())
}

#[test]
fn field_type_macro() -> ErTest {
    #[derive(Pak)]
    struct __Ref(u8);

    macro_rules! field_type {
        () => {
            __Ref
        };
    }

    #[derive(Pak)]
    struct Value(field_type!());

    let bytes = data::encode(&Value(__Ref(7))).er_test()?;
    assert_eq!(data::decode::<Value>(&bytes).er_test()?.0.0, 7);

    Ok(())
}

#[test]
fn generic_field_type_macro() -> ErTest {
    macro_rules! field_type {
        ($ty:ty) => { Option<$ty> };
    }

    #[derive(Pak)]
    struct Field<T>(field_type!(T));

    let bytes = data::encode(&Field(Some(7u8))).er_test()?;
    assert_eq!(data::decode::<Field<u8>>(&bytes).er_test()?.0, Some(7));

    Ok(())
}

#[test]
fn recursive_default_argument() -> ErTest {
    struct Marker;
    impl Value for Marker {
        type Item = u8;
    }

    #[derive(Pak)]
    struct Node<M: Value, T = u8> {
        value: T,
        branches: Vec<Node<M>>,
        marker: M::Item,
    }

    let node = Node::<Marker, u16> {
        value: 512,
        branches: vec![Node {
            value: 7,
            branches: Vec::new(),
            marker: 3,
        }],
        marker: 4,
    };
    let bytes = data::encode(&node).er_test()?;
    assert_eq!(
        data::decode::<Node<Marker, u16>>(&bytes)
            .er_test()?
            .branches[0]
            .value,
        7
    );

    Ok(())
}

#[test]
fn self_projection() -> ErTest {
    #[derive(Pak)]
    struct Projected<C: Value>(
        <Self as Value>::Item,
        #[pak(skip)] core::marker::PhantomData<C>,
    );

    impl<C: Value> Value for Projected<C> {
        type Item = C::Item;
    }

    struct Device;
    impl Value for Device {
        type Item = u32;
    }

    let bytes = data::encode(&Projected::<Device>(17, core::marker::PhantomData)).er_test()?;
    assert_eq!(data::decode::<Projected<Device>>(&bytes).er_test()?.0, 17);

    Ok(())
}

#[test]
#[allow(non_upper_case_globals)]
fn constants_in_scope() {
    const tag: u8 = 5;
    const error: u8 = 6;
    const __pakke_sink: u8 = 7;
    const __pakke_source: u8 = 8;
    const __pakke_tag: u8 = 9;
    const __pakke_field_1: u8 = 10;

    #[derive(Pak, Debug, PartialEq)]
    enum Value {
        Sample([u8; 6]),
    }

    roundtrip(Value::Sample([
        tag,
        error,
        __pakke_sink,
        __pakke_source,
        __pakke_tag,
        __pakke_field_1,
    ]));
}

#[test]
#[allow(non_upper_case_globals)]
fn constants_in_type_macro() {
    const __pakke_sink: usize = 1;
    const __pakke_source: usize = 2;

    macro_rules! bytes {
        () => {
            [u8; __pakke_sink + __pakke_source]
        };
    }

    #[derive(Pak, Debug, PartialEq)]
    struct Packet<T>(T)
    where
        T: Into<bytes!()>;

    roundtrip(Packet([4, 5, 6]));
}

#[track_caller]
fn roundtrip<T: Pak + PartialEq + std::fmt::Debug>(value: T) {
    let bytes = data::encode(&value).unwrap();

    assert_eq!(data::decode::<T>(&bytes).unwrap(), value);
}

#[test]
fn values() -> ErTest {
    roundtrip(Nested {
        rows: vec![
            Ok(Row {
                id: 7,
                name: "row".into(),
                bytes: (0..=255).collect(),
            }),
            Err(Choice::Named { value: 19 }),
        ],
        pair: (23, Some("value".into())),
    });

    roundtrip(Choice::Empty);
    roundtrip(Choice::Text("a".into()));
    roundtrip(Choice::Count(u64::MAX));

    roundtrip(Pair(17, "pair".into()));
    roundtrip(Unit);
    roundtrip(Array { values: [1, 2, 3] });

    roundtrip(Tree::Branch(vec![
        Tree::Leaf(7u64),
        Tree::Branch(vec![Tree::Leaf(19)]),
    ]));

    roundtrip(SelfNode {
        value: 7,
        bytes: [1, 2, 3],
        next: Some(Box::new(SelfNode {
            value: 19,
            next: None,
            bytes: [4, 5, 6],
        })),
    });
    let tree = SelfTree::Branch(vec![
        SelfTree::Leaf(7u64),
        SelfTree::Branch(vec![SelfTree::Leaf(19)]),
    ]);
    roundtrip(tree);
    roundtrip(Qualified { value: 23u32 });

    roundtrip(BTreeMap::from([(
        7u64,
        BTreeSet::from(["value".to_owned()]),
    )]));
    roundtrip(VecDeque::from([1u32, 2, 3]));
    roundtrip(HashMap::from([("key".to_owned(), 7u64)]));
    roundtrip(HashSet::from(["key".to_owned()]));
    roundtrip(vec![1u8, 2, 3].into_boxed_slice());

    for count in [0, 1, 7, 8, 9, 32, 4096] {
        roundtrip(
            (0..count)
                .map(|index| index % 3 == 0)
                .collect::<Vec<bool>>(),
        );
    }
    roundtrip([false; 0]);
    roundtrip([true, false, true, false, true, false, true, false, true]);
    roundtrip(VecDeque::from([true, false, true]));
    roundtrip(BTreeSet::from([true, false]));
    roundtrip(HashSet::from([true, false]));
    roundtrip(VecDeque::from([1.25f32, -2.5]));
    roundtrip(vec![0.0f32, -0.0, f32::INFINITY]);
    let values = vec![f64::NAN, -0.0, f64::NEG_INFINITY];
    let decoded: Vec<f64> = data::decode(&data::encode(&values).er_test()?).er_test()?;
    assert_eq!(
        values
            .iter()
            .map(|value| value.to_bits())
            .collect::<Vec<_>>(),
        decoded
            .iter()
            .map(|value| value.to_bits())
            .collect::<Vec<_>>()
    );

    roundtrip((
        i128::MIN,
        u128::MAX,
        'ø',
        -7isize,
        usize::MAX,
        3.25f64,
        true,
    ));
    roundtrip((
        1u8, 2u8, 3u8, 4u8, 5u8, 6u8, 7u8, 8u8, 9u8, 10u8, 11u8, 12u8,
    ));

    let bytes = vec![37u8; 1024 * 1024];

    let encoded = data::encode(&bytes).er_test()?;
    assert!(encoded.len() < bytes.len() + 8);
    assert_eq!(data::decode::<Vec<u8>>(&encoded).er_test()?, bytes);

    Ok(())
}

#[test]
fn tables() {
    #[derive(Pak, Debug, PartialEq)]
    struct Id(u32);

    #[derive(Debug, PartialEq)]
    struct Handwritten(u8);
    impl Encode for Handwritten {
        fn encode_data(&self, writer: &mut data::Writer) -> Result<(), data::PakError> {
            writer.write(&self.0)
        }
    }
    impl Pak for Handwritten {
        fn decode_data(reader: &mut data::Reader<'_>) -> Result<Self, data::PakError> {
            reader.read().map(Self)
        }
    }

    #[derive(Pak, Debug, PartialEq)]
    struct Member {
        id: Id,
        #[pak(max_len = 8)]
        name: String,
        online: bool,
        delta: i64,
        #[pak(skip)]
        cache: u8,
        jump: u64,
        status: Choice,
        friend: Option<Box<Id>>,
        tags: Vec<(u8, String)>,
        position: [f32; 3],
        key: [u8; 32],
        code: Box<[u8; 4]>,
        grid: [[u8; 7]; 9],
        scores: BTreeMap<u8, i16>,
        codec: Handwritten,
        balance: i128,
    }

    let member = |id: u32| Member {
        id: Id(id),
        name: id.to_string(),
        online: id.is_multiple_of(3),
        delta: -i64::from(id),
        cache: 0,
        jump: if id == 7 { u64::MAX } else { 0 },
        status: match id % 4 {
            0 => Choice::Empty,
            1 => Choice::Text("away".into()),
            2 => Choice::Count(id.into()),
            _ => Choice::Named { value: id as u8 },
        },
        friend: id.is_multiple_of(5).then(|| Box::new(Id(id + 1))),
        tags: (0..id % 11).map(|tag| (tag as u8, "tag".into())).collect(),
        position: [id as f32, 0.5, -1.0],
        key: [id as u8; 32],
        code: Box::new([id as u8; 4]),
        grid: [[id as u8; 7]; 9],
        scores: BTreeMap::from([(id as u8, -3)]),
        codec: Handwritten(id as u8),
        balance: -i128::from(id),
    };

    for count in [31, 32, 64, 65, 4097] {
        roundtrip((0..count).map(member).collect::<Vec<_>>());
        roundtrip((0..count).map(member).collect::<VecDeque<_>>());
        roundtrip(
            (0..count)
                .zip((0..).map(member))
                .collect::<BTreeMap<_, _>>(),
        );
        roundtrip((0..count).collect::<HashSet<_>>());
    }

    let members: Vec<_> = (0..32).map(member).collect();
    let text = data::explain(&members).unwrap();
    assert!(!text.contains("\noffset "), "{text}");
}

#[test]
fn number_lists() {
    for count in [16, 64, 129, 200] {
        let mixed = |index: u64| index.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let numbers = |number: fn(u64) -> u64| (0..count).map(number).collect::<Vec<_>>();

        for numbers in [
            numbers(|_| u64::MAX),
            numbers(|index| u64::MAX - index * 37 % 71),
            numbers(|index| index % 3),
            numbers(|index| index % 6),
            numbers(|index| 1000 - index * 5),
            numbers(|index| if index == 5 { 1 << 40 } else { index % 2 }),
            (0..count).map(mixed).collect(),
        ] {
            roundtrip(numbers.iter().map(|&n| n as u8).collect::<Vec<_>>());
            roundtrip(numbers.iter().map(|&n| n as i16).collect::<Vec<_>>());
            roundtrip(numbers.iter().map(|&n| n as i64).collect::<Vec<_>>());
            roundtrip(numbers.iter().map(|&n| [n as u32; 3]).collect::<Vec<_>>());
            roundtrip(numbers.iter().map(|&n| n as f64).collect::<Vec<_>>());
            roundtrip(numbers);
        }
    }
}

#[test]
fn more_memory_than_bytes() -> ErTest {
    #[derive(Pak, Clone, Debug, PartialEq)]
    struct Row {
        on: bool,
        #[pak(skip)]
        cache: [u64; 32],
    }

    let row = Row {
        on: true,
        cache: [0; 32],
    };
    let rows = vec![row; 80_000];
    roundtrip([rows.clone(), rows.clone()]);

    let boxes: Vec<_> = rows.into_iter().map(Box::new).collect();
    let bytes = data::encode(&boxes).er_test()?;
    assert_eq!(data::decode::<Vec<Box<Row>>>(&bytes).er_test()?, boxes);

    let padding = bytes.iter().rev().take_while(|&&byte| byte == 0).count();
    let decoded = data::decode::<Vec<Box<Row>>>(&bytes[..bytes.len() - padding]);
    assert_reason(decoded, "PakReason::TooMuchMemory");

    let strings = data::encode(&vec![String::new(); 300_000]).er_test()?;
    let shared = data::encode(&vec![Rc::<str>::from(""); 300_000]).er_test()?;
    assert!(strings == shared);

    Ok(())
}

#[test]
fn borrowed_alignment() -> ErTest {
    #[derive(Pak, Clone, Copy)]
    #[repr(align(64))]
    struct Line(u8);
    #[derive(Pak, Clone)]
    struct Slot<T>(T, u8);

    let line = Line(1);
    let borrowed = data::encode(&vec![Slot(&line, 2); 100_000]).er_test()?;
    let owned = data::encode(&vec![Slot(line, 2); 100_000]).er_test()?;
    assert!(borrowed == owned);

    Ok(())
}

#[test]
fn float_arrays() -> ErTest {
    let values = [f64::from_bits(0x7ff8_0000_0000_00ab), -0.0];
    let bytes = data::encode(&values).er_test()?;
    assert_eq!(bytes, values.map(f64::to_le_bytes).concat());

    let decoded = data::decode::<[f64; 2]>(&bytes).er_test()?;
    assert_eq!(decoded.map(f64::to_bits), values.map(f64::to_bits));

    Ok(())
}

#[test]
fn enum_values_are_indexes() -> ErTest {
    #[derive(Pak, Debug, PartialEq)]
    #[repr(u8)]
    enum State {
        Ready = 7,
        Closed = 19,
    }

    assert_eq!(data::encode(&State::Closed).er_test()?, [1]);
    assert_eq!(data::decode::<State>(&[0]).er_test()?, State::Ready);

    Ok(())
}

#[test]
fn skipped_fields() -> ErTest {
    use WithCache::{Empty, Named, Tuple};

    let borrowed = BorrowedCache {
        value: 31,
        cache: "local",
    };

    let restored: BorrowedCache<'_> =
        data::decode(&data::encode(&borrowed).er_test()?).er_test()?;
    assert_eq!(restored.value, 31);
    assert!(restored.cache.is_empty());

    let cached = Cached {
        value: 19,
        cache: Cache { hits: 88 },
    };

    let restored = data::decode::<Cached<Cache>>(&data::encode(&cached).er_test()?).er_test()?;
    assert_eq!((restored.value, restored.cache.hits), (19, 0));

    let only = Local {
        _cache: Cache { hits: 55 },
    };

    let bytes = data::encode(&only).er_test()?;
    assert!(bytes.is_empty());

    for value in [
        Named {
            value: 7,
            cache: Cache { hits: 11 },
        },
        Tuple(19, Cache { hits: 22 }),
        Empty,
    ] {
        let bytes = data::encode(&value).er_test()?;
        let restored = data::decode::<WithCache<Cache>>(&bytes).er_test()?;

        match (value, restored) {
            (Named { value, .. }, Named { value: got, cache })
            | (Tuple(value, _), Tuple(got, cache)) => {
                assert_eq!((got, cache.hits), (value, 0));
            }
            (Empty, Empty) => {}
            _ => panic!("decoded the wrong variant"),
        }
    }

    Ok(())
}

#[test]
fn optional_provenance() {
    for provenance in [None, Some("attachment owner".into())] {
        roundtrip(Receipt { id: 7, provenance });
    }
}

#[track_caller]
fn assert_reason<T>(result: Result<T, (data::PakError, String)>, reason: &str) {
    let Err((_, report)) = result else {
        panic!("expected {reason}");
    };

    assert!(report.contains(reason), "{report}");
}

#[test]
fn unsorted_map() {
    let bytes = data::encode(&vec![(3u8, 1u8), (1, 2), (3, 5)]).unwrap();
    let map = data::decode::<BTreeMap<u8, u8>>(&bytes).unwrap();
    assert_eq!(map, BTreeMap::from([(1, 2), (3, 5)]));
}

#[test]
fn nested_budget() {
    struct Envelope;

    impl Encode for Envelope {
        const MEMORY: usize = 16 << 20;

        fn encode_data(&self, _: &mut data::Writer) -> Result<(), data::PakError> {
            Ok(())
        }
    }
    impl Pak for Envelope {
        fn decode_data(_: &mut data::Reader<'_>) -> Result<Self, data::PakError> {
            data::decode::<Box<u8>>(&[1])?;
            Ok(Self)
        }
    }

    assert_reason(data::decode::<Envelope>(&[]), "PakReason::TooMuchMemory");
    data::decode::<Box<u8>>(&[1]).unwrap();
}

#[test]
fn converted_memory() {
    struct Page(Box<[u8; 16384]>);
    impl From<&Page> for [u8; 16384] {
        fn from(page: &Page) -> Self {
            *page.0
        }
    }
    impl From<[u8; 16384]> for Page {
        fn from(bytes: [u8; 16384]) -> Self {
            Self(Box::new(bytes))
        }
    }

    #[derive(Pak)]
    struct Paged {
        #[pak(as = [u8; 16384])]
        page: Page,
    }

    let pages = data::decode::<Vec<Paged>>(&[0xc9, 0xa4, 2, 0]);
    assert_reason(pages.map(|_| ()), "PakReason::TooMuchMemory");
}

#[test]
fn nested_memory() {
    #[derive(Debug, PartialEq)]
    struct Letter(Vec<u8>);

    impl Encode for Letter {
        fn encode_data(&self, writer: &mut data::Writer) -> Result<(), data::PakError> {
            writer.write(&data::encode(&self.0)?)
        }
    }
    impl Pak for Letter {
        fn decode_data(reader: &mut data::Reader<'_>) -> Result<Self, data::PakError> {
            Ok(Self(data::decode(&reader.read::<Vec<u8>>()?)?))
        }
    }

    roundtrip([1, 2, 3, 4, 5].map(|_| Letter(vec![0; 500_000])));
}

#[test]
fn nested_later() {
    #[derive(Debug, PartialEq)]
    struct Later(Vec<u8>);

    impl Encode for Later {
        fn encode_data(&self, writer: &mut data::Writer) -> Result<(), data::PakError> {
            data::encode(&vec![0u8; 20_000_000])?;
            writer.write(&self.0)
        }
    }
    impl Pak for Later {
        fn decode_data(reader: &mut data::Reader<'_>) -> Result<Self, data::PakError> {
            reader.read().map(Self)
        }
    }

    roundtrip(Later(vec![1, 2, 3]));
}

#[test]
fn big_levels() {
    struct Link;
    #[derive(Pak)]
    struct Big([u8; 4096], Link);

    impl Encode for Link {
        fn encode_data(&self, _: &mut data::Writer) -> Result<(), data::PakError> {
            Ok(())
        }
    }
    impl Pak for Link {
        fn decode_data(reader: &mut data::Reader<'_>) -> Result<Self, data::PakError> {
            reader.read::<Big>().map(|big| big.1)
        }
    }

    let decoded = data::decode::<Big>(&[0; 4096 * 40]);
    assert_reason(decoded, "PakReason::TooDeep");
}

#[test]
fn nested_depth() {
    static DEPTH: AtomicUsize = AtomicUsize::new(0);
    struct Envelope;

    impl Encode for Envelope {
        fn encode_data(&self, _: &mut data::Writer) -> Result<(), data::PakError> {
            data::encode(self)?;
            Ok(())
        }
    }
    impl Pak for Envelope {
        fn decode_data(_: &mut data::Reader<'_>) -> Result<Self, data::PakError> {
            DEPTH.fetch_add(1, Ordering::Relaxed);
            data::decode::<Self>(&[])?;
            Ok(Self)
        }
    }

    assert_reason(data::decode::<Envelope>(&[]), "PakReason::TooDeep");
    assert_eq!(DEPTH.load(Ordering::Relaxed), 128);
    assert_reason(data::encode(&Envelope), "PakReason::TooDeep");
}

#[test]
#[cfg_attr(target_family = "wasm", ignore = "it starts a thread")]
fn big_boxes() {
    #[derive(Pak)]
    #[allow(dead_code, clippy::large_enum_variant)]
    enum Pixels<const N: usize> {
        Empty,
        Full([u8; N]),
    }

    #[derive(Pak)]
    struct Layer<const N: usize> {
        _pixels: Pixels<N>,
        _next: Option<Box<Layer<N>>>,
    }

    let bytes = [[0, 1].repeat(62), vec![0, 0]].concat();
    assert_reason(data::decode::<Layer<4000>>(&bytes), "PakReason::TooDeep");

    // Debug builds need more than a test thread for one this big.
    let thread = std::thread::Builder::new().stack_size(8 << 20);
    let decode = move || {
        let decoded = data::decode::<Layer<{ 64 << 10 }>>(&bytes);
        assert_reason(decoded, "PakReason::TooDeep");
    };
    thread.spawn(decode).unwrap().join().unwrap();
}

#[test]
fn too_deep() {
    let mut node = Node { next: None };
    for _ in 0..140 {
        node = Node {
            next: Some(Box::new(node)),
        };
    }
    assert_reason(data::encode(&node), "PakReason::TooDeep");

    let bytes = [[1; 140].as_slice(), &[0]].concat();
    assert_reason(data::decode::<Node>(&bytes), "PakReason::TooDeep");
}

// An overflow kills the whole test run.
#[test]
fn deep_enums() -> ErTest {
    #[derive(Pak, Clone)]
    enum One<T> {
        One(T),
    }
    type Four<T> = One<One<One<One<T>>>>;
    #[derive(Pak, Clone)]
    struct Link(Four<Four<Option<Box<Link>>>>);

    let link = |next| {
        let four = One::One(One::One(One::One(One::One(next))));
        Link(One::One(One::One(One::One(One::One(four)))))
    };
    let mut links = vec![link(None); 32];
    let mut bytes = Vec::new();
    while let Ok(deeper) = data::encode(&links) {
        bytes = deeper;
        links[0] = link(Some(Box::new(links[0].clone())));
    }
    data::decode::<Vec<Link>>(&bytes).er_test()?;

    Ok(())
}

#[test]
fn empty_values() {
    for count in [0, 1, 8, 1000] {
        roundtrip(vec![(); count]);
        roundtrip((0..count).map(|_| (Unit, ((), Unit))).collect::<Vec<_>>());
    }
    roundtrip(vec![Ok::<[(); 349], ()>([(); 349]); 9]);

    let many = [0xff, 0xff, 0xff, 0xff, 0x0f];
    assert_reason(data::decode::<Vec<()>>(&many), "PakReason::TooMuchMemory");

    let arrays = data::decode::<Vec<[(); 10_000]>>(&[0x81, 0x40]);
    assert_reason(arrays, "PakReason::TooMuchMemory");
}

#[test]
fn garbage() {
    assert_reason(data::decode::<bool>(&[7]), "got: Some(7)");
    assert_reason(data::decode::<char>(&[255]), "PakReason::Truncated");
    assert_reason(data::decode::<String>(&[1, 255]), "UTF8");
    assert_reason(data::decode::<Choice>(&[255]), "got: Some(255)");
    assert_reason(data::decode::<[bool; 1]>(&[2]), "unused bits");

    // 8 numbers and no column has a header like that.
    assert_reason(data::decode::<Vec<u32>>(&[17, 255]), "got: Some(255)");
    assert_reason(data::decode::<Vec<String>>(&[17]), "PakReason::Truncated");
}

#[derive(Debug, PartialEq, Eq, Pak)]
enum WireError {
    Static(std::borrow::Cow<'static, str>),
    Bytes(std::borrow::Cow<'static, [u8]>),
    Label(Box<str>),
}

#[test]
fn cow_and_boxed_str() {
    use std::borrow::Cow;

    roundtrip(Cow::Borrowed(&[10_u32, 20][..]));
    roundtrip(WireError::Static(Cow::Borrowed("invalid tag")));
    roundtrip(WireError::Static(Cow::Owned(String::from("bad file"))));
    roundtrip(WireError::Bytes(Cow::Borrowed(&[9_u8, 8, 7][..])));
    roundtrip(WireError::Label(Box::from("seal")));
}

#[test]
fn peer() {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
    use std::sync::Arc;

    let v4 = Ipv4Addr::LOCALHOST;
    let v6 = Ipv6Addr::LOCALHOST;

    roundtrip((
        Arc::new((v4, v6)),
        Arc::<str>::from("peer"),
        Arc::<[IpAddr]>::from([IpAddr::V4(v4), IpAddr::V6(v6)]),
        #[cfg(feature = "arrayvec")]
        ArrayVec::from([80u16, 443]),
        #[cfg(feature = "arrayvec")]
        ArrayString::<8>::from("ø").unwrap(),
        #[cfg(feature = "uuid")]
        uuid::Uuid::from_u128(123),
    ));
}

#[test]
#[cfg_attr(target_family = "wasm", ignore = "its time starts in 1970")]
fn snapshot() {
    #[cfg(feature = "jiff")]
    use jiff::{
        SignedDuration, Timestamp,
        civil::{Date, DateTime, Time},
    };
    use std::{
        cmp::{Ordering, Reverse},
        marker::PhantomData,
        net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6},
        num::{NonZeroU16, Wrapping},
        ops::{Range, RangeInclusive},
        path::{Path, PathBuf},
        rc::Rc,
        time::{Duration, SystemTime, UNIX_EPOCH},
    };

    #[derive(Pak, Clone, Debug, PartialEq)]
    struct Snapshot {
        elapsed: Duration,
        created: SystemTime,
        folder: PathBuf,
        file: Box<Path>,
        id: Rc<NonZeroU16>,
        name: Rc<str>,
        bytes: Rc<[u8]>,
        peer: SocketAddr,
        local: SocketAddrV4,
        remote: SocketAddrV6,
        rows: Range<usize>,
        pages: RangeInclusive<u32>,
        marker: PhantomData<str>,
        count: Wrapping<u64>,
        order: Reverse<Ordering>,
        #[cfg(feature = "jiff")]
        stamp: Timestamp,
        #[cfg(feature = "jiff")]
        delta: SignedDuration,
        #[cfg(feature = "jiff")]
        date: Date,
        #[cfg(feature = "jiff")]
        time: Time,
        #[cfg(feature = "jiff")]
        updated: DateTime,
    }

    let remote = SocketAddrV6::new(Ipv6Addr::LOCALHOST, 443, 7, 42);
    let snapshot = Snapshot {
        elapsed: Duration::MAX,
        created: UNIX_EPOCH - Duration::new(1, 200),
        folder: r"C:\løb".into(),
        file: Path::new("log").into(),
        id: Rc::new(NonZeroU16::MAX),
        name: "Liv".into(),
        bytes: [1, 2, 3].into(),
        peer: remote.into(),
        local: SocketAddrV4::new(Ipv4Addr::LOCALHOST, 80),
        remote,
        rows: 1..5,
        pages: 2..=4,
        marker: PhantomData,
        count: Wrapping(u64::MAX),
        order: Reverse(Ordering::Greater),
        #[cfg(feature = "jiff")]
        stamp: Timestamp::MIN,
        #[cfg(feature = "jiff")]
        delta: SignedDuration::new(0, -42),
        #[cfg(feature = "jiff")]
        date: Date::MIN,
        #[cfg(feature = "jiff")]
        time: Time::MAX,
        #[cfg(feature = "jiff")]
        updated: DateTime::MAX,
    };

    roundtrip(snapshot.clone());
    roundtrip(vec![snapshot; 16]);
}

#[test]
fn bad_path_and_nanos() {
    #[cfg(any(unix, windows))]
    {
        use std::{ffi::OsString, path::PathBuf};

        #[derive(Pak)]
        struct File {
            filename: PathBuf,
        }

        #[cfg(unix)]
        let name = {
            use std::os::unix::ffi::OsStringExt;
            OsString::from_vec(vec![0xff])
        };
        #[cfg(windows)]
        let name = {
            use std::os::windows::ffi::OsStringExt;
            OsString::from_wide(&[0xd800])
        };

        let file = File {
            filename: name.into(),
        };
        assert_reason(data::encode(&file), "filename");
    }

    let bytes = data::encode(&(u64::MAX, 1_000_000_000u32)).unwrap();
    assert_reason(data::decode::<std::time::Duration>(&bytes), "nanoseconds");
}

#[cfg(feature = "arrayvec")]
#[test]
fn arrayvec_as_list() {
    roundtrip(ArrayVec::from([true, false]));
    roundtrip(ArrayVec::from([7u16; 5000]));
    assert_eq!(
        data::encode(&ArrayVec::from([7u16; 5000])).unwrap(),
        data::encode(&vec![7u16; 5000]).unwrap()
    );
    roundtrip((vec![(); 2_000_000], ArrayVec::from([1u8; 9])));
}

#[cfg(feature = "arrayvec")]
#[test]
fn arrayvec_capacity() {
    let bytes = data::encode(&ArrayVec::from([1u8, 2])).unwrap();
    let decoded = data::decode::<ArrayVec<u8, 1>>(&bytes);

    assert_reason(decoded, "PakReason::MaxLen");
}

#[cfg(feature = "zeroize")]
#[test]
fn secret() {
    #[derive(Pak, Debug, PartialEq)]
    struct Login {
        #[pak(secret)]
        key: String,
    }

    let login = Login {
        key: "hunter2".into(),
    };
    let text = data::explain(&login).unwrap();
    assert!(!text.contains("hunter2"), "{text}");

    #[derive(Pak)]
    enum ToServer {
        Chat(String),
        Login(Login),
    }

    let mut bytes = data::encode(&ToServer::Login(login)).unwrap();
    bytes[0] = 0;
    let text = data::explain_bytes::<ToServer>(&bytes);
    assert!(!text.contains("hunter2"), "{text}");
}

#[cfg(feature = "zeroize")]
#[cfg_attr(target_family = "wasm", ignore = "it has no files")]
#[test]
fn broken_secret() {
    #[derive(zeroize::Zeroize)]
    struct Key(String);
    impl Encode for Key {
        fn encode_data(&self, writer: &mut data::Writer) -> Result<(), data::PakError> {
            writer.write(&self.0)
        }
    }
    impl Pak for Key {
        fn decode_data(_: &mut data::Reader<'_>) -> Result<Self, data::PakError> {
            Err(data::PakError::new("no key fits"))
        }
    }

    #[derive(Pak)]
    struct Login {
        id: u8,
        #[pak(secret)]
        key: Key,
    }

    let logins: Vec<_> = (0..40)
        .map(|id| Login {
            id,
            key: Key("hunter2".into()),
        })
        .collect();
    let file = std::env::temp_dir().join(format!("pakke-secret-{}", std::process::id()));
    // It wrote a new file, so it always panics.
    let _ = std::panic::catch_unwind(|| data::assert_bytes(&file, &logins));

    let text = std::fs::read_to_string(&file).unwrap();
    let _ = std::fs::remove_file(&file);
    assert!(!text.contains("68 75 6e 74"), "{text}");
}

// Nobody tells a `[Key; 2]` that its `Key` has a `Zeroize`, so the derive has to.
#[cfg(feature = "zeroize")]
#[test]
fn half_read_secret() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static WIPED: AtomicUsize = AtomicUsize::new(0);

    struct Key(u8);
    impl zeroize::Zeroize for Key {
        fn zeroize(&mut self) {
            WIPED.fetch_add(1, Ordering::Relaxed);
        }
    }
    impl Encode for Key {
        fn encode_data(&self, writer: &mut data::Writer) -> Result<(), data::PakError> {
            writer.write(&self.0)
        }
    }
    impl Pak for Key {
        fn decode_data(reader: &mut data::Reader<'_>) -> Result<Self, data::PakError> {
            match reader.read()? {
                0 => Err(data::PakError::new("no key fits")),
                key => Ok(Self(key)),
            }
        }
    }

    #[derive(Pak)]
    struct Login {
        #[pak(secret)]
        keys: [(Key, Key); 2],
    }

    let bytes = data::encode(&Login {
        keys: [(Key(1), Key(2)), (Key(3), Key(0))],
    });
    assert!(data::decode::<Login>(&bytes.unwrap()).is_err());
    assert_eq!(WIPED.load(Ordering::Relaxed), 3);
}

#[cfg(feature = "zeroize")]
#[test]
fn secret_type_and_field() -> ErTest {
    #[derive(Pak, Debug, PartialEq)]
    #[pak(secret)]
    struct Key([u8; 4]);

    #[derive(Pak, Debug, PartialEq)]
    struct Login {
        #[pak(secret)]
        key: Key,
    }

    let login = Login { key: Key([7; 4]) };
    assert_eq!(
        data::encode(&login).er_test()?,
        data::encode(&login.key).er_test()?
    );
    roundtrip(login);

    Ok(())
}

#[test]
fn max_len() -> ErTest {
    #[derive(Pak)]
    struct Loose {
        bytes: Vec<u8>,
    }
    #[derive(Pak)]
    struct Capped {
        #[pak(max_len = 4)]
        bytes: Vec<u8>,
    }

    let long = data::encode(&Loose { bytes: vec![0; 5] }).er_test()?;

    assert_reason(data::decode::<Capped>(&long), "PakReason::MaxLen");
    assert_reason(
        data::encode(&Capped { bytes: vec![0; 5] }),
        "PakReason::MaxLen",
    );

    Ok(())
}

#[test]
fn wire_shape_limit() {
    #[derive(Pak)]
    struct Packet<const LIMIT: usize> {
        #[pak(max_len = LIMIT)]
        bytes: Vec<u8>,
    }
    mod literal {
        #[derive(pakke::Pak)]
        pub struct Packet {
            #[pak(max_len = 1_024)]
            pub bytes: Vec<u8>,
        }
    }

    assert_eq!(
        data::shape::<Packet<1024>>(),
        data::shape::<literal::Packet>()
    );
    assert_ne!(data::shape::<Packet<1024>>(), data::shape::<Packet<4096>>());
}

#[test]
fn handwritten_codec_report() -> ErTest {
    #[derive(Er)]
    struct SlotError(u32);

    struct Slot;

    impl Encode for Slot {
        fn encode_data(&self, _: &mut data::Writer) -> Result<(), data::PakError> {
            Err((SlotError(4), "device refused the slot".into()).into())
        }
    }
    impl Pak for Slot {
        fn decode_data(_: &mut data::Reader<'_>) -> Result<Self, data::PakError> {
            Err((SlotError(4), "device refused the slot".into()).into())
        }
    }

    #[derive(Pak)]
    struct Page {
        slot: Slot,
    }

    let encoded = er_assert_err!(data::encode(&Page { slot: Slot }));
    let decoded = er_assert_err!(data::decode::<Page>(&[]));

    for (error, report) in [encoded, decoded] {
        assert!(matches!(
            er_new!(error).er_find::<SlotError>(),
            Some(SlotError(4))
        ));
        assert_eq!(report.matches("device refused the slot").count(), 1);
    }

    Ok(())
}

#[test]
fn shadowed_usize_alias() {
    #[allow(non_camel_case_types, dead_code)]
    type usize = u32;

    #[derive(Debug, PartialEq, Eq, Pak)]
    struct Item {
        value: u8,
    }

    roundtrip(Item { value: 7 });
}

#[test]
fn shadowed_stringify_macro() {
    #[derive(Pak)]
    enum Shadowed {
        First { value: u8 },
    }

    mod shadowed {
        use pakke::Pak;

        #[allow(unused_macros)]
        macro_rules! stringify {
            ($($tokens:tt)*) => {
                "wrong"
            };
        }

        #[derive(Pak)]
        pub enum Shadowed {
            First { value: u8 },
        }
    }

    assert_eq!(
        data::shape::<Shadowed>(),
        data::shape::<shadowed::Shadowed>()
    );
}
