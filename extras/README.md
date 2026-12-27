# Benchmarks

Run this in `extras/`.

```sh
cargo run --release
```

We check that we get the same `Vec` back before timing anything. Each encode gets a fresh buffer and each decode allocates a new `Vec` (including the names and tags, even for rkyv).

The sizes and times are for the whole list. We use the median CPU time per call over 25 rounds (on one core on Linux).

The [user IDs](src/bin/data.rs) run from 1 to 1,000 in order.
