# Changelog

## 0.0.3

* `save_file` and `load_file`, or `save` and `load` for just the bytes. Old files still open after you change the type
* `save_cache` for files you can make again
* `old_shape` reads database rows from before an update, `compare_shape` says what changed
* `reset` throws away an old value that doesn't fit anymore, `default` only fills in what's missing
* A field with a `Zeroizing` in it needs `#[pak(secret)]`, and `encode` gives you bytes that wipe themselves
* `remote` for enums and structs from other crates, `as` on a whole type, `check`
* `max_len` and `max_items` for the whole message, `max_len::<T>()` and `encoded_len`
* `impl Encode` needs a `type Bytes`
* Lists of big things like pictures are a lot faster

## 0.0.2

Redo.

## 0.0.1

Initial.
