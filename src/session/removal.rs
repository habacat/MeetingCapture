//! Check the whole delete set before making a change. Never recursively erase
//! an arbitrary directory tree or a file outside the confirmed manifest.
use super::{SESSION_MANIFEST_FILE, SLIDES_SUBDIR, SessionManifest, THUMBNAILS_SUBDIR};
use crate::{MeetingCaptureError, Result};
use std::collections::HashSet;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

fn unexpected(path: &Path) -> MeetingCaptureError {
    MeetingCaptureError::Session(format!(
        "Unlisted file or folder found. Move it before deleting the meeting: {}",
        path.display()
    ))
}

pub(super) fn check_asset_dirs(dir: &Path) -> Result<()> {
    for name in [SLIDES_SUBDIR, THUMBNAILS_SUBDIR] {
        let path = dir.join(name);
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_dir() => {}
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
            _ => return Err(unexpected(&path)),
        }
    }
    Ok(())
}

/// A locked thumbnail must not cause us to delete its original first. Test
/// delete access without requesting delete-on-close. A missing asset is OK.
pub(super) fn check_files(files: &[PathBuf]) -> Result<()> {
    for path in files {
        let meta = match fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == ErrorKind::NotFound => continue,
            Err(err) => return Err(err.into()),
        };
        if !meta.is_file() {
            return Err(unexpected(path));
        }
        if meta.permissions().readonly() {
            return Err(MeetingCaptureError::Session(format!(
                "Read-only file: {}",
                path.display()
            )));
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use windows::Win32::Storage::FileSystem::DELETE;
            retry(|| {
                fs::OpenOptions::new()
                    .access_mode(DELETE.0)
                    .open(path)
                    .map(drop)
            })?;
        }
    }
    Ok(())
}

pub(super) fn remove_owned_session(dir: &Path, manifest: &SessionManifest) -> Result<()> {
    let mut allowed = HashSet::with_capacity(manifest.slides.len() * 2 + 1);
    for slide in &manifest.slides {
        allowed.insert((SLIDES_SUBDIR, slide.filename.as_str()));
        allowed.insert((THUMBNAILS_SUBDIR, slide.thumbnail_filename.as_str()));
    }
    let mut files = Vec::new();
    let mut dirs = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let kind = entry.file_type()?;
        match entry.file_name().to_str() {
            Some(SESSION_MANIFEST_FILE) if kind.is_file() => {}
            Some(crate::audio::AUDIO_FILE) if kind.is_file() && manifest.audio.is_some() => {
                files.push(path);
            }
            Some(sub @ (SLIDES_SUBDIR | THUMBNAILS_SUBDIR)) if kind.is_dir() => {
                for asset in fs::read_dir(&path)? {
                    let asset = asset?;
                    if !asset.file_type()?.is_file()
                        || !asset
                            .file_name()
                            .to_str()
                            .is_some_and(|name| allowed.contains(&(sub, name)))
                    {
                        return Err(unexpected(&asset.path()));
                    }
                    files.push(asset.path());
                }
                dirs.push(path);
            }
            _ => return Err(unexpected(&path)),
        }
    }
    let manifest_path = dir.join(SESSION_MANIFEST_FILE);
    check_files(std::slice::from_ref(&manifest_path))?;
    check_files(&files)?;
    for path in files {
        retry(|| fs::remove_file(&path))?;
    }
    for path in dirs {
        retry(|| fs::remove_dir(&path))?;
    }
    // Preserve the manifest until all assets have gone. A new, unlisted
    // attachment appearing mid-operation will prevent removal of the folder.
    retry(|| fs::remove_file(&manifest_path))?;
    retry(|| fs::remove_dir(dir))
}

fn retry(mut op: impl FnMut() -> std::io::Result<()>) -> Result<()> {
    let mut waits = [15, 30, 60, 120, 200].into_iter();
    loop {
        match op() {
            Ok(()) => return Ok(()),
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
            Err(err) if crate::storage::is_transient_windows_lock_error(&err) => {
                let Some(ms) = waits.next() else {
                    return Err(err.into());
                };
                std::thread::sleep(std::time::Duration::from_millis(ms));
            }
            Err(err) => return Err(err.into()),
        }
    }
}
