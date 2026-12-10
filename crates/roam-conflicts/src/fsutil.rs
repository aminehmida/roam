//! Crash-safe file operations. Every write goes to a temp file next to its
//! target, is flushed to disk and then renamed into place.

use crate::error::{Result, io};
use std::fs::{self, File, OpenOptions, Permissions};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// Same naming as `roam_core::config::write_atomic`, plus a counter so
/// threads of one process never share a temp file.
fn tmp_path(target: &Path) -> PathBuf {
    let name = target.file_name().unwrap_or_default().to_string_lossy();
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    target.with_file_name(format!(".{name}.roam-tmp-{}-{n}", std::process::id()))
}

fn sync_dir(dir: &Path) {
    // Best effort: makes the rename itself durable.
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
}

fn atomic_with(
    path: &Path,
    mode: u32,
    fill: impl FnOnce(&mut File) -> std::io::Result<()>,
) -> Result<()> {
    let parent = path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(parent).map_err(|e| io(parent, e))?;
    let tmp = tmp_path(path);
    let result = (|| {
        // Private until complete, whatever the final mode.
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        fill(&mut file)?;
        file.set_permissions(Permissions::from_mode(mode))?;
        file.sync_all()?;
        fs::rename(&tmp, path)
    })();
    if let Err(e) = result {
        let _ = fs::remove_file(&tmp);
        return Err(io(path, e));
    }
    sync_dir(parent);
    Ok(())
}

/// Write `bytes` to `path` atomically with permission bits `mode`.
pub fn write_atomic(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    atomic_with(path, mode, |f| f.write_all(bytes))
}

/// Copy `src` to `dst` atomically with permission bits `mode`.
pub fn copy_atomic(src: &Path, dst: &Path, mode: u32) -> Result<()> {
    let mut input = File::open(src).map_err(|e| io(src, e))?;
    atomic_with(dst, mode, |f| std::io::copy(&mut input, f).map(|_| ()))
}

pub fn mode_of(path: &Path) -> Option<u32> {
    fs::metadata(path)
        .ok()
        .map(|m| m.permissions().mode() & 0o7777)
}

pub fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// Remove a file; a file that is already gone is fine.
pub fn remove(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io(path, e)),
    }
}

/// Read a file; `None` when it does not exist.
pub fn read_opt(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io(path, e)),
    }
}

pub fn files_equal(a: &Path, b: &Path) -> Result<bool> {
    let len = |p: &Path| fs::metadata(p).map(|m| m.len()).map_err(|e| io(p, e));
    if len(a)? != len(b)? {
        return Ok(false);
    }
    let mut fa = File::open(a).map_err(|e| io(a, e))?;
    let mut fb = File::open(b).map_err(|e| io(b, e))?;
    let (mut ba, mut bb) = (vec![0u8; 64 * 1024], vec![0u8; 64 * 1024]);
    loop {
        let n = read_full(&mut fa, &mut ba).map_err(|e| io(a, e))?;
        let m = read_full(&mut fb, &mut bb).map_err(|e| io(b, e))?;
        if n != m || ba[..n] != bb[..m] {
            return Ok(false);
        }
        if n == 0 {
            return Ok(true);
        }
    }
}

fn read_full(file: &mut File, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match file.read(&mut buf[filled..])? {
            0 => break,
            n => filled += n,
        }
    }
    Ok(filled)
}

/// Create `dir` and every folder between it and `base` with mode 0700.
/// `base` itself is created and made 0700 too.
pub fn create_private_dirs(base: &Path, dir: &Path) -> Result<()> {
    fs::create_dir_all(base).map_err(|e| io(base, e))?;
    let private =
        |d: &Path| fs::set_permissions(d, Permissions::from_mode(0o700)).map_err(|e| io(d, e));
    private(base)?;
    let Ok(rel) = dir.strip_prefix(base) else {
        return Ok(());
    };
    let mut current = base.to_path_buf();
    for part in rel.components() {
        current.push(part);
        match fs::DirBuilder::new().mode(0o700).create(&current) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => private(&current)?,
            Err(e) => return Err(io(&current, e)),
        }
    }
    Ok(())
}

