//! Crash-safe draft storage.
//!
//! A take is stored as raw little-endian f32 PCM (`take.pcm`) plus an
//! atomically replaced `manifest.json` that records how many frames are
//! durable. A draft can therefore always be recovered up to its last commit,
//! independent of output format or the 4 GiB WAV limit.

use crate::model::{frame_bytes, frames_for_duration};
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const MANIFEST_VERSION: u32 = 1;
pub const SESSION_COMMIT_INTERVAL: Duration = Duration::from_secs(1);
pub const PEAKS_PER_SECOND: u64 = 50;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Manifest {
    pub version: u32,
    pub id: String,
    pub created_unix: i64,
    pub sample_rate: u32,
    pub channels: u16,
    pub committed_frames: u64,
    pub complete: bool,
    #[serde(default)]
    pub saved_to: Option<String>,
    #[serde(default)]
    pub interrupted: u64,
    #[serde(default)]
    pub gain_db: f32,
    #[serde(default)]
    pub effect: String,
    #[serde(default)]
    pub effect_amount: f32,
    #[serde(default = "default_true")]
    pub limiter: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone)]
pub struct DraftEntry {
    pub manifest: Manifest,
    pub dir: PathBuf,
    pub frames: u64,
    pub bytes: u64,
    pub saved_to: Option<String>,
}

impl DraftEntry {
    pub fn duration_secs(&self) -> f32 {
        if self.manifest.sample_rate == 0 {
            0.0
        } else {
            self.frames as f32 / self.manifest.sample_rate as f32
        }
    }
}

/// A finalized take held in memory (metadata + waveform peaks only; audio stays
/// on disk in the draft spool).
#[derive(Debug, Clone)]
pub struct Take {
    pub id: String,
    pub dir: PathBuf,
    pub sample_rate: u32,
    pub channels: u16,
    pub frames: u64,
    pub peak_abs: f32,
    pub peaks: Vec<(f32, f32)>,
    pub interrupted: u64,
    pub created_unix: i64,
    pub saved_to: Option<String>,
}

impl Take {
    pub fn duration_secs(&self) -> f32 {
        if self.sample_rate == 0 {
            0.0
        } else {
            self.frames as f32 / self.sample_rate as f32
        }
    }

    pub fn spool_path(&self) -> PathBuf {
        self.dir.join("take.pcm")
    }

    pub fn size_bytes(&self) -> u64 {
        self.frames
            .saturating_mul(frame_bytes(self.channels) as u64)
    }
}

pub fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Resolve the state directory. `RICOCHET_STATE_DIR` overrides the XDG default
/// so users can relocate drafts or run tests in isolation.
pub fn default_state_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("RICOCHET_STATE_DIR") {
        if !dir.is_empty() {
            return PathBuf::from(dir);
        }
    }
    if let Some(dir) = std::env::var_os("XDG_STATE_HOME") {
        if !dir.is_empty() {
            return PathBuf::from(dir).join("ricochet");
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        if !home.is_empty() {
            return PathBuf::from(home).join(".local/state/ricochet");
        }
    }
    std::env::temp_dir().join("ricochet-state")
}

#[cfg(unix)]
fn create_private_dir(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    if path.is_dir() {
        return Ok(());
    }
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
}

#[cfg(not(unix))]
fn create_private_dir(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path)
}

#[cfg(unix)]
fn open_private_file(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
}

#[cfg(not(unix))]
fn open_private_file(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)
}

fn sync_parent(dir: &Path) {
    // Best effort: makes the rename durable on filesystems that support it.
    if let Ok(f) = File::open(dir) {
        let _ = f.sync_all();
    }
}

