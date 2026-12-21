# Pakke

Pakke is a simple binary encoding/decoding library for going FAAST (and being small).

```toml
[dependencies]
pakke = "0.0.1"
```

```rust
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
```

The `?` above works in [er](https://crates.io/crates/er)'s `ErMain` or with a `From<(PakError, String)>` impl. In an `ErResult` use `.er(..)?`. To return just the `PakError`, log the report yourself.

```rust
let bytes = pakke::encode(&players).map_err(|(err, report)| {
    tracing::error!("{report}");
    err
})?;
```

## What does it do

Small numbers take small space. In a list of structs each field gets just the bits it needs, so a thousand bools are a thousand bits, and a field that never changes costs nothing per row.

```text
1,000 users          Bytes       Encode       Decode
pakke               34,720     11.34 µs     84.32 µs
bitcode             35,481      9.08 µs     68.15 µs
postcard            42,018     17.51 µs     85.65 µs
bincode             42,646     19.04 µs     94.15 µs
rkyv                80,024     20.25 µs     71.44 µs
wincode             81,401     10.05 µs     75.12 µs

4,096 booleans       Bytes       Encode       Decode
pakke                  515      0.08 µs      0.13 µs
bitcode                516      0.17 µs      0.22 µs
wincode              4,104      0.04 µs      0.41 µs
rkyv                 4,104      0.05 µs      0.62 µs
bincode              4,099      1.54 µs      2.31 µs
postcard             4,098      1.64 µs      2.30 µs
```

There are no names or types in the bytes, so you need the same type on both sides. [How to read them](pakke/docs/format.md).

## What you can send

Your own structs and enums, and most things from std like `String`, `Vec`, `HashMap`, `Option`, `Arc`, `Duration`, `SystemTime` and `PathBuf` (UTF8 only).

Enable `jiff` for its dates and times, `arrayvec` for `ArrayVec` and `ArrayString`, or `uuid` for `Uuid`.

When a type like `url::Url` doesn't implement `Pak`, tell pakke what to send it as.

```rust
#[derive(Pak)]
struct Download {
    #[pak(as = String)]
    from: url::Url,
}
```

You get a `Url` back as long as it can parse what it prints. `String` uses `Display` and `FromStr`. Other types use `Into` on the way out and `TryFrom` on the way back. Pakke borrows the field when it can and clones it when only the owned value implements `Into`.

You don't need a `Vec` or `String` to send a part of a list or some text, the bytes are the same.

```rust
let bytes = pakke::encode(&players[10..20])?;
let bytes = pakke::encode("hej")?;
```

An array like `[u8; 4]` doesn't send its length. Use `&numbers[..]` when the other side reads a `Vec`.

Use `#[pak(skip)]` for a field you don't want to send, you get its `Default` on the other side.

## What if stuff changes?

Change a field and an old program might reject your messages, or worse, read the wrong numbers. One test tells you before your users do.

```rust
#[test]
fn messages() {
    pakke::assert_shape::<(ToServer, ToClient)>("messages.txt");
}
```

```text
messages.txt doesn't match your types anymore
- ToServer::Move.speed: u16
+ ToServer::Move.speed: u32
```

The first run writes `messages.txt` next to your Cargo.toml and fails, commit the file with your types. If you meant the change, delete the file and run the test again.

`pakke::shape::<(ToServer, ToClient)>()` gives you the same text. Compare it when you connect and different versions of your app can keep talking as long as nothing changed.

To see which bytes belong to `speed`, save one message the same way.

```rust
let message = ToServer::Move { speed: 300, y: -3 };
pakke::assert_bytes("move.txt", &message);
```

```text
01       ToServer::Move
ac 02      speed: u16 = 300
05         y: i16 = -3
```

`pakke::explain(&message)?` gives you the text. For bytes from a log, `pakke::explain_bytes::<ToServer>(&bytes)` shows as much as it can read and where it got stuck.

## Bytes from somebody else

`max_len` rejects a longer name on the way out and on the way in. It counts bytes in text and elements in a list. When a field fails its name is in the report.

A few bytes can describe a huge list, so the decoder limits how much memory and how deep it goes based on the size of the input.

## Without std

You only need `alloc`.

```toml
pakke = { version = "0.0.1", default-features = false, features = ["macros"] }
```

`jiff` needs atomics, so on a chip without them like thumbv6m turn on portable-atomic's `critical-section` feature yourself.

## Docs

[How the bytes work](pakke/docs/format.md)

[Changelog](pakke/docs/changelog.md)

## Links

[Docs.rs](https://docs.rs/pakke)

[Crates.io](https://crates.io/crates/pakke)

[GitHub Repo](https://github.com/Viterkim/pakke)
