# Examples

```rust
use pakke::Pak;

#[derive(Pak, Clone)]
struct Player {
    name: String,
    score: u32,
}

let player = Player {
    name: "HaandboldFuglen".into(),
    score: 85,
};

let bytes = pakke::encode(&player)?;
let player: Player = pakke::decode(&bytes)?;
```

You get an `(error, report)` pair when it fails. The report is for printing, it says which field it was.

[All derive attributes](https://docs.rs/pakke/latest/pakke/derive.Pak.html#attributes)

## Borrowed data

```rust
let bytes = pakke::encode(&players[10..20])?;
let some: Vec<Player> = pakke::decode(&bytes)?;
```

Watch out for arrays, `[Player; 10]` leaves the length out. Send `&players[..]` when the other side reads a `Vec`.

With `Cow` you can borrow in a struct when you send it and own what you read.

```rust
use std::borrow::Cow;

#[derive(Pak)]
struct Joined<'a> {
    room: Cow<'a, str>,
    players: Cow<'a, [Player]>,
}
```

A plain `&'a str` works too, then you can only send it.

## Reuse a buffer

```rust
let mut bytes = Vec::new();

for positions in updates {
    bytes.clear(); // encode_into appends
    pakke::encode_into(&mut bytes, &positions)?;

    socket.send(&bytes)?;
}
```

When a packet won't decode, print `pakke::explain_bytes::<Vec<Position>>(&packet)` to see how far it got.

## Types from other crates

Most of std already works. For `jiff`, `uuid` and `arrayvec` turn on the feature with that name.

For something like `url::Url` use `as`, it goes through `Display` and `FromStr`.

```rust
#[derive(Pak)]
struct Download {
    #[pak(as = String)]
    from: url::Url,
    #[pak(skip)] // Start at 0 again
    received: usize,
}
```

`#[pak(as = u32)]` does the same with `TryFrom` and `TryInto`.

For an enum or a struct copy what's in it, `remote` makes the conversions.

```rust
#[derive(Pak)]
#[pak(remote = mouse::Button)]
enum SavedButton {
    Left,
    Right,
    Middle,
}

#[derive(Pak)]
struct Settings {
    #[pak(as = SavedButton)]
    talk: mouse::Button,
}
```

## Check a value

```rust
#[derive(Pak)]
#[pak(check = validate)]
struct Range {
    from: u64,
    to: u64,
}
impl Range {
    fn validate(&self) -> Result<(), &'static str> {
        match self.from <= self.to {
            true => Ok(()),
            false => Err("it goes backwards"),
        }
    }
}
```

Pakke calls it on encode and decode. You can also put a `check` on one field.

## Implement Pak

In steps of 0.005 a volume from 0.0 to 1.0 fits in a byte. Pakke puts another byte in front for the length.

```rust
use pakke::{Encode, Pak, PakError, Reader, Writer};

struct Volume(f32);
impl Encode for Volume {
    type Bytes = Vec<u8>;

    const VERSION: usize = 1;

    fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError> {
        writer.write(&((self.0 * 200.0) as u8))
    }
}
impl Pak for Volume {
    fn decode_data(reader: &mut Reader<'_>) -> Result<Self, PakError> {
        let volume: u8 = reader.read()?;
        Ok(Self(f32::from(volume) / 200.0))
    }
}
```

Change 200 to 100 and an old 0.5 comes back as 1.0. `assert_shape` can't see inside a function, so bump `VERSION` when the bytes change. You'll forget, so put this in a test.

```rust
pakke::assert_bytes("volume.txt", &Volume(0.5));
```

## Rename a field

```rust
#[derive(Pak)]
struct Save {
    name: String,
    #[pak(was = "volume", default = 80)] // 80 for files from before we added volume
    loudness: u8,
}
```

Without the `was` pakke thinks you deleted one field and added another, so everybody's volume goes to 80. Keep the old names when you rename it again, like `#[pak(was = "volume", was = "loudness", default = 80)]`.

It works on types and variants too.

## Change a field type

A `u8` can become a `u32` or an `Option<u8>`. Changing it to a `String` breaks old files even with a `default`, because the field is there. `reset` throws the old value away.

```rust
#[derive(Pak)]
struct Save {
    name: String,
    #[pak(reset, default = "loud".into())]
    volume: String,
}
```

To convert it yourself keep `volume: Option<u8>` next to the new field and put `#[pak(default)]` on both. After `load`, use the old value from `save.volume.take()` to fill in the new field.

Watch out for units. When a field in `Save` goes from `Kmh { speed: f32 }` to `Mph { speed: f32 }` the fields still match and you'll read the old number as if nothing happened.

## Remove a variant

Put `#[pak(default)]` on the enum and a removed `Neon` comes back as `Dark`. Without it files with a `Neon` in them won't load.

```rust
#[derive(Pak, Default)]
#[pak(default)]
enum Theme {
    #[default]
    Dark,
    Light,
}
```

## When a file won't load

```rust
use pakke::PakReason;

match pakke::load_file::<Save>("bingo.save") {
    Ok((save, changes)) => play(save, changes),
    Err((error, report)) => match &error.reason {
        PakReason::NoFile { .. } => new_game(),
        PakReason::Empty | PakReason::CutOff { .. } | PakReason::Broken => restore_backup(),
        _ => println!("{report}"),
    },
}
```

`save_file` writes a new file and renames it over the old one, so a crash leaves you one of the two.

## Files you can make again

For thumbnails or an index use `save_cache`. It leaves the names and types out, so even a rename gives you `PakReason::OldCache` and you make it again.

```rust
let file = pakke::save_cache(&index)?;

let index = match pakke::load::<Index>(&file) {
    Ok((index, _)) => index,
    Err((error, _)) if matches!(error.reason, PakReason::OldCache { .. }) => build_index(),
    Err(error) => return Err(error),
};
```

## Rows with the same shape

With a thousand notes in a database, store `pakke::shape::<Note>()` once and `pakke::encode(&note)?` for each row. After an update give the saved shape to `old_shape`.

```rust
let old = pakke::old_shape::<Note>("notes", &shape)?;

for row in rows {
    let (note, changes) = old.decode(&row)?;
}
```

To store the row with today's shape, `old.convert(&row)?` gives you `(bytes, changes)`. `old.is_current()` says if you even have to.

## max_len

```rust
#[derive(Pak)]
#[pak(max_len = 65_536, max_items = 20_000)] // The whole message
struct Layout {
    #[pak(max_len = 32)] // Bytes of text, or items in a list
    name: String,
    windows: Vec<Window>,
}
```

`max_items` counts everything in all the lists together, because a few bytes can turn into 2 million empty items. A `Vec<u8>` doesn't count, so put a `max_len` on that one. The two on top do nothing when it's inside another message.

`pakke::max_len::<Layout>()` tells you how big to make the buffer. It won't compile unless you limit the whole message or pakke can work it out from the fields.

## Secrets

With the `zeroize` feature `#[pak(secret)]` hides a field in errors and `explain`. It's still plain text in the bytes.

```rust
use zeroize::Zeroizing;

#[derive(Pak)]
struct Login {
    name: String,
    #[pak(secret)]
    password: Zeroizing<String>,
}

let bytes = pakke::encode(&login)?; // Wiped when it's dropped
let login: Login = pakke::decode(&bytes)?;
```

A field with a `Login` in it needs the mark too or it won't compile. To hide a whole type everywhere put it on the type.

```rust
#[derive(Pak, zeroize::ZeroizeOnDrop)]
#[pak(secret)]
struct Key([u8; 32]);
```

Don't derive `Debug` on that one, it'll happily print the key. The bytes you read from a socket are yours to wipe.

[What can stay in memory](https://docs.rs/pakke/latest/pakke/derive.Pak.html#where-copies-can-stick-around)

## Sign or hash a value

Sign the bytes from `encode`. Use a `BTreeMap` there, a `HashMap` can give you different bytes for the same entries.

## no_std

```toml
pakke = { version = "0.0.3", default-features = false, features = ["macros"] }
```

You still need `alloc`. Don't decode recursive types from strangers on a small chip, you can run out of stack before pakke stops at 128 levels.
