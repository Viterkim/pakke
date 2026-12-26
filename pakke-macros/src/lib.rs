#![forbid(unsafe_code)]
#![doc = include_str!("../README.md")]

mod derive;
mod names;
mod path;

use proc_macro::TokenStream;
use syn::{DeriveInput, parse_macro_input};

/// Derive `Encode` and `Pak` on a struct or enum.
///
/// A type with a field like `name: &'a str` only gets `Encode`. Read it into a struct with `name: String`,
/// and give both structs the same name if you compare their `shape()`.
///
/// # Attributes
///
/// On a field:
///
/// * `#[pak(skip)]` leaves the field out and gives you its `Default` on read.
/// * `#[pak(as = String)]` sends it as text with `Display`, and `FromStr` has to be able to read that back.
/// * `#[pak(as = u32)]` converts with `TryInto` and `TryFrom`, or `Into` and `From`. It clones the field unless it can convert a reference.
/// * `#[pak(max_len = 32)]` limits the bytes in a text or the items in a list, on encode and decode.
/// * `#[pak(check = validate)]` calls the field's `validate` method on encode and decode, an `Err` rejects the value. For a free function give its path, like `rules::range`.
/// * `#[pak(secret)]` hides the value in errors and `explain`, and `encode` returns `PakSecretBytes`. Needs the `zeroize` feature.
///
/// On the type:
///
/// * `#[pak(as = u32)]` sends it as a `u32` everywhere, so the fields don't need an `as`.
/// * `#[pak(remote = mouse::Button)]` on your own copy, `SavedButton`, makes the conversions both ways. Fields then use `#[pak(as = SavedButton)]`. Copy every field and variant, and an enum's `#[non_exhaustive]` so a variant you don't have fails on encode.
/// * `#[pak(max_len = 4096)]` limits the bytes of the whole message. Next to an `as` it limits the text or list, wherever you use the type.
/// * `#[pak(max_items = 500)]` limits the items in all lists, maps and sets together. A `Vec<u8>` doesn't count, put a `max_len` on that field.
/// * `#[pak(check = validate)]` is for fields that depend on each other.
/// * `#[pak(secret)]` hides the whole type everywhere.
/// * `#[pak(bound = "T: Pak")]` replaces the bounds pakke comes up with. Types that hold each other, like `Node<T>` and `Kids<T>`, need it on both (E0275). An empty one also allows a field that can only be sent, as long as nobody reads the type.
/// * `#[pak(crate = my_lib::pakke)]` points to a reexport. Renamed dependencies and `aktor::pakke` work without it.
///
/// The message limits only count on the type you send. On a `Descriptor` in a `Vec<Descriptor>` they do nothing.
///
/// # Reading old files
///
/// For `load`, and rows you read with `old_shape`:
///
/// * `#[pak(was = "volume")]` keeps the value when you rename a field, variant or type. Without it the renamed field counts as a new one.
/// * `#[pak(default)]` uses the `Default` when the field is missing. On a struct missing fields come from the struct's `Default`, on an enum removed variants become the default variant.
/// * `#[pak(default = 80)]` takes any expression, including a call like `loudness()`.
/// * `#[pak(reset)]` replaces an old value that no longer fits or that a `check` or `TryFrom` rejects, with the field's default. A `default` alone doesn't do that. For a change inside a secret or a map key put it on the field with the whole secret or map.
///
/// # Secrets
///
/// The bytes are still plaintext, and your own `Debug` can print the password.
///
/// Pakke wipes its own buffers, half decoded fields and `PakSecretBytes`. You have to wipe the decoded value and the bytes you
/// read it from.
///
/// A field with a secret anywhere in its type, like a `Zeroizing<String>`, doesn't compile without `#[pak(secret)]`. Only the
/// secret in there is hidden. A type with `ZeroizeOnDrop` and only numbers and text needs the mark on the type. What you mark
/// needs `Zeroize`, unless its type is already a secret.
///
/// Send a secret `as` another secret, like `#[pak(secret, as = Zeroizing<String>)]`. Any other `as` on it doesn't compile.
/// Errors leave out what your `check`, `TryFrom` or `FromStr` said when there's a secret in the type.
///
/// Pakke can't see these:
///
/// * A secret that a handwritten type keeps for itself.
/// * A password that your own conversion puts in the open, like in the `u32` you send a `Login` as.
/// * What a `T` prints. With `#[pak(as = String)] password: T` a `Login<Password>` can send the password in the open.
/// * What your `TryFrom` or `FromStr` does with a secret. Wipe your copies there, also the ones in your error.
///
/// ## Where copies can stick around
///
/// * Map keys, set items and copies left behind when a `BTreeMap` grows.
/// * Fields already read when decoding a generic struct or type alias fails.
/// * The stack and unused space in a `PakError`.
/// * An enum with an array key in it or next to it, where a smaller variant has spare room. Use a `Vec` for the key there.
/// * A handwritten type with `Zeroize` and no `ZeroizeOnDrop` that leaves some of its bytes unread. Decode fails then, and nobody wipes what it did read.
#[proc_macro_derive(Pak, attributes(pak))]
pub fn pakke(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);

    match derive::expand(input) {
        Ok(tokens) => tokens.into(),
        Err(error) => error.to_compile_error().into(),
    }
}
