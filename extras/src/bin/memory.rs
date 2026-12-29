#[path = "../user.rs"]
mod user;

use er::*;
use rkyv::rancor::Error;
use std::{
    env, fs,
    hint::black_box,
    process::{Command, Stdio},
};
use user::user;

#[derive(Er)]
struct StatusErr(&'static str);
fn status(key: &'static str) -> ErResult<u64, StatusErr> {
    let status = fs::read_to_string("/proc/self/status").er(key)?;
    let line = status.lines().find(|line| line.starts_with(key)).er(key)?;
    let kb: u64 = line.split_whitespace().nth(1).er(key)?.parse().er(key)?;
    Ok(kb * 1024)
}

#[derive(Er)]
struct EncodeErr(String);
fn encode(name: &str) -> ErResult<(), EncodeErr> {
    let users: Vec<_> = (1..=1_000_000).map(user).collect();
    fs::write("/proc/self/clear_refs", "5").er(name)?;
    let before = status("VmRSS:").er(name)?;

    let bytes: &[u8] = match name {
        "pakke" => &pakke::encode(&users).er(name)?,
        "postcard" => &postcard::to_allocvec(&users).er(name)?,
        "bincode" => &bincode::encode_to_vec(&users, bincode::config::standard()).er(name)?,
        "musli" => &musli::storage::to_vec(&users).er(name)?,
        "bitcode" => &bitcode::encode(&users),
        "rkyv" => &rkyv::to_bytes::<Error>(&users).er(name)?,
        _ => er_bail!(name),
    };

    let peak = status("VmHWM:").er(name)?.checked_sub(before).er(name)?;
    println!("{peak} {}", black_box(bytes).len());
    Ok(())
}

#[derive(Er)]
struct RunErr(&'static str);
fn run(name: &'static str) -> ErResult<(u64, u64), RunErr> {
    let output = Command::new(env::current_exe().er(name)?)
        .arg(name)
        .stderr(Stdio::inherit())
        .output()
        .er(name)?;

    if !output.status.success() {
        er_bail!(name);
    }

    let stdout = String::from_utf8(output.stdout).er(name)?;
    let (peak, bytes) = stdout.trim().split_once(' ').er(name)?;
    Ok((peak.parse().er(name)?, bytes.parse().er(name)?))
}

fn main() -> ErMain {
    if let Some(name) = env::args().nth(1) {
        encode(&name).er(())?;
        return Ok(());
    }

    let mut rows = Vec::new();
    for name in ["pakke", "postcard", "bincode", "musli", "bitcode", "rkyv"] {
        let (peak, bytes) = run(name).er(())?;
        rows.push((name, peak, bytes));
    }
    rows.sort_by_key(|row| row.1);

    println!("1,000,000 users   Peak   Message");
    for (name, peak, bytes) in rows {
        let mb = |n: u64| n as f64 / 1_000_000.0;
        println!("{name:15} {:3.0} MB    {:3.0} MB", mb(peak), mb(bytes));
    }

    Ok(())
}
