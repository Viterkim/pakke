#![forbid(unsafe_code)]
#![doc = include_str!("../README.md")]

mod derive;
mod names;
mod path;

use proc_macro::TokenStream;
use syn::{DeriveInput, parse_macro_input};

/// Derive `Encode` and `Pak` for a struct or enum.
///
/// With `name: &'a str` you only get `Encode`. Decode into a struct with `name: String`
/// (same struct name if you compare `shape()`), or use `Cow<'a, str>` for both.
///
/// # Attributes
///
/// ## Fields
///
/// * `#[pak(skip)]` leaves the field out and fills it with `Default::default()` on decode.
/// * `#[pak(as = String)]` writes with `Display` and reads with `FromStr`.
/// * `#[pak(as = u32)]` uses `TryInto` and `TryFrom` (or `Into` and `From`). Pakke clones the field
///   unless it can convert a reference.
/// * `#[pak(max_len = 32)]` limits a string to 32 bytes or a list to 32 items on encode and decode,
///   including inside `Option`, `Result`, `Box`, `Rc` and `Arc`.
/// * `#[pak(item(max_len = 32))]` on a `Vec<String>` limits each string to 32 bytes.
///   You can nest `item`, `key`, `value`, `ok`, `err`, `some` and tuple indices like `1(max_len = 32)`.
/// * `#[pak(check = validate)]` calls `.validate()` on encode and decode. An `Err` rejects the field.
///   For a free function use its path, like `rules::range`.
/// * `#[pak(secret)]` hides the value in errors and `explain`. See [Secrets](#secrets).
///
/// ## Structs and enums
///
/// * `#[pak(as = u32)]` sends this type as a `u32` everywhere.
/// * `#[pak(remote = mouse::Button)]` on your copy (`SavedButton`) generates both conversions for
///   `#[pak(as = SavedButton)]`. Copy every field and variant, including `#[non_exhaustive]` on enums
///   so unknown variants fail on encode.
/// * `#[pak(max_len = 4096)]` limits the message to 4096 bytes. With `as` it limits the string or list
///   wherever you use the type.
/// * `#[pak(max_items = 500)]` allows 500 items total across all lists, maps and sets in the message.
///   A `Vec<u8>` doesn't count, use `max_len` on that field.
/// * `#[pak(check = validate)]` checks the whole struct or enum, e.g. `from <= to`.
/// * `#[pak(secret)]` hides the whole type in errors and `explain`.
/// * `#[pak(bound = "T: Pak")]` replaces the inferred bounds. Put it on both `Node<T>` and `Kids<T>`
///   for mutual recursion (E0275). With `#[pak(bound = "")]` you can have a field that only
///   implements `Encode` if you never decode the type.
/// * `#[pak(crate = my_lib::pakke)]` points to a reexport. Renamed dependencies and `aktor::pakke` work without it.
///
/// Message limits on `Player` don't apply when you send a `Vec<Player>`.
///
/// # Reading old files
///
/// * `#[pak(was = "volume")]` lets `load` and `old_shape` follow a renamed field, variant or type.
///   Without it a renamed field counts as a new one.
/// * `#[pak(default)]` fills in a missing field with its `Default`. On a struct, missing fields come
///   from the struct's `Default`. On an enum, removed variants become the enum's default.
/// * `#[pak(default = 80)]` or any expression in place of `80`, like `loudness()`.
/// * `#[pak(reset)]` uses the default when the old value no longer fits or fails a `check` or `TryFrom`.
///   `default` alone only covers missing fields. For changes inside a secret or a map key put `reset`
///   on the whole secret or map field. A collision between two keys still fails the load.
///
/// # Secrets
///
/// Enable the `zeroize` feature. Messages with secrets encode to `PakSecretBytes`.
/// The bytes are still plaintext and your own `Debug` can print the password.
///
/// Put `#[pak(secret)]` on `password: Zeroizing<String>` or it won't compile. If the password is in
/// `Login`, mark the `login: Login` field as well. This only hides the password. To hide the whole
/// login put `#[pak(secret)]` on `Login` itself.
///
/// `ZeroizeOnDrop` alone won't hide anything. On a type with only numbers and text,
/// mark the type or the secret fields.
///
/// A secret field needs `Zeroize` unless its type is already a secret. With `as` the new type has to
/// be secret, like `#[pak(secret, as = Zeroizing<String>)]`.
///
/// Pakke hides error text from `check`, `TryFrom` and `FromStr` on secrets.
/// Watch out for your own `Encode` and conversions. You can leak a password in the `u32`
/// you convert a `Login` to, or through `Display` with `#[pak(as = String)] password: T` in a `Login<Password>`.
///
/// ## Where copies can stick around
///
/// `PakSecretBytes` wipes itself on drop. Pakke wipes temporary buffers and partially decoded fields
/// with the exceptions below. Wipe the input bytes, the decoded value and any copies you make in
/// `TryFrom` or `FromStr`, including the ones in your error.
///
/// * The first bytes `load_file` reads before an IO error, or an old buffer if it grows while reading a pipe.
/// * Map keys, set items and copies left behind when a `BTreeMap` grows.
/// * Fields already read when decoding a generic struct or type alias fails.
/// * The stack and unused space in a `PakError`.
/// * Spare bytes in a small enum variant when an array key is in or next to the enum. Use a `Vec` for the key there.
/// * A value returned by `decode_data` with unread bytes. Decode fails and drops the value.
///   Derive `ZeroizeOnDrop` to wipe it, `Zeroize` alone won't.
#[proc_macro_derive(Pak, attributes(pak))]
pub fn pakke(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);

    derive::expand(input)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}
