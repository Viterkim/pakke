use super::{Encode, explain, old_shape::compare_file, shape};
use std::{
    collections::{HashMap, HashSet},
    fmt::Write,
    fs::{self, File},
    io::{ErrorKind, Write as _},
    path::Path,
};

/// Fails the test when your [`shape`](crate::shape()) changes. A tuple like `(ToServer, ToClient)` checks both.
///
/// The first run writes the file and fails, commit it with your types. To accept a change delete the file and run the
/// test again. For types you can decode you also see which files [`load`](crate::load()) can still read.
#[track_caller]
pub fn assert_shape<T: Encode>(file: impl AsRef<Path>) {
    assert_file(
        file.as_ref(),
        &shape::<T>(),
        Snapshot::Shape(compare_file::<T>),
    );
}

/// Like [`assert_shape`] for the bytes of one example message.
///
/// Panics with more than one entry in a `HashMap` or `HashSet`, their order can change between runs.
#[track_caller]
pub fn assert_bytes<T: Encode>(file: impl AsRef<Path>, value: &T) {
    let current = match explain::render(value, true) {
        Ok(current) => current,
        Err((_, report)) => panic!("{report}"),
    };
    assert_file(file.as_ref(), &current, Snapshot::Bytes);
}

enum Snapshot {
    Shape(fn(&str) -> String),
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
        Snapshot::Shape(_) => format!("{name} doesn't match your types anymore\n"),
        Snapshot::Bytes => format!("{name} doesn't match your message anymore\n"),
    };

    let old: Vec<_> = saved.lines().collect();
    let new: Vec<_> = current.lines().collect();

    let mut common = common_lines(&old, &new);
    let stays = |line: &&&str| common.iter().any(|&(index, _)| old[index] == **line);
    let moved: HashSet<_> = match kind {
        Snapshot::Shape(_) => old
            .iter()
            .filter(|line| new.contains(line) && !stays(line))
            .collect(),
        Snapshot::Bytes => HashSet::new(),
    };
    common.push((old.len(), new.len()));

    let (mut i, mut j) = (0, 0);
    for (a, b) in common {
        for line in old[i..a].iter().filter(|line| !moved.contains(line)) {
            let _ = writeln!(report, "- {line}");
        }
        for line in &new[j..b] {
            let _ = match moved.contains(line) {
                true => writeln!(report, "~ {line} moved"),
                false => writeln!(report, "+ {line}"),
            };
        }

        i = a + 1;
        j = b + 1;
    }

    if let Snapshot::Shape(compare) = kind {
        report.push_str(&compare(saved));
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
        mismatch(
            Path::new("messages.txt"),
            old,
            &new,
            Snapshot::Shape(|_| String::new())
        ),
        "messages.txt doesn't match your types anymore\n\
         - ToServer::Move.speed: u16\n\
         + ToServer::Move.speed: u32\n\
         Check that old programs can still read these. If you meant it, delete messages.txt and run the test again."
    );
}
