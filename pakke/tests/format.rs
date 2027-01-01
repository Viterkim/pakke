#![cfg(feature = "macros")]
use er::*;
use pakke::{
    Encode, Pak, PakError, Reader, Writer, encode, encode_to_sign, load, longest_len, save,
};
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

#[track_caller]
fn bytes(value: impl Encode, expected: &[u8]) -> ErTest {
    assert_eq!(*encode(&value).er_test()?, *expected);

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

    let tenths: Vec<_> = (0..32).map(|x| f64::from(x) / 10.0).collect();
    bytes(tenths, &[65, 194, 10, 130, 0, 2, 0])?;
    bytes(
        [1u64 << 62, 5].repeat(16),
        &[
            &[65, 128, 2, 64][..],
            &(1u64 << 62).to_le_bytes(),
            &5u64.to_le_bytes(),
            &[1],
            &[0xaa; 4],
        ]
        .concat(),
    )?;

    let points: Vec<_> = (0..32).map(|x| Point { x, y: -3 }).collect();
    bytes(points, &[65, 130, 0, 2, 65, 5])?;
    let id = |x| if x % 8 == 3 { 1 << 35 } else { x };
    let ids = (0..32).flat_map(|x| match x % 8 {
        3 => vec![0x80, 0x80, 0x80, 0x80, 0x80, 1],
        _ => vec![x as u8],
    });
    let ids: Vec<u8> = ids.collect();
    bytes(
        (0..32).map(|x| (id(x), 9u8)).collect::<Vec<(u64, _)>>(),
        &[&[65, 129, 52][..], &ids, &[65, 9]].concat(),
    )?;

    Ok(())
}

fn numbers() -> impl FnMut() -> u64 {
    let mut state = 85;
    move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        match state % 4 {
            0 => state,
            1 => state >> (state % 60),
            _ => state % 200,
        }
    }
}

#[test]
fn never_longer_than_rows() -> ErTest {
    fn check(list: impl Encode) -> ErTest {
        let rows = encode_to_sign(&list).er_test()?.len();
        assert!(encode(&list).er_test()?.len() <= rows);
        Ok(())
    }

    check(vec![[false; 32]; 40])?;
    let mut number = numbers();
    check(
        (0..128)
            .map(|x| ((x * x * 7) >> 3) as u8)
            .collect::<Vec<_>>(),
    )?;
    check((0..33).map(|x| 1.0 / x as f32).collect::<Vec<_>>())?;
    check([vec![String::new(); 31], vec!["x".repeat(300)]].concat())?;

    for count in [4, 16, 31, 64, 100, 5000] {
        check((0..count).map(|_| number()).collect::<Vec<_>>())?;
        check((0..count).map(|_| number() as i32).collect::<Vec<_>>())?;
        check(
            (0..count)
                .map(|_| (number(), number().is_multiple_of(2), "x"))
                .collect::<Vec<_>>(),
        )?;

        let lists = (0..count).map(|_| (0..number() % 40).map(|_| number()).collect::<Vec<_>>());
        check(
            lists
                .map(|list| (list.len() > 9).then_some(list))
                .collect::<Vec<_>>(),
        )?;
    }
    Ok(())
}

#[test]
fn every_float_bit() -> ErTest {
    let odd = [
        f64::from_bits(0x7ff8_0000_0000_0123),
        -f64::NAN,
        -0.0,
        f64::from_bits(1),
        f64::INFINITY,
        0.1 + 0.2,
        f64::MAX,
    ];
    for divisor in [1.0, 8.0, 10.0, 1000.0, 3.0, 60.0, 255.0, 32768.0] {
        let nice = (0..300).map(|x| f64::from(x * 7 % 200 - 90) / divisor);
        let floats: Vec<_> = nice.chain(odd).collect();
        let small: Vec<_> = floats.iter().map(|&float| float as f32).collect();

        let bytes = encode(&(&floats, &small)).er_test()?;
        let (floats2, small2): (Vec<f64>, Vec<f32>) = pakke::decode(&bytes).er_test()?;
        assert!(
            floats
                .into_iter()
                .map(f64::to_bits)
                .eq(floats2.into_iter().map(f64::to_bits))
        );
        assert!(
            small
                .into_iter()
                .map(f32::to_bits)
                .eq(small2.into_iter().map(f32::to_bits))
        );
    }
    Ok(())
}

#[test]
fn lists_in_a_list() -> ErTest {
    let ids: Vec<u32> = (7..1000).collect();
    let one = encode(&ids).er_test()?.len();
    assert!(encode(&vec![ids; 50]).er_test()?.len() < 51 * one);
    Ok(())
}

