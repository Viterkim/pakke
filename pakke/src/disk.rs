use crate::{
    Encode, Pak, PakChange, PakError, PakReason,
    decode::read_varint,
    file::{START, load_plain, save_plain},
    types::Budget,
};
use std::{
    any::type_name,
    format,
    fs::{self, DirEntry, File, OpenOptions},
    io::{Error, ErrorKind, Read, Write},
    iter,
    path::{Path, PathBuf},
    process,
    string::ToString,
    sync::atomic::{AtomicUsize, Ordering},
    thread,
    time::{Duration, SystemTime},
    vec::Vec,
};

const FRONT: usize = START.len() + 10;

const MOST_SHAPE: usize = 16 << 20;

const MOST_LINKS: usize = 40;

const MOST_NAME: usize = 100;

const LEFT_BEHIND: Duration = Duration::from_secs(24 * 60 * 60);

/// Saves a value so that [`load_file`] can read it, also after you've changed your types.
///
/// It writes another file next to it and renames that one, so after a crash you have the old one or the new one. A
/// `.settings.pak.pakke-..` can stay behind, saving the same file again removes it once it's a day old.
///
/// The folder is made when it isn't there. On Unix a new file is only for you, and an old one keeps its permissions.
/// Only its group loses access when you aren't in that group.
///
/// With [`PakReason::NotFlushed`] the new file is already there.
///
/// This waits for the disk, and on Windows up to half a second more when another program has the old file open.
#[track_caller]
pub fn save_file<T: Encode>(path: impl AsRef<Path>, value: &T) -> Result<(), (PakError, String)> {
    let saved = save_plain(value).and_then(|bytes| write(path.as_ref(), &bytes));
    match saved {
        Ok(()) => Ok(()),
        Err(error) => Err(error.reported("save_file", type_name::<T>())),
    }
}

/// Reads a file from [`save_file`] or one with the bytes of [`save`](crate::save()), like [`load`](crate::load()) does.
///
/// When there's no file yet you get [`PakReason::NoFile`]. With a `#[pak(max_len = ..)]` on the type it doesn't read a
/// file that's more than 16 MiB longer than that.
#[track_caller]
pub fn load_file<T: Pak + 'static>(
    path: impl AsRef<Path>,
) -> Result<(T, Vec<PakChange>), (PakError, String)> {
    let loaded = read(path.as_ref(), T::MAX_BYTES).and_then(|bytes| {
        #[cfg(feature = "zeroize")]
        let bytes = zeroize::Zeroizing::new(bytes);
        load_plain(&bytes)
    });
    match loaded {
        Ok(loaded) => Ok(loaded),
        Err(error) => Err(error.reported("load_file", type_name::<T>())),
    }
}

fn failed<'p>(path: &'p Path, msg: &'static str) -> impl Fn(Error) -> PakError + 'p {
    move |error| {
        let path = path.display().to_string();
        PakReason::File {
            path,
            msg,
            error: error.into(),
        }
        .into()
    }
}

fn read(path: &Path, max: usize) -> Result<Vec<u8>, PakError> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            let path = path.display().to_string();
            return Err(PakReason::NoFile { path }.into());
        }
        Err(error) => return Err(failed(path, "open")(error)),
    };

    let mut front = Vec::with_capacity(FRONT);
    let mut start = (&file).take(FRONT as u64);
    start
        .read_to_end(&mut front)
        .map_err(failed(path, "read"))?;
    // The front is broken, and `load_plain` says what's wrong with it.
    let mut rest = front.strip_prefix(START).unwrap_or_default();
    let Ok(length) = read_varint(&mut rest) else {
        return Ok(front);
    };
    let length = usize::try_from(length).unwrap_or(usize::MAX);
    let all = (front.len() - rest.len()).saturating_add(length);

    // One more byte shows if there's something behind the end. Growing would leave a copy behind.
    let there = file.metadata().map_or(0, |file| file.len());
    let there = usize::try_from(there).unwrap_or(usize::MAX);
    // A pipe doesn't know how long it is and says 0.
    let size = if there == 0 { all } else { all.min(there) };
    Budget::with(|budget| {
        let most = max.saturating_add(MOST_SHAPE);
        budget.within(size, most, "bytes in the file")
    })?;

    let mut bytes = Vec::new();
    let room = all.saturating_add(1).min(there.saturating_add(64));
    if let Err(error) = bytes.try_reserve_exact(room) {
        return Err(PakReason::Allocation { count: room, error }.into());
    }
    bytes.extend_from_slice(&front);
    #[cfg(feature = "zeroize")]
    crate::buffer::wipe(&mut front);

    let more = all.saturating_add(1).saturating_sub(bytes.len());
    file.take(more as u64)
        .read_to_end(&mut bytes)
        .map_err(failed(path, "read"))?;
    Ok(bytes)
}

fn write(path: &Path, bytes: &[u8]) -> Result<(), PakError> {
    let path = &follow(path).map_err(failed(path, "follow the link to"))?;
    let folder = folder_of(path);
    let around = make(folder)?;

    let name = path.file_name().unwrap_or_default();
    let mut name = name.to_string_lossy().into_owned();
    name.truncate(name.floor_char_boundary(MOST_NAME));
    let start = format!(".{name}.pakke-");

    let old = fs::metadata(path).ok();
    let (new, file) = create(folder, &start)?;
    // Before we write, on a full disk the leftovers are in the way.
    sweep(folder, &start, &file);
    let written = fill(file, bytes, old).and_then(|()| replace(&new, path));
    if let Err(error) = written {
        let error = match fs::remove_file(&new) {
            Ok(()) => error,
            Err(left) => Error::new(
                error.kind(),
                format!("{error}. {} is still there, {left}", new.display()),
            ),
        };
        return Err(failed(path, "write")(error));
    }

    let mut folders = iter::once(folder).chain(around);
    folders.try_for_each(flush).map_err(|error| {
        let path = path.display().to_string();
        PakReason::NotFlushed {
            path,
            error: error.into(),
        }
        .into()
    })
}

