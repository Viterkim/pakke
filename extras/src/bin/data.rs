use er::*;
use pakke::Pak;
use pakke_extras::{measure, one_core};
use rkyv::rancor::Error;
use rustix::time::{ClockId, clock_gettime};
use std::{hint::black_box, time::Duration};

#[derive(
    PartialEq,
    Pak,
    serde::Serialize,
    serde::Deserialize,
    bincode::Encode,
    bincode::Decode,
    bitcode::Encode,
    bitcode::Decode,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
    musli::Encode,
    musli::Decode,
    wincode::SchemaWrite,
    wincode::SchemaRead,
)]
struct User {
    id: u64,
    name: String,
    active: bool,
    score: f64,
    tags: Vec<String>,
    last_login: Option<u64>,
    role: Role,
}

#[derive(
    PartialEq,
    Pak,
    serde::Serialize,
    serde::Deserialize,
    bincode::Encode,
    bincode::Decode,
    bitcode::Encode,
    bitcode::Decode,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
    musli::Encode,
    musli::Decode,
    wincode::SchemaWrite,
    wincode::SchemaRead,
)]
enum Role {
    Guest,
    Member,
    Admin,
}

#[derive(
    PartialEq,
    Pak,
    serde::Serialize,
    serde::Deserialize,
    bincode::Encode,
    bincode::Decode,
    bitcode::Encode,
    bitcode::Decode,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
    musli::Encode,
    musli::Decode,
    wincode::SchemaWrite,
    wincode::SchemaRead,
)]
struct Row {
    id: u16,
    room: u16,
    flags: u16,
}

#[derive(
    PartialEq,
    Pak,
    serde::Serialize,
    serde::Deserialize,
    bincode::Encode,
    bincode::Decode,
    bitcode::Encode,
    bitcode::Decode,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
    musli::Encode,
    musli::Decode,
    wincode::SchemaWrite,
    wincode::SchemaRead,
)]
struct Member {
    id: u16,
    person: u64,
    name: String,
    profile: Option<u32>,
    badges: Vec<u16>,
}

fn row(id: u16) -> Row {
    Row {
        id,
        room: if id.is_multiple_of(40) { id % 7 + 1 } else { 0 },
        flags: if id.is_multiple_of(97) {
            1 << (id % 5)
        } else {
            0
        },
    }
}

fn member(id: u16) -> Member {
    Member {
        id,
        person: 9_000_000_000 + u64::from(id) * 17,
        name: format!("Person {id}"),
        profile: None,
        badges: Vec::new(),
    }
}

fn user(id: u64) -> User {
    let role = match id % 10 {
        0 => Role::Admin,
        1 | 2 => Role::Guest,
        _ => Role::Member,
    };

    User {
        id,
        name: format!("User {id}"),
        active: !id.is_multiple_of(5),
        score: id as f64 / 10.0,
        tags: vec![format!("team-{}", id % 20), format!("group-{}", id % 7)],
        last_login: (!id.is_multiple_of(4)).then_some(1_750_000_000 + id * 3600),
        role,
    }
}

struct Codec<'a> {
    name: &'static str,
    bytes: usize,
    encode: Box<dyn Fn(u32) -> ErResult<Duration, MeasureErr> + 'a>,
    decode: Box<dyn Fn(u32) -> ErResult<Duration, MeasureErr> + 'a>,
}

fn cpu_time() -> Duration {
    let time = clock_gettime(ClockId::ProcessCPUTime);
    Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
}

#[derive(Er)]
struct CodecErr;
fn time<T>(calls: u32, run: impl Fn() -> ErResult<T, CodecErr>) -> ErResult<Duration, CodecErr> {
    let start = cpu_time();

    for _ in 0..calls {
        let result = run()?;
        black_box(&result);
    }

    Ok(cpu_time() - start)
}

#[derive(Er)]
struct MeasureErr {
    name: &'static str,
    operation: &'static str,
}