#[test]
fn longest() -> ErTest {
    #[derive(Pak)]
    enum Change {
        Say(#[pak(max_len = 20)] String, u64),
        Many(Vec<Point>),
        Left(Option<i64>),
    }

    let mut number = numbers();
    let mut changes = || -> Vec<_> {
        (0..90)
            .map(|index| match index % 4 {
                0 => Change::Say("x".repeat(number() as usize % 21), number()),
                1 => Change::Left(Some(number() as i64)),
                2 => Change::Left(None),
                _ => {
                    let point = |_| Point {
                        x: number() as u16,
                        y: number() as i16,
                    };
                    Change::Many((0..index).map(point).collect())
                }
            })
            .collect()
    };

    let longest = longest_len(&changes()).er_test()?;
    for count in [90, 90, 33, 5, 0] {
        assert!(encode(&changes()[..count]).er_test()?.len() <= longest);
    }

    assert_eq!(
        longest_len(&Some((1usize, "abc", [true; 9]))).er_test()?,
        17
    );
    Ok(())
}

// Never change these bytes. Old signatures would stop verifying.
#[test]
fn bytes_to_sign() -> ErTest {
    let sevens = encode_to_sign(&[7u64; 33][..]).er_test()?;
    assert_eq!(sevens, [&[66][..], &[7; 33]].concat());

    let points: Vec<_> = (0..32).map(|x| Point { x, y: -3 }).collect();
    let rows: Vec<_> = (0..32).flat_map(|x| [x, 5]).collect();
    assert_eq!(
        encode_to_sign(&points).er_test()?,
        [&[64][..], &rows].concat()
    );

    let mixed = (
        ("invite", Command::Move(Point { x: 300, y: 4 })),
        BTreeMap::from([(2u8, vec![true, false]), (1, Vec::new())]),
        (Some(-1.5f32), f64::NAN, usize::MAX as u32 as usize),
    );
    assert_eq!(
        encode_to_sign(&mixed).er_test()?,
        [
            &b"\x06invite\x01\xac\x02\x08"[..],
            &[4, 1, 0, 2, 4, 0b01],
            &[1, 0, 0, 0xc0, 0xbf],
            &[0, 0, 0, 0, 0, 0, 0xf8, 0x7f],
            &[0xff, 0xff, 0xff, 0xff, 0x0f],
        ]
        .concat()
    );

    let read: Vec<u64> = pakke::decode(&sevens).er_test()?;
    assert_eq!(read, [7; 33]);

    Ok(())
}

#[cfg(feature = "std")]
#[test]
fn sign_what_everybody_reads() -> ErTest {
    use std::{collections::HashMap, time::SystemTime};

    struct Nested(HashMap<u8, u8>);
    impl Encode for Nested {
        type Bytes = Vec<u8>;

        fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError> {
            writer.write(&encode(&self.0)?)
        }
    }

    assert!(encode_to_sign(&(1u8, HashMap::<u8, u8>::new())).is_err());
    assert!(encode_to_sign(&Nested(HashMap::new())).is_err());
    assert!(encode_to_sign(&SystemTime::UNIX_EPOCH).is_err());

    #[derive(Pak)]
    #[pak(check = hashes)]
    struct Checked(u8);
    impl Checked {
        fn hashes(&self) -> Result<(), PakError> {
            encode(&HashMap::from([(1u8, self.0)]))?;
            Ok(())
        }
    }
    encode_to_sign(&Checked(1)).er_test()?;

    #[derive(Pak)]
    #[pak(max_len = 9)]
    struct Small(Vec<u64>);
    assert_eq!(encode_to_sign(&Small(vec![7; 40])).er_test()?.len(), 41);
    Ok(())
}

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

#[derive(Pak)]
enum Theme {
    Dark,
    Own { name: String },
}

#[derive(Pak)]
struct Player {
    name: String,
    score: u32,
    theme: Theme,
    volume: Volume,
    friend: Option<u64>,
}

#[derive(Pak)]
struct Save {
    name: String,
    volume: Volume,
    theme: Theme,
    ids: Vec<u64>,
    players: Vec<Player>,
    scores: BTreeMap<String, i32>,
}

#[test]
fn flipped_bits() -> ErTest {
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

    let game = Save {
        name: "BingoManden".into(),
        volume: Volume(80),
        theme: Theme::Own {
            name: "neon".into(),
        },
        ids: (1..=100).collect(),
        players: players.collect(),
        scores: BTreeMap::from([("Katten".into(), -85), ("Fuglen".into(), 300)]),
    };

    let mut file = save(&game).er_test()?;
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
    let mut references = Vec::new();
    for level in 1..100 {
        references.push(format!("{path}.b: like {path}.a\n"));
        path += ".a";
        shape += &format!("{path}: struct T{level}\n");
    }
    shape.extend(references.into_iter().rev());

    let old = pakke::old_shape::<Stamp>("rows", &shape).er_test()?;
    let (stamp, _) = old.decode(&encode(&"85").er_test()?).er_test()?;
    assert_eq!(stamp.build, "85");

    Ok(())
}

#[cfg(feature = "std")]
#[cfg_attr(
    target_family = "wasm",
    ignore = "the wasm test runner has no filesystem"
)]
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
#[cfg_attr(
    target_family = "wasm",
    ignore = "the wasm test runner has no filesystem"
)]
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
