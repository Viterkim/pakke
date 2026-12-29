# Benchmarks

Run this in `extras/`.

```sh
cargo run --release
```

We check the decoded `Vec` before timing. Each encode starts with a fresh buffer and each decode allocates a new `Vec` (including names and tags, even for rkyv).

Sizes and times cover the whole list. We use median CPU time per call over 25 rounds on one Linux core.

The [user IDs](src/user.rs) run from 1 to 1,000 in order.

## Memory

```sh
cargo run --release --bin memory
```

Each library runs in its own Linux process. We make a million [users](src/user.rs), reset the peak and encode them once. Subtracting the starting `VmRSS` from `VmHWM` leaves out the users but includes the message.

Linux counts pages used. At a million users bincode and pakke ask the allocator for about the same space. At 1,000 bincode asks for less because it measures first and allocates once. We need room to gather the columns.

Wincode's default limit rules out a million users.