#[derive(Er)]
struct RoundTripErr {
    name: &'static str,
    msg: &'static str,
}
fn codec<'a, T: PartialEq, B: AsRef<[u8]> + 'a>(
    name: &'static str,
    value: &'a T,
    encode: impl Fn(&T) -> ErResult<B, CodecErr> + 'a,
    decode: impl Fn(&[u8]) -> ErResult<T, CodecErr> + 'a,
) -> ErResult<Codec<'a>, RoundTripErr> {
    let bytes = encode(value).er((name, "encode"))?;

    if decode(bytes.as_ref()).er((name, "decode"))? != *value {
        er_bail!((name, "decoded value differs from input"));
    }

    Ok(Codec {
        name,
        bytes: bytes.as_ref().len(),
        encode: Box::new(move |n| time(n, || encode(black_box(value))).er((name, "encode"))),
        decode: Box::new(move |n| {
            time(n, || decode(black_box(bytes.as_ref()))).er((name, "decode"))
        }),
    })
}

#[derive(Er)]
struct TableErr {
    input: &'static str,
}
fn table<const N: usize>(
    input: &'static str,
    codecs: [ErResult<Codec<'_>, RoundTripErr>; N],
) -> ErResult<(), TableErr> {
    let codecs: Vec<_> = codecs.into_iter().er_collect_all(input)?;

    let encode = measure(&codecs, |codec, n| (codec.encode)(n)).er(input)?;
    let decode = measure(&codecs, |codec, n| (codec.decode)(n)).er(input)?;
    let total = |i: usize| encode[i] + decode[i];
    let mut order: Vec<_> = (0..codecs.len()).collect();
    order.sort_by(|&a, &b| total(a).total_cmp(&total(b)));

    println!("\n{input:20} Bytes       Encode       Decode");

    for i in order {
        let codec = &codecs[i];
        let bytes = codec.bytes;
        let bytes = if bytes < 1000 {
            bytes.to_string()
        } else {
            format!("{},{:03}", bytes / 1000, bytes % 1000)
        };

        println!(
            "{:18} {bytes:>7}    {:6.2} µs   {:6.2} µs",
            codec.name,
            encode[i] / 1000.0,
            decode[i] / 1000.0
        );
    }

    Ok(())
}

macro_rules! compare {
    ($name:literal, $values:expr) => {{
        let input = $values.collect::<Vec<_>>();
        let config = bincode::config::standard();

        table(
            $name,
            [
                codec(
                    "pakke",
                    &input,
                    |v| pakke::encode(v).er(()),
                    |b| pakke::decode(b).er(()),
                ),
                codec(
                    "Postcard",
                    &input,
                    |v| postcard::to_allocvec(v).er(()),
                    |b| postcard::from_bytes(b).er(()),
                ),
                codec(
                    "bincode",
                    &input,
                    |v| bincode::encode_to_vec(v, config).er(()),
                    |b| Ok(bincode::decode_from_slice(b, config).er(())?.0),
                ),
                codec(
                    "bitcode",
                    &input,
                    |v| Ok(bitcode::encode(v)),
                    |b| bitcode::decode(b).er(()),
                ),
                codec(
                    "rkyv",
                    &input,
                    |v| rkyv::to_bytes::<Error>(v).er(()),
                    |b| rkyv::from_bytes::<_, Error>(b).er(()),
                ),
                codec(
                    "Müsli",
                    &input,
                    |v| musli::storage::to_vec(v).er(()),
                    |b| musli::storage::decode(b).er(()),
                ),
                codec(
                    "wincode",
                    &input,
                    |v| wincode::serialize(v).er(()),
                    |b| wincode::deserialize(b).er(()),
                ),
            ],
        )
        .er(())?;
    }};
}

fn main() -> ErMain {
    one_core().er(())?;

    compare!("1,000 users", (1..=1000).map(user));
    compare!("4,096 rows", (1..=4096).map(row));
    compare!("4,096 people", (1..=4096).map(member));
    compare!("4,096 booleans", (0..4096).map(|i| i % 3 == 0));
    compare!("4,096 signed bytes", (0..4096).map(|i| (i + 128) as i8));
    compare!("4,096 f64s", (0..4096).map(|i| f64::from(i) / 10.0));

    Ok(())
}
