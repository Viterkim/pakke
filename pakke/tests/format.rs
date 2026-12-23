#![cfg(feature = "macros")]
use er::*;
use pakke::{Pak, encode};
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
    assert_eq!(
        encode(&value).er(())?,
        expected,
        "Changing the format? Update pakke/docs/format.md, FORMAT in pakke/src/shape.rs and these bytes."
    );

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
