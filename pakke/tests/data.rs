#![cfg(all(feature = "macros", feature = "std"))]
#[cfg(feature = "arrayvec")]
use arrayvec::{ArrayString, ArrayVec};
use er::*;
use pakke::{self as data, Pak};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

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
    impl Pak for Word<2> {
        fn encode_data(&self, writer: &mut data::Writer) -> Result<(), data::PakError> {
            writer.write(&self.0)
        }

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
    const __pakke_serializer: u8 = 7;
    const __pakke_deserializer: u8 = 8;
    const __pakke_writer: u8 = 9;
    const __pakke_field_1: u8 = 10;

    #[derive(Pak, Debug, PartialEq)]
    enum Value {
        Sample([u8; 6]),
    }

    roundtrip(Value::Sample([
        tag,
        error,
        __pakke_serializer,
        __pakke_deserializer,
        __pakke_writer,
        __pakke_field_1,
    ]));
}

#[test]
#[allow(non_upper_case_globals)]
fn constants_in_type_macro() {
    const __pakke_serializer: usize = 1;
    const __pakke_deserializer: usize = 2;

    macro_rules! bytes {
        () => {
            [u8; __pakke_serializer + __pakke_deserializer]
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
fn columns() {
    #[derive(Pak, Debug, PartialEq)]
    struct Id(u32);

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
    }

    for count in [15, 16, 17, 1000] {
        let member = |id| Member {
            id: Id(id),
            name: id.to_string(),
            online: id % 3 == 0,
            delta: -i64::from(id),
            cache: 0,
            jump: if id == 7 { u64::MAX } else { 0 },
        };

        roundtrip((0..count).map(member).collect::<Vec<_>>());
        roundtrip((0..count).map(member).collect::<VecDeque<_>>());
    }
}

#[test]
fn large_rows_in_several_lists() {
    #[derive(Pak, Debug, PartialEq)]
    struct Row {
        on: bool,
        #[pak(skip)]
        cache: [u64; 16],
    }

    let list = || {
        (0..60_000)
            .map(|_| Row {
                on: true,
                cache: [0; 16],
            })
            .collect::<Vec<_>>()
    };

    roundtrip([list(), list(), list(), list()]);
}

#[test]
fn float_arrays() -> ErTest {
    let values = [f64::from_bits(0x7ff8_0000_0000_00ab), -0.0];
    let bytes = data::encode(&values).er_test()?;
    assert_eq!(bytes, values.map(f64::to_le_bytes).concat());

    let decoded = data::decode::<[f64; 2]>(&bytes).er_test()?;
    assert_eq!(decoded.map(f64::to_bits), values.map(f64::to_bits));

    struct Partial(u8);
    impl Pak for Partial {
        fn encode_data(&self, _: &mut data::Writer) -> Result<(), data::PakError> {
            Ok(())
        }

        fn decode_data(reader: &mut data::Reader<'_>) -> Result<Self, data::PakError> {
            assert!(reader.read::<[f32; 2]>().is_err());
            reader.byte().map(Self)
        }
    }

    assert_eq!(data::decode::<Partial>(&[0, 0, 0, 0, 85]).er_test()?.0, 85);
    Ok(())
}

#[test]
fn representation() -> ErTest {
    use WithCache::{Empty, Named, Tuple};

    #[derive(Pak, Debug, PartialEq)]
    #[repr(u8)]
    enum State {
        Ready = 7,
        Closed = 19,
    }

    assert_eq!(data::encode(&State::Closed).er_test()?, [1]);
    assert_eq!(data::decode::<State>(&[0]).er_test()?, State::Ready);

    for byte in 0..=u8::MAX {
        let bits: [bool; 8] = std::array::from_fn(|bit| byte & (1 << bit) != 0);
        assert_eq!(data::decode::<Vec<bool>>(&[2, byte, 1]).er_test()?, bits);
    }

    let signed = vec![-128i8, -1, 0, 127];
    let encoded = [4, 128, 255, 0, 127];
    assert_eq!(data::encode(&signed).er_test()?, encoded);
    assert_eq!(data::decode::<Vec<i8>>(&encoded).er_test()?, signed);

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
fn nested_budget() {
    struct Envelope;

    impl Pak for Envelope {
        const MEMORY: usize = 8 << 20;

        fn encode_data(&self, _: &mut data::Writer) -> Result<(), data::PakError> {
            Ok(())
        }

        fn decode_data(_: &mut data::Reader<'_>) -> Result<Self, data::PakError> {
            data::decode::<u8>(&[1])?;
            Ok(Self)
        }
    }

    assert_reason(data::decode::<Envelope>(&[]), "PakReason::TooMuchMemory");
    data::decode::<u8>(&[1]).unwrap();
}

#[test]
fn big_boxes() {
    #[derive(Pak)]
    #[allow(dead_code, clippy::large_enum_variant)]
    enum Pixels {
        Empty,
        Full([u8; 64 << 10]),
    }

    #[derive(Pak)]
    struct Layer {
        _pixels: Pixels,
        _next: Option<Box<Layer>>,
    }

    // Debug builds keep a lot more copies on the stack.
    let thread = std::thread::Builder::new().stack_size(8 << 20);
    let decode = || {
        let bytes = [[0, 1].repeat(62), vec![0, 0]].concat();
        assert_reason(data::decode::<Layer>(&bytes), "PakReason::TooDeep");
    };
    thread.spawn(decode).unwrap().join().unwrap();
}

#[test]
fn skipped_enum_memory() {
    #[derive(Pak)]
    enum Cached<T> {
        Empty,
        Value {
            #[pak(skip)]
            _cache: T,
        },
    }

    type Row = Cached<[u64; 32]>;

    let count = 40_000;
    let bytes = data::encode(&vec![0_u8; count]).unwrap();

    let rows = data::decode::<Vec<Row>>(&bytes).unwrap();
    let encoded = data::encode(&rows);
    #[cfg(target_pointer_width = "64")]
    assert_eq!(encoded.unwrap(), bytes);
    #[cfg(target_pointer_width = "32")]
    assert_reason(encoded, "PakReason::TooMuchMemory");
    drop(rows);

    assert_eq!(data::decode::<Vec<Box<Row>>>(&bytes).unwrap().len(), count);
}

#[test]
fn bounds() -> ErTest {
    let mut node = Node { next: None };
    for _ in 0..140 {
        node = Node {
            next: Some(Box::new(node)),
        };
    }

    let bytes = [[1; 140].as_slice(), &[0]].concat();
    assert_reason(data::encode(&node), "PakReason::TooDeep");
    assert_reason(data::decode::<Node>(&bytes), "PakReason::TooDeep");

    for count in [0, 1, 100, 500] {
        roundtrip(vec![(); count]);
    }
    for count in [0, 1, 20, 50] {
        let values = (0..count).map(|_| (Unit, ((), Unit))).collect::<Vec<_>>();
        roundtrip(values);
    }

    roundtrip(vec![Ok::<[(); 349], ()>([(); 349]); 2]);

    #[derive(Pak)]
    struct Pointers(Box<()>, Vec<String>);

    assert_eq!(<Box<()>>::MEMORY, 8);
    assert_eq!(Pointers::MEMORY, 32);

    let rows = (0..40_000)
        .map(|_| {
            Box::new(Local {
                _cache: [0_u64; 32],
            })
        })
        .collect::<Vec<_>>();
    assert_reason(
        data::encode(&(vec![7u8; 1024], rows)),
        "PakReason::TooMuchMemory",
    );

    let bytes = [0xe8, 0x07];

    let values = vec![(); 1_000];
    assert_reason(data::decode::<Vec<()>>(&bytes), "PakReason::TooManyValues");
    assert_reason(data::encode(&values), "PakReason::TooManyValues");

    let values = (0..1_000).map(|_| (Unit, ((), Unit))).collect::<Vec<_>>();
    assert_reason(
        data::decode::<Vec<(Unit, ((), Unit))>>(&bytes),
        "PakReason::TooManyValues",
    );
    assert_reason(data::encode(&values), "PakReason::TooManyValues");
    assert_reason(
        data::encode(&vec![(); usize::MAX]),
        "PakReason::TooManyValues",
    );

    let encoded_count = [0xff, 0xff, 0xff, 0xff, 0x0f];
    assert_reason(
        data::decode::<Vec<()>>(&encoded_count),
        "PakReason::TooManyValues",
    );
    assert_reason(
        data::decode::<Vec<String>>(&encoded_count),
        "PakReason::Truncated",
    );
    assert_reason(data::decode::<bool>(&[7]), "PakReason::InvalidBool(7)");
    assert_reason(data::decode::<char>(&[255]), "PakReason::Truncated");
    let (error, _) = er_assert_err!(data::decode::<String>(&[1, 255]));
    assert!(er_new!(error).er_contains::<std::str::Utf8Error>());

    assert_reason(data::decode::<Choice>(&[255]), "PakReason::Truncated");
    assert_reason(
        data::decode::<Vec<bool>>(&encoded_count),
        "PakReason::Truncated",
    );
    assert_reason(
        data::decode::<Vec<bool>>(&[1, 0]),
        "PakReason::MissingEndBit",
    );
    assert_reason(data::decode::<[bool; 1]>(&[2]), "PakReason::NonzeroPadding");
    assert_reason(
        data::decode::<Vec<f64>>(&[1, 0]),
        "PakReason::IncompleteFixed",
    );

    Ok(())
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
fn arrayvec_capacity() {
    let bytes = data::encode(&ArrayVec::from([1u8, 2])).unwrap();
    let decoded = data::decode::<ArrayVec<u8, 1>>(&bytes);

    assert_reason(decoded, "PakReason::MaxLen");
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

    impl Pak for Slot {
        fn encode_data(&self, _: &mut data::Writer) -> Result<(), data::PakError> {
            Err((SlotError(4), "device refused the slot".into()).into())
        }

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
