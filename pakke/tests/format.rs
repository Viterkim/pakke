#![cfg(feature = "macros")]
use er::*;
use pakke::{Encode, Pak, PakError, Reader, Writer, encode, load, save};
use std::collections::BTreeMap;
use std::time::Duration;

#[derive(Pak)]
struct Point {
    x: u16,
    y: i16,
}

#[derive(Pak)]
enum Command {
    Stop,
    Move(Point),
}

#[derive(Er)]
struct BytesErr;
#[track_caller]
fn bytes(value: impl Pak, expected: &[u8]) -> ErResult<(), BytesErr> {
    assert_eq!(*encode(&value).er(())?, *expected);

    Ok(())
}

#[test]
fn format() -> ErTest {
    bytes((300u16, -2i16, -1i8), &[0xac, 2, 3, 0xff])?;
    bytes(1.0f32, &[0, 0, 0x80, 0x3f])?;
    bytes(Some(String::from("ø")), &[1, 2, 0xc3, 0xb8])?;
    bytes(Command::Move(Point { x: 4, y: -3 }), &[1, 4, 5])?;

    bytes(BTreeMap::from([(3u8, 8u16)]), &[2, 3, 8])?;
    bytes(Duration::new(1, 128), &[1, 0x80, 1])?;

    bytes(vec![-1i8, 0, 127], &[6, 0xff, 0, 127])?;
    bytes(vec![true, false, true], &[6, 0b101])?;

    bytes(vec![7u64; 16], &[33, 65, 7])?;
    bytes((5u64..21).collect::<Vec<_>>(), &[33, 130, 5, 2])?;
    bytes([1u64, 0, 3, 2].repeat(4), &[33, 2, 0xb1, 0xb1, 0xb1, 0xb1])?;

    let points: Vec<_> = (0..32).map(|x| Point { x, y: -3 }).collect();
    bytes(points, &[65, 130, 0, 2, 65, 5])?;

    Ok(())
}

#[derive(Debug, PartialEq)]
struct Volume(u8);
impl Encode for Volume {
    type Bytes = Vec<u8>;

    fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError> {
        writer.write(&self.0)
    }
}
impl Pak for Volume {
    fn decode_data(reader: &mut Reader<'_>) -> Result<Self, PakError> {
        reader.read().map(Self)
    }
}

#[derive(Pak, Debug, PartialEq)]
enum Theme {
    Dark,
    Own { name: String },
}

#[derive(Pak, Debug, PartialEq)]
struct Player {
    name: String,
    score: u32,
    theme: Theme,
    volume: Volume,
    friend: Option<u64>,
}

#[derive(Pak, Debug, PartialEq)]
struct Save {
    name: String,
    volume: Volume,
    theme: Theme,
    ids: Vec<u64>,
    players: Vec<Player>,
    scores: BTreeMap<String, i32>,
}

fn saved() -> Save {
    let players = (0..40).map(|id| Player {
        name: format!("Player {id}"),
        score: id * id,
        theme: match id % 3 {
            0 => Theme::Own { name: "ø".into() },
            _ => Theme::Dark,
        },
        volume: Volume(id as u8),
        friend: id.is_multiple_of(2).then_some(9_000_000_000),
    });
    Save {
        name: "BingoManden".into(),
        volume: Volume(80),
        theme: Theme::Own {
            name: "neon".into(),
        },
        ids: (1..=100).collect(),
        players: players.collect(),
        scores: BTreeMap::from([("Katten".into(), -85), ("Fuglen".into(), 300)]),
    }
}

#[test]
fn flipped_bits() -> ErTest {
    let mut file = save(&saved()).er_test()?;
    for bit in 0..8 * file.len() {
        file[bit / 8] ^= 1 << (bit % 8);
        assert!(load::<Save>(&file).is_err(), "bit {bit}");

        file[bit / 8] ^= 1 << (bit % 8);
    }

    Ok(())
}

#[test]
fn shared_types() -> ErTest {
    #[derive(Pak)]
    struct Stamp {
        build: String,
    }

    let mut path = "Stamp.theme".to_owned();
    let mut shape = format!("format 0\nstruct Stamp\nStamp.build: String\n{path}: struct T0\n");
    let mut again = Vec::new();
    for level in 1..100 {
        again.push(format!("{path}.b: like {path}.a\n"));
        path += ".a";
        shape += &format!("{path}: struct T{level}\n");
    }
    again.reverse();
    shape += &again.concat();

    let old = pakke::old_shape::<Stamp>("rows", &shape).er_test()?;
    let (stamp, _) = old.decode(&encode(&"85").er_test()?).er_test()?;
    assert_eq!(stamp.build, "85");

    Ok(())
}

#[cfg(feature = "std")]
#[cfg_attr(target_family = "wasm", ignore = "it has no files")]
#[test]
fn move_bytes() {
    #[derive(Pak)]
    enum ToServer {
        Stop,
        Move { speed: u16, y: i16 },
    }

    pakke::assert_bytes("tests/move.txt", &ToServer::Move { speed: 300, y: -3 });
}

#[cfg(feature = "std")]
#[cfg_attr(target_family = "wasm", ignore = "it has no files")]
#[test]
#[should_panic(expected = "scores is a HashMap")]
fn random_order() {
    use std::collections::HashMap;

    #[derive(Pak)]
    struct Round {
        scores: HashMap<u8, u16>,
    }

    let scores = HashMap::from([(1, 10), (2, 20)]);
    pakke::assert_bytes(".", &Some(Round { scores }));
}
