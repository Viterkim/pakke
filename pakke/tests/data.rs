#![cfg(all(feature = "macros", feature = "std"))]
#[cfg(feature = "arrayvec")]
use arrayvec::{ArrayString, ArrayVec};
use er::*;
use pakke::{self as data, Encode, Pak, PakBytes, PakChangeKind, PakFixed};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::num::{NonZeroU8, NonZeroU32, TryFromIntError};
use std::rc::Rc;
use std::sync::Arc;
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

#[derive(Pak, Clone, Debug, PartialEq)]
enum Choice {
    Empty,
    Text(String),
    Count(u64),
    Named { value: u8 },
}

#[derive(Pak, Debug, PartialEq)]
struct Pair(u64, String);

#[derive(Pak, Debug, PartialEq)]
struct Array<const N: usize> {
    values: [u64; N],
}

#[derive(Pak, Debug, PartialEq)]
enum Tree<r#T> {
    Leaf(r#T),
    Branch(Vec<Tree<r#T>>),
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
            #[pak(secret)]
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
        type Error = TryFromIntError;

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
    assert!(er_new!(error).er_contains::<TryFromIntError>());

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
    let saves = vec![save; 40];
    let bytes = data::encode(&(&saves[..1], &saves)).er_test()?;
    let shape = data::shape::<(Vec<old::Save>, Vec<old::Save>)>();
    let old = data::old_shape::<(Vec<Save>, Vec<Save>)>("main.saves", &shape).er_test()?;
    let ((one, all), changes) = old.decode(&bytes).er_test()?;

    let new = Save {
        names: vec!["hej".into()],
        volume: 80,
        level: Some(300),
    };
    assert_eq!(one, [new]);
    assert!(all.iter().all(|save| *save == one[0]));

    let removed: Vec<_> = changes
        .iter()
        .filter(|change| change.kind == PakChangeKind::Unknown)
        .map(|change| change.path.to_string())
        .collect();
    assert_eq!(removed, ["main.saves.0.theme", "main.saves.1.theme"]);

    let names = data::shape_names::<(Vec<old::Save>, Vec<old::Save>)>();
    let path = &changes[0].path;
    assert!(names.iter().any(|name| name.steps == path.steps));
    Ok(())
}

#[test]
fn typed_id() {
    struct Channel;
    struct Server;

    #[derive(Pak)]
    struct Id<T> {
        value: u64,
        #[pak(skip)]
        of: std::marker::PhantomData<T>,
    }

    let other = data::old_shape::<Id<Server>>("rows", &data::shape::<Id<Channel>>());
    assert!(other.is_err());
}

#[test]
fn renames() -> ErTest {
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
    let shape = data::shape::<old::Save>();
    let old = data::old_shape::<Save>("rows", &shape).er_test()?;
    let (save, changes) = old.decode(&bytes).er_test()?;

    let expected = Save {
        speed: Speed(30),
        loudness: 80,
        theme: Theme::Pink,
    };
    assert_eq!(save, expected);
    assert!(changes.is_empty());

    Ok(())
}

#[test]
fn current_rows() -> ErTest {
    mod old {
        #[derive(super::Pak)]
        pub struct Note<const MAX: usize> {
            #[pak(max_len = MAX)]
            pub title: String,
            pub seen: Vec<bool>,
        }
    }

    #[derive(Pak)]
    #[pak(as = bool)]
    struct Seen(bool);
    impl From<&Seen> for bool {
        fn from(seen: &Seen) -> Self {
            seen.0
        }
    }
    impl From<bool> for Seen {
        fn from(seen: bool) -> Self {
            Self(seen)
        }
    }

    #[derive(Pak)]
    struct Note {
        #[pak(was = "title", max_len = 50)]
        name: String,
        seen: Vec<bool>,
    }

    #[derive(Pak)]
    #[pak(was = "Note")]
    struct Converted {
        #[pak(max_len = 50)]
        title: String,
        seen: Vec<Seen>,
    }

    let shape = data::shape::<old::Note<40>>();
    assert!(
        data::old_shape::<Note>("rows", &shape)
            .er_test()?
            .is_current()
    );
    assert!(
        !data::old_shape::<Converted>("rows", &shape)
            .er_test()?
            .is_current()
    );

    let longer = data::shape::<old::Note<60>>();
    assert!(
        !data::old_shape::<Note>("rows", &longer)
            .er_test()?
            .is_current()
    );

    Ok(())
}

#[test]
fn nonzero_to_u8() -> ErTest {
    let row = [NonZeroU8::MAX; 3];
    let shape = data::shape::<Vec<[NonZeroU8; 3]>>();
    let bytes = data::encode(&vec![row; 32]).er_test()?;

    let old = data::old_shape::<Vec<[u8; 3]>>("rows", &shape).er_test()?;
    let (rows, _) = old.decode(&bytes).er_test()?;
    assert_eq!(rows, [[255; 3]; 32]);

    Ok(())
}

#[test]
fn deque_in_two_halves() -> ErTest {
    let mut rows = VecDeque::from(vec![(1u8, vec![85u8; 2000]); 40]);
    let bytes = data::encode(&rows).er_test()?;

    rows.truncate(20);
    for _ in 0..20 {
        rows.push_front((1, vec![85; 2000]));
    }
    assert!(!rows.as_slices().1.is_empty());
    assert_eq!(data::encode(&rows).er_test()?, bytes);

    Ok(())
}

#[test]
fn nested_type_name() {
    #[derive(Pak)]
    struct Kmh(f32);

    #[derive(Pak)]
    struct Mph(f32);

    let read = data::old_shape::<[Mph; 1]>("rows", &data::shape::<[Kmh; 1]>());
    assert!(read.is_err());
}

#[test]
fn tuple_names() -> ErTest {
    #[derive(Pak)]
    struct Point {
        #[pak(was = "1")]
        y: u8,
        #[pak(was = "0")]
        x: u8,
    }

    let file = data::save(&vec![(3u8, 7u8); 40]).er_test()?;
    let (points, _) = data::load::<Vec<Point>>(&file).er_test()?;
    assert_eq!((points[0].x, points[0].y), (3, 7));

    Ok(())
}

#[test]
fn shorter_tuple() {
    mod old {
        #[derive(super::Pak)]
        pub struct Stats(pub u8, pub u8, pub u8);
    }

    #[derive(Pak)]
    struct Stats(u8, u8);

    let read = data::old_shape::<Stats>("rows", &data::shape::<old::Stats>());
    assert!(read.is_err());
}

#[test]
fn removed_handwritten_field() -> ErTest {
    macro_rules! id {
        ($module:ident: $ty:ty) => {
            mod $module {
                use pakke::{Encode, Pak, PakError, Reader, Writer};

                pub struct Id(pub $ty);
                impl Encode for Id {
                    type Bytes = Vec<u8>;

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

    let old = data::old_shape::<Vec<New>>("rows", &data::shape::<Vec<Old>>()).er_test()?;
    for count in [1, 40] {
        let rows = (0..count).map(|_| Old {
            user: user::Id((3, 3)),
            name: "ab".into(),
            host: host::Id(7),
        });
        let bytes = data::encode(&rows.collect::<Vec<_>>()).er_test()?;

        let (rows, _) = old.decode(&bytes).er_test()?;
        assert!(rows.iter().all(|row| row.name == "ab" && row.host.0 == 7));
    }

    Ok(())
}

#[test]
fn convert_enum_rows() -> ErTest {
    mod old {
        #[derive(super::Pak)]
        pub enum Row {
            Fax(u8),
            Chat { text: String, seen: Vec<u64> },
        }
    }

    #[derive(Pak)]
    enum Row {
        Chat {
            text: String,
            seen: Vec<u64>,
            #[pak(default)]
            pinned: bool,
        },
    }

    let shape = data::shape::<old::Row>();
    assert_reason(data::old_shape::<Row>(&shape, "rows"), "swap them");
    let old = data::old_shape::<Row>("rows", &shape).er_test()?;
    let fax = data::encode(&old::Row::Fax(3)).er_test()?;
    assert_eq!(old.variant(&fax), Some("Fax"));

    for count in [2, 40] {
        let (text, seen) = (String::from("hej"), vec![7; count]);
        let row = old::Row::Chat {
            text: text.clone(),
            seen: seen.clone(),
        };
        let expected = Row::Chat {
            text,
            seen,
            pinned: false,
        };

        let bytes = data::encode(&row).er_test()?;
        let (converted, _) = old.convert(&bytes).er_test()?;
        assert_eq!(converted, data::encode(&expected).er_test()?);
    }

    Ok(())
}

#[test]
fn wrong_file() -> ErTest {
    #[derive(Pak)]
    struct Save {
        name: String,
    }

    #[derive(Pak)]
    struct Settings {
        name: String,
    }

    #[derive(Pak)]
    #[pak(was = "Save")]
    struct Game {
        name: String,
    }

    mod other {
        #[derive(super::Pak)]
        pub struct Save {
            #[pak(default)]
            pub ids: Vec<u64>,
        }
    }

    let save = Save { name: "hej".into() };
    let file = data::save(&save).er_test()?;
    assert!(data::load::<Game>(&file).is_ok());

    assert_reason(data::load::<Settings>(&file), "PakReason::OtherType");
    assert_reason(data::load::<Vec<Save>>(&file), "PakReason::OtherType");
    assert_reason(data::load::<other::Save>(&file), "PakReason::OtherType");

    Ok(())
}

#[test]
fn invalid_file() -> ErTest {
    let file = data::save(&42u8).er_test()?;
    let cut = &file[..file.len() - 1];
    assert_reason(data::load::<u8>(cut), "PakReason::CutOff");
    assert_reason(data::load::<u8>(br#"{ "a": 1 }"#), "PakReason::NotSaved");
    assert_reason(data::load::<u8>(b""), "PakReason::Empty");

    Ok(())
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn files() -> ErTest {
    #[derive(Pak, Debug, PartialEq)]
    #[pak(was = "Long", max_len = 100)]
    struct Save {
        bytes: Vec<u8>,
    }

    #[derive(Pak)]
    struct Long {
        bytes: Vec<u8>,
    }

    let folder = std::env::temp_dir().join(format!("pakke-files-{}", std::process::id()));
    let path = folder.join("new/bingo.save");
    assert_reason(data::load_file::<Save>(&path), "PakReason::NoFile");

    for count in [3, 50] {
        let save = Save {
            bytes: (0..count).collect(),
        };
        data::save_file(&path, &save).er_test()?;
        assert_eq!(data::load_file::<Save>(&path).er_test()?.0, save);
    }

    let stale = path.with_file_name(".bingo.save.pakke-1-1");
    let file = std::fs::File::create(&stale).er_test()?;
    file.set_modified(std::time::UNIX_EPOCH).er_test()?;

    let bytes = (0..=255).collect();
    data::save_file(&path, &Long { bytes }).er_test()?;
    assert_reason(data::load_file::<Save>(&path), "PakReason::MessageTooLong");
    assert!(!stale.exists());
    assert!(data::save_file(&folder, &Save { bytes: Vec::new() }).is_err());

    let entries = std::fs::read_dir(&folder).er_test()?.count();
    std::fs::remove_dir_all(&folder).er_test()?;
    assert_eq!(entries, 1);

    Ok(())
}

#[test]
fn caches() -> ErTest {
    mod new {
        #[derive(super::Pak, Debug, PartialEq)]
        pub struct Hour {
            #[pak(max_len = 9)]
            pub title: String,
            pub volume: u8,
        }
    }

    #[derive(Pak)]
    struct Hour {
        title: String,
        volume: u8,
    }

    #[derive(Pak, Debug)]
    #[pak(was = "Hour")]
    struct Day {
        title: String,
        volume: u8,
    }

    let hour = Hour {
        title: "noon".into(),
        volume: 80,
    };
    let file = data::save_cache(&hour).er_test()?;
    assert_eq!(data::load::<new::Hour>(&file).er_test()?.0.volume, 80);
    assert_reason(data::load::<Day>(&file), "PakReason::OldCache");

    // Changing this hash invalidates existing caches.
    assert_eq!(&file[15..24], [255, 120, 242, 249, 106, 221, 67, 41, 23]);
    Ok(())
}

#[test]
fn remote() {
    mod other {
        #[derive(Clone, Debug, PartialEq)]
        pub enum Key {
            Code(u16),
            Named { name: String, button: Button },
        }

        #[derive(Clone, Copy, Debug, PartialEq)]
        pub enum Button {
            Left,
            Right,
        }
    }

    #[derive(Pak)]
    #[pak(remote = other::Key)]
    enum SavedKey {
        Code(u16),
        Named {
            name: String,
            #[pak(as = SavedButton)]
            button: other::Button,
        },
    }

    #[derive(Pak)]
    #[pak(remote = other::Button)]
    #[non_exhaustive]
    enum SavedButton {
        Left,
    }

    #[derive(Pak, Debug, PartialEq)]
    struct Bindings {
        #[pak(as = Vec<SavedKey>)]
        keys: Vec<other::Key>,
    }

    let named = |button| other::Key::Named {
        name: "talk".into(),
        button,
    };
    roundtrip(Bindings {
        keys: vec![other::Key::Code(85), named(other::Button::Left)],
    });

    let keys = vec![named(other::Button::Right)];
    assert_reason(data::encode(&Bindings { keys }), "SavedButton");
}

#[test]
fn checked_range() -> ErTest {
    #[derive(Pak)]
    #[pak(check = validate)]
    struct Range {
        to: u64,
        from: u64,
        name: String,
    }
    impl Range {
        fn validate(&self) -> Result<(), &'static str> {
            if self.from > self.to {
                return Err("range start exceeds range end");
            }
            Ok(())
        }
    }

    mod old {
        #[derive(super::Pak, Clone)]
        pub struct Range {
            pub from: u64,
            pub to: u64,
            pub name: String,
        }

        #[derive(super::Pak)]
        pub struct Save {
            pub ranges: Vec<Range>,
        }
    }

    #[derive(Pak)]
    struct Save {
        #[pak(reset)]
        ranges: Vec<Range>,
    }

    let wrong = Range {
        to: 1,
        from: 2,
        name: String::new(),
    };
    assert_reason(data::encode(&wrong), "range start exceeds range end");
    let bytes = data::encode(&(1u8, 2u8, String::new())).er_test()?;
    assert_reason(
        data::decode::<Range>(&bytes),
        "range start exceeds range end",
    );

    for (to, count) in [(2, 1), (1, 0)] {
        let range = old::Range {
            from: 2,
            to,
            name: "a".repeat(400),
        };
        let file = data::save(&old::Save {
            ranges: vec![range],
        })
        .er_test()?;
        let (save, _) = data::load::<Save>(&file).er_test()?;
        assert_eq!(save.ranges.len(), count);
    }

    let current = data::old_shape::<Save>("rows", &data::shape::<Save>()).er_test()?;
    let bytes = data::encode(&(vec![(1u8, 2u8, "hej")],)).er_test()?;
    let (_, changes) = current.convert(&bytes).er_test()?;
    assert_eq!(changes[0].to_string(), "rows.ranges was reset");

    Ok(())
}

#[test]
fn checked_enum() {
    #[derive(Pak)]
    #[pak(check = validate)]
    #[allow(dead_code)]
    enum Volume {
        Off,
        On(u8),
    }
    impl Volume {
        fn validate(&self) -> Result<(), &'static str> {
            match self {
                Self::On(101..) => Err("volume exceeds 100"),
                Self::On(_) | Self::Off => Ok(()),
            }
        }
    }

    assert_reason(data::encode(&Volume::On(101)), "volume exceeds 100");
}

#[test]
fn checked_field() -> ErTest {
    #[derive(Pak)]
    struct Player {
        #[pak(as = u32, reset, default = NonZeroU32::MIN)]
        level: NonZeroU32,
        #[pak(check = even::check, reset)]
        team: u8,
    }

    mod even {
        pub fn check(team: &u8) -> Result<(), &'static str> {
            match team % 2 {
                0 => Ok(()),
                _ => Err("team must be even"),
            }
        }
    }

    let old = data::old_shape::<Player>("rows", &data::shape::<Player>()).er_test()?;
    let (player, _) = old.decode(&[0, 3]).er_test()?;
    assert_eq!((player.level, player.team), (NonZeroU32::MIN, 0));
    assert_reason(data::decode::<Player>(&[1, 3]), "team must be even");

    let player = Player {
        level: NonZeroU32::MIN,
        team: 3,
    };
    assert_reason(data::encode(&player), "team must be even");

    Ok(())
}

#[test]
fn removed_variant() -> ErTest {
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

    let shape = data::shape::<Vec<old::Theme>>();
    let list = data::old_shape::<Vec<Theme>>("rows", &shape).er_test()?;
    let _: &(dyn Send + Sync) = &list;

    let bytes = data::encode(&vec![old::Theme::Dark, old::Theme::Neon]).er_test()?;
    let (themes, changes) = list.decode(&bytes).er_test()?;
    assert_eq!(themes, [Theme::Dark, Theme::Light]);
    assert_eq!(
        changes[0].to_string(),
        "rows::Neon is missing from the current type"
    );

    #[derive(Pak)]
    enum Dark {
        Dark,
    }

    let no_default = data::old_shape::<Dark>("rows", &data::shape::<old::Theme>()).er_test()?;
    let dark = data::encode(&old::Theme::Dark).er_test()?;
    let neon = data::encode(&old::Theme::Neon).er_test()?;
    assert!(no_default.decode(&dark).is_ok());
    assert!(no_default.decode(&neon).is_err());

    let shape = data::shape::<BTreeSet<old::Theme>>();
    let set = data::old_shape::<BTreeSet<Theme>>("rows", &shape).er_test()?;
    let dark = data::encode(&BTreeSet::from([old::Theme::Dark])).er_test()?;
    let neon = data::encode(&BTreeSet::from([old::Theme::Neon])).er_test()?;
    assert!(set.decode(&dark).is_ok());
    assert!(set.decode(&neon).is_err());
    Ok(())
}

#[test]
fn changed_type() -> ErTest {
    mod old {
        #[derive(super::Pak)]
        pub struct Save {
            pub volume: u8,
        }
    }
    mod reset {
        #[derive(super::Pak)]
        pub struct Save {
            #[pak(default = "loud".into(), reset)]
            pub volume: String,
        }
    }

    #[derive(Pak)]
    struct Save {
        #[pak(default)]
        volume: String,
    }

    let shape = data::shape::<Vec<old::Save>>();
    assert!(data::old_shape::<Vec<Save>>("rows", &shape).is_err());

    let bytes = data::encode(&vec![old::Save { volume: 12 }]).er_test()?;
    let old = data::old_shape::<Vec<reset::Save>>("rows", &shape).er_test()?;
    let (saves, changes) = old.decode(&bytes).er_test()?;
    assert_eq!(saves[0].volume, "loud");
    assert_eq!(changes[0].to_string(), "rows.volume was reset");
    Ok(())
}

#[test]
fn converted_elements() -> ErTest {
    #[derive(Pak, Clone, Copy, Debug, PartialEq)]
    #[pak(as = u8)]
    struct Side(u8);
    impl From<Side> for u8 {
        fn from(side: Side) -> Self {
            side.0
        }
    }
    impl TryFrom<u8> for Side {
        type Error = &'static str;

        fn try_from(side: u8) -> Result<Self, Self::Error> {
            match side {
                0 => Err("side must be nonzero"),
                side => Ok(Self(side)),
            }
        }
    }

    #[derive(Pak, Clone, Copy, Debug, PartialEq)]
    #[pak(as = bool)]
    struct On(bool);
    impl From<On> for bool {
        fn from(on: On) -> Self {
            on.0
        }
    }
    impl From<bool> for On {
        fn from(on: bool) -> Self {
            Self(on)
        }
    }

    #[derive(Pak, Clone, Debug, PartialEq)]
    struct Lists {
        one: Side,
        sides: Vec<Side>,
        five: [Side; 5],
        keys: Vec<[Side; 4]>,
        on: Vec<On>,
        both: [On; 2],
    }

    #[derive(Pak)]
    struct Old {
        lists: Lists,
    }

    #[derive(Pak)]
    struct New {
        lists: Lists,
        #[pak(default)]
        volume: u8,
    }

    assert_reason(data::decode::<Side>(&[0]), "side must be nonzero");
    let lists = Lists {
        one: Side(1),
        sides: (0..5000).map(|side| Side(side as u8 | 1)).collect(),
        five: [Side(5); 5],
        keys: vec![[Side(4); 4]; 40],
        on: [true, false, true].repeat(20).into_iter().map(On).collect(),
        both: [On(false), On(true)],
    };
    roundtrip(vec![lists.clone(); 40]);

    let old = data::old_shape::<Vec<New>>("rows", &data::shape::<Vec<Old>>()).er_test()?;
    for count in [1, 40] {
        let rows = (0..count).map(|_| Old {
            lists: lists.clone(),
        });
        let bytes = data::encode(&rows.collect::<Vec<_>>()).er_test()?;

        let (rows, _) = old.decode(&bytes).er_test()?;
        assert!(rows.iter().all(|row| row.volume == 0 && row.lists == lists));
    }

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
        type Bytes = Vec<u8>;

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
    #[pak(bound = "Word<N>: Pak")]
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
    let Packet(packet) = data::decode::<Packet<u8>>(&bytes).er_test()?;
    assert_eq!(packet.er_test()?.0, 5);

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
    let node = data::decode::<Node<Marker, u16>>(&bytes).er_test()?;
    assert_eq!(node.branches[0].value, 7);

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
fn fixed_point() -> ErTest {
    #[derive(Pak, Debug, PartialEq)]
    struct Window {
        #[pak(as = PakFixed<100>)]
        zoom: f32,
        #[pak(as = Option<[PakFixed<10>; 2]>)]
        at: Option<[f64; 2]>,
    }

    let window = |zoom, at| Window { zoom, at };
    let bytes = data::encode(&window(1.256, Some([-3.51, 0.0]))).er_test()?;
    let read: Window = data::decode(&bytes).er_test()?;
    assert_eq!(read, window(1.26, Some([-3.5, 0.0])));

    let file = data::save(&read).er_test()?;
    assert_eq!(data::load::<Window>(&file).er_test()?.0, read);

    for zoom in [f32::NAN, f32::INFINITY, f32::MAX] {
        assert_reason(data::encode(&window(zoom, None)), "PakFixed");
    }
    Ok(())
}

#[test]
fn roundtrips() {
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

    roundtrip(Choice::Count(u64::MAX));
    roundtrip(Pair(17, "pair".into()));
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
    roundtrip(SelfTree::Branch(vec![
        SelfTree::Leaf(7u64),
        SelfTree::Branch(vec![SelfTree::Leaf(19)]),
    ]));
    roundtrip(Qualified { value: 23u32 });

    roundtrip(BTreeMap::from([(
        7u64,
        BTreeSet::from(["value".to_owned()]),
    )]));
    roundtrip(VecDeque::from([1u32, 2, 3]));
    roundtrip(HashMap::from([("key".to_owned(), 7u64)]));
    roundtrip(HashSet::from(["key".to_owned()]));
    roundtrip(vec![1u8, 2, 3].into_boxed_slice());
    roundtrip(vec![(0..100).collect::<Vec<i8>>(); 40]);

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
}

#[test]
fn float_bits() -> ErTest {
    let values = vec![f64::NAN, -0.0, f64::NEG_INFINITY];
    let bytes = data::encode(&values).er_test()?;
    let decoded = data::decode::<Vec<f64>>(&bytes).er_test()?;

    assert!(
        values
            .into_iter()
            .map(f64::to_bits)
            .eq(decoded.into_iter().map(f64::to_bits))
    );
    Ok(())
}

#[test]
fn byte_vector_overhead() -> ErTest {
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
        type Bytes = Vec<u8>;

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
        let map: BTreeMap<_, _> = (0..count).map(|id| (id, member(id))).collect();
        roundtrip(map);
        roundtrip((0..count).collect::<HashSet<_>>());
        roundtrip((0..count).collect::<BTreeSet<_>>());
    }

    let members: Vec<_> = (0..32).map(member).collect();
    let text = data::explain(&members).unwrap();
    assert!(!text.contains("\noffset "), "{text}");
}

#[test]
fn number_lists() {
    let patterns: &[fn(u64) -> u64] = &[
        |_| u64::MAX,
        |index| u64::MAX - index * 37 % 71,
        |index| index % 3,
        |index| index % 6,
        |index| 1000 - index * 5,
        |index| if index == 5 { 1 << 40 } else { index % 2 },
        |index| index.wrapping_mul(0x9e37_79b9_7f4a_7c15),
    ];

    for count in [16, 64, 129, 200] {
        for &pattern in patterns {
            let numbers: Vec<_> = (0..count).map(pattern).collect();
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
fn memory_padding() -> ErTest {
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

#[test]
fn skipped_fields() -> ErTest {
    use WithCache::{Empty, Named, Tuple};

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

    #[derive(Pak)]
    struct BorrowedCache<'de> {
        value: u64,
        #[pak(skip)]
        cache: &'de str,
    }

    let borrowed = BorrowedCache {
        value: 31,
        cache: "local",
    };

    let bytes = data::encode(&borrowed).er_test()?;
    let restored = data::decode::<BorrowedCache<'_>>(&bytes).er_test()?;
    assert_eq!(restored.value, 31);
    assert!(restored.cache.is_empty());

    let cached = Cached {
        value: 19,
        cache: Cache { hits: 88 },
    };

    let bytes = data::encode(&cached).er_test()?;
    let restored = data::decode::<Cached<Cache>>(&bytes).er_test()?;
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

#[track_caller]
fn assert_reason<T>(result: Result<T, (data::PakError, String)>, reason: &str) {
    let Err((_, report)) = result else {
        panic!("expected {reason}");
    };

    assert!(report.contains(reason), "{report}");
}

#[test]
fn unsorted_map() {
    let bytes = data::encode(&vec![(3u8, 5u8), (1, 2)]).unwrap();
    let map = data::decode::<BTreeMap<u8, u8>>(&bytes).unwrap();
    assert_eq!(map, BTreeMap::from([(1, 2), (3, 5)]));
}

#[test]
fn duplicate_map_key() {
    let bytes = data::encode(&vec![(1u8, 1u8), (1, 2)]).unwrap();
    assert_reason(
        data::decode::<BTreeMap<u8, u8>>(&bytes),
        "keys are the same",
    );
}

#[test]
fn column_overflow() {
    let bytes = [33, 67, 255, 255, 3, 255, 255, 255, 255];
    assert_reason(data::decode::<Vec<u16>>(&bytes), "out of range");

    let bytes = [33, 199, 0, 20, 3, 255, 255, 3];
    assert_reason(data::decode::<Vec<u16>>(&bytes), "out of range");
}

#[test]
fn nested_budget() {
    struct Envelope;
    impl Encode for Envelope {
        type Bytes = Vec<u8>;

        const MEMORY: usize = (16 << 20) + 512;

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

    assert_reason(data::decode::<Envelope>(&[0]), "PakReason::TooMuchMemory");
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
    assert_reason(pages, "PakReason::TooMuchMemory");
}

#[test]
fn nested_memory() {
    #[derive(Debug, PartialEq)]
    struct Letter(Vec<u8>);
    impl Encode for Letter {
        type Bytes = Vec<u8>;

        fn encode_data(&self, writer: &mut data::Writer) -> Result<(), data::PakError> {
            writer.write(&data::encode(&self.0)?)
        }
    }
    impl Pak for Letter {
        fn decode_data(reader: &mut data::Reader<'_>) -> Result<Self, data::PakError> {
            Ok(Self(data::decode(&reader.read::<Vec<u8>>()?)?))
        }
    }

    roundtrip([(); 5].map(|_| Letter(vec![0; 500_000])));
}

#[test]
fn discarded_nested_message() {
    #[derive(Debug, PartialEq)]
    struct Envelope(Vec<u8>);
    impl Encode for Envelope {
        type Bytes = Vec<u8>;

        fn encode_data(&self, writer: &mut data::Writer) -> Result<(), data::PakError> {
            data::encode(&vec![0u8; 20_000_000])?;
            writer.write(&self.0)
        }
    }
    impl Pak for Envelope {
        fn decode_data(reader: &mut data::Reader<'_>) -> Result<Self, data::PakError> {
            reader.read().map(Self)
        }
    }

    roundtrip(Envelope(vec![1, 2, 3]));
}

#[test]
fn large_stack_frames() {
    #[derive(Pak)]
    struct Big([u8; 4096], Link);

    struct Link;
    impl Encode for Link {
        type Bytes = Vec<u8>;

        fn encode_data(&self, _: &mut data::Writer) -> Result<(), data::PakError> {
            Ok(())
        }
    }
    impl Pak for Link {
        fn decode_data(reader: &mut data::Reader<'_>) -> Result<Self, data::PakError> {
            reader.read::<Big>().map(|big| big.1)
        }
    }

    let mut bytes = Vec::new();
    for _ in 0..40 {
        let length = data::encode(&bytes.len()).unwrap();
        bytes = [vec![0; 4096], length, bytes].concat();
    }
    assert_reason(data::decode::<Big>(&bytes), "PakReason::TooDeep");
}

#[test]
fn nested_depth() {
    static DEPTH: AtomicUsize = AtomicUsize::new(0);

    struct Envelope;
    impl Encode for Envelope {
        type Bytes = Vec<u8>;

        fn encode_data(&self, _: &mut data::Writer) -> Result<(), data::PakError> {
            data::encode(self)?;
            Ok(())
        }
    }
    impl Pak for Envelope {
        fn decode_data(_: &mut data::Reader<'_>) -> Result<Self, data::PakError> {
            DEPTH.fetch_add(1, Ordering::Relaxed);
            data::decode::<Self>(&[0])?;
            Ok(Self)
        }
    }

    assert_reason(data::decode::<Envelope>(&[0]), "PakReason::TooDeep");
    assert_eq!(DEPTH.load(Ordering::Relaxed), 128);
    assert_reason(data::encode(&Envelope), "PakReason::TooDeep");
}

#[test]
#[cfg_attr(target_family = "wasm", ignore = "this test spawns a thread")]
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

    let thread = std::thread::Builder::new().stack_size(8 << 20);
    let decode = move || {
        let decoded = data::decode::<Layer<{ 64 << 10 }>>(&bytes);
        assert_reason(decoded, "PakReason::TooDeep");
    };
    thread.spawn(decode).unwrap().join().unwrap();
}

#[test]
fn too_deep() {
    #[derive(Pak)]
    struct Node {
        next: Option<Box<Node>>,
    }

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
    #[derive(Pak, Debug, PartialEq)]
    struct Unit;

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
fn invalid_bytes() {
    assert_reason(data::decode::<bool>(&[7]), "got: Some(7)");
    assert_reason(data::decode::<char>(&[255]), "PakReason::Truncated");
    assert_reason(data::decode::<String>(&[1, 255]), "UTF8");
    assert_reason(data::decode::<Choice>(&[255]), "got: Some(255)");
    assert_reason(data::decode::<[bool; 1]>(&[2]), "unused bits");

    assert_reason(data::decode::<Vec<u32>>(&[17, 255]), "got: Some(255)");
    assert_reason(data::decode::<Vec<String>>(&[17]), "PakReason::Truncated");
}

#[test]
fn cow_and_boxed_str() {
    use std::borrow::Cow;

    #[derive(Debug, PartialEq, Eq, Pak)]
    enum WireError {
        Static(Cow<'static, str>),
        Bytes(Cow<'static, [u8]>),
        Label(Box<str>),
    }

    roundtrip(Cow::Borrowed(&[10_u32, 20][..]));
    let choice = Choice::Text("hej".into());
    roundtrip(vec![Cow::Borrowed(&choice); 40]);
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
#[cfg_attr(
    target_family = "wasm",
    ignore = "wasm SystemTime cannot represent dates before 1970"
)]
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
        name: "HaandboldFuglen".into(),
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

    roundtrip(vec![snapshot; 16]);
}

#[cfg(any(unix, windows))]
#[test]
fn invalid_path() {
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

#[test]
fn invalid_nanoseconds() {
    let bytes = data::encode(&(u64::MAX, 1_000_000_000u32)).unwrap();
    assert_reason(data::decode::<std::time::Duration>(&bytes), "nanoseconds");
}

#[cfg(feature = "arrayvec")]
#[test]
fn arrayvec_as_list() {
    roundtrip(ArrayVec::from([true, false]));
    roundtrip((vec![(); 2_000_000], ArrayVec::from([1u8; 9])));

    let values = ArrayVec::from([7u16; 5000]);
    let bytes = data::encode(&values).unwrap();

    assert_eq!(bytes, data::encode(&vec![7u16; 5000]).unwrap());
    assert_eq!(data::decode::<ArrayVec<u16, 5000>>(&bytes).unwrap(), values);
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
fn secret_bytes() {
    #[derive(Pak)]
    struct Login {
        #[pak(secret)]
        key: String,
    }

    #[derive(Pak)]
    enum ToServer {
        Chat(String),
        Login(#[pak(secret)] Login),
    }

    let login = Login {
        key: "hunter2".into(),
    };
    let text = data::explain(&login).unwrap();
    assert!(!text.contains("hunter2"), "{text}");

    #[derive(Pak)]
    struct Retry(#[pak(secret)] PakBytes<Login>);

    let retry = Retry(PakBytes::encode(&login).unwrap());
    let sent: data::PakSecretBytes = data::encode(&retry).unwrap();
    let text = data::explain_bytes::<Retry>(&sent);
    assert!(text.contains("secret"), "{text}");

    let bytes = data::encode(&login).unwrap();
    let mut message = data::encode(&ToServer::Login(login)).unwrap();
    message[0] = 0;
    let text = data::explain_bytes::<ToServer>(&message);
    assert!(!text.contains("hunter2"), "{text}");

    mod wiped {
        #[derive(pakke::Pak)]
        pub struct Login {
            #[pak(secret)]
            pub key: zeroize::Zeroizing<String>,
        }
    }

    let wiped = data::decode::<wiped::Login>(&bytes).unwrap();
    assert_eq!(*wiped.key, "hunter2");
    assert_eq!(bytes, data::encode(&wiped).unwrap());
    assert_eq!(data::shape::<wiped::Login>(), data::shape::<Login>());

    mod plain {
        #[derive(pakke::Pak, Clone)]
        pub struct Login {
            pub key: String,
        }
    }

    let key = "hunter2".into();
    let bytes = data::encode(&vec![plain::Login { key }; 40]).unwrap();
    let old =
        data::old_shape::<Vec<wiped::Login>>("rows", &data::shape::<Vec<plain::Login>>()).unwrap();
    let (logins, _) = old.decode(&bytes).unwrap();
    assert_eq!(*logins[39].key, "hunter2");
}

#[cfg(feature = "zeroize")]
#[test]
fn secret_field_error() {
    mod password {
        pub fn check(passwords: &[Option<zeroize::Zeroizing<String>>; 1]) -> Result<(), String> {
            Err(format!("{:?} is too short", passwords[0].as_deref()))
        }
    }

    #[derive(Pak)]
    struct Login {
        #[pak(check = password::check)]
        #[pak(secret)]
        passwords: [Option<zeroize::Zeroizing<String>>; 1],
    }

    let passwords = [Some(String::from("hunter2").into())];
    let (_, report) = data::encode(&Login { passwords }).unwrap_err();
    assert!(!report.contains("hunter2"), "{report}");
}

#[cfg(feature = "zeroize")]
#[test]
fn secret_struct_error() {
    #[derive(Pak)]
    #[pak(check = validate)]
    struct Login {
        #[pak(secret)]
        password: zeroize::Zeroizing<String>,
    }
    impl Login {
        fn validate(&self) -> Result<(), String> {
            Err(format!("{} is too short", *self.password))
        }
    }

    let password = String::from("hunter2").into();
    let (_, report) = data::encode(&Login { password }).unwrap_err();
    assert!(!report.contains("hunter2"), "{report}");
}

#[cfg(feature = "zeroize")]
#[cfg_attr(
    target_family = "wasm",
    ignore = "the wasm test runner has no filesystem"
)]
#[test]
fn redact_failed_decode() {
    #[derive(zeroize::Zeroize)]
    struct Key(String);
    impl Encode for Key {
        type Bytes = Vec<u8>;

        fn encode_data(&self, writer: &mut data::Writer) -> Result<(), data::PakError> {
            writer.write(&self.0)
        }
    }
    impl Pak for Key {
        fn decode_data(_: &mut data::Reader<'_>) -> Result<Self, data::PakError> {
            Err(data::PakError::new("key decoding failed"))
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
    let _ = std::panic::catch_unwind(|| data::assert_bytes(&file, &logins));

    let text = std::fs::read_to_string(&file).unwrap();
    let _ = std::fs::remove_file(&file);
    assert!(!text.contains("68 75 6e 74"), "{text}");
}

#[cfg(feature = "zeroize")]
#[test]
fn wipe_partial_array() {
    static WIPED: AtomicUsize = AtomicUsize::new(0);

    struct Key(u8);
    impl zeroize::Zeroize for Key {
        fn zeroize(&mut self) {
            WIPED.fetch_add(1, Ordering::Relaxed);
        }
    }
    impl Encode for Key {
        type Bytes = Vec<u8>;

        fn encode_data(&self, writer: &mut data::Writer) -> Result<(), data::PakError> {
            writer.write(&self.0)
        }
    }
    impl Pak for Key {
        fn decode_data(reader: &mut data::Reader<'_>) -> Result<Self, data::PakError> {
            match reader.read()? {
                0 => Err(data::PakError::new("invalid key value 0")),
                key => Ok(Self(key)),
            }
        }
    }

    #[derive(Pak)]
    struct Login {
        #[pak(secret)]
        keys: [(Key, Key); 2],
    }

    let login = Login {
        keys: [(Key(1), Key(2)), (Key(3), Key(0))],
    };
    let bytes = data::encode(&login).unwrap();
    assert!(data::decode::<Login>(&bytes).is_err());
    assert_eq!(WIPED.load(Ordering::Relaxed), 3);
}

#[cfg(feature = "zeroize")]
#[test]
fn secret_type_and_field() -> ErTest {
    #[derive(Pak, Debug, PartialEq)]
    #[pak(secret, check = validate)]
    struct Key([u8; 4]);
    impl Key {
        fn validate(&self) -> Result<(), &'static str> {
            Ok(())
        }
    }

    #[derive(Pak, Debug, PartialEq)]
    struct Login {
        #[pak(secret)]
        key: Key,
    }

    let login = Login { key: Key([7; 4]) };
    let bytes = data::encode(&login).er_test()?;

    assert_eq!(bytes, data::encode(&login.key).er_test()?);
    assert_eq!(data::decode::<Login>(&bytes).er_test()?, login);

    Ok(())
}

#[test]
fn max_len() -> ErTest {
    #[derive(Pak)]
    struct Capped {
        #[pak(max_len = 4)]
        bytes: Vec<u8>,
    }

    #[derive(Pak)]
    struct Maybe {
        #[pak(max_len = 4)]
        name: Option<String>,
    }

    let bytes = vec![0u8; 5];
    let long = data::encode(&bytes).er_test()?;
    assert_reason(data::decode::<Capped>(&long), "PakReason::MaxLen");
    assert_reason(data::encode(&Capped { bytes }), "PakReason::MaxLen");

    let name = Some(String::from("Katten"));
    let long = data::encode(&name).er_test()?;
    assert_reason(data::decode::<Maybe>(&long), "PakReason::MaxLen");
    assert_reason(data::encode(&Maybe { name }), "PakReason::MaxLen");

    Ok(())
}

#[test]
fn limits_inside() -> ErTest {
    type Members = Vec<(u64, Vec<String>)>;

    #[derive(Pak, Clone, Default)]
    struct Room<const MAX: usize> {
        #[pak(max_len = MAX)]
        end: Option<Result<(), String>>,
        #[pak(max_len = 9, item(max_len = MAX))]
        chunks: Vec<Vec<u8>>,
        #[pak(max_len = 9, item(1(max_len = MAX, item(max_len = 9))))]
        members: Option<Arc<Members>>,
        #[pak(max_len = 9, key(max_len = MAX), value(item(max_len = MAX)))]
        names: BTreeMap<String, [Box<str>; 2]>,
        #[pak(1(some(max_len = MAX)))]
        place: (u8, Option<std::borrow::Cow<'static, str>>),
        #[cfg_attr(feature = "zeroize", pak(secret))]
        #[pak(item(max_len = MAX))]
        keys: Vec<String>,
        free: Vec<String>,
    }
    const ANY: usize = usize::MAX;

    let long = || String::from("Katten");
    let changes: [fn(&mut Room<ANY>, String); 7] = [
        |room, text| room.end = Some(Err(text)),
        |room, text| room.chunks = vec![vec![], text.into()],
        |room, text| room.members = Some(Arc::new(vec![(1, vec![text; 5])])),
        |room, text| room.names = [(text, Default::default())].into(),
        |room, text| room.names = [("".into(), ["".into(), text.into()])].into(),
        |room, text| room.place.1 = Some(text.into()),
        |room, text| room.keys = vec!["".into(), text],
    ];
    for change in changes {
        let mut room = Room::<ANY> {
            free: vec![long()],
            ..Room::default()
        };
        change(&mut room, long());

        for count in [1, 40] {
            let bytes = data::encode(&vec![room.clone(); count]).er_test()?;
            let _: Vec<Room<6>> = data::decode(&bytes).er_test()?;
            let rooms: Vec<Room<4>> = pakke::same_program::decode(&bytes).er_test()?;

            assert_reason(data::decode::<Vec<Room<4>>>(&bytes), "PakReason::MaxLen");
            assert_reason(data::encode(&rooms), "PakReason::MaxLen");
            assert_reason(data::encoded_len(&rooms), "PakReason::MaxLen");
            assert_reason(data::explain(&rooms), "PakReason::MaxLen");
        }
    }

    Ok(())
}

#[cfg(feature = "zeroize")]
#[test]
fn max_len_on_secret_type() -> ErTest {
    use zeroize::{Zeroize, Zeroizing};

    #[derive(Pak, Clone, Zeroize)]
    #[pak(as = Zeroizing<String>, max_len = 4)]
    struct Password(String);
    impl From<Password> for Zeroizing<String> {
        fn from(password: Password) -> Self {
            Self::new(password.0)
        }
    }
    impl From<Zeroizing<String>> for Password {
        fn from(password: Zeroizing<String>) -> Self {
            Self(password.to_string())
        }
    }

    #[derive(Pak)]
    struct Login(#[pak(secret)] Password);

    let password = String::from("hunter2");
    let bytes = data::encode(&Zeroizing::new(password.clone())).er_test()?;

    assert_reason(
        data::encode(&Login(Password(password))),
        "PakReason::MaxLen",
    );
    assert_reason(data::decode::<Login>(&bytes), "PakReason::MaxLen");

    Ok(())
}

#[cfg(feature = "zeroize")]
#[test]
fn reset_long_secret() -> ErTest {
    mod old {
        #[derive(super::Pak)]
        pub struct Login {
            pub key: String,
            #[pak(secret, max_len = 300)]
            pub password: Option<String>,
        }
    }

    #[derive(Pak, Debug, PartialEq, Default)]
    struct Login {
        #[pak(secret, max_len = 4, reset)]
        key: String,
        #[pak(secret, max_len = 299, reset)]
        password: Option<String>,
    }

    let login = old::Login {
        key: "hunter2".into(),
        password: Some("a".repeat(300)),
    };
    let file = data::save(&login).er_test()?;

    let (login, _) = data::load::<Login>(&file).er_test()?;
    assert_eq!(login, Login::default());

    Ok(())
}

#[test]
fn max_len_scope() -> ErTest {
    #[derive(Pak, Clone)]
    struct Note {
        #[pak(max_len = 2)]
        tag: Option<String>,
        text: String,
        #[pak(max_len = 1)]
        words: Vec<String>,
    }

    let note = Note {
        tag: None,
        text: "Fuglen".into(),
        words: vec!["Haandbold".into()],
    };

    for notes in [vec![note.clone()], vec![note; 40]] {
        let bytes = data::encode(&notes).er_test()?;
        data::decode::<Vec<Note>>(&bytes).er_test()?;
    }

    Ok(())
}

#[test]
fn longest_message() -> ErTest {
    #[derive(Pak, Clone)]
    struct Row {
        id: u64,
        #[pak(max_len = 200)]
        name: Option<String>,
        color: [u8; 6],
        volume: Result<f32, char>,
    }

    #[derive(Pak)]
    #[pak(max_items = 5000)]
    struct Rows {
        wide: u128,
        rows: Vec<Row>,
    }

    let row = Row {
        id: u64::MAX,
        name: Some("a".repeat(200)),
        color: [255; 6],
        volume: Err(char::MAX),
    };
    let max = data::max_len::<Rows>();
    for count in [20, 5000] {
        let rows = Rows {
            wide: u128::MAX,
            rows: vec![row.clone(); count],
        };
        let length = data::encode(&rows).er_test()?.len();
        assert!(length <= max);
        assert_eq!(data::encoded_len(&rows).er_test()?, length);
    }

    Ok(())
}

#[test]
fn max_len_with_conversion() -> ErTest {
    struct Page([u64; 1000]);
    impl From<&Page> for u8 {
        fn from(page: &Page) -> Self {
            page.0[0] as u8
        }
    }
    impl From<u8> for Page {
        fn from(first: u8) -> Self {
            Self([first.into(); 1000])
        }
    }

    #[derive(Pak)]
    struct Book {
        #[pak(as = Vec<u8>, max_len = 3000)]
        pages: Vec<Page>,
    }

    let book = Book {
        pages: (0..3000).map(|_| Page::from(7)).collect(),
    };
    assert!(data::encoded_len(&book).er_test()? <= data::max_len::<Book>());

    Ok(())
}

#[test]
fn mutual_recursion() {
    #[derive(Pak, Debug, PartialEq)]
    struct Folder {
        #[pak(max_len = 3)]
        files: Vec<File>,
    }

    #[derive(Pak, Debug, PartialEq)]
    struct File {
        folder: Option<Box<Folder>>,
    }

    roundtrip(Folder {
        files: vec![File { folder: None }],
    });
}

#[test]
fn handwritten_length() -> ErTest {
    #[derive(Clone)]
    struct Picture(Vec<u8>);
    impl Encode for Picture {
        type Bytes = Vec<u8>;

        fn encode_data(&self, writer: &mut data::Writer) -> Result<(), data::PakError> {
            writer.write(&self.0)
        }
    }

    let noise: Vec<_> = (0..70_000u32)
        .map(|i| (i.wrapping_mul(i) >> 7) as u8)
        .collect();
    let pictures = vec![(Picture(noise.clone()), "a".repeat(300), noise); 40];
    for count in [1, 3, 40] {
        let pictures = &pictures[..count];
        let length = data::encode(pictures).er_test()?.len();
        assert_eq!(data::encoded_len(pictures).er_test()?, length);
    }

    Ok(())
}

#[test]
fn handwritten_table() {
    #[derive(Debug, PartialEq)]
    struct Album(Vec<(u8, Vec<u8>)>);
    impl Encode for Album {
        type Bytes = Vec<u8>;

        fn encode_data(&self, writer: &mut data::Writer) -> Result<(), data::PakError> {
            writer.write(&self.0)
        }
    }
    impl Pak for Album {
        fn decode_data(reader: &mut data::Reader<'_>) -> Result<Self, data::PakError> {
            reader.read().map(Self)
        }
    }

    roundtrip((7u8, Album(vec![(1, vec![85; 3000]); 40])));
}

#[cfg(feature = "std")]
#[test]
fn explain_short_lists() -> ErTest {
    let lists = vec![vec![(1u64, true); 20]; 20];
    assert!(data::explain(&lists).er_test()?.contains("in columns"));
    Ok(())
}

#[test]
fn limits_end_with_the_part() {
    #[derive(Pak, PartialEq, Debug)]
    struct Own {
        name: String,
    }
    #[derive(Pak, PartialEq, Debug)]
    struct Node<T> {
        value: T,
        #[pak(max_len = 2)]
        kids: Vec<Node<T>>,
        #[pak(max_len = 2)]
        names: BTreeMap<u8, Own>,
    }

    let name = String::from("Katten");
    let node = |kids| Node {
        value: 85u8,
        kids,
        names: BTreeMap::from([(1, Own { name: name.clone() })]),
    };
    roundtrip(node(vec![node(Vec::new())]));
}

#[test]
fn every_container_takes_limits() -> ErTest {
    use std::{borrow::Cow, collections::*, rc::Rc};

    macro_rules! check {
        ($($name:ident: $ty:ty, [$($limit:tt)*], $value:expr;)*) => { $({
            #[derive(Pak, Clone)]
            struct Free {
                value: $ty,
            }
            #[derive(Pak, Clone)]
            struct Limited {
                #[pak($($limit)*)]
                value: $ty,
            }

            let value: $ty = $value;
            let limited = Limited { value: value.clone() };
            let free = Free { value };
            let name = stringify!($name);
            assert!(data::encode(&limited).is_err(), "{name}");
            assert!(data::encode(&vec![limited; 40]).is_err(), "{name} in a table");

            let one = data::encode(&free).er_test()?;
            let table = data::encode(&vec![free; 40]).er_test()?;
            assert!(data::decode::<Limited>(&one).is_err(), "reading {name}");
            assert!(data::decode::<Vec<Limited>>(&table).is_err(), "reading {name} in a table");
        })* };
    }
    let name = || String::from("Katten");
    check! {
        some: Option<String>, [some(max_len = 2)], Some(name());
        ok: Result<String, u8>, [ok(max_len = 2)], Ok(name());
        err: Result<(), String>, [err(max_len = 2)], Err(name());
        boxed: Box<String>, [max_len = 2], Box::new(name());
        rc: Rc<String>, [max_len = 2], Rc::new(name());
        arc: Arc<String>, [max_len = 2], Arc::new(name());
        cow: Cow<'static, (u8, String)>, [1(max_len = 2)], Cow::Owned((1, name()));
        tuple: (u8, String), [1(max_len = 2)], (1, name());
        vec: Vec<String>, [item(max_len = 2)], vec![name()];
        deque: VecDeque<String>, [item(max_len = 2)], [name()].into();
        slice: Box<[String]>, [item(max_len = 2)], [name()].into();
        rc_slice: Rc<[String]>, [item(max_len = 2)], [name()].into();
        arc_slice: Arc<[String]>, [item(max_len = 2)], [name()].into();
        cow_slice: Cow<'static, [String]>, [item(max_len = 2)], vec![name()].into();
        bytes: Vec<Arc<[u8]>>, [item(max_len = 2)], vec![Arc::new([1; 9])];
        array: [String; 2], [item(max_len = 2)], [name(), name()];
        long_array: [String; 40], [item(max_len = 2)], std::array::from_fn(|_| name());
        set: BTreeSet<String>, [item(max_len = 2)], [name()].into();
        key: BTreeMap<String, u8>, [key(max_len = 2)], [(name(), 1)].into();
        value: BTreeMap<u8, String>, [value(max_len = 2)], [(1, name())].into();
    }
    #[cfg(feature = "std")]
    check! {
        hash_set: HashSet<String>, [item(max_len = 2)], [name()].into();
        hash_key: HashMap<String, u8>, [key(max_len = 2)], [(name(), 1)].into();
        hash_value: HashMap<u8, String>, [value(max_len = 2)], [(1, name())].into();
    }
    #[cfg(feature = "arrayvec")]
    check! {
        array_vec: arrayvec::ArrayVec<String, 3>, [item(max_len = 2)], [name()].into_iter().collect();
    }
    Ok(())
}

#[cfg(feature = "zeroize")]
#[test]
fn limits_in_a_secret() -> ErTest {
    #[derive(Clone, zeroize::Zeroize)]
    struct Hand(String);
    impl data::Encode for Hand {
        type Bytes = Vec<u8>;

        fn encode_data(&self, writer: &mut data::Writer) -> Result<(), data::PakError> {
            writer.write(&self.0)
        }
    }
    impl Pak for Hand {
        fn decode_data(reader: &mut data::Reader<'_>) -> Result<Self, data::PakError> {
            reader.read().map(Self)
        }
    }

    #[derive(Pak)]
    struct Keys<const MAX: usize> {
        #[pak(secret, max_len = 1, item(0(max_len = MAX)))]
        keys: Vec<(String, Hand)>,
    }

    let keys = |keys: &str| vec![(keys.into(), Hand("Katten".into()))];
    let bytes = data::encode(&Keys::<9> {
        keys: keys("Fuglen"),
    })
    .er_test()?;
    data::decode::<Keys<9>>(&bytes).er_test()?;
    assert!(data::decode::<Keys<4>>(&bytes).is_err());
    Ok(())
}

#[test]
fn empty_bytes_at_the_deepest_level() -> ErTest {
    #[derive(Pak)]
    struct Node {
        bytes: Arc<[u8]>,
        next: Option<Box<Node>>,
    }

    let mut node = None;
    loop {
        node = Some(Box::new(Node {
            bytes: Arc::new([]),
            next: node,
        }));
        let Ok(bytes) = data::encode(&node) else {
            return Ok(());
        };
        data::decode::<Option<Box<Node>>>(&bytes).er_test()?;
    }
}

#[test]
fn message_in_a_result() -> ErTest {
    #[derive(Pak, PartialEq, Debug)]
    #[pak(max_len = 9)]
    struct Small(String);

    let long = "x".repeat(20);
    let small = Ok::<_, String>(Small(long.clone()));
    assert!(data::encode(&small).is_err());
    let bytes = data::encode(&Ok::<_, String>(&long)).er_test()?;
    assert!(data::decode::<Result<Small, String>>(&bytes).is_err());

    roundtrip(Err::<Small, _>(long));
    assert!(data::shape::<Result<Small, u8>>().contains("Ok: struct Small max_len = 9\n"));
    Ok(())
}

#[test]
fn limits_in_the_shape() {
    #[derive(Pak)]
    #[pak(max_len = 500)]
    struct Down<const MAX: usize> {
        #[pak(max_len = 3, item(1(max_len = MAX)))]
        members: Arc<Vec<(u64, Vec<bool>)>>,
        #[pak(max_len = MAX)]
        end: Result<(), String>,
        #[pak(key(max_len = MAX))]
        names: BTreeMap<String, u8>,
    }
    #[derive(Pak)]
    #[pak(max_items = 9)]
    struct Up(bool);

    let shape = data::shape::<((Up, Down<20>), Up)>();
    for line in [
        "0.0: struct Up max_items = 9\n",
        "0.1: struct Down max_len = 500\n",
        "0.1.members.item: Vec max_len = 3\n",
        "0.1.members.item.item.1: Vec max_len = 20\n",
        "0.1.end: Result\n",
        "0.1.end.Err: String max_len = 20\n",
        "0.1.names.key: String max_len = 20\n",
        "1: struct Up max_items = 9\n",
    ] {
        assert!(shape.contains(line), "{line}{shape}");
    }
    assert_ne!(shape, data::shape::<((Up, Down<21>), Up)>());
}

#[test]
fn protocol() {
    #[derive(Pak)]
    struct Up(u8);
    #[derive(Pak)]
    struct Down(u8);

    let text = data::protocol::<Up>();
    let version = format!("pakke wire {}\n", data::WIRE_VERSION);
    assert_eq!(text, version + &data::shape::<Up>());
    assert_ne!(text, data::protocol::<Down>());
}

#[test]
fn packed_message() -> ErTest {
    #[derive(Pak)]
    #[pak(max_items = 1)]
    struct Command(Vec<u16>);

    #[derive(Pak)]
    #[pak(max_items = 0)]
    struct Frame(#[pak(max_len = 3)] PakBytes<Command>);

    let command = PakBytes::encode(&Command(vec![85])).er_test()?;
    let frame = Frame(command.clone());
    let bytes = data::encode(&frame).er_test()?;
    assert_eq!(bytes, data::encode(&*command).er_test()?);

    let too_many = data::encode(&vec![1u16, 2]).er_test()?;
    let bytes = data::encode(&too_many).er_test()?;
    let frame: Frame = data::decode(&bytes).er_test()?;
    assert_reason(frame.0.decode(), "PakReason::MaxLen");

    Ok(())
}

#[test]
fn checked_bytes() -> ErTest {
    let bytes = data::encode_to_sign(&[85u32; 64][..]).er_test()?;
    let packed = PakBytes::<Vec<u32>>::from_bytes(bytes.clone()).er_test()?;
    assert_eq!(*packed, bytes);

    assert!(PakBytes::<u8>::from_bytes(vec![85, 0]).is_err());
    Ok(())
}

#[test]
fn packed_shape() {
    #[derive(Pak)]
    #[pak(max_len = MAX)]
    enum Command<const MAX: usize> {
        Stop,
        Again(PakBytes<Self>),
    }

    type Old = PakBytes<Command<100>>;
    type New = PakBytes<Command<200>>;
    let shape = data::shape::<Old>();
    assert!(data::old_shape::<Old>("command", &shape).is_ok());
    assert_ne!(data::protocol::<Old>(), data::protocol::<New>());

    let raised = shape.replace("max_len = 100", "max_len = 99");
    assert!(data::old_shape::<Old>("command", &raised).is_ok());
    let lowered = shape.replace("max_len = 100", "max_len = 101");
    assert!(data::old_shape::<Old>("command", &lowered).is_err());
}

#[test]
fn like_a_message() {
    #[derive(Pak)]
    #[pak(max_len = 512)]
    struct File {
        id: u64,
        name: String,
        bytes: Vec<u8>,
    }
    #[derive(Pak)]
    struct Page {
        number: u32,
        file: File,
    }

    let text = "\
format 0
tuple
0: struct File max_len = 512
File.id: u64
File.name: String
File.bytes: Vec
File.bytes.item: u8
1: struct Page
Page.number: u32
Page.file: like File
";
    assert_eq!(data::shape::<(File, Page)>(), text);
}

#[test]
fn stricter_inside() -> ErTest {
    #[derive(Pak, Debug, PartialEq, Default)]
    struct Room<const MAX: usize> {
        #[pak(item(max_len = MAX), reset)]
        tags: Vec<String>,
        #[pak(item(max_len = MAX), reset)]
        names: Vec<String>,
    }

    let room = Room::<9> {
        tags: vec!["Katten".into()],
        names: vec!["Bo".into()],
    };
    let file = data::save(&room).er_test()?;
    let (room, _) = data::load::<Room<4>>(&file).er_test()?;

    assert_eq!(room.tags, Vec::<String>::new());
    assert_eq!(room.names, ["Bo"]);

    Ok(())
}

#[test]
fn message_too_long() -> ErTest {
    #[derive(Pak)]
    #[pak(max_len = 2000)]
    struct Down {
        rows: Vec<Option<String>>,
    }

    for (count, text) in [(3, 3000), (31, 100), (5000, 9)] {
        let down = Down {
            rows: vec![Some("a".repeat(text)); count],
        };
        assert_reason(data::encoded_len(&down), "PakReason::MessageTooLong");

        let mut bytes = vec![7];
        let result = data::encode_into(&mut bytes, &down);
        let Err((error, _)) = result else {
            panic!(
                "encode_into accepted an oversized message, buffer length is {}",
                bytes.len()
            );
        };
        assert_eq!(bytes, [7]);
        assert_eq!(error.path, []);
    }

    Ok(())
}

#[test]
fn message_limits() -> ErTest {
    #[derive(Pak, Debug, PartialEq)]
    #[pak(max_len = 64, max_items = 5)]
    struct Layout {
        name: String,
        windows: Vec<Vec<u16>>,
    }

    roundtrip(Layout {
        name: "hej".into(),
        windows: vec![vec![1, 2, 3], vec![]],
    });

    let many = vec![vec![0; 2]; 2];
    let long = ("a".repeat(64), Vec::new(), "PakReason::MessageTooLong");
    for (name, windows, reason) in [long, (String::new(), many, "PakReason::MaxLen")] {
        let layout = Layout { name, windows };
        assert_reason(data::encode(&layout), reason);
        assert_reason(data::explain(&layout), reason);

        let bytes = data::encode(&(layout.name, layout.windows)).er_test()?;
        assert_reason(data::decode::<Layout>(&bytes), reason);
    }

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
        type Bytes = Vec<u8>;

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

    struct Backup;
    impl Encode for Backup {
        type Bytes = Vec<u8>;

        fn encode_data(&self, writer: &mut data::Writer) -> Result<(), data::PakError> {
            writer.write(&Slot).or_else(|_| writer.write(&7u8))
        }
    }
    assert_eq!(data::encode(&Backup).er_test()?, [1, 7]);

    let encoded = er_assert_err!(data::encode(&Page { slot: Slot }));
    let decoded = er_assert_err!(data::decode::<Page>(&[0]));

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

#[cfg(feature = "zeroize")]
#[test]
fn nested_secret_bytes() {
    #[derive(Pak, Clone)]
    struct Login {
        name: String,
        #[pak(secret)]
        password: zeroize::Zeroizing<String>,
    }

    #[derive(Pak)]
    struct Message {
        #[pak(secret)]
        login: Login,
    }

    let login = Login {
        name: "bingo".into(),
        password: "hunter2".to_string().into(),
    };
    for count in [1, 40] {
        let logins = vec![login.clone(); count];
        let messages: Vec<_> = logins
            .iter()
            .cloned()
            .map(|login| Message { login })
            .collect();
        assert_eq!(
            data::encode(&messages).unwrap(),
            data::encode(&logins).unwrap()
        );
    }
}

#[cfg(feature = "zeroize")]
#[test]
fn optional_secret_bytes() {
    #[derive(Pak)]
    struct Login {
        #[pak(secret)]
        password: Option<zeroize::Zeroizing<String>>,
    }

    let password = Some("hunter2".to_string().into());
    let login = Login { password };
    assert_eq!(
        data::encode(&login).unwrap(),
        data::encode(&login.password).unwrap()
    );
}

#[cfg(feature = "zeroize")]
#[test]
fn handwritten_secret() {
    #[derive(zeroize::Zeroize)]
    struct Key(String);
    impl Encode for Key {
        type Bytes = data::PakSecretBytes;

        fn encode_data(&self, writer: &mut data::Writer) -> Result<(), data::PakError> {
            writer.write(&self.0)
        }
    }
    impl Pak for Key {
        fn decode_data(reader: &mut data::Reader<'_>) -> Result<Self, data::PakError> {
            reader.read().map(Self)
        }
    }

    #[derive(Pak)]
    struct Login {
        #[pak(secret)]
        keys: Vec<Key>,
    }

    let keys = vec![Key("hunter2".into())];
    let text = data::explain(&Login { keys }).unwrap();
    assert!(!text.contains("hunter2"), "{text}");
}

// Compile tests for the generated bounds.
#[derive(Pak)]
struct Private<T>(T);

#[derive(Pak)]
pub struct Public<T>(Vec<Private<T>>);

#[derive(Pak)]
pub struct Pathed<T> {
    value: T,
    kids: Vec<crate::Pathed<T>>,
}

#[derive(Pak)]
pub struct Both<'a, 'b, T> {
    first: &'a T,
    second: Option<&'b T>,
}

#[derive(Pak, Clone)]
#[pak(as = Vec<Folder>)]
struct Folder(Vec<Folder>);
impl From<&Folder> for Vec<Folder> {
    fn from(folder: &Folder) -> Self {
        folder.0.clone()
    }
}
impl From<Vec<Folder>> for Folder {
    fn from(kids: Vec<Folder>) -> Self {
        Self(kids)
    }
}

#[cfg(feature = "arrayvec")]
#[test]
fn same_program_capacity() -> ErTest {
    let bytes = pakke::encode("Katten").er_test()?;
    let text = pakke::same_program::decode::<arrayvec::ArrayString<2>>(&bytes);
    assert_reason(text, "PakReason::MaxLen");

    Ok(())
}