fn write_atomic(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    let tmp = dir.join(format!(".{name}.tmp-{}", std::process::id()));
    let dst = dir.join(name);
    {
        let mut f = open_private_file(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    match fs::rename(&tmp, &dst) {
        Ok(()) => {
            sync_parent(dir);
            Ok(())
        }
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// Create a session directory and return its path. The directory is private
/// (0700 on Unix) and must not already exist.
pub fn create_session_dir(root: &Path, id: &str) -> io::Result<PathBuf> {
    create_private_dir(root)?;
    let dir = root.join(id);
    create_private_dir(&dir)?;
    // Re-assert permissions even if umask or a pre-existing directory differs.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    }
    Ok(dir)
}

/// Write the manifest atomically with owner-only permissions.
pub fn write_manifest(dir: &Path, manifest: &Manifest) -> io::Result<()> {
    let json = serde_json::to_vec_pretty(manifest)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    write_atomic(dir, "manifest.json", &json)
}

pub fn read_manifest(dir: &Path) -> io::Result<Manifest> {
    let bytes = fs::read(dir.join("manifest.json"))?;
    serde_json::from_slice(&bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

pub fn take_path(dir: &Path) -> PathBuf {
    dir.join("take.pcm")
}

/// Generates a unique session ID from local time, process ID and a counter.
pub fn new_session_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let now = chrono::Local::now();
    format!(
        "{}-{:05}-{:06}",
        now.format("%Y%m%d-%H%M%S"),
        std::process::id() % 100_000,
        n % 1_000_000
    )
}

/// Streaming writer for a new draft. All writes are sequential; durability is
/// committed at most once per second and on finish.
pub struct SpoolWriter {
    dir: PathBuf,
    manifest: Manifest,
    file: BufWriter<File>,
    /// Frames handed to `write_frames` since the last successful commit.
    uncommitted_frames: u64,
    committed_frames: u64,
    last_commit: Instant,
    byte_buf: Vec<u8>,
    finished: bool,
}

impl SpoolWriter {
    pub fn create(
        root: &Path,
        id: &str,
        sample_rate: u32,
        channels: u16,
        gain_db: f32,
        effect: &str,
        effect_amount: f32,
        limiter: bool,
    ) -> io::Result<Self> {
        if sample_rate == 0 || channels == 0 || channels > 2 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid session format",
            ));
        }
        let dir = create_session_dir(root, id)?;
        let take = take_path(&dir);
        let file = open_private_file(&take)?;
        let manifest = Manifest {
            version: MANIFEST_VERSION,
            id: id.to_string(),
            created_unix: now_unix(),
            sample_rate,
            channels,
            committed_frames: 0,
            complete: false,
            saved_to: None,
            interrupted: 0,
            gain_db,
            effect: effect.to_string(),
            effect_amount,
            limiter,
        };
        if let Err(e) = write_manifest(&dir, &manifest) {
            let _ = fs::remove_dir_all(&dir);
            return Err(e);
        }
        Ok(Self {
            dir,
            manifest,
            file: BufWriter::with_capacity(64 * 1024, file),
            uncommitted_frames: 0,
            committed_frames: 0,
            last_commit: Instant::now(),
            byte_buf: Vec::with_capacity(64 * 1024),
            finished: false,
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn frames_written(&self) -> u64 {
        self.committed_frames + self.uncommitted_frames
    }

    /// Append interleaved frames. On error the draft remains recoverable up to
    /// the previously committed frame count.
    pub fn write_frames(&mut self, interleaved: &[f32], frames: usize) -> io::Result<()> {
        if self.finished {
            return Err(io::Error::new(
                io::ErrorKind::Other,
                "spool already finished",
            ));
        }
        let need = frames
            .checked_mul(self.manifest.channels as usize)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "too many frames"))?;
        if need > interleaved.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "not enough samples for frame count",
            ));
        }
        self.byte_buf.clear();
        for s in &interleaved[..need] {
            let v = if s.is_finite() { *s } else { 0.0 };
            self.byte_buf.extend_from_slice(&v.to_le_bytes());
        }
        self.file.write_all(&self.byte_buf)?;
        self.uncommitted_frames += frames as u64;
        if self.last_commit.elapsed() >= SESSION_COMMIT_INTERVAL {
            self.commit(false)?;
        }
        Ok(())
    }

    /// Flush and fsync data, then atomically advance the manifest.
    pub fn commit(&mut self, complete: bool) -> io::Result<()> {
        self.file.flush()?;
        self.file.get_ref().sync_data()?;
        let total = self.committed_frames + self.uncommitted_frames;
        let mut m = self.manifest.clone();
        m.committed_frames = total;
        m.complete = complete;
        write_manifest(&self.dir, &m)?;
        self.manifest = m;
        self.committed_frames = total;
        self.uncommitted_frames = 0;
        self.last_commit = Instant::now();
        Ok(())
    }

    pub fn set_interrupted(&mut self, count: u64) {
        self.manifest.interrupted = count;
    }

    /// Finalize the draft and return its manifest. On failure the draft stays
    /// on disk and recoverable up to its last good commit.
    pub fn finish(mut self) -> io::Result<Manifest> {
        self.commit(true)?;
        self.finished = true;
        Ok(self.manifest.clone())
    }
}

