# 0.0.5

`pakke::protocol` now starts with `pakke wire 0` instead of the crate version. It stays 0 through 0.0.x, so it won't tell you when two releases pack differently. Use the same pakke on both ends.

Pakke can pack `f32` and `f64` columns as integers without losing a bit and store repeated wide values once per column. To round a float to hundredths, use `#[pak(as = PakFixed<100>)]`.

# 0.0.4

Added `pakke::protocol`. In 0.0.4 its first line used the crate version.

There's `PakBytes<T>` now when you want to send a message you already packed, and `encode_to_sign` for bytes you can sign or hash across versions. You can also call `longest_len` to check how big a value can get before encoding it.

Change `encode_into::<T>(..)` to `encode_into(..)`, you don't pass the type argument anymore.

If a message is longer than its own `max_len` you get `PakReason::MessageTooLong` now (`MaxLen` is just for fields).

You can put `max_len` on `Result`, `Box`, `Rc` and `Arc` fields now, and `item(max_len = 32)` to limit each string in a list.

Some `assert_shape` tests will fail once, delete the file and run them again.

# 0.0.3

Added `save_file` and `load_file` (`save` and `load` for bytes).

`decode_from` is gone. Use `let old = old_shape::<Note>("notes", &shape)?;` once, then `old.decode(&row)` for each row. Shapes from 0.0.2 won't load.

`default` only fills in missing fields now. Use `reset` to discard values that no longer fit.

Fields containing `Zeroizing` need `#[pak(secret)]`. The `PakSecretBytes` you get from `encode` wipe themselves on drop.

In your own `impl Encode` add `type Bytes = Vec<u8>;` (`PakSecretBytes` for secrets).

# 0.0.2

Redo.

# 0.0.1

Initial.
