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

If either fails you get a `(PakError, String)`. Print the string to see which field failed, or `pakke::explain_bytes::<Player>(&bytes)` to see how far `decode` got.

[All derive attributes](https://docs.rs/pakke/latest/pakke/derive.Pak.html#attributes)

## Borrowed data

Just send a slice for a `Vec`.

```rust
let bytes = pakke::encode(&players[10..20])?;
let team: Vec<Player> = pakke::decode(&bytes)?;
```

If you have a `[Player; 10]` use `&array[..]` (arrays leave out the length).

To borrow on send and decode into the same struct use `Cow` (`decode` returns `Cow::Owned`).

```rust
use std::borrow::Cow;

#[derive(Pak)]
struct Joined<'a> {
    room: Cow<'a, str>,
    players: Cow<'a, [Player]>,
}
```

Plain `&str` and `&[Player]` fields only work for sending. Decode into a struct with `String` and `Vec<Player>` in the same order (same struct name if you compare shapes).

## Reuse a buffer

```rust
let mut bytes = Vec::new();

for positions in updates {
    bytes.clear(); // encode_into appends
    pakke::encode_into(&mut bytes, &positions)?;

    socket.send(&bytes)?;
}
```

`encode_into` keeps the original contents on error. Leave about 100 bytes spare to avoid growing the buffer.

## Types from other crates

For `jiff`, `uuid` and `arrayvec` enable the feature with the same name.

If your type can parse its own `Display` output (`FromStr`) you can just use `as = String`.

```rust
#[derive(Pak)]
struct Download {
    #[pak(as = String)]
    from: url::Url,
    #[pak(skip)]
    received: usize,
}
```

`skip` uses `Default::default()` on decode, so `received` starts at 0.

Other types like `#[pak(as = u32)]` use `TryInto<u32>` and `TryFrom<u32>` (or `Into` and `From`). If you implement the conversion on a reference we don't have to clone the field.

Or copy the definition and let `remote` write both conversions.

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

Include all fields and variants and copy `#[non_exhaustive]` on enums (unknown variants fail on encode).

## Check a value

`check` runs on encode and decode.

```rust
#[derive(Pak)]
#[pak(check = validate)]
struct Range {
    from: u64,
    to: u64,
}
impl Range {
    fn validate(&self) -> Result<(), &'static str> {
        if self.from > self.to {
            return Err("it goes backwards");
        }

        Ok(())
    }
}
```

If you already have a function taking `&Range` use its path (`#[pak(check = rules::range)]`). You can put `check` on individual fields.

## Implement Pak

A volume from 0.0 to 1.0 in steps of 0.005 fits in a `u8` (2 bytes including the length pakke adds for a handwritten type).

```rust
use pakke::{Encode, Pak, PakError, Reader, Writer};

struct Volume(f32);
impl Encode for Volume {
    type Bytes = Vec<u8>;

    const VERSION: usize = 1;

    fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError> {
        let volume = (self.0 * 200.0) as u8;
        writer.write(&volume)
    }
}
impl Pak for Volume {
    fn decode_data(reader: &mut Reader<'_>) -> Result<Self, PakError> {
        let volume: u8 = reader.read()?;
        Ok(Self(f32::from(volume) / 200.0))
    }
}
```

`assert_shape` only sees the full module path and `VERSION` for a handwritten type. Bump `VERSION` whenever you change the format (including the types inside yours).

If you want a test for the bytes themselves

```rust
pakke::assert_bytes("volume.txt", &Volume(0.5));
```

## Rename a field

Put the old name in `was` to keep [the volume from the file](../../README.md#save-a-file).

```rust
#[derive(Pak)]
struct Save {
    name: String,
    #[pak(was = "volume", default = 80)]
    loudness: u8,
}
```

Without `was` all the old saves would load with volume 80. You can rename types and variants the same way.

Keep all the old names if you rename it again (`#[pak(was = "volume", was = "loudness", default = 80)]`).

To read a `(u8, u8)` into a struct put `#[pak(was = "0")]` and `#[pak(was = "1")]` on its fields.

## Change a field type

`load` can read the old `u8` into a `u32` or an `Option<u8>`. If you need a `String` and you're ok with losing the number, use `reset`.

```rust
#[derive(Pak)]
struct Save {
    name: String,
    #[pak(reset, default = "loud".into())]
    volume: String,
}
```

`default` alone won't do it, the field isn't missing! `reset` also covers a failed `check` or a stricter `max_len`.

To convert it yourself keep `volume: Option<u8>` alongside `loudness: String` (both `#[pak(default)]`) and use `save.volume.take()` to fill in `loudness`.

Don't rely on the type name for units. Inside `Save`, `Kmh { speed: f32 }` and `Mph { speed: f32 }` still match on `speed` (100 km/h would load as 100 mph).

## Remove a variant

Only files with `Theme::Neon` break if you remove `Neon`. To read those as `Dark` give the enum a default.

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

`save_file` writes to a temporary file first so you still have the old one if you crash halfway through.

## Files you can make again

If you can rebuild the index, `save_cache` saves just the version and hash (18 bytes) in place of the shape.

```rust
use pakke::PakReason;

let file = pakke::save_cache(&index)?;

let index = match pakke::load::<Index>(&file) {
    Ok((index, _)) => index,
    Err((error, _)) if matches!(error.reason, PakReason::OldCache { .. }) => build_index(),
    Err(error) => return Err(error),
};
```

Renaming a field invalidates the cache (including renames with `was`). You can change limits if the data fits.

## Rows with the same shape

Save `pakke::shape::<Note>()` for the whole table and just `pakke::encode(&note)?` for each row.

```rust
let old = pakke::old_shape::<Note>("notes", &shape)?;

for row in rows {
    let (note, changes) = old.decode(&row)?;
}
```

If you're rewriting the table, `old.convert(&row)?` returns `(bytes, changes)`. Save the new shape along with the rows (you can skip rewriting them if `old.is_current()`).

## max_len

```rust
#[derive(Pak)]
#[pak(max_len = 65_536, max_items = 20_000)]
struct Layout {
    #[pak(max_len = 32)] // Bytes of text, or items in a list
    name: String,
    windows: Vec<Window>,
}
```

`max_items` limits all the lists, maps and sets together (a few bytes can decode to 2 million empty items). Use `max_len` for `Vec<u8>`, byte buffers don't count.

If you send a `Vec<Layout>` only the 32 byte limit on `name` applies. Put the message limits on a struct around the `Vec`.

Use `pakke::max_len::<Layout>()` for your buffer size. It won't compile unless you limit the whole message or pakke can work it out from the fields. If you have the value, `pakke::encoded_len(&layout)?` is the exact size.

## Secrets

Enable `zeroize` and put `#[pak(secret)]` on the password to hide it in errors and `explain`.

```rust
use zeroize::Zeroizing;

#[derive(Pak)]
struct Login {
    name: String,
    #[pak(secret)]
    password: Zeroizing<String>,
}

let bytes = pakke::encode(&login)?;
let login: Login = pakke::decode(&bytes)?;
```

It's still plaintext! `encode` returns a `PakSecretBytes` that wipes itself on drop and `Zeroizing` does the same for the password. Wipe other copies yourself (including what you read from the socket).

If you have a `login: Login` field it needs `#[pak(secret)]` or it won't compile. Only the password is hidden.

To hide the whole type put `secret` on the type itself (enable `derive` on `zeroize` for `ZeroizeOnDrop`).

```rust
#[derive(Pak, zeroize::ZeroizeOnDrop)]
#[pak(secret)]
struct Key([u8; 32]);
```

Don't derive `Debug` on `Key`, it'll print the key.

[What can stay in memory](https://docs.rs/pakke/latest/pakke/derive.Pak.html#where-copies-can-stick-around)

## Sign or hash a value

If you're signing the bytes use a `BTreeMap`. The same entries in a `HashMap` can come out in a different order.

## no_std

```toml
pakke = { version = "0.0.3", default-features = false, features = ["macros"] }
```

You still need `alloc`. On a small chip you can run out of stack before pakke hits its limit of 128 levels, so don't decode recursive types from untrusted input there.
