# Reading Pak, format 3

You need the type first. The bytes have no names, types or version in them. A handwritten codec has its own rules.

Reject anything the type can't hold, like a bool of 2, bad UTF8, an unknown variant or a number out of range. That goes for the numbers in a table too.

## Single values

* Read unsigned integers (u16 to u128, usize), Unicode scalar values (char), counts, byte lengths and enum indices as unsigned LEB128. Seven bits per byte, lowest first, the top bit says another byte follows. Reject a final zero byte unless it's the only byte.
* Signed numbers (i16 to i128, isize) use zigzag first, so 0, -1, 1, -2 become 0, 1, 2, 3.
* u8 and i8 are one raw byte. NonZero uses its integer and refuses zero. f32 and f64 are little endian.
* A bool is one byte, 0 or 1.
* Text is a byte length and UTF8, for String, Cow, Box, Arc, Rc and ArrayString alike. PathBuf and `Box<Path>` are text too, with backslashes left alone.
* Uuid and IP addresses are raw bytes. IpAddr has a 0 (v4) or 1 (v6) in front.
* An Option is 0, or 1 and the value. A Result is 0 and the Ok value, or 1 and the error.
* A struct or tuple is its fields in order, without the skipped ones. An enum is the index of the variant, counted from 0, then its fields. Box, Arc and Rc add nothing. PhantomData takes no bytes.
* A field or type with `#[pak(secret)]` is a byte length followed by exactly one Pak value. When both have it there's still only one length. The `max_len` of the field counts the bytes after the length. A list inside a secret never has a table, only a whole message that a handwritten type keeps in there can have them. The bytes are plaintext. The caller owns the input, the returned bytes and the decoded value. Handwritten codecs must clean up their own temporaries and arrange for sensitive values to wipe on drop, including when used inside generic containers.
* An array is its elements without a count. An array of bools is bits, lowest first, with zeros filling the last byte.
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

A Vec, a VecDeque, an ArrayVec, a slice in a Box, Arc, Rc or Cow, a map and a set all start the same way. The first number is the count times two, plus 1 when the rest is in tables.

Without tables it's the elements after each other. A list of bools is bits like the array, a set of bools has a byte for each. Maps have the key and then the value for every entry. The entries of a map or set can come in any order. When something is in there twice a map keeps the last value and a set keeps the first item.

pakke uses tables from 32 elements and up. For a list of numbers it goes by size, from 128 bytes, so 16 of a u64 and 128 of a bool. A shorter list only gets a little smaller and takes a lot longer to write. A reader takes tables for any count except 0.

## Tables

With 10,000 orders in a list you often have ids that count up, a status that's nearly always the same and counts that all fit in 3 bits. A row at a time you can't see any of that. So a table has the first field of every row, then the second field of every row, and each of those columns gets packed by itself.

After 4,096 rows a new table starts for the next 4,096, until you have the whole list or map. A list inside a table doesn't do that. Neither does a list or set of numbers up to 64 bits, or of the arrays that get one column below. Those are one column however many there are.

Go through the type to find the columns.

* A number is a column. That goes for integers up to 64 bits, floats as their bits, char, bool, and NonZero as the number in it.
* A u128 is two u64 columns, the low half and then the high half. An i128 is zigzag first and then the same.
* A struct or tuple is the columns of its fields in order. A map is the columns of the key, then the ones of the value.
* An enum is a column with the index of the variant for each row. Then every variant with fields has a table with only the rows that are that variant, in the order of the variants. Option, Result, IpAddr and SocketAddr are enums here too.
* Text is a column with the byte lengths, then the UTF8 of all rows without anything between them. The text has to be valid where each row starts and ends too.
* A list, a map or a set is a column with the counts, not times two in here, then one table with the items of all rows after each other.
* Box, Arc and Rc are a table with the same number of rows, and the columns in it are the ones the item always has.
* A handwritten type and anything with `#[pak(secret)]` are one byte length for all the rows together, then the usual bytes of every row after each other. They have to use up exactly that many bytes.

An inner table with 0 rows isn't there at all, no headers and no lengths. Lists of structs without fields have no columns either, so the count is all there is.

An array has the columns of its item over and over, once for each item. More than 32 columns stops paying off, so an array that needs more is one table with the items of all rows, `rows * N` of them.

