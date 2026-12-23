#![cfg(all(feature = "macros", feature = "std"))]
#![allow(dead_code, unused_variables)]
use er::*;
use pakke::{Encode, Pak, PakChanges, PakError, PakReason, Reader, Writer};
use std::fs;

#[test]
fn readme() {
    let source: Vec<_> = include_str!("readme.rs").lines().map(str::trim).collect();

    for block in include_str!("../README.md").split("```").skip(1).step_by(2) {
        let mut lines = block.lines().map(str::trim);
        if lines.next().and_then(|tag| tag.split(',').next()) != Some("rust") {
            continue;
        }

        let code: Vec<_> = lines.collect();
        assert!(
            !code.is_empty() && source.windows(code.len()).any(|part| part == code),
            "readme.rs is missing\n{block}"
        );
    }
}

fn _encode() -> ErMain {
    let players: Vec<Player> = Vec::new();

    use pakke::Pak;

    #[derive(Pak)]
    struct Player {
        #[pak(max_len = 32)]
        name: String,
        health: u8,
        alive: bool,
        position: [f32; 3],
    }

    let bytes = pakke::encode(&players)?;
    let players = pakke::decode::<Vec<Player>>(&bytes)?;

    Ok(())
}

#[derive(Pak)]
struct Player {
    #[pak(max_len = 32)]
    name: String,
}

#[derive(Er)]
struct SaveErr;
fn save(players: &[Player]) -> ErResult<(), SaveErr> {
    let bytes = pakke::encode(players).er(())?;
    fs::write("players", bytes).er(())
}

#[test]
fn name() -> ErTest {
    let bytes = pakke::encode("hej").er_test()?;
    assert_eq!(pakke::decode::<String>(&bytes).er_test()?, "hej");
    Ok(())
}

fn _reason(bytes: Vec<u8>, join: fn(Player), reply: fn(String), hang_up: fn(String)) {
    match pakke::decode::<Player>(&bytes) {
        Ok(player) => join(player),
        Err((err, report)) => match err.reason {
            PakReason::MaxLen { max, .. } => reply(format!("{max} bytes at most")),
            _ => hang_up(report),
        },
    }
}

mod tracing {
    pub use std::eprintln as error;
}

fn _map_err() -> Result<Vec<u8>, PakError> {
    let players = vec![0u8; 20];

    let bytes = pakke::encode(&players).map_err(|(err, report)| {
        tracing::error!("{report}");
        err
    })?;

    Ok(bytes)
}

mod url {
    pub use std::net::IpAddr as Url;
}

#[derive(Pak)]
struct Download {
    #[pak(as = String)]
    from: url::Url,
}

fn _slices() -> ErMain {
    let players = [0u8; 20];

    let bytes = pakke::encode(&players[10..20])?;
    let bytes = pakke::encode("hej")?;

    Ok(())
}

fn _borrowed(room: &str, players: &[Player]) -> ErMain {
    #[derive(Pak)]
    struct Outgoing<'a> {
        room: &'a str,
        players: &'a [Player],
    }

    let bytes = pakke::encode(&Outgoing { room, players })?;
    let bytes = pakke::encode(&("joined", &players[0]))?;
    pakke::assert_shape::<Outgoing>("outgoing.txt");

    Ok(())
}

fn _encode_into(mut bytes: Vec<u8>, header: Player) -> ErMain {
    const PICTURE: u8 = 1;

    bytes.clear();
    bytes.push(PICTURE);
    pakke::encode_into(&mut bytes, &header)?;

    Ok(())
}

fn _save(save: Save) -> ErResult<(), SaveErr> {
    fs::write("save.shape", pakke::shape::<Save>()).er(())?;
    fs::write("save", pakke::encode(&save).er(())?).er(())?;

    Ok(())
}

fn _load() -> ErResult<(), SaveErr> {
    #[derive(Pak)]
    struct Save {
        name: String,
        #[pak(default = 80)]
        volume: u8,
    }

    let shape = fs::read_to_string("save.shape").er(())?;
    let bytes = fs::read("save").er(())?;
    let (save, changes) = pakke::decode_from::<Save>(&shape, &bytes).er(())?;

    Ok(())
}

fn _renamed() {
    #[derive(Pak)]
    struct Save {
        name: String,
        #[pak(was = "volume", default = 80)]
        loudness: u8,
    }
}

fn _by_hand(shape: String, bytes: Vec<u8>) -> ErResult<(Save, PakChanges), SaveErr> {
    #[derive(Pak)]
    struct OldSave {
        name: String,
    }
    impl From<OldSave> for Save {
        fn from(old: OldSave) -> Self {
            Self { name: old.name }
        }
    }

    let (save, changes) = match shape.contains("Save.scores: Vec") {
        true => {
            let (old, changes) = pakke::decode_from::<OldSave>(&shape, &bytes).er(())?;
            (Save::from(old), changes)
        }
        false => pakke::decode_from::<Save>(&shape, &bytes).er(())?,
    };

    Ok((save, changes))
}

fn _rows(shape: String, rows: Vec<Vec<u8>>) -> ErResult<(), SaveErr> {
    #[derive(Pak)]
    struct Note(String);

    let old = pakke::old_shape::<Note>(&shape).er(())?;
    for row in rows {
        let (note, changes) = old.decode(&row).er(())?;
    }

    Ok(())
}

struct Percent(f32);
impl Encode for Percent {
    fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError> {
        writer.write(&((self.0 * 200.0) as u8))
    }
}
impl Pak for Percent {
    fn decode_data(reader: &mut Reader<'_>) -> Result<Self, PakError> {
        match reader.read::<u8>()? {
            half @ 0..=200 => Ok(Self(f32::from(half) / 200.0)),
            _ => Err(PakError::new("over 100%")),
        }
    }
}

#[derive(Pak)]
struct Save {
    name: String,
}

#[cfg(feature = "zeroize")]
#[derive(Pak)]
#[pak(secret)]
struct Key([u8; 32]);

#[derive(Pak)]
enum ToServer {
    Stop,
    Move { speed: u16, y: i16 },
}
#[derive(Pak)]
enum ToClient {
    Welcome,
}

#[allow(unnameable_test_items)]
fn _snapshots() {
    #[test]
    fn messages() {
        pakke::assert_shape::<(ToServer, ToClient)>("messages.txt");
    }

    let message = ToServer::Move { speed: 300, y: -3 };
    pakke::assert_bytes("move.txt", &message);
}
