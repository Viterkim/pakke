# pakke-macros

`#[derive(Pak)]` comes with [pakke](https://docs.rs/pakke).

```rust
use pakke::Pak;

#[derive(Pak)]
struct Player {
    #[pak(max_len = 32)] // 32 bytes of UTF8 on encode and decode
    name: String,
    score: u32,
}
```

[All the `#[pak(...)]` attributes](https://docs.rs/pakke/latest/pakke/derive.Pak.html)
