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

On error, print the string in `(PakError, String)` to see which field failed. Use `pakke::explain_bytes::<Player>(&bytes)` to see how far `decode` got.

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

For a list of large `u64` player ids, send the slice as it is. When the same few ids repeat, pakke can [store each id once](format.md#repeated-values) and pack the indexes.

## When you connect

Exchange the protocol before sending the first message. Put `ToServer` first on both ends.

```rust
let ours = pakke::protocol::<(ToServer, ToClient)>();

if ours != theirs {
    return Err("different protocols");
}
```

Compare the whole string. The first line is `pakke wire 0` through 0.0.x, so build both ends with the same pakke. The rest describes both message types and their limits.

## Send the same message again

Pack the command once. Clones of `PakBytes` share the buffer.

```rust
use pakke::PakBytes;

#[derive(Pak)]
struct Request {
    id: u32,
    #[pak(max_len = 4096)]
    command: PakBytes<Command>,
}

let command = PakBytes::encode(&command)?;
let request = Request { id, command: command.clone() };
```

`pakke::protocol::<Request>()` includes `Command`, but `command` can hold up to 4,096 bytes of garbage. `request.command.decode()?` checks the command and its limits.

## Reuse a buffer

```rust
let mut bytes = Vec::new();

for positions in updates {
    bytes.clear(); // encode_into appends
    pakke::encode_into(&mut bytes, &positions)?;

    socket.send(&bytes)?;
}
```

If encoding fails, `encode_into` leaves your buffer as it was. When comparing sizes, `encode_into` can temporarily store the same list in the buffer twice, once as a table and once as rows.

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

## Round a float

A single `f32` takes 4 bytes and an `f64` takes 8. Pakke can already [pack a column of tenths](format.md#floats) as integers without losing a bit.

For a zoom setting we only care about hundredths. The `N` in `PakFixed<N>` is the number of steps per unit, so we use `PakFixed<100>`.

```rust
use pakke::{Pak, PakFixed};

#[derive(Pak)]
struct Window {
    #[pak(as = PakFixed<100>)]
    zoom: f32,
    #[pak(as = [PakFixed<10>; 2])]
    size: [f32; 2],
}
```

`zoom` stays an `f32` in your code. For 1.256 we send 126 steps (2 bytes) and you get 1.26 back. Each coordinate in `size` rounds to the nearest tenth.

Encoding fails for NaN, infinity and values larger than `2^50 / N` in magnitude. Halfway between steps we round to the even step.

The scale is part of the shape. `assert_shape` catches a change from `PakFixed<100>` to `PakFixed<1000>`. Keep the old type for existing saves because `load` can't convert a plain float or a different scale to `PakFixed<100>`.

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
            return Err("range start exceeds range end");
        }

        Ok(())
    }
}
```

If you already have a function taking `&Range` use its path (`#[pak(check = rules::range)]`). You can put `check` on individual fields.

## Implement Pak

An angle fits in a `u8` if you're fine with steps of 1.4 degrees, and 360 wraps around to 0 by itself (2 bytes including the length pakke adds for a handwritten type).

```rust
use pakke::{Encode, Pak, PakError, Reader, Writer};

struct Angle(f32);
impl Encode for Angle {
    type Bytes = Vec<u8>;

    const VERSION: usize = 1;

    fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError> {
        let turn = (self.0 / 360.0 * 256.0).round() as i32 as u8;
        writer.write(&turn)
    }
}
impl Pak for Angle {
    fn decode_data(reader: &mut Reader<'_>) -> Result<Self, PakError> {
        let turn: u8 = reader.read()?;
        Ok(Self(f32::from(turn) / 256.0 * 360.0))
    }
}
```

`assert_shape` only sees the full module path and `VERSION` for a handwritten type. Bump `VERSION` whenever you change the format (including the types inside yours).

If you call `pakke::encode` inside `encode_data`, leave room in `max_len`. The same value can use more bytes inside a `Vec` than when you encode it on its own.

`assert_bytes` catches changes to the bytes themselves.

```rust
pakke::assert_bytes("angle.txt", &Angle(90.0));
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

If you can rebuild the index, `save_cache` stores the file format version and a hash (18 bytes) in place of the shape.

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

`old.convert(&row)?` returns `(bytes, changes)`. Save the new shape with the converted rows.

`old.is_current()` means you can skip rewriting. A stricter `check` can reject a row without changing its shape, so keep using `old.decode` or `old.convert` for `#[pak(reset)]`.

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

Limit each string with `item(max_len = 32)`. Use `key` and `value` for maps.

```rust
#[derive(Pak)]
struct Room {
    #[pak(max_len = 10, item(max_len = 32))] // 10 tags of 32 bytes
    tags: Vec<String>,
    #[pak(key(max_len = 32), value(item(max_len = 4_096)))]
    drawings: HashMap<String, Vec<Vec<u8>>>,
    #[pak(max_len = 64, item(1(max_len = 200)))] // 1 is the Vec<Person>
    members: Option<Arc<Vec<(u64, Vec<Person>)>>>,
    #[pak(max_len = 200)] // The text in the Err
    ended: Result<(), String>,
}
```

If you send a `Vec<Layout>` only the 32 byte limit on `name` applies. Put the message limits on a struct around the `Vec`.

Use `pakke::max_len::<Layout>()` for your buffer size. It won't compile unless you limit the whole message or pakke can work it out from the fields. If you have the value, `pakke::encoded_len(&layout)?` is the exact size.

`pakke::longest_len(&message)?` counts numbers at their widest and strings at their `max_len` (current byte length without a limit). Put the next row in the list before asking if it fits. Padding and handwritten encoders can put you over the estimate.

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

Send with `encode`. Its bytes can change between versions. Sign or hash `pakke::encode_to_sign(&value)?` on both sides.

`encode_to_sign` rejects `HashMap` and `HashSet` because order can change. Use `BTreeMap` or `BTreeSet`. It rejects `SystemTime` because Windows rounds it. Use the `Duration` since `UNIX_EPOCH`.

The type isn't in the bytes, so sign `("invite", &invite)` when one key signs different things.

## no_std

```toml
pakke = { version = "0.0.5", default-features = false, features = ["macros"] }
```

You need `alloc`. Don't decode untrusted recursive data on a small chip, you can run out of stack before 128 levels. Encoding a recursive value with handwritten types can use far more memory than the value itself.
