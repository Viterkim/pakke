# Pakke

Pakke is a simple binary encoding/decoding library for going FAAST (and being small).

```toml
[dependencies]
pakke = "0.0.3"
```

[Examples / usage patterns](pakke/docs/examples.md)

## Encode and decode

Put `#[derive(Pak)]` on your structs and enums.

```rust
use pakke::Pak;

#[derive(Pak)]
struct Position {
    x: i16,
    y: i16,
}

fn main() -> Result<(), (pakke::PakError, String)> {
    let pos = Position { x: 300, y: -3 };

    let bytes = pakke::encode(&pos)?; // Just d8 04 05
    let pos = pakke::decode::<Position>(&bytes)?;

    println!("{}", pakke::explain(&pos)?);
    Ok(())
}
```

```text
         Position
d8 04      x: i16 = 300
05         y: i16 = -3
```

We already told `decode` it's a `Position` so we can leave all the names and types out. Small numbers like `-3` fit in a byte even though we used an `i16`.

## Size and speed

For a `Vec<Position>` with 32 or more positions pakke can pack each field on its own. So for 1,000 positions with the same `y` we only send that `y` once.

The [user ids here](extras/src/bin/data.rs) go from 1 to 1,000 in order so after the start and the step we spend 0 bits per id. The 4,096 bools take 1 bit each + 3 bytes for the whole list.

```text
1,000 users          Bytes       Encode       Decode
pakke               30,010     17.06 µs     94.73 µs
bitcode             35,481     11.68 µs     93.58 µs
postcard            42,018     22.50 µs    118.68 µs
bincode             42,646     25.41 µs    128.70 µs
rkyv                80,024     26.63 µs     97.46 µs
wincode             81,401     13.63 µs    104.37 µs

4,096 booleans       Bytes       Encode       Decode
pakke                  515      0.16 µs      0.12 µs
bitcode                516      0.21 µs      0.28 µs
wincode              4,104      0.06 µs      0.53 µs
rkyv                 4,104      0.08 µs      0.73 µs
bincode              4,099      1.97 µs      2.90 µs
postcard             4,098      2.10 µs      2.88 µs
```

For those 1,000 users pakke saves 12,008 bytes over postcard. I'd take bitcode if I just wanted to write them as fast as possible.

For one position at a time there's no list to pack. If you already use serde and postcard for that I'd stick with them.

## Shape test

I'd put this in every project. You can swap `x` and `y` and still pass a round trip test even though `decode` now reads the old `(300, -3)` as `(-3, 300)`.

```rust
#[test]
fn positions() {
    pakke::assert_shape::<Position>("positions.txt");
}
```

The first run fails and writes the field names and types in order to `positions.txt` next to your Cargo.toml. Commit it with your code (for files people already have, run it on the version they have first).

Now try moving `y` above `x`.

```text
positions.txt doesn't match your types anymore
~ Position.x: i16 moved
Old files can still be read
Check that old programs can still read these. If you meant it, delete positions.txt and run the test again.
```

"Old files can still be read" means [`load_file`](#save-a-file) can put `x` and `y` back in order. `decode` can't.

You can check both directions with `pakke::assert_shape::<(ToServer, ToClient)>("messages.txt")` and compare `pakke::shape::<(ToServer, ToClient)>()` when you connect (different versions can talk to each other as long as the shapes match).

## Save a file

`save_file` puts the names and types of your fields in front of the bytes, so `load_file` can still read it after you change them. Both wait for the disk, so keep them off the window thread.

```rust
#[derive(Pak)]
struct Save {
    name: String,
}

let save = Save {
    name: "BingoManden".into(),
};

pakke::save_file("bingo.save", &save)?;
```

Now we can add a field and still read that file.

```rust
#[derive(Pak, Debug)]
struct Save {
    name: String,
    #[pak(default = 80)] // For files without volume
    volume: u8,
}

let (save, changes) = pakke::load_file::<Save>("bingo.save")?;

println!("{save:?}");
for change in &changes {
    println!("{change}");
}
```

```text
Save { name: "BingoManden", volume: 80 }
Save.volume is only in your type, so it got its default
```

When there's no file yet you get [`PakReason::NoFile`](pakke/docs/examples.md#when-a-file-wont-load), even with defaults for every field.

Make a copy before overwriting the file or you'll lose whatever's gone or reset in there.

`save` and `load` do the same with the bytes, for a database or a browser.

With a thousand rows in a database you only want to [keep the names and types once](pakke/docs/examples.md#rows-with-the-same-shape).

## Examples

[Borrowed data](pakke/docs/examples.md#borrowed-data)

[Reuse a buffer](pakke/docs/examples.md#reuse-a-buffer)

[Types from other crates](pakke/docs/examples.md#types-from-other-crates)

[Implement Pak](pakke/docs/examples.md#implement-pak)

[When a file won't load](pakke/docs/examples.md#when-a-file-wont-load)

[Rename a field](pakke/docs/examples.md#rename-a-field)

[max_len](pakke/docs/examples.md#max_len)

[Secrets](pakke/docs/examples.md#secrets)

[no_std](pakke/docs/examples.md#no_std)

## Links

[How the bytes work](pakke/docs/format.md)

[Benchmarks](extras/README.md)

[Changelog](pakke/docs/changelog.md)

[Docs.rs](https://docs.rs/pakke)

[Crates.io](https://crates.io/crates/pakke)

[GitHub Repo](https://github.com/Viterkim/pakke)