/// Mark a draft as saved to `saved_to`. Once marked, startup cleanup treats
/// the draft as a disposable playback cache.
pub fn mark_saved(dir: &Path, saved_to: &Path) -> io::Result<Manifest> {
    let mut m = read_manifest(dir)?;
    m.saved_to = Some(saved_to.to_string_lossy().into_owned());
    write_manifest(dir, &m)?;
    Ok(m)
}

fn unique_quarantine_path(quarantine_root: &Path, name: &str) -> PathBuf {
    let base = quarantine_root.join(name);
    if !base.exists() {
        return base;
    }
    for i in 1..10_000 {
        let candidate = quarantine_root.join(format!("{name}-{i}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    quarantine_root.join(format!("{name}-{}", now_unix()))
}

fn quarantine(quarantine_root: &Path, dir: &Path, name: &str) -> Option<PathBuf> {
    create_private_dir(quarantine_root).ok()?;
    let dest = unique_quarantine_path(quarantine_root, name);
    match fs::rename(dir, &dest) {
        Ok(()) => Some(dest),
        Err(_) => None,
    }
}

/// Scan the session directory for recoverable drafts.
///
/// `sessions_root` is the directory that directly contains session folders
/// (normally `<state>/sessions`). Quarantine lives next to it in
/// `<state>/quarantine`.
///
/// - Drafts explicitly marked saved are removed (they were playback caches).
/// - Empty drafts are removed.
/// - Corrupt or incomplete manifests are moved to `quarantine/` and reported.
/// - A take file shorter than the manifest claims is clamped to whole frames.
///
/// Never auto-deletes unsaved audio with at least one committed frame.
pub fn scan_drafts(sessions_root: &Path) -> (Vec<DraftEntry>, Vec<String>) {
    let mut drafts = Vec::new();
    let mut warnings = Vec::new();
    let sessions = sessions_root.to_path_buf();
    let quarantine_root = sessions_root
        .parent()
        .map(|p| p.join("quarantine"))
        .unwrap_or_else(|| sessions_root.join("quarantine"));
    let entries = match fs::read_dir(&sessions) {
        Ok(e) => e,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return (drafts, warnings),
        Err(e) => {
            warnings.push(format!(
                "Could not scan drafts in {}: {e}",
                sessions.display()
            ));
            return (drafts, warnings);
        }
    };

    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let manifest_path = dir.join("manifest.json");
        let manifest = match fs::read(&manifest_path)
            .map_err(|e| e.to_string())
            .and_then(|b| serde_json::from_slice::<Manifest>(&b).map_err(|e| e.to_string()))
        {
            Ok(m) => m,
            Err(e) => {
                match quarantine(&quarantine_root, &dir, &name) {
                    Some(dest) => warnings.push(format!(
                        "Draft {name} had an unreadable manifest ({e}); moved to {}",
                        dest.display()
                    )),
                    None => warnings.push(format!(
                        "Draft {name} had an unreadable manifest ({e}) and could not be quarantined"
                    )),
                }
                continue;
            }
        };

        if manifest.version != MANIFEST_VERSION
            || manifest.sample_rate == 0
            || manifest.channels == 0
            || manifest.channels > 2
        {
            let msg = format!(
                "Draft {name} uses an unsupported format (version {}, {} Hz, {} channels)",
                manifest.version, manifest.sample_rate, manifest.channels
            );
            if quarantine(&quarantine_root, &dir, &name).is_none() {
                warnings.push(format!("{msg}; quarantine failed"));
            } else {
                warnings.push(msg);
            }
            continue;
        }

        if manifest.saved_to.is_some() {
            // Successful saves mark the draft as a playback cache before it is
            // deleted. Clean up leftovers without prompting.
            let _ = fs::remove_dir_all(&dir);
            continue;
        }

        let take = take_path(&dir);
        let file_len = match fs::metadata(&take) {
            Ok(m) => m.len(),
            Err(e) => {
                let msg = format!("Draft {name} has no readable take.pcm ({e})");
                if quarantine_root.exists() || quarantine(&quarantine_root, &dir, &name).is_some() {
                    warnings.push(format!("{msg}; moved to quarantine"));
                } else {
                    warnings.push(msg);
                }
                continue;
            }
        };
        let fb = frame_bytes(manifest.channels) as u64;
        let available_frames = file_len / fb;
        let frames = manifest.committed_frames.min(available_frames);
        if frames == 0 {
            let _ = fs::remove_dir_all(&dir);
            continue;
        }
        let mut effective = manifest.clone();
        if effective.committed_frames != frames {
            warnings.push(format!(
                "Draft {name} was shorter than expected; recovered {frames} frames"
            ));
            effective.committed_frames = frames;
            let _ = write_manifest(&dir, &effective);
        }
        drafts.push(DraftEntry {
            manifest: effective,
            dir,
            frames,
            bytes: frames * fb,
            saved_to: None,
        });
    }

    drafts.sort_by_key(|d| std::cmp::Reverse(d.manifest.created_unix));
    (drafts, warnings)
}

/// Read a draft's spool and compute waveform overview peaks and peak level.
/// Progress is reported as a fraction in 0..=1.
pub fn load_take(entry: &DraftEntry, mut progress: impl FnMut(f32)) -> io::Result<Take> {
    let rate = entry.manifest.sample_rate;
    let channels = entry.manifest.channels as usize;
    let total_frames = entry.frames;
    let bucket = ((rate as u64) / PEAKS_PER_SECOND).max(1);
    let mut reader = BufReader::with_capacity(64 * 1024, File::open(take_path(&entry.dir))?);
    let mut peaks: Vec<(f32, f32)> = Vec::new();
    let mut peak_abs = 0.0_f32;
    let mut cur_min = 0.0_f32;
    let mut cur_max = 0.0_f32;
    let mut cur_count = 0u64;
    let mut frames_done = 0u64;
    let block_frames = 8192usize;
    let mut bytes = Vec::<u8>::new();

    while frames_done < total_frames {
        let want_frames = ((total_frames - frames_done) as usize).min(block_frames);
        let want_bytes = want_frames * channels * 4;
        bytes.resize(want_bytes, 0);
        reader.read_exact(&mut bytes[..want_bytes])?;
        let bytes = &bytes[..want_bytes];
        let mut pos = 0;
        for _ in 0..want_frames {
            let mut frame_min = f32::INFINITY;
            let mut frame_max = f32::NEG_INFINITY;
            for _ in 0..channels {
                let v = f32::from_le_bytes([
                    bytes[pos],
                    bytes[pos + 1],
                    bytes[pos + 2],
                    bytes[pos + 3],
                ]);
                pos += 4;
                let v = if v.is_finite() { v } else { 0.0 };
                frame_min = frame_min.min(v);
                frame_max = frame_max.max(v);
                peak_abs = peak_abs.max(v.abs());
            }
            cur_min = cur_min.min(frame_min);
            cur_max = cur_max.max(frame_max);
            cur_count += 1;
            if cur_count >= bucket {
                peaks.push((cur_min, cur_max));
                cur_min = 0.0;
                cur_max = 0.0;
                cur_count = 0;
            }
            frames_done += 1;
        }
        progress((frames_done as f32 / total_frames.max(1) as f32).clamp(0.0, 1.0));
    }
    if cur_count > 0 {
        peaks.push((cur_min, cur_max));
    }
    if peaks.is_empty() {
        peaks.push((0.0, 0.0));
    }
    Ok(Take {
        id: entry.manifest.id.clone(),
        dir: entry.dir.clone(),
        sample_rate: rate,
        channels: entry.manifest.channels,
        frames: total_frames,
        peak_abs,
        peaks,
        interrupted: entry.manifest.interrupted,
        created_unix: entry.manifest.created_unix,
        saved_to: None,
    })
}

/// Load metadata, waveform peaks and peak level for an edited draft directory.
pub fn load_take_from_dir(dir: &Path) -> io::Result<Take> {
    let manifest = read_manifest(dir)?;
    if manifest.version != MANIFEST_VERSION
        || manifest.sample_rate == 0
        || manifest.channels == 0
        || manifest.channels > 2
        || manifest.committed_frames == 0
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "draft manifest has an unsupported format or no frames",
        ));
    }
    let fb = frame_bytes(manifest.channels) as u64;
    let file_len = fs::metadata(take_path(dir))?.len();
    let frames = manifest.committed_frames.min(file_len / fb.max(1));
    if frames == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "draft has no audio",
        ));
    }
    let entry = DraftEntry {
        frames,
        bytes: frames * fb,
        saved_to: None,
        dir: dir.to_path_buf(),
        manifest,
    };
    load_take(&entry, |_| {})
}

