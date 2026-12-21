use super::{Pak, encode, explain, shape};
use std::{
    collections::HashMap,
    fmt::Write,
    fs::{self, File},
    io::{ErrorKind, Write as _},
    path::Path,
};

/// Fails when [`shape`](crate::shape()) of `T` doesn't match `file` anymore. The first run writes the file and fails.
#[track_caller]
pub fn assert_shape<T: Pak>(file: impl AsRef<Path>) {
    assert_file(file.as_ref(), &shape::<T>(), Snapshot::Shape);
}

/// Fails when [`explain`](crate::explain()) of `value` doesn't match `file` anymore. The first run writes the file and fails.
#[track_caller]
pub fn assert_bytes<T: Pak>(file: impl AsRef<Path>, value: &T) {
    let bytes = match encode(value) {
        Ok(bytes) => bytes,
        Err((_, report)) => panic!("{report}"),
    };

    let (mut text, shortened) = explain::render::<T>(&bytes, true);
    if shortened {
        text.push_str("\nAll bytes\n");
        for (index, chunk) in bytes.chunks(16).enumerate() {
            let _ = write!(text, "{:08x}", index * 16);
            for byte in chunk {
                let _ = write!(text, " {byte:02x}");
            }
            text.push('\n');
        }
    }

    assert_file(file.as_ref(), &text, Snapshot::Bytes);
}

enum Snapshot {
    Shape,
    Bytes,
}

#[track_caller]
fn assert_file(file: &Path, current: &str, kind: Snapshot) {
    let name = file.display();

    let saved = match fs::read_to_string(file) {
        Ok(saved) => saved,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            if let Err(error) =
                File::create_new(file).and_then(|mut f| f.write_all(current.as_bytes()))
            {
                panic!("couldn't write {name}: {error}");
            }

            panic!("wrote {name}, commit it");
        }
        Err(error) => panic!("couldn't read {name}: {error}"),
    };

    if !saved.lines().eq(current.lines()) {
        panic!("{}", mismatch(file, &saved, current, kind));
    }
}

fn mismatch(file: &Path, saved: &str, current: &str, kind: Snapshot) -> String {
    let name = file.display();
    let mut report = match kind {
        Snapshot::Shape => format!("{name} doesn't match your types anymore\n"),
        Snapshot::Bytes => format!("{name} doesn't match your message anymore\n"),
    };

    let old: Vec<_> = saved.lines().collect();
    let new: Vec<_> = current.lines().collect();

    let mut common = common_lines(&old, &new);
    common.push((old.len(), new.len()));

    let (mut i, mut j) = (0, 0);
    for (a, b) in common {
        for line in &old[i..a] {
            let _ = writeln!(report, "- {line}");
        }
        for line in &new[j..b] {
            let _ = writeln!(report, "+ {line}");
        }

        i = a + 1;
        j = b + 1;
    }

    if let Snapshot::Shape = kind {
        report.push_str("Check that old programs can still read these. ");
    }
    let _ = write!(
        report,
        "If you meant it, delete {name} and run the test again."
    );
    report
}

struct Match {
    old: usize,
    new: usize,
    previous: Option<usize>,
}

fn common_lines(old: &[&str], new: &[&str]) -> Vec<(usize, usize)> {
    let mut positions = HashMap::<_, Vec<usize>>::new();
    for (index, line) in new.iter().enumerate() {
        positions.entry(*line).or_default().push(index);
    }

    let mut matches = Vec::<Match>::new();
    let mut tails = Vec::<usize>::new();
    for (index, line) in old.iter().enumerate() {
        let Some(indices) = positions.get(line) else {
            continue;
        };

        for &next in indices.iter().rev() {
            let length = tails.partition_point(|&last| matches[last].new < next);
            let previous = tails[..length].last().copied();
            let id = matches.len();
            matches.push(Match {
                old: index,
                new: next,
                previous,
            });

            if length == tails.len() {
                tails.push(id);
            } else {
                tails[length] = id;
            }
        }
    }

    let mut common = Vec::with_capacity(tails.len());
    let mut last = tails.pop();
    while let Some(index) = last {
        let line = &matches[index];
        common.push((line.old, line.new));
        last = line.previous;
    }

    common.reverse();
    common
}

#[test]
fn changed_field() {
    let old = "ToServer::Move\nToServer::Move.speed: u16\nToServer::Stop";
    let new = old.replace("u16", "u32");

    assert_eq!(
        mismatch(Path::new("messages.txt"), old, &new, Snapshot::Shape),
        "messages.txt doesn't match your types anymore\n\
         - ToServer::Move.speed: u16\n\
         + ToServer::Move.speed: u32\n\
         Check that old programs can still read these. If you meant it, delete messages.txt and run the test again."
    );
}
