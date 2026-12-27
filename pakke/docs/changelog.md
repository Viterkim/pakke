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
