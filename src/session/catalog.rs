use super::{
    SESSION_MANIFEST_FILE, SessionLifecycleStatus, SessionManager, SessionSummary, parse_manifest,
    read_bytes_with_retry,
};
use crate::{MeetingCaptureError, Result};
use std::{collections::HashMap, path::PathBuf, sync::Mutex};

/// Only validated summaries survive a scan. A byte digest also catches edits
/// that preserve file length and modification time. Destructive operations
/// always reopen and validate the manifest independently.
#[derive(Debug, Default)]
pub(super) struct SummaryCache(Mutex<HashMap<PathBuf, (blake3::Hash, SessionSummary)>>);

#[derive(Default)]
struct Scan {
    all: Vec<SessionSummary>,
    recovered: Vec<SessionSummary>,
}

/// A copied meeting folder may still carry the original ID. Never pick one of
/// two different directories by enumeration order for export or removal.
pub(crate) struct SessionDirectories<'a>(HashMap<&'a str, Option<&'a str>>);

impl<'a> SessionDirectories<'a> {
    pub(crate) fn from_list(list: &'a [SessionSummary]) -> Self {
        let mut dirs = HashMap::with_capacity(list.len());
        for summary in list {
            dirs.entry(summary.session_id.as_str())
                .and_modify(|v| *v = None)
                .or_insert(Some(summary.dir_name.as_str()));
        }
        Self(dirs)
    }

    pub(crate) fn conflicts(&self) -> impl Iterator<Item = &'a str> + '_ {
        self.0
            .iter()
            .filter_map(|(&id, dir)| dir.is_none().then_some(id))
    }

    pub(crate) fn is_unique(&self, id: &str) -> bool {
        matches!(self.0.get(id), Some(Some(_)))
    }

    pub(crate) fn unique(&self, id: &str) -> Result<&'a str> {
        match self.0.get(id) {
            Some(Some(dir)) => Ok(dir),
            Some(None) => Err(MeetingCaptureError::Session(format!(
                "Multiple folders have the same meeting ID '{id}'. Move the backup outside the sessions folder."
            ))),
            None => Err(MeetingCaptureError::Session(format!(
                "Session '{id}' not found"
            ))),
        }
    }
}

impl SessionManager {
    pub(super) fn unique_session_dir(&self, id: &str) -> Result<PathBuf> {
        let list = self.list_sessions()?;
        let dirs = SessionDirectories::from_list(&list);
        Ok(self.sessions_dir().join(dirs.unique(id)?))
    }

    pub(crate) fn folder_to_open(&self, id: Option<&str>) -> Result<PathBuf> {
        if let Some(id) = id {
            return self.resolve_session_dir(id);
        }
        let root = self.sessions_dir();
        let list = self.list_sessions()?;
        if let Some(latest) = list.first() {
            // If there are multiple copies, open their parent so the user
            // can move the backup without us choosing the wrong copy.
            return Ok(
                if SessionDirectories::from_list(&list).is_unique(&latest.session_id) {
                    root.join(&latest.dir_name)
                } else {
                    root
                },
            );
        }
        std::fs::create_dir_all(&root)?;
        Ok(root)
    }

    pub fn list_sessions(&self) -> Result<Vec<SessionSummary>> {
        Ok(self.scan_sessions(false)?.all)
    }

    pub fn recover_unclean_sessions(&self) -> Result<Vec<SessionSummary>> {
        Ok(self.scan_sessions(true)?.recovered)
    }

    pub(crate) fn recover_and_list_sessions(&self) -> Result<Vec<SessionSummary>> {
        let scan = self.scan_sessions(true)?;
        if !scan.recovered.is_empty() {
            tracing::info!(
                count = scan.recovered.len(),
                "Recovered interrupted sessions"
            );
        }
        Ok(scan.all)
    }

    fn scan_sessions(&self, recover: bool) -> Result<Scan> {
        let mut scan = Scan::default();
        // No locks during filesystem access or recovery. Concurrent scans can
        // each rebuild the cache independently without affecting correctness.
        let mut previous =
            std::mem::take(&mut *self.catalog.0.lock().unwrap_or_else(|e| e.into_inner()));
        let mut next = HashMap::with_capacity(previous.len());
        let dirs = match std::fs::read_dir(self.sessions_dir()) {
            Ok(dirs) => dirs,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(scan),
            Err(err) => return Err(err.into()),
        };
        let active = self.active_session().map(|s| &s.session_dir);
        let active_canonical = active.and_then(|dir| std::fs::canonicalize(dir).ok());
        for entry in dirs {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let dir = entry.path();
            let path = dir.join(SESSION_MANIFEST_FILE);
            let bytes = match read_bytes_with_retry(&path) {
                Ok(bytes) => bytes,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                Err(err) => {
                    tracing::warn!(path = %path.display(), error = %err, "Cannot read session");
                    continue;
                }
            };
            let digest = blake3::hash(&bytes);
            let canonical = std::fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
            if let Some((old, summary)) = previous.remove(&canonical)
                && old == digest
                && !(recover && summary.status == SessionLifecycleStatus::Active)
            {
                next.insert(canonical, (digest, summary.clone()));
                scan.all.push(summary);
                continue;
            }
            let manifest = match parse_manifest(&bytes, &path, &canonical) {
                Ok(manifest) => manifest,
                Err(err) => {
                    tracing::warn!(path = %path.display(), error = %err, "Skipping unreadable session manifest");
                    continue;
                }
            };
            let summary = manifest.to_summary();
            if recover
                && summary.status == SessionLifecycleStatus::Active
                && active != Some(&dir)
                && active_canonical.as_ref() != Some(&canonical)
            {
                match self.recover_single_unclean_session(&dir, &path, manifest) {
                    Ok(updated) => {
                        // The recovery wrote new bytes. Never cache them under
                        // the digest of the interrupted manifest.
                        scan.recovered.push(updated.clone());
                        scan.all.push(updated);
                        continue;
                    }
                    Err(err) => {
                        tracing::warn!(path = %path.display(), error = %err, "Recovery deferred");
                    }
                }
            }
            next.insert(canonical, (digest, summary.clone()));
            scan.all.push(summary);
        }
        *self.catalog.0.lock().unwrap_or_else(|e| e.into_inner()) = next;
        for list in [&mut scan.all, &mut scan.recovered] {
            list.sort_by(|a, b| {
                b.start_time_utc
                    .cmp(&a.start_time_utc)
                    .then_with(|| b.dir_name.cmp(&a.dir_name))
            });
        }
        Ok(scan)
    }
}
