# Reading Pak, format 1

You need the type first. The bytes have no names, types or version in them. A handwritten codec has its own rules.

Reject anything the type can't hold, like a bool of 2, bad UTF8, an unknown variant or a number out of range. That goes for packed values too.

## Single values

* Read unsigned integers (u16 to u128, usize), Unicode scalar values (char), counts, byte lengths and enum indices as unsigned LEB128. Seven bits per byte, lowest first, the top bit says another byte follows. Reject a final zero byte unless it's the only byte.
* Signed numbers (i16 to i128, isize) use zigzag first, so 0, -1, 1, -2 become 0, 1, 2, 3.
* u8 and i8 are one raw byte. NonZero uses its integer and refuses zero. f32 and f64 are little endian.
* A bool is one byte, 0 or 1.
* Text is a byte length and UTF8, for String, Cow, Box, Arc, Rc and ArrayString alike. PathBuf and `Box<Path>` are text too, with backslashes left alone.
* Uuid and IP addresses are raw bytes. IpAddr has a 0 (v4) or 1 (v6) in front.
* An Option is 0, or 1 and the value. A Result is 0 and the Ok value, or 1 and the error.
* A struct or tuple is its fields in order, without the skipped ones. An enum is the index of the variant, counted from 0, then its fields. Box, Arc and Rc add nothing. PhantomData takes no bytes.
* An array is its elements without a count. An array of bools is bits, lowest first, with zeros filling the last byte.
* A VecDeque is a count followed by the elements in queue order. Maps and sets also start with a count, but the entries can come in any order. Read the key before the value. The last value for a key wins.
* Ordering is an enum with Less, Equal and Greater in that order. SocketAddr is an enum with V4(SocketAddrV4) and V6(SocketAddrV6).

## Structs with known fields

Read these like derived structs, including in lists.

* SocketAddrV4 is an Ipv4Addr and a u16 port. SocketAddrV6 is an Ipv6Addr, a u16 port, then flowinfo and scope ID as u32.
* Range and RangeInclusive are start then end. The writer refuses a RangeInclusive whose end became exclusive during iteration.
* Wrapping and Reverse have one field, the wrapped value.
* Duration is u64 seconds and u32 nanoseconds below 1,000,000,000.
* SystemTime is a bool (true before the Unix epoch) and a Duration from the epoch. Refuse times outside of what the receiver can hold, and round to its own steps, 100 ns on Windows.
* Jiff SignedDuration is i64 seconds and i32 nanoseconds strictly between −1,000,000,000 and 1,000,000,000. The signs must agree when both are nonzero.
* Timestamp is a SignedDuration from the Unix epoch, from −377705023201 through 253402207200.999999999 seconds.
* Date is an i16 year (−9999 to 9999), i8 month and i8 day. Time is i8 hours, minutes and seconds, then i32 nanoseconds. DateTime is Date then Time. Refuse invalid dates and times, including leap seconds.

## Lists

A list is a Vec, a slice in a Box, Arc, Rc or Cow, or an ArrayVec.

Only lists of u8, i8, f32 and f64 use a byte length and raw values. A list of bools is a byte length and bits, lowest first, with one extra 1 bit after the last bool. An empty one is just the length 0, so the last byte is never zero and a single byte never holds only the extra bit.

Every other list starts with a count. Below 16, read the elements as usual. From 16 on, look for packed fields in the element type, including the element itself.

* bool takes 1 bit, 1 is true.
* Option takes 1 bit, 1 is Some, then what's inside it is searched too.
* An enum without fields takes the bits its highest index needs. Skipped fields count here, so an enum that has one isn't packed. A single variant keeps its ordinary 0 byte.
* A char or an integer up to 64 bits is a number. That includes NonZero, and u8 and i8 inside a row.
* Text is a number, its byte length. The UTF8 bytes aren't packed.
* A derived struct is searched field by field.

Nothing else is packed or searched here. That goes for tuples, arrays, lists, maps, Box, Arc, Rc and Cow around anything besides str or Path, 128 bit integers, floats, repr(packed) structs and enums with fields. A list inside an element still follows these list rules by itself, with its own count and headers. If the search finds nothing, the elements follow the count as usual.

When you find a packed field, read a byte length after the count. Zero means ordinary elements follow. A positive length counts just the bytes of packed bits. Before them comes a one byte header for each number, in field order.

* 0 means this number isn't packed, read it as a single value.
* 1 to 56 is how many bits it takes.
* 64 to 120 is 64 plus the bit count, followed by a LEB128 start value. At 64 it stays at that value and takes no bits.
* Refuse the rest.

Then come the packed bits and then everything that isn't packed. Read the elements in order with both open. A packed field comes from the bits, lowest first with no gaps, everything else from the bytes after them. When an Option is None, skip what's inside it, it has nothing in either place.

A packed number without a start value is those bits as they are, no zigzag. With one, keep a running value per field that begins at the start value. Every time you meet the field, take the bits, undo the zigzag and add it to the running value, and that's your number. The first one works the same way. Do it in 64 bits and let it wrap, then read the result as signed if the field is signed. The start value isn't zigzagged, so -1 is written as 2⁶⁴ - 1.

At the end there must be fewer than 8 unused bits in the packed bytes, all zero. Nothing follows the last value of the message.

For example, `vec![7u16; 16]` gives you `[16, 2, 65, 7, 0, 0]`. The 16 numbers share two bytes of bits. Header 65 says to start at 7 and read one bit per change. All 16 changes are zero. With zero bits per change we'd have a byte length of 0, which means ordinary elements follow.

You can check a reader against [these examples](../tests/format.rs).

## Limits

pakke also refuses a message that nests deeper than 128, has more than 64 values per byte read plus 512, or needs more memory than 256 times its size plus 8 MiB. So a list of 2,000 empty structs follows the rules above and still gets refused. A value of 4 KiB or more in a Box, Arc, Rc, list or map counts one level deeper for each 4 KiB, at most 64.
