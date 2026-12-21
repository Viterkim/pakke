# pakke-macros

Macros for [pakke](https://docs.rs/pakke), you use this through the `pakke` crate.

```rust
use pakke::Pak;

#[derive(Pak)]
struct Player {
    #[pak(max_len = 32)]
    name: String,
    score: u32,
}
```
