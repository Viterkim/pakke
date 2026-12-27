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

const HEADER_BYTES: usize = START.len() + 10;

const MAX_SHAPE_BYTES: usize = 16 << 20;

const MAX_LINKS: usize = 40;

const MAX_NAME_BYTES: usize = 100;

const STALE_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

/// Writes the bytes from [`save`](crate::save()) to a temporary file and renames it over the old one.
/// A crash leaves the old or the new file intact. With [`PakReason::NotFlushed`] the new file is already there.
///
/// Creates missing directories. Each save cleans up temporary files like `.settings.pak.pakke-..`
/// once they're a day old.
/// On Unix new files are private. Replacing a file keeps its permissions, minus the group bits if we
/// can't keep the old group.
///
/// Waits for the disk. On Windows the rename can add half a second if another program has the file open.
#[track_caller]
pub fn save_file<T: Encode>(path: impl AsRef<Path>, value: &T) -> Result<(), (PakError, String)> {
    let saved = save_plain(value).and_then(|bytes| write(path.as_ref(), &bytes));
    match saved {
        Ok(()) => Ok(()),
        Err(error) => Err(error.reported("save_file", type_name::<T>())),
    }
}

/// Like [`load`](crate::load()) from disk. A missing file gives you [`PakReason::NoFile`].
///
/// With `#[pak(max_len = ..)]` on the type, allows up to 16 MiB extra for the header and shape.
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

    let mut header = Vec::with_capacity(HEADER_BYTES);
    (&file)
        .take(HEADER_BYTES as u64)
        .read_to_end(&mut header)
        .map_err(failed(path, "read"))?;
    let mut rest = header.strip_prefix(START).unwrap_or_default();
    let Ok(length) = read_varint(&mut rest) else {
        return Ok(header);
    };
    let length = usize::try_from(length).unwrap_or(usize::MAX);
    let expected = (header.len() - rest.len()).saturating_add(length);

    let file_size = file.metadata().map_or(0, |file| file.len());
    let file_size = usize::try_from(file_size).unwrap_or(usize::MAX);
    // A pipe reports a length of 0.
    let size = if file_size == 0 {
        expected
    } else {
        expected.min(file_size)
    };
    Budget::with(|budget| {
        let limit = max.saturating_add(MAX_SHAPE_BYTES);
        budget.within(size, limit, "bytes in the file")
    })?;

    // Reserve the extra byte for trailing data or a reallocation can leave a copy behind.
    let mut bytes = Vec::new();
    let with_trailing_byte = expected.saturating_add(1);
    let capacity = with_trailing_byte.min(file_size.saturating_add(64));
    if let Err(error) = bytes.try_reserve_exact(capacity) {
        return Err(PakReason::Allocation {
            count: capacity,
            error,
        }
        .into());
    }
    bytes.extend_from_slice(&header);
    #[cfg(feature = "zeroize")]
    crate::buffer::wipe(&mut header);

    let remaining = with_trailing_byte.saturating_sub(bytes.len());
    let read = file.take(remaining as u64).read_to_end(&mut bytes);
    #[cfg(feature = "zeroize")]
    if read.is_err() {
        crate::buffer::wipe_all(&mut bytes);
    }
    read.map_err(failed(path, "read"))?;

    Ok(bytes)
}

fn write(path: &Path, bytes: &[u8]) -> Result<(), PakError> {
    let path = &follow_links(path).map_err(failed(path, "follow the link to"))?;
    let folder = folder_of(path);
    let parents = create_folders(folder)?;

    let name = path.file_name().unwrap_or_default();
    let mut name = name.to_string_lossy().into_owned();
    name.truncate(name.floor_char_boundary(MAX_NAME_BYTES));
    let prefix = format!(".{name}.pakke-");

    let old = fs::metadata(path).ok();
    let (temp, file) = create_temp(folder, &prefix)?;
    remove_stale_files(folder, &prefix, &file);
    let written = write_temp(file, bytes, old).and_then(|()| replace(&temp, path));
    if let Err(error) = written {
        let error = match fs::remove_file(&temp) {
            Ok(()) => error,
            Err(cleanup) => Error::new(
                error.kind(),
                format!("{error}. {} is still there, {cleanup}", temp.display()),
            ),
        };
        return Err(failed(path, "write")(error));
    }

    let mut folders = iter::once(folder).chain(parents);
    folders.try_for_each(flush).map_err(|error| {
        let path = path.display().to_string();
        PakReason::NotFlushed {
            path,
            error: error.into(),
        }
        .into()
    })
}

