#![forbid(unsafe_code)]
#![doc = include_str!("../README.md")]

mod derive;
mod names;
mod path;

use proc_macro::TokenStream;
use syn::{DeriveInput, parse_macro_input};

/// Derives `Encode` and `Pak` for a struct or enum.
///
/// A field like `name: &'a str` only supports encoding. Decode into a struct with `name: String`
/// and keep the same struct name if you compare `shape()`. Use `Cow<'a, str>` to encode and decode with one type.
///
/// # Attributes
///
/// ## Fields
///
/// * `#[pak(skip)]` skips the field on encode and uses `Default::default()` on decode.
/// * `#[pak(as = String)]` writes with `Display` and reads with `FromStr`.
/// * `#[pak(as = u32)]` uses `TryInto` and `TryFrom` (or `Into` and `From`). Pakke clones the field
///   unless it can convert a reference. `Option`, `Vec` and arrays convert each item, like `as = [PakFixed<10>; 2]`
///   on a `[f32; 2]`.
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
/// * `#[pak(as = u32)]` encodes and decodes every occurrence of this type as a `u32`.
/// * `#[pak(remote = mouse::Button)]` on your copy (`SavedButton`) generates both conversions for
///   `#[pak(as = SavedButton)]`. Copy every field and variant, including `#[non_exhaustive]` on enums
///   so unknown variants fail on encode.
/// * `#[pak(max_len = 4096)]` limits the message to 4096 bytes. With `as`, the limit applies to the
///   converted string or list wherever you use the type.
/// * `#[pak(max_items = 500)]` allows 500 items total across all lists, maps and sets in the message.
///   Use `max_len` on a `Vec<u8>` field because its bytes don't count toward `max_items`.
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
/// * `#[pak(was = "volume")]` tells `load` and `old_shape` the old name of a field, variant or type.
///   Without `was`, Pakke treats a renamed field as new.
/// * `#[pak(default)]` uses the field's `Default` for a missing field. On a struct, Pakke fills in missing
///   fields from the struct's `Default`. On an enum, Pakke replaces removed variants with the enum's default.
/// * `#[pak(default = 80)]` sets the value for a missing field. Any expression works, like `loudness()`.
/// * `#[pak(reset)]` uses the default when the old value no longer fits or fails a `check` or `TryFrom`.
///   `default` alone only covers missing fields. For changes inside a secret or a map key put `reset`
///   on the whole secret or map field. Pakke rejects the file if two keys collide.
///
/// # Secrets
///
/// Enable the `zeroize` feature. Pakke encodes messages containing secrets into `PakSecretBytes`.
/// The bytes are still plaintext and your own `Debug` can print the password.
///
/// A `password: Zeroizing<String>` field requires `#[pak(secret)]`. When `Login` contains the password,
/// mark each `login: Login` field as well. Pakke only hides the password unless you put
/// `#[pak(secret)]` on `Login` itself to hide the whole login.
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
/// ## Copies that may remain in memory
///
/// `PakSecretBytes` wipes its buffer on drop. Pakke wipes temporary buffers and partially decoded fields
/// with the exceptions below. Wipe the input bytes, the decoded value and any copies you make in
/// `TryFrom` or `FromStr`, including copies in errors.
///
/// * Bytes `load_file` reads before an I/O error, or the old buffer after resizing while reading a pipe.
/// * Map keys, set items and copies left behind when a `BTreeMap` grows.
/// * Fields already read when decoding a generic struct or type alias fails.
/// * The stack and unused space in a `PakError`.
/// * Unused space in a small enum variant when an array key is inside or next to the enum. Use a `Vec` for the key.
/// * The value `decode_data` returns if bytes remain unread. Pakke rejects the message and drops the value.
///   Derive `ZeroizeOnDrop` to wipe the value on drop. `Zeroize` alone won't wipe it.
#[proc_macro_derive(Pak, attributes(pak))]
pub fn pakke(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);

    derive::expand(input)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}
