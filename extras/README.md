# Benchmarks

Run this in `extras/` to get the numbers for your machine.

```sh
cargo run --release
```

The sizes and times are for the whole list. Each library makes a fresh buffer on encode and builds a new `Vec` of the same values on decode. So even with rkyv we're paying to allocate all those names and tags. Reading a field straight out of the archive would be a different benchmark.

We check that we got the same values back before we start timing. Encode and Decode each show the median CPU time per call over 25 rounds.

The [users](src/bin/data.rs) have IDs from 1 to 1,000 in order. Try your own IDs there before you count on getting the same size with random ones.