/// Guard against malformed keep ranges before touching any files.
fn validate_keep_ranges(total_frames: u64, keep_ranges: &[(u64, u64)]) -> io::Result<u64> {
    let mut prev_end = 0u64;
    let mut new_frames = 0u64;
    for &(start, end) in keep_ranges {
        if start >= end || end > total_frames || start < prev_end {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid edit range",
            ));
        }
        prev_end = end;
        new_frames = new_frames
            .checked_add(end - start)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "edit result too large"))?;
    }
    if new_frames == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "an edit cannot remove every frame",
        ));
    }
    Ok(new_frames)
}

/// Non-destructive-to-the-user spool edit: write a new `take.pcm` containing
/// only the sorted, non-overlapping `keep_ranges` (in frames). The previous
/// spool is preserved as `take.undo.pcm` (hard link where possible) for one
/// level of undo, and the manifest is advanced atomically.
///
/// If anything fails before the manifest commit, the old spool remains in
/// place. Returns the new frame count.
pub fn rewrite_spool_ranges(
    dir: &Path,
    total_frames: u64,
    channels: u16,
    keep_ranges: &[(u64, u64)],
) -> io::Result<u64> {
    let new_frames = validate_keep_ranges(total_frames, keep_ranges)?;
    let src = take_path(dir);
    let undo = dir.join("take.undo.pcm");
    let tmp = dir.join(format!(".take.edit-{}", std::process::id()));
    let _ = fs::remove_file(&tmp);
    let fb = frame_bytes(channels) as u64;

    let copy_result = (|| -> io::Result<()> {
        let mut reader = BufReader::with_capacity(64 * 1024, File::open(&src)?);
        let mut writer = BufWriter::with_capacity(64 * 1024, open_private_file(&tmp)?);
        let mut buf = vec![0u8; 64 * 1024];
        for &(start, end) in keep_ranges {
            reader.seek(SeekFrom::Start(start * fb))?;
            let mut remaining = (end - start) * fb;
            while remaining > 0 {
                let want = remaining.min(buf.len() as u64) as usize;
                reader.read_exact(&mut buf[..want])?;
                writer.write_all(&buf[..want])?;
                remaining -= want as u64;
            }
        }
        writer.flush()?;
        writer.get_ref().sync_all()?;
        Ok(())
    })();
    if let Err(e) = copy_result {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }

    // Keep the previous spool as a one-level undo copy. A hard link is O(1)
    // and same-filesystem; fall back to a copy on filesystems without links.
    let _ = fs::remove_file(&undo);
    if fs::hard_link(&src, &undo).is_err() {
        if let Err(e) = fs::copy(&src, &undo) {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
    }
    if let Err(e) = fs::rename(&tmp, &src) {
        let _ = fs::remove_file(&tmp);
        let _ = fs::remove_file(&undo);
        return Err(e);
    }
    sync_parent(dir);

    let mut manifest = match read_manifest(dir) {
        Ok(m) => m,
        Err(e) => {
            // Roll back to the previous spool; the old manifest is still valid.
            let _ = fs::rename(&undo, &src);
            sync_parent(dir);
            return Err(e);
        }
    };
    manifest.committed_frames = new_frames;
    manifest.complete = true;
    manifest.saved_to = None;
    if let Err(e) = write_manifest(dir, &manifest) {
        // The old manifest still describes the previous frame count; restore it.
        let _ = fs::rename(&undo, &src);
        sync_parent(dir);
        return Err(e);
    }
    Ok(new_frames)
}

/// Undo the most recent spool edit by moving `take.undo.pcm` back into place
/// and restoring `old_frames` in the manifest.
pub fn undo_spool_edit(dir: &Path, old_frames: u64) -> io::Result<()> {
    let src = take_path(dir);
    let undo = dir.join("take.undo.pcm");
    if !undo.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "no undo copy is available",
        ));
    }
    let mut manifest = read_manifest(dir)?;
    let current_frames = manifest.committed_frames;
    manifest.committed_frames = old_frames;
    manifest.complete = true;
    manifest.saved_to = None;
    write_manifest(dir, &manifest)?;
    if let Err(e) = fs::rename(&undo, &src) {
        manifest.committed_frames = current_frames;
        let _ = write_manifest(dir, &manifest);
        return Err(e);
    }
    sync_parent(dir);
    Ok(())
}

