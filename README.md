# Pakke

Pakke is a simple binary encoding/decoding library for going FAAST (and being small).

```toml
[dependencies]
pakke = "0.0.2"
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

When it fails you get a `(PakError, String)`. The string is a report with the field that failed and the line in your code. With [er](https://crates.io/crates/er) the `?` above works in an `ErMain`. In an `ErResult` you put your own error on top with `.er(..)?`, and in a test it's `.er_test()?`.

```rust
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
```

Without er, log the report and pass on the `PakError`. It's a normal `Error`, so it fits in anyhow or your own enum.

```rust
let bytes = pakke::encode(&players).map_err(|(err, report)| {
    tracing::error!("{report}");
    err
})?;
```

## What does it do

Small numbers take small space. In a list of 32 structs and up each field gets just the bits it needs, so a thousand bools are a thousand bits, and a field that's the same in every row, or counts up like an id, costs nothing per row.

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

A whole message can borrow like that, so you don't have to clone your players to send them.

```rust
#[derive(Pak)]
struct Outgoing<'a> {
    room: &'a str,
    players: &'a [Player],
}

let bytes = pakke::encode(&Outgoing { room, players })?;
let bytes = pakke::encode(&("joined", &players[0]))?;
```

The other side reads it into a struct with a `String` and a `Vec`. Reading it into `Outgoing` doesn't compile.

For something you send 60 times a second you can keep the same buffer. It goes after what's in there already, so you can put a tag in front. Take that off again before you `decode` the rest.

```rust
bytes.clear();
bytes.push(PICTURE);
pakke::encode_into(&mut bytes, &header)?;
```

Use `#[pak(skip)]` for a field you don't want to send, you get its `Default` on the other side.

When you want to pick the bytes yourself, write the two halves by hand.

```rust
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
```

Pakke can't see what you do in there, so bump `const VERSION: usize` in `impl Encode` when you change it, or a type that you write in there.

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
decode_from can still read old files
```

The first run writes `messages.txt` next to your Cargo.toml and fails, commit the file with your types. If you meant the change, delete the file and run the test again.

`pakke::shape::<(ToServer, ToClient)>()` gives you the same text. Compare it when you connect and different versions of your app can keep talking as long as nothing changed. The names of your types are in there, so a borrowed one like `Outgoing` needs the same name as the struct that reads it. A handwritten one has its whole path in there, so moving it to another module looks like a change.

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

## Files from last year

You can update both ends of a connection, but a file stays the way it was. Save the shape next to it, so later you still know what the type looked like.

```rust
fs::write("save.shape", pakke::shape::<Save>()).er(())?;
fs::write("save", pakke::encode(&save).er(())?).er(())?;
```

Say you add a volume later.

```rust
#[derive(Pak)]
struct Save {
    name: String,
    #[pak(default = 80)]
    volume: u8,
}

let shape = fs::read_to_string("save.shape").er(())?;
let bytes = fs::read("save").er(())?;
let (save, changes) = pakke::decode_from::<Save>(&shape, &bytes).er(())?;
```

An old file gets the 80, or whatever your function says with `#[pak(default = loudness())]`. A plain `#[pak(default)]` uses the `Default` of the field, and on the struct every new field comes from the `Default` of the struct, like in serde. Forget it and you get an error with the name of the field, `assert_shape` already says so in the test.

You can move fields, remove them and turn a `u8` into a `u32` or an `Option<u8>`. When you rename one, say what it was. Otherwise the old one is gone and you have a new one.

```rust
#[derive(Pak)]
struct Save {
    name: String,
    #[pak(was = "volume", default = 80)]
    loudness: u8,
}
```

That also goes on a variant and on a type. A `Kmh(f32)` that's a `Mph(f32)` now is an error until you do, nobody can see if you only changed the name. In a tuple struct only the place counts, so new fields go at the end and you can't take one out. Handwritten types only read when they're still the same, and in a secret only the names can change, with a `was`.

When you drop `Theme::Neon`, a file that has it is an error until you say what it turns into. `#[pak(default)]` on the enum makes it the `Default` one, also in the middle of a list. On a field it does the same for everything that doesn't fit in there anymore, like a theme that's a `String` now.

`changes.new` and `changes.gone` say what happened to this file, like `Save.volume` and `Save.theme::Neon`. What's in `gone` isn't in your `Save` anymore, so keep a copy of the old file before you write over it.

For everything else, like a list that's a map now, keep the old type under another name and turn it into the new one yourself. The shape you saved is a text with a line for every field, so it says which of the two it was.

```text
Save.name: String
Save.scores: Vec
```

```rust
let (save, changes) = match shape.contains("Save.scores: Vec") {
    true => {
        let (old, changes) = pakke::decode_from::<OldSave>(&shape, &bytes).er(())?;
        (Save::from(old), changes)
    }
    false => pakke::decode_from::<Save>(&shape, &bytes).er(())?,
};
```

A store with a thousand notes from the same version only has to compare the shapes once.

```rust
let old = pakke::old_shape::<Note>(&shape).er(())?;
for row in rows {
    let (note, changes) = old.decode(&row).er(())?;
}
```

## Bytes from somebody else

`max_len` rejects a longer name on the way out and on the way in. It counts bytes in text and elements in a list. The `PakError` tells you if that's what happened or if the bytes were garbage.

```rust
match pakke::decode::<Player>(&bytes) {
    Ok(player) => join(player),
    Err((err, report)) => match err.reason {
        PakReason::MaxLen { max, .. } => reply(format!("{max} bytes at most")),
        _ => hang_up(report),
    },
}
```

With the `zeroize` feature you can put `#[pak(secret)]` on a password or a key.

```rust
#[derive(Pak)]
#[pak(secret)]
struct Key([u8; 32]);
```

On the type it's a secret wherever you send it, on a field it's only that one. Pakke wipes its own buffers and half decoded fields, and keeps the value out of errors and `explain`. A `#[derive(Debug)]` of your own still prints it.

It isn't encrypted, and the encoded bytes and the decoded value are yours to wipe. With `encode_into` they can go straight into your own `Zeroizing<Vec<u8>>`. A field needs `Zeroize` unless its type is already a secret, and so does everything in a secret type. With `max_len` on the field the limit counts its encoded bytes. An `as` further down hands the value to your `TryFrom` or `FromStr`, so from there on it's up to you.

It can't wipe keys in a map or a set, or the copies a `BTreeMap` leaves behind while it grows, or what an error of your own kept of it. When a generic struct or a type alias in there is broken halfway, the part before that stays too. And a few bytes can stay on the stack or in the unused bytes of a `PakError`. When the key is an array, an enum around it or next to it can carry a copy in the bytes a smaller variant doesn't use, so put the key in a `Vec` there.

A few bytes can describe a huge list, so the decoder only uses as much memory as the size of the message allows, about 16 MB for the smallest ones. It also stops at 128 levels of nesting, sooner for big types.

## Without std

You only need `alloc`.

```toml
pakke = { version = "0.0.2", default-features = false, features = ["macros"] }
```

128 levels can be more stack than a small chip has, so don't read a recursive type from strangers there. And when the heap is full a `Box` or a map aborts like it always does.

`jiff` needs atomics, so on a chip without them like thumbv6m turn on portable-atomic's `critical-section` feature yourself.

## Docs

[How the bytes work](pakke/docs/format.md)

[Changelog](pakke/docs/changelog.md)

## Links

[Docs.rs](https://docs.rs/pakke)

[Crates.io](https://crates.io/crates/pakke)

[GitHub Repo](https://github.com/Viterkim/pakke)
