# Pakke

Pakke is a simple binary encoding/decoding library for going FAAST (and being small).

```toml
[dependencies]
pakke = "0.0.3"
```

[Examples / usage patterns](pakke/docs/examples.md)

## Encode and decode

Derive `Pak` on the structs and enums you want to send.

```rust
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
```

```text
         Position
d8 04      x: i16 = 300
05         y: i16 = -3
```

`decode` reads the fields in order (we don't send the names or types).

## Size and speed

If you send 32 or more positions in a `Vec<Position>` we can pack each field separately. That lets us send just one `y` for 1,000 positions at the same height.

The [user ids in the benchmark](extras/src/bin/data.rs) go from 1 to 1,000 in order so we just write the first id and the step (0 bits per id). The 4,096 booleans are 1 bit each plus 3 bytes for the length and column header.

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

## Shape test

Add this test to catch changes to your types that can break old messages or files.

```rust
#[test]
fn positions() {
    pakke::assert_shape::<Position>("positions.txt");
}
```

If people already have files, run it on their version first. The first run fails and writes `positions.txt` next to your Cargo.toml (field names and types in order). Commit it with your code.

```text
positions.txt doesn't match your types anymore
~ Position.x: i16 moved
Old files can still be read
Check that old programs can still read these. If you meant it, delete positions.txt and run the test again.
```

[`load_file`](#save-a-file) can read the fields by name. `decode` would get the wrong numbers without an error.

You can test both directions with `pakke::assert_shape::<(ToServer, ToClient)>("messages.txt")` and compare `pakke::shape::<(ToServer, ToClient)>()` when you connect (different versions can have the same shape).

## Save a file

`save_file` includes the shape so `load_file` can read old saves when you add a field. Don't call these on the UI thread, they wait for the disk.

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

```rust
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
```

```text
Save { name: "BingoManden", volume: 80 }
Save.volume is only in your type, so it got its default
```

If the file itself is missing you get [`PakReason::NoFile`](pakke/docs/examples.md#when-a-file-wont-load).

Check `changes` before saving over the file or you can lose fields we skipped or reset.

If you just need the bytes (browser, database etc) use `save` and `load`. You can [store the shape once](pakke/docs/examples.md#rows-with-the-same-shape) for a whole table.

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