* Count the columns the row itself gets, so one for a number, a length or an index, and two for a u128. Something that only has a table or bytes in the row counts as one too, like a Box, a handwritten type or an array inside this one that's too big.
* An array of u8 with 5 items or more is u64 columns with 8 bytes in each, the first byte lowest, and the last one has what's left. That way 256 bytes still fit. Uuid and the IP addresses have the same columns as an array of u8 that size.
* When the items of a list or of an array that's too big are nothing but arrays of u8, i8, f32 or f64, or arrays of those arrays, it's always one column with all the numbers. A list of Uuid or IP addresses keeps its own columns.

## Columns

Every column of numbers starts with one byte that says how it's packed. The lowest value is often far from 0 and only a few bits ever change, so most of them say how many bits each number takes and what to add.

* 0 to 64 is the number of bits each one takes. The bits are the number itself, two's complement when all of them are there.
* 65 to 129 is 65 plus the number of bits, then the base that gets added to all of them.
* 130 to 194 is 130 plus the number of bits, then the start and a step. The first number is the start plus its own bits. Every one after it is the number before it, plus the step, plus its own bits. So ids that count up have no bits at all, however many there are.
* 195 is five numbers in a byte, `a + 3b + 9c + 27d + 81e`. 196 is the same with a base after it.
* 197 is three numbers in a byte, `a + 6b + 36c`. 198 is the same with a base after it.
* 199 to 255 is 199 plus the number of bits, then a base and one more byte, for columns where only a few numbers don't fit. See the patches below.

A base or start is LEB128, zigzag for signed types, also for i8. It has to be between the lowest and the highest number of the type, but it's fine when no value can be that one, like 0 for a NonZero or a surrogate for a char. The step is always zigzag and has to fit the signed type of the same width, so −128 to 127 for a u8. The bits never are zigzag. Everything wraps around at the size of the type in the column. That's 8, 16, 32 or 64 bits, usize and isize are 64, char and the lengths are 32, bool is 8, and an index is 8 up to 256 variants and 32 above that. Check the number after the math.

Refuse a header with any other number of bits than 0 to 14, 16 to 28, 32, 36, 40, 44, 48, 52, 56 or 64. The bits have to be fewer than the type has, except for a header of 0 to 64, which can have all of them.

The bits come after the header, lowest first and without gaps. What's left over in the last byte has to be zero.

195 to 198 are only for types of 8 bits, and they start on a new byte every 64 rows. When there aren't enough numbers left for the last byte of those, the digits after them have to be zero. Five numbers never make more than 242 and three never more than 215, so refuse a byte above that.

### Patches

One huge number in a column of small ones would make all of them wide. With 199 to 255 the bits only have the low part, and the rows where something is cut off come after them.

The extra byte says how many bits of a patch are for the value, it's under 64. After the bits you get a byte length and that many bytes of patches. Each patch is a LEB128 number.

* The bits above `extra` are how many rows to skip. Count from the row after the last patch, or from the first row.
* The lowest `extra` bits are the part that was cut off, minus 1. Add the 1 back, shift it up by the width of the column and add it to the number. When the column has 0 bits every number would be the base, so there you xor it with the base.

A bool that's nearly always true is a base of 1, no bits and a few patches.

## Check your reader

`vec![7u64; 16]` is `[33, 65, 7]`. 33 is 16 times two plus 1, 65 is no bits with a base, and the base is 7.

32 points with an x that counts up from 0 and a y of -3 are `[65, 130, 0, 2, 65, 5]`. The x starts at 0 and has a step of 1, which is 2 in zigzag. The y has no bits and a base of -3.

There are more in [the tests](../tests/format.rs). There's often more than one way to pack a column and a reader takes them all. pakke always picks the same one, so the same value gives you the same bytes, except for a HashMap or HashSet with its random order.

## Limits

pakke also refuses a message that nests deeper than 128 or needs more memory than 512 times its size plus 16 MiB. The writer only counts on half of that, because the same list can take more memory on the other side. Big types use up the depth faster. One that can hold more nesting counts about one level extra for every 768 bytes it takes up in Rust, at most 64. An enum or an array right inside another one counts as 200 bytes for that, because they need the stack too. And things that take no memory still count for a few bytes each, or a tiny message could keep the reader busy for seconds.

A list of 2 million empty structs is 4 bytes and needs a lot more memory than that pays for. The writer puts `pad` after the last value, in ASCII, and then zeros until the message is big enough. How many depends on how big the types are in Rust, so a skipped field can add a few. Skip all of that, and refuse anything else that's left over.
