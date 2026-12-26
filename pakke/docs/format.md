# How the bytes work

```rust
#[derive(Pak)]
struct Point {
    x: u16,
    y: i16,
}

let point = Point { x: 300, y: -3 };
println!("{}", pakke::explain(&point)?);
```

```text
         Point
ac 02      x: u16 = 300
05         y: i16 = -3
```

There's no names or types in there, just the fields in order. That's why it's small and why you can't read it without knowing it's a `Point`.

A number uses 7 bits of each byte and the top bit says there's more coming (LEB128). `ac` has it set, so we take 44 from there and 2 × 128 from the next byte. `-3` would be huge like that, so signed numbers take turns, 0, -1, 1, -2, 2, -3 (zigzag), and -3 ends up as 5.

`u8`, `i8` and floats are just their bytes. Text gets its length in front. An `Option` starts with 0 or 1 and an enum with the number of its variant.

```text
01 02 c3 b8    Some("ø")
01 04 05       Command::Move(Point { x: 4, y: -3 }), the second variant
```

A handwritten `Pak` or a secret also gets its length in front, so pakke can check that you read all of it.

## Lists

The number in front of a list is the length times two. The spare bit says if it's a table.

```text
06 ff 00 7f    vec![-1i8, 0, 127], so 3 items one by one
06 05          vec![true, false, true], bools are a bit each
21 41 07       vec![7u64; 16]
```

`21` is 33, so 16 items and a table. Lists usually become one at 32 items, or 16 for plain `u64`s.

In a table all the `x` go together and then all the `y`, so we can pack each column differently. Here's 32 points where `x` counts up and `y` is always -3.

```text
41          32 points in a table
82 00 02    x starts at 0 and goes up by 1
41 05       y is always -3
```

The first byte of a column says how it's packed and how many bits each number gets. `82` is a start and a step with 0 bits left for the rest, `41` is a number to add to all of them, also with 0 bits. When only a few numbers are big they go in a list after the others, so one of them doesn't make the whole column wide.

[The packing](../src/table/plan.rs)

[Bytes for the common types](../tests/format.rs)

## Files

`save` puts the names and types in front and a checksum at the end. This is a `Save` with the name `BingoManden`.

```text
ff 70 61 6b    ff and "pak"
3a             58 bytes after this one
29             41 bytes of shape
66 6f 72 …     "format 0", "struct Save", "Save.name: String"
0b 42 69 …     The message, same as from encode
34 e9 b1 99    CRC-32 of everything above
```

`load` compares that shape with your type, and that's how it can still read the file after you change something. `save_cache` keeps a hash of the shape without the limits. You can change a limit if the data still fits, but even a rename means making the cache again.

## Bad input

`decode` refuses a bool of 2, a variant that isn't there, broken UTF8, a map with the same key twice or anything after the message except padding (`pad` followed by zeros).

A few bytes can claim to be a list with millions of items. The reader gets 16 MiB plus 512 bytes for every byte of input and says no when a message needs more. It also stops at 128 levels of nesting, sooner for big types.
