# Pakke

Pakke is a simple binary encoding/decoding library for going FAAST (and being small).

```toml
[dependencies]
pakke = "0.0.5"
```

[Examples](pakke/docs/examples.md)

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

With 32 or more positions in a `Vec<Position>`, pakke can pack each field as a column. For 1,000 positions at the same height we send just one `y`. When the same few `u64` ids keep turning up, we can send each id once and an index per row.

Plain `f32` and `f64` columns keep every bit, even when pakke packs them as integers. To round a field to hundredths, use [`#[pak(as = PakFixed<100>)]`](pakke/docs/examples.md#round-a-float).

The [user ids in the benchmarks](extras/src/user.rs) start at 1 and go up by 1. We just write the first id and the step (0 bits per id). The 4,096 booleans are 1 bit each plus 2 bytes for the length.

```text
1,000 users          Bytes       Encode       Decode
pakke               23,499     15.10 µs     72.97 µs
bitcode             35,481      9.53 µs     70.81 µs
postcard            42,018     18.00 µs     90.52 µs
bincode             42,646     20.22 µs     99.39 µs
rkyv                80,024     21.35 µs     74.75 µs
wincode             81,401     10.66 µs     79.27 µs

4,096 booleans       Bytes       Encode       Decode
pakke                  514      0.14 µs      0.10 µs
bitcode                516      0.18 µs      0.23 µs
wincode              4,104      0.04 µs      0.43 µs
rkyv                 4,104      0.06 µs      0.64 µs
bincode              4,099      1.61 µs      2.54 µs
postcard             4,098      1.81 µs      2.48 µs
```

[Extra memory while encoding](extras/README.md#memory) on Linux, including the message.

```text
1,000,000 users   Peak   Message
pakke            27 MB     26 MB
postcard         46 MB     46 MB
bincode          49 MB     49 MB
musli            55 MB     55 MB
bitcode          94 MB     41 MB
rkyv            104 MB     92 MB
```

At 1,000 users bincode asks for less heap than we do.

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
Check that older programs can read the new messages. To accept the change, delete positions.txt and run the test again.
```

[`load_file`](#save-a-file) can read the fields by name. `decode` would get the wrong numbers without an error.

For messages in both directions use `pakke::assert_shape::<(ToServer, ToClient)>("messages.txt")`.

## When you connect

Compare `pakke::protocol::<(ToServer, ToClient)>()` on both ends. The first line is `pakke wire 0` and the rest is the shape. It stays 0 through 0.0.x and any release can change how we pack a list, so use the same pakke on both ends.

## Save a file

`save_file` includes the shape so `load_file` can read old saves when you add a field. Don't call these on the UI thread, they wait for the disk.

```rust,no_run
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
```

Later we add a volume setting. Old saves get the default.

```rust,no_run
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
```

```text
Save { name: "BingoManden", volume: 80 }
Save.volume is missing from the saved data. Pakke used the field's default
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