/// Move `src` into the private store at `dst` (mode 0600), across file
/// systems if needed. The source is removed only once the destination is
/// complete. Returns the path used: `dst`, or `dst.N` if a different file
/// already sits there. Safe to repeat after a crash at any point.
pub fn move_private(src: &Path, dst: &Path) -> Result<PathBuf> {
    let mut target = dst.to_path_buf();
    let mut n = 1;
    while exists(&target) {
        if !exists(src) {
            return Ok(target); // Finished by an earlier run.
        }
        if files_equal(src, &target)? {
            remove(src)?; // Copied by an earlier run that died before this.
            return Ok(target);
        }
        n += 1;
        let name = dst.file_name().unwrap_or_default().to_string_lossy();
        target = dst.with_file_name(format!("{name}.{n}"));
    }
    match fs::rename(src, &target) {
        Ok(()) => {
            fs::set_permissions(&target, Permissions::from_mode(0o600))
                .map_err(|e| io(&target, e))?;
            if let Some(parent) = target.parent() {
                sync_dir(parent);
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::CrossesDevices => {
            copy_atomic(src, &target, 0o600)?;
            remove(src)?;
        }
        Err(e) => return Err(io(src, e)),
    }
    Ok(target)
}

fn swap_marker(saved: &Path) -> PathBuf {
    let name = saved.file_name().unwrap_or_default().to_string_lossy();
    saved.with_file_name(format!("{name}.roam-swap"))
}

/// Exchange the contents of `current` and `saved`. Each file keeps its own
/// permission bits.
///
/// Steps: (1) copy `current` to `<saved>.roam-swap`; (2) atomically replace
/// `current` with a copy of `saved`; (3) rename the swap file over `saved`.
/// Both versions exist on disk at every moment. A crash after (2) leaves
/// `current == saved` plus the swap file; calling this again finishes the
/// job instead of starting over.
pub fn swap_files(current: &Path, saved: &Path) -> Result<()> {
    let marker = swap_marker(saved);
    if exists(&marker) {
        if files_equal(current, saved)? {
            fs::rename(&marker, saved).map_err(|e| io(saved, e))?;
            return Ok(());
        }
        remove(&marker)?; // Died before step (2): start over.
    }
    let current_mode = mode_of(current).unwrap_or(0o644);
    let saved_mode = mode_of(saved).unwrap_or(0o600);
    copy_atomic(current, &marker, saved_mode)?;
    copy_atomic(saved, current, current_mode)?;
    fs::rename(&marker, saved).map_err(|e| io(saved, e))?;
    if let Some(parent) = saved.parent() {
        sync_dir(parent);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(p: &Path) -> u32 {
        mode_of(p).unwrap()
    }

    #[test]
    fn atomic_write_sets_mode_and_leaves_no_temp() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("a/b/file");
        write_atomic(&p, b"one", 0o640).unwrap();
        write_atomic(&p, b"two", 0o600).unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"two");
        assert_eq!(mode(&p), 0o600);
        assert_eq!(fs::read_dir(p.parent().unwrap()).unwrap().count(), 1);
    }

    #[test]
    fn private_dirs_and_move() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("conflicts");
        let dst = base.join("2026-12-03/acme/docs/N.md");
        create_private_dirs(&base, dst.parent().unwrap()).unwrap();
        for d in [
            &base,
            &base.join("2026-12-03"),
            &base.join("2026-12-03/acme/docs"),
        ] {
            assert_eq!(mode(d), 0o700, "{d:?}");
        }
        let src = tmp.path().join("N.conflict.md");
        fs::write(&src, b"mine").unwrap();
        fs::set_permissions(&src, Permissions::from_mode(0o644)).unwrap();
        assert_eq!(move_private(&src, &dst).unwrap(), dst);
        assert!(!src.exists());
        assert_eq!(mode(&dst), 0o600);
        // Repeating is a no-op.
        assert_eq!(move_private(&src, &dst).unwrap(), dst);
        // A crash after the copy but before removing the source.
        fs::write(&src, b"mine").unwrap();
        assert_eq!(move_private(&src, &dst).unwrap(), dst);
        assert!(!src.exists());
        // A different file never overwrites the stored one.
        fs::write(&src, b"other").unwrap();
        let second = move_private(&src, &dst).unwrap();
        assert_eq!(second, base.join("2026-12-03/acme/docs/N.md.2"));
        assert_eq!(fs::read(&dst).unwrap(), b"mine");
        assert_eq!(fs::read(&second).unwrap(), b"other");
    }

    #[test]
    fn swap_and_recovery() {
        let tmp = tempfile::tempdir().unwrap();
        let cur = tmp.path().join("cur");
        let saved = tmp.path().join("saved");
        fs::write(&cur, b"theirs").unwrap();
        fs::write(&saved, b"mine").unwrap();
        fs::set_permissions(&saved, Permissions::from_mode(0o600)).unwrap();
        fs::set_permissions(&cur, Permissions::from_mode(0o644)).unwrap();
        swap_files(&cur, &saved).unwrap();
        assert_eq!(fs::read(&cur).unwrap(), b"mine");
        assert_eq!(fs::read(&saved).unwrap(), b"theirs");
        assert_eq!((mode(&cur), mode(&saved)), (0o644, 0o600));
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 2);

        // Crash after step 1: marker exists, files untouched. Starts over.
        fs::write(swap_marker(&saved), b"partial").unwrap();
        swap_files(&cur, &saved).unwrap();
        assert_eq!(fs::read(&cur).unwrap(), b"theirs");
        assert_eq!(fs::read(&saved).unwrap(), b"mine");

        // Crash after step 2: current already replaced, marker holds the
        // old current. Finishes instead of swapping twice.
        fs::write(swap_marker(&saved), b"theirs").unwrap();
        fs::write(&cur, b"mine").unwrap();
        swap_files(&cur, &saved).unwrap();
        assert_eq!(fs::read(&cur).unwrap(), b"mine");
        assert_eq!(fs::read(&saved).unwrap(), b"theirs");
        assert!(!swap_marker(&saved).exists());
    }

    #[test]
    fn equality() {
        let tmp = tempfile::tempdir().unwrap();
        let (a, b) = (tmp.path().join("a"), tmp.path().join("b"));
        let big = vec![7u8; 200_000];
        fs::write(&a, &big).unwrap();
        fs::write(&b, &big).unwrap();
        assert!(files_equal(&a, &b).unwrap());
        let mut other = big.clone();
        other[150_000] = 8;
        fs::write(&b, &other).unwrap();
        assert!(!files_equal(&a, &b).unwrap());
        assert!(files_equal(&a, &tmp.path().join("nope")).is_err());
    }
}
