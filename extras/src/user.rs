use pakke::Pak;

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
pub struct User {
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

pub fn user(id: u64) -> User {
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
