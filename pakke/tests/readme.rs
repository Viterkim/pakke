#![cfg(all(feature = "macros", feature = "std"))]
#![allow(dead_code, unused_variables)]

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
            "missing README example in readme.rs\n{block}"
        );
    }
}

use pakke::Pak;

#[derive(Pak)]
struct Position {
    x: i16,
    y: i16,
}

fn main() -> Result<(), (pakke::PakError, String)> {
    let pos = Position { x: 300, y: -3 };

    let bytes = pakke::encode(&pos)?;
    let pos = pakke::decode::<Position>(&bytes)?;

    println!("{}", pakke::explain(&pos)?);
    Ok(())
}

#[allow(unnameable_test_items)]
fn snapshots() {
    #[test]
    fn positions() {
        pakke::assert_shape::<Position>("positions.txt");
    }
}

#[cfg(not(target_family = "wasm"))]
fn write() -> Result<(), (pakke::PakError, String)> {
    use pakke::Pak;

    #[derive(Pak)]
    struct Save {
        name: String,
    }

    let save = Save {
        name: "BingoManden".into(),
    };

    pakke::save_file("bingo.save", &save)?;
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
fn read() -> Result<(), (pakke::PakError, String)> {
    use pakke::Pak;

    #[derive(Pak, Debug)]
    struct Save {
        name: String,
        #[pak(default = 80)]
        volume: u8,
    }

    let (save, changes) = pakke::load_file::<Save>("bingo.save")?;

    println!("{save:?}");
    for change in &changes {
        println!("{change}");
    }
    Ok(())
}
