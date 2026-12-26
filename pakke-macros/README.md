# pakke-macros

Add [pakke](https://docs.rs/pakke) to your project. It already comes with the derive.

```rust
use pakke::Pak;

#[derive(Pak)]
struct Player {
    #[pak(max_len = 32)]
    name: String,
    score: u32,
}
```

That's 32 bytes of UTF8. Pakke rejects a longer name both when you send the player and when you read one.

[All the `#[pak(...)]` attributes](https://docs.rs/pakke/latest/pakke/derive.Pak.html)
