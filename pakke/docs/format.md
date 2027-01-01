# How the bytes work

You can see where each byte comes from with `pakke::explain`.

```rust
use pakke::Pak;

#[derive(Pak)]
struct Point {
    x: u16,
    y: i16,
}

fn main() -> Result<(), (pakke::PakError, String)> {
    let point = Point { x: 300, y: -3 };
    println!("{}", pakke::explain(&point)?);
    Ok(())
}
```

```text
         Point
ac 02      x: u16 = 300
05         y: i16 = -3
```

`decode::<Point>` knows the fields and their order so we start right away with `x`.

For integers wider than 8 bits we use 7 bits per byte (LEB128). The top bit in `ac` means there's another byte, so `ac 02` is 44 + 2 × 128 = 300.

If it's signed we count `0, -1, 1, -2, 2, -3` as `0, 1, 2, 3, 4, 5` first (zigzag) so small negative numbers fit in one byte.

`i8` and `u8` are always one byte and floats are little endian.

An enum starts with the variant number (counting from 0) and then its fields. So `None` is just 0 and `Some` is 1 followed by the value. A string starts with the length of the UTF8 in bytes.

```text
01 02 c3 b8    Some("ø")
01 04 05       Command::Move(Point { x: 4, y: -3 }), the second variant
```

We put a length in front of secrets and handwritten types to check that you read all the bytes.

`encode` leaves the version and shape out of the message. Compare `pakke::protocol::<Point>()` when you connect. It starts with `pakke wire 0` (the number is `pakke::WIRE_VERSION`) followed by the shape on the next lines.

## Lists

We write twice the number of items as a varint and add 1 if it's a table.

```text
06 ff 00 7f    vec![-1i8, 0, 127], so 3 items one by one
06 05          vec![true, false, true], bools are a bit each
21 41 07       vec![7u64; 16]
```

`0x21` is 33 so that's 16 items in a table. `41` means add a base (`07`) to every value and use 0 bits per item.

We usually pack at 32 items (16 for `u64`), or earlier if we count 256 items including nested lists.

Here's a whole `Vec` of 32 points in 6 bytes.

```text
41          32 points in a table
82 00 02    x starts at 0 and steps by 1
41 05       y is always -3
```

Each field has its own column. `82` means start and step (+1 zigzags to `02`), `41` is a base. Both use 0 bits per item here.

Numbers needing extra bits can go after the column as exceptions. `81` means a byte length followed by plain varints.

### Floats

For 32 `f64` values from 0.0 to 3.1 in tenths, we can pack the integers 0 through 31 and divide by 10 on decode.

```text
41             32 floats in a table
c2 0a          Scaled column, divisor 10
82 00 02       Start at 0 and step by 1
00             0 bytes of corrections
```

Division won't always give us the original bits. For example, `0.1_f64 + 0.2` differs from `3.0 / 10.0`. We store the XOR of the two bit patterns for each value that needs correcting. This keeps every bit of an `f32` or `f64`, including the sign of zero and NaN payloads.

`#[pak(as = PakFixed<N>)]` rounds to the nearest `1 / N`. We send the step count as a signed `i64` and keep `N` in the shape. There's no correction.

### Repeated values

For `[1u64 << 62, 5].repeat(16)` we only need one bit per row to say which of the two values to use.

```text
41                         32 values in a table
80 02                      2 distinct values
40                         64 bits each
00 00 00 00 00 00 00 40    1 << 62
05 00 00 00 00 00 00 00    5
01 aa aa aa aa             1 bit per index, alternating 0 and 1
```

Pakke can do this for numeric columns at least 32 bits wide with up to 256 distinct values. It packs the values and the indexes as two columns and uses them only if they save space.

[The packing](../src/table/plan.rs)

[Bytes for the common types](../tests/format.rs)

## Files

Here's what `save` writes for a `Save` with just the name `BingoManden`.

```text
ff 70 61 6b    ff and "pak"
3a             58 bytes after this one
29             41 bytes of shape
66 6f 72 …     "format 0", "struct Save", "Save.name: String"
0b 42 69 …     The message, same as from encode
34 e9 b1 99    CRC-32 of everything above
```

After the first line of the shape we write how many bytes to copy from the previous line, then the rest of the line including the newline. `load` compares that shape with your type to see which fields to move, skip or fill in.

`save_cache` keeps the first line and replaces the rest with `ff` and a hash. Even renaming a field invalidates the cache (limits aren't in the hash so you can change those if the data still fits).

## Bad input

`decode` rejects a 2 for a bool, unknown variants, invalid UTF8 and duplicate map keys. After the message you can only have padding (`pad` followed by zeros).

A few bytes can ask for millions of items so `decode` limits estimated memory use to 16 MiB plus 512 bytes per input byte. It stops at 128 levels of nesting (sooner for big types).
