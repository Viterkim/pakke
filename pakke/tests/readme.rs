#![cfg(all(feature = "macros", feature = "std"))]
#![allow(dead_code, unused_variables)]
use er::*;
use pakke::{Pak, PakError};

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