/// After a power cut a new folder can be gone just like a file, so the folders around the new ones need a flush too.
fn make(folder: &Path) -> Result<Vec<&Path>, PakError> {
    let around = folder.ancestors();
    let missing = around.take_while(|folder| !folder.as_os_str().is_empty() && !folder.exists());
    let missing: Vec<_> = missing.collect();
    fs::create_dir_all(folder).map_err(failed(folder, "make the folder"))?;

    let around = missing.into_iter().map(folder_of);
    Ok(around.collect())
}

fn folder_of(path: &Path) -> &Path {
    match path.parent() {
        Some(folder) if !folder.as_os_str().is_empty() => folder,
        _ => Path::new("."),
    }
}

/// Renaming a file onto a link replaces the link, and the file it points at stays old.
fn follow(path: &Path) -> Result<PathBuf, Error> {
    let mut path = path.to_path_buf();
    for _ in 0..MOST_LINKS {
        let Ok(to) = fs::read_link(&path) else {
            return Ok(path);
        };
        path = match path.parent() {
            Some(folder) => folder.join(to),
            None => to,
        };
    }
    Err(Error::other("too many links"))
}

fn create(folder: &Path, start: &str) -> Result<(PathBuf, File), PakError> {
    static NEXT: AtomicUsize = AtomicUsize::new(0);

    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);

    loop {
        let next = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = folder.join(format!("{start}{}-{next}", process::id()));
        match options.open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(failed(&path, "create")(error)),
        }
    }
}

/// The time comes from the file we just made, a network drive has its own clock.
fn sweep(folder: &Path, start: &str, new: &File) {
    let now = new.metadata().and_then(|file| file.modified());
    let (Ok(now), Ok(files)) = (now, fs::read_dir(folder)) else {
        return;
    };

    for file in files.flatten() {
        let name = file.file_name();
        let numbers = name.to_str().and_then(|name| name.strip_prefix(start));
        if numbers.is_some_and(is_ours) && is_left(&file, now) {
            let _ = fs::remove_file(file.path());
        }
    }
}

fn is_ours(numbers: &str) -> bool {
    let is_number = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    numbers
        .split_once('-')
        .is_some_and(|(id, next)| is_number(id) && is_number(next))
}

fn is_left(file: &DirEntry, now: SystemTime) -> bool {
    let written = file.metadata().and_then(|file| file.modified());
    let age = written.map(|written| now.duration_since(written).unwrap_or_default());
    age.is_ok_and(|age| age > LEFT_BEHIND)
}

fn fill(mut file: File, bytes: &[u8], old: Option<fs::Metadata>) -> Result<(), Error> {
    file.write_all(bytes)?;
    if let Some(old) = old {
        file.set_permissions(permissions(&file, &old)?)?;
        give_back(&file, &old);
    }
    file.sync_all()
}

/// On Windows a virus scanner or a backup can have the old file open for a moment, and until then the rename fails.
fn replace(new: &Path, path: &Path) -> Result<(), Error> {
    const LONGEST: Duration = Duration::from_millis(512);

    let mut wait = Duration::from_millis(1);
    loop {
        match fs::rename(new, path) {
            Err(error) if cfg!(windows) && is_held(&error) && wait < LONGEST => {
                thread::sleep(wait);
                wait *= 2;
            }
            renamed => return renamed,
        }
    }
}

/// Access denied and a sharing violation.
fn is_held(error: &Error) -> bool {
    matches!(error.raw_os_error(), Some(5 | 32))
}

/// The old permissions let its group in, so take those bits off when the new file can't have that group.
#[cfg(unix)]
fn permissions(file: &File, old: &fs::Metadata) -> Result<fs::Permissions, Error> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt, fchown};

    let is_same = file.metadata()?.gid() == old.gid();
    let mut permissions = old.permissions();
    if !is_same && fchown(file, None, Some(old.gid())).is_err() {
        permissions.set_mode(permissions.mode() & !0o070);
    }
    Ok(permissions)
}

/// When root saves somebody's file it stays theirs, or they can't open it anymore. For everybody else this fails.
#[cfg(unix)]
fn give_back(file: &File, old: &fs::Metadata) {
    use std::os::unix::fs::{MetadataExt, fchown};

    let _ = fchown(file, Some(old.uid()), None);
}

#[cfg(not(unix))]
fn give_back(_: &File, _: &fs::Metadata) {}

#[cfg(not(unix))]
fn permissions(_: &File, old: &fs::Metadata) -> Result<fs::Permissions, Error> {
    Ok(old.permissions())
}

/// Without this the new name can be gone after a power cut.
#[cfg(unix)]
fn flush(folder: &Path) -> Result<(), Error> {
    let folder = match File::open(folder) {
        // You can be allowed to write in a folder and not to look at it.
        Err(error) if error.kind() == ErrorKind::PermissionDenied => return Ok(()),
        folder => folder?,
    };
    match folder.sync_all() {
        // Some network drives only do that for files.
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::InvalidInput | ErrorKind::Unsupported
            ) =>
        {
            Ok(())
        }
        flushed => flushed,
    }
}

/// Windows has no flush for a folder.
#[cfg(not(unix))]
fn flush(_: &Path) -> Result<(), Error> {
    Ok(())
}