/// Remove a draft directory. Errors are reported to the caller.
pub fn delete_draft(dir: &Path) -> io::Result<()> {
    if dir.exists() {
        fs::remove_dir_all(dir)?;
    }
    Ok(())
}

/// Format a duration in seconds as a compact human-readable string.
pub fn format_entry_duration(secs: f32) -> String {
    let frames = frames_for_duration(secs, 1000);
    crate::model::format_duration(frames, 1000)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn write_test_frames(w: &mut SpoolWriter, frames: usize, channels: u16) {
        let mut data = Vec::with_capacity(frames * channels as usize);
        for i in 0..frames {
            let v = ((i as f32) * 0.05).sin() * 0.5;
            for _ in 0..channels {
                data.push(v);
            }
        }
        w.write_frames(&data, frames).unwrap();
    }

    #[test]
    fn writer_creates_private_files_and_commits() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().join("sessions");
        let mut w =
            SpoolWriter::create(&root, "test-1", 48_000, 2, 0.0, "none", 0.5, true).unwrap();
        let dir = w.dir().to_path_buf();
        write_test_frames(&mut w, 1000, 2);
        assert_eq!(read_manifest(&dir).unwrap().committed_frames, 0);
        w.commit(false).unwrap();
        assert_eq!(read_manifest(&dir).unwrap().committed_frames, 1000);
        let m = w.finish().unwrap();
        assert!(m.complete);
        assert_eq!(m.committed_frames, 1000);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
                0o700
            );
            assert_eq!(
                fs::metadata(take_path(&dir)).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn uncommitted_tail_is_not_recovered() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().join("sessions");
        let mut w = SpoolWriter::create(&root, "crash", 48_000, 1, 0.0, "none", 0.5, true).unwrap();
        write_test_frames(&mut w, 500, 1);
        w.commit(false).unwrap();
        write_test_frames(&mut w, 700, 1);
        let dir = w.dir().to_path_buf();
        std::mem::forget(w); // simulate a crash before the next commit
        let (drafts, warnings) = scan_drafts(&root);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(drafts.len(), 1);
        assert_eq!(drafts[0].frames, 500);
        let take = load_take(&drafts[0], |_| {}).unwrap();
        assert_eq!(take.frames, 500);
        assert!(!take.peaks.is_empty());
        let _ = dir;
    }

    #[test]
    fn truncated_take_is_clamped_to_whole_frames() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().join("sessions");
        let mut w = SpoolWriter::create(&root, "short", 48_000, 2, 0.0, "none", 0.5, true).unwrap();
        write_test_frames(&mut w, 1000, 2);
        let dir = w.dir().to_path_buf();
        w.commit(false).unwrap();
        std::mem::forget(w);
        // Truncate the take file to 600.5 stereo frames.
        let f = OpenOptions::new()
            .write(true)
            .open(take_path(&dir))
            .unwrap();
        f.set_len(600 * 8 + 3).unwrap();
        drop(f);
        let (drafts, warnings) = scan_drafts(&root);
        assert_eq!(drafts.len(), 1);
        assert_eq!(drafts[0].frames, 600);
        assert!(warnings.iter().any(|w| w.contains("shorter")));
        assert_eq!(read_manifest(&dir).unwrap().committed_frames, 600);
    }

    #[test]
    fn corrupt_manifest_is_quarantined_not_deleted() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().join("sessions");
        let mut w = SpoolWriter::create(&root, "bad", 48_000, 1, 0.0, "none", 0.5, true).unwrap();
        write_test_frames(&mut w, 100, 1);
        let dir = w.dir().to_path_buf();
        w.commit(false).unwrap();
        std::mem::forget(w);
        fs::write(dir.join("manifest.json"), b"{ definitely not json").unwrap();
        let (drafts, warnings) = scan_drafts(&root);
        assert!(drafts.is_empty());
        assert!(warnings.iter().any(|w| w.contains("unreadable manifest")));
        assert!(!dir.exists());
        let q = tmp.path().join("quarantine");
        assert!(fs::read_dir(q).unwrap().next().is_some());
    }

    #[test]
    fn saved_cache_is_cleaned_up_without_prompt() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().join("sessions");
        let mut w =
            SpoolWriter::create(&root, "saved-cache", 48_000, 1, 0.0, "none", 0.5, true).unwrap();
        write_test_frames(&mut w, 100, 1);
        w.commit(false).unwrap();
        let dir = w.dir().to_path_buf();
        let mut manifest = read_manifest(&dir).unwrap();
        manifest.saved_to = Some("/tmp/final.flac".into());
        write_manifest(&dir, &manifest).unwrap();
        std::mem::forget(w); // simulate exit after saving but before cache cleanup

        let mut other =
            SpoolWriter::create(&root, "still-unsaved", 48_000, 1, 0.0, "none", 0.5, true).unwrap();
        write_test_frames(&mut other, 100, 1);
        let other_dir = other.dir().to_path_buf();
        other.commit(false).unwrap();
        std::mem::forget(other);

        let (drafts, warnings) = scan_drafts(&root);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert!(!dir.exists());
        assert!(other_dir.exists());
        assert_eq!(drafts.len(), 1);
        assert_eq!(drafts[0].manifest.id, "still-unsaved");
    }

    #[test]
    fn load_take_downsamples_waveform() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().join("sessions");
        let mut w = SpoolWriter::create(&root, "wave", 48_000, 1, 0.0, "none", 0.5, true).unwrap();
        write_test_frames(&mut w, 48_000, 1);
        let dir = w.dir().to_path_buf();
        w.finish().unwrap();
        let (drafts, _) = scan_drafts(&root);
        assert_eq!(drafts.len(), 1);
        let take = load_take(&drafts[0], |_| {}).unwrap();
        assert_eq!(take.frames, 48_000);
        assert!(
            take.peaks.len() >= 45 && take.peaks.len() <= 55,
            "{}",
            take.peaks.len()
        );
        assert!(take.peak_abs > 0.4);
        let _ = dir;
    }

    #[test]
    fn spool_edit_cuts_and_trims_with_undo() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().join("sessions");
        let mut w =
            SpoolWriter::create(&root, "edit-test", 48_000, 1, 0.0, "none", 0.5, true).unwrap();
        let dir = w.dir().to_path_buf();
        let frames = 1000usize;
        let data: Vec<f32> = (0..frames).map(|i| i as f32).collect();
        w.write_frames(&data, frames).unwrap();
        w.finish().unwrap();

        // Cut frames 100..500, keeping [0,100) and [500,1000).
        let new_frames = rewrite_spool_ranges(&dir, 1000, 1, &[(0, 100), (500, 1000)]).unwrap();
        assert_eq!(new_frames, 600);
        let bytes = fs::read(take_path(&dir)).unwrap();
        let values: Vec<f32> = bytes
            .chunks_exact(4)
            .map(|c| f32::from_le_bytes(c.try_into().unwrap()))
            .collect();
        assert_eq!(values.len(), 600);
        assert_eq!(values[0], 0.0);
        assert_eq!(values[99], 99.0);
        assert_eq!(values[100], 500.0);
        assert_eq!(values[599], 999.0);
        let take = load_take_from_dir(&dir).unwrap();
        assert_eq!(take.frames, 600);
        assert!(
            take.peaks
                .iter()
                .any(|&(lo, hi)| lo <= 500.0 && hi >= 999.0)
        );
        assert_eq!(read_manifest(&dir).unwrap().committed_frames, 600);

        // Undo restores the full spool and manifest.
        undo_spool_edit(&dir, 1000).unwrap();
        assert_eq!(load_take_from_dir(&dir).unwrap().frames, 1000);
        let bytes = fs::read(take_path(&dir)).unwrap();
        let last = f32::from_le_bytes(bytes[frames * 4 - 4..].try_into().unwrap());
        assert_eq!(last, 999.0);

        // Trim to [200, 400).
        let n = rewrite_spool_ranges(&dir, 1000, 1, &[(200, 400)]).unwrap();
        assert_eq!(n, 200);
        let bytes = fs::read(take_path(&dir)).unwrap();
        let vals: Vec<f32> = bytes
            .chunks_exact(4)
            .map(|c| f32::from_le_bytes(c.try_into().unwrap()))
            .collect();
        assert_eq!(vals[0], 200.0);
        assert_eq!(vals[199], 399.0);
        // A second undo is available for the latest edit.
        undo_spool_edit(&dir, 1000).unwrap();
        assert_eq!(load_take_from_dir(&dir).unwrap().frames, 1000);
        // Undo copy is consumed; a second undo fails cleanly.
        assert!(undo_spool_edit(&dir, 600).is_err());
    }

    #[test]
    fn invalid_edit_ranges_are_rejected_without_touching_the_spool() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().join("sessions");
        let mut w =
            SpoolWriter::create(&root, "edit-bad", 48_000, 2, 0.0, "none", 0.5, true).unwrap();
        let dir = w.dir().to_path_buf();
        write_test_frames(&mut w, 100, 2);
        w.commit(false).unwrap();
        let before = fs::read(take_path(&dir)).unwrap();
        for bad in [
            vec![],
            vec![(60, 40)],
            vec![(10, 20), (5, 30)],
            vec![(0, 101)],
            vec![(0, 50), (40, 100)],
        ] {
            assert!(
                rewrite_spool_ranges(&dir, 100, 2, &bad).is_err(),
                "ranges {bad:?} should fail"
            );
            assert_eq!(fs::read(take_path(&dir)).unwrap(), before);
        }
        assert_eq!(read_manifest(&dir).unwrap().committed_frames, 100);
        std::mem::forget(w);
    }

    #[test]
    fn zero_frame_draft_is_removed() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().join("sessions");
        let mut w = SpoolWriter::create(&root, "empty", 48_000, 1, 0.0, "none", 0.5, true).unwrap();
        w.commit(false).unwrap();
        let dir = w.dir().to_path_buf();
        std::mem::forget(w);
        let (drafts, warnings) = scan_drafts(&root);
        assert!(drafts.is_empty());
        assert!(warnings.is_empty());
        assert!(!dir.exists());
    }

    #[test]
    fn ids_are_unique() {
        let a = new_session_id();
        let b = new_session_id();
        assert_ne!(a, b);
        assert!(!a.contains('/') && !a.contains('\\'));
    }
}