// A power cut can undo mkdir unless we flush the parent.
fn create_folders(folder: &Path) -> Result<Vec<&Path>, PakError> {
    let parents = folder
        .ancestors()
        .take_while(|folder| !folder.as_os_str().is_empty() && !folder.exists())
        .map(folder_of)
        .collect();

    fs::create_dir_all(folder).map_err(failed(folder, "make the folder"))?;
    Ok(parents)
}

fn folder_of(path: &Path) -> &Path {
    match path.parent() {
        Some(folder) if !folder.as_os_str().is_empty() => folder,
        _ => Path::new("."),
    }
}

// A rename would replace the symlink and leave its target untouched.
fn follow_links(path: &Path) -> Result<PathBuf, Error> {
    let mut path = path.to_path_buf();
    for _ in 0..MAX_LINKS {
        let Ok(target) = fs::read_link(&path) else {
            return Ok(path);
        };
        path = match path.parent() {
            Some(folder) => folder.join(target),
            None => target,
        };
    }
    Err(Error::other("too many links"))
}

fn create_temp(folder: &Path, prefix: &str) -> Result<(PathBuf, File), PakError> {
    static NEXT: AtomicUsize = AtomicUsize::new(0);

    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);

    loop {
        let next = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = folder.join(format!("{prefix}{}-{next}", process::id()));
        match options.open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(failed(&path, "create")(error)),
        }
    }
}

// Use the new file's timestamp in case a network drive has a different clock.
fn remove_stale_files(folder: &Path, prefix: &str, new: &File) {
    let now = new.metadata().and_then(|file| file.modified());
    let (Ok(now), Ok(files)) = (now, fs::read_dir(folder)) else {
        return;
    };

    for file in files.flatten() {
        let name = file.file_name();
        let numbers = name.to_str().and_then(|name| name.strip_prefix(prefix));
        if numbers.is_some_and(is_temp_suffix) && is_stale(&file, now) {
            let _ = fs::remove_file(file.path());
        }
    }
}

fn is_temp_suffix(numbers: &str) -> bool {
    let is_number = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    numbers
        .split_once('-')
        .is_some_and(|(id, next)| is_number(id) && is_number(next))
}

fn is_stale(file: &DirEntry, now: SystemTime) -> bool {
    let written = file.metadata().and_then(|file| file.modified());
    let age = written.map(|written| now.duration_since(written).unwrap_or_default());
    age.is_ok_and(|age| age > STALE_AFTER)
}

fn write_temp(mut file: File, bytes: &[u8], old: Option<fs::Metadata>) -> Result<(), Error> {
    file.write_all(bytes)?;
    if let Some(old) = old {
        file.set_permissions(permissions(&file, &old)?)?;
        restore_owner(&file, &old);
    }
    file.sync_all()
}

// On Windows even a virus scan can block the rename.
fn replace(temp: &Path, path: &Path) -> Result<(), Error> {
    const MAX_DELAY: Duration = Duration::from_millis(512);

    let mut delay = Duration::from_millis(1);
    loop {
        match fs::rename(temp, path) {
            Err(error) if cfg!(windows) && is_sharing_error(&error) && delay < MAX_DELAY => {
                thread::sleep(delay);
                delay *= 2;
            }
            renamed => return renamed,
        }
    }
}

// Windows access denied and sharing violation.
fn is_sharing_error(error: &Error) -> bool {
    matches!(error.raw_os_error(), Some(5 | 32))
}

// Don't give the new group the old group's permissions.
#[cfg(unix)]
fn permissions(file: &File, old: &fs::Metadata) -> Result<fs::Permissions, Error> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt, fchown};

    let same_group = file.metadata()?.gid() == old.gid();
    let mut permissions = old.permissions();
    if !same_group && fchown(file, None, Some(old.gid())).is_err() {
        permissions.set_mode(permissions.mode() & !0o070);
    }
    Ok(permissions)
}

#[cfg(unix)]
fn restore_owner(file: &File, old: &fs::Metadata) {
    use std::os::unix::fs::{MetadataExt, fchown};

    let _ = fchown(file, Some(old.uid()), None);
}

#[cfg(not(unix))]
fn restore_owner(_: &File, _: &fs::Metadata) {}

#[cfg(not(unix))]
fn permissions(_: &File, old: &fs::Metadata) -> Result<fs::Permissions, Error> {
    Ok(old.permissions())
}

#[cfg(unix)]
fn flush(folder: &Path) -> Result<(), Error> {
    let folder = match File::open(folder) {
        // A directory can be writable without being readable.
        Err(error) if error.kind() == ErrorKind::PermissionDenied => return Ok(()),
        folder => folder?,
    };
    match folder.sync_all() {
        // Some network drives only support syncing files.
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

#[cfg(not(unix))]
fn flush(_: &Path) -> Result<(), Error> {
    Ok(())
}
