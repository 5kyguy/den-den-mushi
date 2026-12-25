//! Notification history.
//!
//! Entries are newest first. The cap is a hard limit: a new notification
//! drops the oldest ones, and a lower cap drops them from disk on the next
//! load. Image pixel data is never stored. An icon is a glyph, a theme icon
//! name, or a file path.

use crate::model::{
    bound_action, cap_glyph, truncate_bytes, IconSource, Note, Urgency, GLYPH_BELL, MAX_ACTIONS,
    MAX_ACTION_PAIRS_SCANNED,
};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::io::{self, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const FILE_VERSION: u32 = 1;

/// Per-entry caps, in bytes, cut on a character boundary. The bus already
/// clamps a notification tighter than this; these also bound a hand-edited
/// or stale file on load.
const MAX_APP_BYTES: usize = 1024;
const MAX_SUMMARY_BYTES: usize = 16 * 1024;
const MAX_BODY_BYTES: usize = 32 * 1024;
const MAX_URGENCY_BYTES: usize = 16;
/// Longest icon name or file path kept. A longer one becomes the bell
/// glyph: a cut path or name would point at something else.
const MAX_ICON_VALUE_BYTES: usize = 4096;
/// Budget for the encoded list. Past it the oldest entries are dropped, so
/// the file and each `History` reply stay bounded at any `history_max`.
pub const MAX_HISTORY_BYTES: usize = 8 * 1024 * 1024;
/// How long the writer waits for the log to go quiet before saving.
const SAVE_DEBOUNCE: Duration = Duration::from_millis(500);
/// Longest a change waits on disk while notifications keep arriving.
const SAVE_MAX_DELAY: Duration = Duration::from_secs(2);
/// How long `flush` waits for the writer.
const FLUSH_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub id: u32,
    pub app_name: String,
    pub icon: HistoryIcon,
    pub summary: String,
    pub body: String,
    pub urgency: String,
    pub timestamp: i64,
    pub actions: Vec<HistoryAction>,
    pub dismissed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryAction {
    pub key: String,
    pub label: String,
}

/// Icon reference stored with a history entry. There is no pixel variant.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryIcon {
    pub kind: HistoryIconKind,
    pub value: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HistoryIconKind {
    Glyph,
    IconName,
    File,
}

#[derive(Debug)]
pub struct HistoryLog {
    entries: Vec<HistoryEntry>,
    /// Sum of `encoded_len` over `entries`, kept in step with every change.
    bytes: usize,
    max: usize,
    persist: bool,
    path: PathBuf,
}

#[derive(Serialize)]
struct HistoryDocument<'a> {
    version: u32,
    entries: &'a [HistoryEntry],
}

#[derive(Deserialize)]
struct HistoryDocumentOwned {
    version: u32,
    entries: Vec<HistoryEntry>,
}

impl HistoryLog {
    /// In-memory log. Nothing is read or written.
    #[cfg(test)]
    pub fn memory(max: usize) -> Self {
        Self::load(max, false, PathBuf::new())
    }

    /// Load `$XDG_STATE_HOME/den-den-mushi/history.json` when `persist` is set.
    ///
    /// A missing file is an empty log. A file this process cannot decode is
    /// ignored so a bad write cannot stop the daemon. When persistence is
    /// off, an existing file is left untouched.
    pub fn load(max: usize, persist: bool, path: PathBuf) -> Self {
        let mut log = Self {
            entries: Vec::new(),
            bytes: 0,
            max,
            persist,
            path,
        };
        if !persist || log.path.as_os_str().is_empty() {
            return log;
        }
        match read_document(&log.path) {
            Ok(entries) => {
                log.entries = entries;
                if log.normalize() {
                    log.store();
                } else {
                    tighten(&log.path);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                eprintln!("den-den-mushi: ignoring history file ({error})");
            }
        }
        log
    }

    #[cfg(test)]
    pub fn entries(&self) -> &[HistoryEntry] {
        &self.entries
    }

    /// First freedesktop id that is not already saved.
    ///
    /// The counter starts here after a restart so a new notification cannot
    /// reuse an id that `RemoveHistory` and `InvokeHistory` still mean.
    pub fn next_id_seed(&self) -> u32 {
        self.entries
            .iter()
            .map(|entry| entry.id)
            .max()
            .unwrap_or(0)
            .saturating_add(1)
            .max(1)
    }

    pub fn contains_id(&self, id: u32) -> bool {
        self.entries.iter().any(|entry| entry.id == id)
    }

    /// JSON array, newest first. This is the `History` return value.
    pub fn to_json(&self) -> String {
        serde_json::to_string(&self.entries).unwrap_or_else(|_| "[]".to_string())
    }

    /// Insert or replace `note` at the front. Returns whether the log changed.
    pub fn record(&mut self, note: &Note, actions: &[String], dismissed: bool) -> bool {
        if self.max == 0 {
            return self.clear();
        }
        let entry = HistoryEntry::from_note(note, actions, dismissed);
        if let Some(index) = self
            .entries
            .iter()
            .position(|existing| existing.id == entry.id)
        {
            let replaced = self.entries.remove(index);
            self.bytes -= replaced.encoded_len();
        }
        self.bytes += entry.encoded_len();
        self.entries.insert(0, entry);
        while self.entries.len() > self.max {
            self.pop_oldest();
        }
        self.fit_budget();
        true
    }

    fn pop_oldest(&mut self) {
        if let Some(oldest) = self.entries.pop() {
            self.bytes -= oldest.encoded_len();
        }
    }

    fn recount(&mut self) {
        self.bytes = self.entries.iter().map(HistoryEntry::encoded_len).sum();
    }

    /// Drop the oldest entries until the encoded list fits
    /// [`MAX_HISTORY_BYTES`]. The newest entry always stays.
    fn fit_budget(&mut self) {
        while self.bytes > MAX_HISTORY_BYTES && self.entries.len() > 1 {
            self.pop_oldest();
        }
    }

    /// User dismiss (freedesktop reason 2). Expiry and a client close do not.
    pub fn mark_dismissed(&mut self, id: u32) -> bool {
        let Some(entry) = self.entries.iter_mut().find(|entry| entry.id == id) else {
            return false;
        };
        if entry.dismissed {
            return false;
        }
        entry.dismissed = true;
        true
    }

    pub fn remove(&mut self, id: u32) -> bool {
        let before = self.entries.len();
        self.entries.retain(|entry| entry.id != id);
        self.recount();
        self.entries.len() != before
    }

    pub fn clear(&mut self) -> bool {
        if self.entries.is_empty() {
            return false;
        }
        self.entries.clear();
        self.bytes = 0;
        true
    }

    /// Write the file now, on this thread. The daemon saves through
    /// [`HistoryWriter`] instead, off the bus threads.
    pub fn store(&self) {
        if let Some((path, bytes)) = self.snapshot() {
            save_bytes(&path, &bytes);
        }
    }

    /// Path and encoded file, or `None` when nothing should be written.
    fn snapshot(&self) -> Option<(PathBuf, Vec<u8>)> {
        if !self.persist || self.path.as_os_str().is_empty() {
            return None;
        }
        Some((self.path.clone(), file_bytes(&self.entries)?))
    }

    /// Apply a new cap at runtime. Entries past the cap are dropped from
    /// the list, and from disk on the next store. Returns whether entries
    /// were dropped.
    pub fn set_max(&mut self, max: usize) -> bool {
        self.max = max;
        let before = self.entries.len();
        self.entries.truncate(max);
        self.recount();
        before != self.entries.len()
    }

    /// Turn persistence on or off at runtime. Returns whether the switch
    /// moved. The caller stores the list when it moves on: that is the
    /// moment the file starts existing again. Turning it off leaves the
    /// file as it is.
    pub fn set_persist(&mut self, persist: bool) -> bool {
        let was = self.persist;
        self.persist = persist;
        was != persist
    }

    /// Drop duplicate ids (keep the newest copy) and anything past the cap,
    /// bound each entry, and fit the byte budget.
    fn normalize(&mut self) -> bool {
        let original = self.entries.clone();
        let mut seen = HashSet::new();
        self.entries.retain(|entry| seen.insert(entry.id));
        self.entries.truncate(self.max);
        for entry in &mut self.entries {
            entry.bound();
        }
        self.recount();
        self.fit_budget();
        self.entries != original
    }
}

fn save_bytes(path: &Path, bytes: &[u8]) {
    if let Err(error) = crate::fsutil::write_private(path, bytes) {
        eprintln!("den-den-mushi: could not store history: {error}");
    }
}

enum WriterMessage {
    Dirty,
    Flush(mpsc::Sender<()>),
}

/// Saves the history file off the D-Bus threads.
///
/// A change only marks the log dirty. The worker waits until the log has
/// been quiet for [`SAVE_DEBOUNCE`], or [`SAVE_MAX_DELAY`] after the first
/// change, then encodes the list under the lock and writes it outside the
/// lock. After startup only this thread writes the file, so saves land in
/// order. Dropping the writer saves anything pending.
pub struct HistoryWriter {
    tx: Mutex<Option<mpsc::Sender<WriterMessage>>>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl HistoryWriter {
    pub fn spawn(log: Arc<Mutex<HistoryLog>>) -> Self {
        let (tx, rx) = mpsc::channel();
        let worker = std::thread::Builder::new()
            .name("den-den-mushi-history".into())
            .spawn(move || write_loop(&log, &rx));
        let worker = match worker {
            Ok(handle) => Some(handle),
            Err(error) => {
                eprintln!("den-den-mushi: history writer did not start ({error})");
                None
            }
        };
        Self {
            tx: Mutex::new(worker.as_ref().map(|_| tx)),
            worker: Mutex::new(worker),
        }
    }

    /// The log changed. It reaches disk after the debounce.
    pub fn mark_dirty(&self) {
        if let Some(tx) = lock(&self.tx).as_ref() {
            let _ = tx.send(WriterMessage::Dirty);
        }
    }

    /// Block until every change marked so far is on disk, or the timeout.
    pub fn flush(&self) {
        let (ack_tx, ack_rx) = mpsc::channel();
        let sent = lock(&self.tx)
            .as_ref()
            .is_some_and(|tx| tx.send(WriterMessage::Flush(ack_tx)).is_ok());
        if sent {
            let _ = ack_rx.recv_timeout(FLUSH_TIMEOUT);
        }
    }
}

impl Drop for HistoryWriter {
    fn drop(&mut self) {
        drop(lock(&self.tx).take());
        if let Some(worker) = lock(&self.worker).take() {
            let _ = worker.join();
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn write_loop(log: &Mutex<HistoryLog>, rx: &mpsc::Receiver<WriterMessage>) {
    let save = || {
        let snapshot = lock(log).snapshot();
        if let Some((path, bytes)) = snapshot {
            save_bytes(&path, &bytes);
        }
    };
    let mut dirty_since: Option<Instant> = None;
    loop {
        let message = match dirty_since {
            None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
            Some(first) => {
                let left = SAVE_MAX_DELAY.saturating_sub(first.elapsed());
                rx.recv_timeout(SAVE_DEBOUNCE.min(left))
            }
        };
        match message {
            Ok(WriterMessage::Dirty) => {
                dirty_since.get_or_insert_with(Instant::now);
            }
            Ok(WriterMessage::Flush(ack)) => {
                if dirty_since.take().is_some() {
                    save();
                }
                let _ = ack.send(());
            }
            Err(RecvTimeoutError::Timeout) => {
                dirty_since = None;
                save();
            }
            Err(RecvTimeoutError::Disconnected) => {
                if dirty_since.is_some() {
                    save();
                }
                return;
            }
        }
    }
}

impl HistoryEntry {
    fn from_note(note: &Note, actions: &[String], dismissed: bool) -> Self {
        let mut entry = Self {
            id: note.id,
            app_name: note.app_name.clone(),
            icon: history_icon(note),
            summary: note.summary.clone(),
            body: note.body.clone(),
            urgency: urgency_name(note.urgency).to_string(),
            timestamp: note.created_unix,
            actions: history_actions(actions),
            dismissed,
        };
        entry.bound();
        entry
    }

    /// Apply the per-entry caps. Returns whether anything was cut.
    fn bound(&mut self) -> bool {
        let mut changed = cut(&mut self.app_name, MAX_APP_BYTES);
        changed |= cut(&mut self.summary, MAX_SUMMARY_BYTES);
        changed |= cut(&mut self.body, MAX_BODY_BYTES);
        changed |= cut(&mut self.urgency, MAX_URGENCY_BYTES);
        changed |= self.icon.bound();
        let before = self.actions.clone();
        self.actions = before
            .iter()
            .take(MAX_ACTION_PAIRS_SCANNED)
            .filter_map(|action| bound_action(&action.key, &action.label))
            .take(MAX_ACTIONS + 1)
            .map(|(key, label)| HistoryAction { key, label })
            .collect();
        changed | (self.actions != before)
    }

    /// Bytes this entry adds to the pretty-printed file, including JSON
    /// escapes. Close enough to budget by, without encoding it.
    fn encoded_len(&self) -> usize {
        const ENTRY_OVERHEAD: usize = 256;
        const ACTION_OVERHEAD: usize = 64;
        ENTRY_OVERHEAD
            + json_len(&self.app_name)
            + json_len(&self.icon.value)
            + json_len(&self.summary)
            + json_len(&self.body)
            + json_len(&self.urgency)
            + self
                .actions
                .iter()
                .map(|action| ACTION_OVERHEAD + json_len(&action.key) + json_len(&action.label))
                .sum::<usize>()
    }
}

impl HistoryIcon {
    fn bound(&mut self) -> bool {
        let fits = match self.kind {
            HistoryIconKind::Glyph => {
                let capped = cap_glyph(&self.value);
                if capped.len() == self.value.len() {
                    return false;
                }
                self.value = capped.to_string();
                return true;
            }
            HistoryIconKind::IconName | HistoryIconKind::File => {
                self.value.len() <= MAX_ICON_VALUE_BYTES
            }
        };
        if fits {
            return false;
        }
        self.kind = HistoryIconKind::Glyph;
        self.value = GLYPH_BELL.to_string();
        true
    }
}

fn cut(text: &mut String, max: usize) -> bool {
    let end = truncate_bytes(text, max).len();
    if end == text.len() {
        return false;
    }
    text.truncate(end);
    true
}

/// Length of `text` as a JSON string body.
fn json_len(text: &str) -> usize {
    text.bytes()
        .map(|byte| match byte {
            b'"' | b'\\' | b'\n' | b'\r' | b'\t' | 0x08 | 0x0c => 2,
            0x00..=0x1f => 6,
            _ => 1,
        })
        .sum()
}

pub fn parse_entries(json: &str) -> Result<Vec<HistoryEntry>, String> {
    serde_json::from_str(json).map_err(|error| format!("history response was not a list ({error})"))
}

fn urgency_name(urgency: Urgency) -> &'static str {
    match urgency {
        Urgency::Low => "low",
        Urgency::Normal => "normal",
        Urgency::Critical => "critical",
    }
}

/// Glyph, icon name, or file path. `image-data` pixels become the glyph.
pub fn history_icon(note: &Note) -> HistoryIcon {
    match &note.icon {
        IconSource::Glyph(value) if !value.is_empty() => HistoryIcon {
            kind: HistoryIconKind::Glyph,
            value: value.clone(),
        },
        IconSource::IconName(value) if !value.is_empty() => HistoryIcon {
            kind: HistoryIconKind::IconName,
            value: value.clone(),
        },
        IconSource::File(path) => HistoryIcon {
            kind: HistoryIconKind::File,
            value: path.display().to_string(),
        },
        IconSource::Rgba { .. } | IconSource::Glyph(_) | IconSource::IconName(_) => HistoryIcon {
            kind: HistoryIconKind::Glyph,
            value: note.glyph_fallback.clone(),
        },
    }
}

/// Every kept action, `default` included, under the same caps as the card.
fn history_actions(actions: &[String]) -> Vec<HistoryAction> {
    actions
        .chunks_exact(2)
        .take(MAX_ACTION_PAIRS_SCANNED)
        .filter_map(|pair| bound_action(&pair[0], &pair[1]))
        .take(MAX_ACTIONS + 1)
        .map(|(key, label)| HistoryAction { key, label })
        .collect()
}

fn file_bytes(entries: &[HistoryEntry]) -> Option<Vec<u8>> {
    let document = HistoryDocument {
        version: FILE_VERSION,
        entries,
    };
    let mut bytes = serde_json::to_vec_pretty(&document).ok()?;
    bytes.push(b'\n');
    Some(bytes)
}

/// A history file larger than this is not read.
const MAX_HISTORY_FILE_BYTES: u64 = 4 * MAX_HISTORY_BYTES as u64;

fn read_document(path: &Path) -> io::Result<Vec<HistoryEntry>> {
    let mut text = String::new();
    fs::File::open(path)?
        .take(MAX_HISTORY_FILE_BYTES + 1)
        .read_to_string(&mut text)?;
    if text.len() as u64 > MAX_HISTORY_FILE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "history file is too large",
        ));
    }
    let document: HistoryDocumentOwned = serde_json::from_str(&text)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    if document.version != FILE_VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unsupported history version {}", document.version),
        ));
    }
    Ok(document.entries)
}

fn tighten(path: &Path) {
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{IconSource, Note, Urgency, GLYPH_BELL};
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static SCRATCH_SEQ: AtomicU64 = AtomicU64::new(0);

    struct Scratch {
        dir: PathBuf,
    }

    impl Scratch {
        fn new() -> Self {
            let n = SCRATCH_SEQ.fetch_add(1, Ordering::Relaxed);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0);
            let dir = std::env::temp_dir().join(format!(
                "den-den-mushi-history-{}-{nanos}-{n}",
                std::process::id()
            ));
            fs::create_dir_all(&dir).expect("scratch dir");
            Self { dir }
        }

        fn path(&self) -> PathBuf {
            self.dir.join("history.json")
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn note(id: u32, summary: &str) -> Note {
        Note {
            id,
            app_name: "Spotify".into(),
            summary: summary.into(),
            body: format!("body {id}"),
            icon: IconSource::IconName("spotify".into()),
            glyph_fallback: GLYPH_BELL.into(),
            actions: vec![("pay".into(), "Pay".into())],
            has_default: true,
            urgency: Urgency::Normal,
            battery: false,
            expire_ms: None,
            exec: None,
            created_unix: 1_700_000_000 + i64::from(id),
            stack_tag: None,
        }
    }

    fn actions() -> Vec<String> {
        vec!["default".into(), "Open".into(), "pay".into(), "Pay".into()]
    }

    fn record_all(log: &mut HistoryLog, ids: &[u32]) {
        for id in ids {
            assert!(log.record(&note(*id, &format!("note {id}")), &actions(), false));
        }
    }

    #[test]
    fn id_seed_is_one_past_the_highest_saved_id() {
        let mut log = HistoryLog::memory(10);
        assert_eq!(log.next_id_seed(), 1);
        record_all(&mut log, &[1, 7, 3]);
        assert_eq!(log.next_id_seed(), 8);
        assert!(log.contains_id(7));
        assert!(!log.contains_id(8));
    }

    #[test]
    fn newest_entry_is_first() {
        let mut log = HistoryLog::memory(100);
        record_all(&mut log, &[4, 7, 9]);
        let ids: Vec<u32> = log.entries().iter().map(|entry| entry.id).collect();
        assert_eq!(ids, vec![9, 7, 4]);
        assert_eq!(log.entries()[0].summary, "note 9");
        assert_eq!(log.entries()[0].app_name, "Spotify");
        assert_eq!(log.entries()[0].urgency, "normal");
        assert_eq!(log.entries()[0].timestamp, 1_700_000_009);
        assert!(!log.entries()[0].dismissed);
        assert_eq!(
            log.entries()[0].actions,
            vec![
                HistoryAction {
                    key: "default".into(),
                    label: "Open".into(),
                },
                HistoryAction {
                    key: "pay".into(),
                    label: "Pay".into(),
                },
            ]
        );
        assert_eq!(log.entries()[0].icon.kind, HistoryIconKind::IconName);
        assert_eq!(log.entries()[0].icon.value, "spotify");
    }

    #[test]
    fn cap_drops_the_oldest_entries() {
        let mut log = HistoryLog::memory(2);
        record_all(&mut log, &[1, 2, 3]);
        let ids: Vec<u32> = log.entries().iter().map(|entry| entry.id).collect();
        assert_eq!(ids, vec![3, 2]);
        assert!(log.entries().iter().all(|entry| entry.id != 1));
    }

    #[test]
    fn zero_cap_keeps_nothing() {
        let mut log = HistoryLog::memory(0);
        assert!(!log.record(&note(1, "nope"), &actions(), false));
        assert!(log.entries().is_empty());
    }

    #[test]
    fn replacing_an_id_moves_it_to_the_front() {
        let mut log = HistoryLog::memory(10);
        record_all(&mut log, &[1, 2]);
        assert!(log.mark_dismissed(1));
        let mut updated = note(1, "replaced");
        updated.body = "new body".into();
        assert!(log.record(&updated, &actions(), false));
        let ids: Vec<u32> = log.entries().iter().map(|entry| entry.id).collect();
        assert_eq!(ids, vec![1, 2]);
        assert_eq!(log.entries()[0].summary, "replaced");
        assert!(!log.entries()[0].dismissed);
        assert_eq!(log.entries().len(), 2);
    }

    #[test]
    fn clear_and_remove_drop_entries() {
        let mut log = HistoryLog::memory(10);
        record_all(&mut log, &[1, 2, 3]);
        assert!(log.remove(2));
        assert!(!log.remove(2));
        let ids: Vec<u32> = log.entries().iter().map(|entry| entry.id).collect();
        assert_eq!(ids, vec![3, 1]);
        assert!(log.clear());
        assert!(log.entries().is_empty());
        assert!(!log.clear());
        assert!(!log.mark_dismissed(3));
    }

    #[test]
    fn dismiss_flag_sticks_until_the_entry_is_replaced() {
        let mut log = HistoryLog::memory(10);
        record_all(&mut log, &[5]);
        assert!(!log.mark_dismissed(9));
        assert!(log.mark_dismissed(5));
        assert!(!log.mark_dismissed(5));
        assert!(log.entries()[0].dismissed);
    }

    #[test]
    fn image_pixels_are_not_stored() {
        let mut pixels = note(8, "with image");
        pixels.icon = IconSource::Rgba {
            width: 1,
            height: 1,
            rgba: vec![9, 8, 7, 6],
        };
        pixels.glyph_fallback = GLYPH_BELL.into();
        let mut log = HistoryLog::memory(10);
        assert!(log.record(&pixels, &[], false));
        let json = log.to_json();
        assert!(!json.contains("\"rgba\""));
        assert!(!json.contains("[9,8,7,6]"));
        assert!(!json.contains("9,8,7,6"));
        assert_eq!(log.entries()[0].icon.kind, HistoryIconKind::Glyph);
        assert_eq!(log.entries()[0].icon.value, GLYPH_BELL);
        assert!(json.contains(GLYPH_BELL));
        let parsed = parse_entries(&json).unwrap();
        assert_eq!(parsed, log.entries());
    }

    #[test]
    fn file_icon_stores_the_path_only() {
        let mut image = note(3, "path");
        image.icon = IconSource::File(PathBuf::from("/tmp/album-art.png"));
        let mut log = HistoryLog::memory(10);
        log.record(&image, &[], false);
        assert_eq!(log.entries()[0].icon.kind, HistoryIconKind::File);
        assert_eq!(log.entries()[0].icon.value, "/tmp/album-art.png");
        assert!(!log.to_json().contains("rgba"));
    }

    #[test]
    fn persist_roundtrip_is_private_and_newest_first() {
        let scratch = Scratch::new();
        let path = scratch.path();
        let mut log = HistoryLog::load(2, true, path.clone());
        record_all(&mut log, &[1, 2, 3]);
        log.store();

        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let dir_mode = fs::metadata(&scratch.dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
        let names: Vec<_> = fs::read_dir(&scratch.dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["history.json".to_string()]);

        let text = fs::read_to_string(&path).unwrap();
        let document: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(document["version"], 1);
        assert!(text.ends_with('\n'));
        assert!(!text.contains("rgba"));

        let loaded = HistoryLog::load(2, true, path);
        let ids: Vec<u32> = loaded.entries().iter().map(|entry| entry.id).collect();
        assert_eq!(ids, vec![3, 2]);
        assert_eq!(loaded.entries()[0].summary, "note 3");
        assert_eq!(loaded.entries()[1].body, "body 2");
    }

    #[test]
    fn a_lower_cap_rewrites_the_file_without_the_dropped_entries() {
        let scratch = Scratch::new();
        let path = scratch.path();
        let mut log = HistoryLog::load(10, true, path.clone());
        record_all(&mut log, &[1, 2, 3]);
        log.store();
        let loaded = HistoryLog::load(1, true, path.clone());
        assert_eq!(loaded.entries().len(), 1);
        assert_eq!(loaded.entries()[0].id, 3);
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("note 3"));
        assert!(!text.contains("note 1"));
        assert!(!text.contains("note 2"));
    }

    #[test]
    fn set_max_trims_the_list_at_runtime() {
        let mut log = HistoryLog::memory(10);
        record_all(&mut log, &[1, 2, 3]);
        assert!(log.set_max(2));
        let ids: Vec<u32> = log.entries().iter().map(|entry| entry.id).collect();
        assert_eq!(ids, vec![3, 2]);
        // Growing the cap drops nothing.
        assert!(!log.set_max(10));
        assert_eq!(log.entries().len(), 2);
        // A new entry honors the runtime cap.
        assert!(!log.set_max(2));
        record_all(&mut log, &[4]);
        assert_eq!(log.entries().len(), 2);
        assert!(log.set_max(0));
        assert!(log.entries().is_empty());
        assert!(!log.record(&note(5, "nope"), &actions(), false));
    }

    #[test]
    fn set_max_trims_the_file_when_persist_is_on() {
        let scratch = Scratch::new();
        let path = scratch.path();
        let mut log = HistoryLog::load(10, true, path.clone());
        record_all(&mut log, &[1, 2, 3]);
        log.store();
        assert!(log.set_max(1));
        log.store();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("note 3"));
        assert!(!text.contains("note 1"));
        assert!(!text.contains("note 2"));
    }

    #[test]
    fn set_persist_writes_when_turned_on_and_freezes_when_off() {
        let scratch = Scratch::new();
        let path = scratch.path();
        let mut log = HistoryLog::load(10, false, path.clone());
        record_all(&mut log, &[1, 2]);
        log.store();
        assert!(!path.exists());

        assert!(log.set_persist(true));
        assert!(!log.set_persist(true));
        log.store();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("note 1"));
        assert!(text.contains("note 2"));

        assert!(log.set_persist(false));
        record_all(&mut log, &[3]);
        log.store();
        let after = fs::read_to_string(&path).unwrap();
        assert_eq!(after, text);
    }

    #[test]
    fn loose_file_mode_is_tightened_when_the_log_is_loaded() {
        let scratch = Scratch::new();
        let path = scratch.path();
        fs::write(&path, "{\"version\":1,\"entries\":[]}\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        let log = HistoryLog::load(10, true, path.clone());
        assert!(log.entries().is_empty());
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn replace_does_not_mix_the_previous_file_with_the_new_one() {
        let scratch = Scratch::new();
        let path = scratch.path();
        let mut log = HistoryLog::load(10, true, path.clone());
        record_all(&mut log, &[1]);
        log.store();
        let first = fs::read(&path).unwrap();
        record_all(&mut log, &[2]);
        log.store();
        let second = fs::read(&path).unwrap();
        assert_ne!(first, second);
        let text = String::from_utf8(second).unwrap();
        let document: serde_json::Value = serde_json::from_str(&text).unwrap();
        let ids: Vec<u64> = document["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["id"].as_u64().unwrap())
            .collect();
        assert_eq!(ids, vec![2, 1]);
    }

    #[test]
    fn memory_only_does_not_read_or_write_the_file() {
        let scratch = Scratch::new();
        let path = scratch.path();
        fs::write(&path, "{\"version\":1,\"entries\":[{\"id\":1}]}\n").unwrap();
        let before = fs::read(&path).unwrap();
        let mut log = HistoryLog::load(10, false, path.clone());
        assert!(log.entries().is_empty());
        assert!(log.record(&note(4, "ram"), &actions(), false));
        log.store();
        assert_eq!(log.entries().len(), 1);
        assert_eq!(fs::read(&path).unwrap(), before);
    }

    #[test]
    fn a_broken_file_is_ignored() {
        let scratch = Scratch::new();
        let path = scratch.path();
        fs::write(&path, b"{not json").unwrap();
        let log = HistoryLog::load(10, true, path.clone());
        assert!(log.entries().is_empty());
        assert_eq!(fs::read(&path).unwrap(), b"{not json");
    }

    #[test]
    fn clear_persists_an_empty_list() {
        let scratch = Scratch::new();
        let path = scratch.path();
        let mut log = HistoryLog::load(10, true, path.clone());
        record_all(&mut log, &[1, 2]);
        log.store();
        assert!(log.clear());
        log.store();
        let loaded = HistoryLog::load(10, true, path);
        assert!(loaded.entries().is_empty());
    }

    #[test]
    fn entries_are_capped_on_utf8_boundaries() {
        let mut long = note(1, &"é".repeat(MAX_SUMMARY_BYTES));
        long.app_name = "ü".repeat(MAX_APP_BYTES);
        long.body = "🔔".repeat(MAX_BODY_BYTES);
        long.icon = IconSource::IconName("x".repeat(MAX_ICON_VALUE_BYTES + 1));
        let mut flat = vec!["default".to_string(), "Open".to_string()];
        flat.push("k".repeat(crate::model::MAX_ACTION_KEY_BYTES + 1));
        flat.push("Dropped".into());
        for index in 0..(MAX_ACTIONS + 4) {
            flat.push(format!("k{index}"));
            flat.push("ä".repeat(200));
        }
        let mut log = HistoryLog::memory(10);
        assert!(log.record(&long, &flat, false));
        let entry = &log.entries()[0];
        assert!(entry.summary.len() <= MAX_SUMMARY_BYTES);
        assert!(entry.app_name.len() <= MAX_APP_BYTES);
        assert!(entry.body.len() <= MAX_BODY_BYTES);
        assert!(long.summary.starts_with(&entry.summary));
        assert!(long.body.starts_with(&entry.body));
        assert!(entry.body.chars().all(|c| c == '🔔'));
        assert_eq!(entry.icon.kind, HistoryIconKind::Glyph);
        assert_eq!(entry.icon.value, GLYPH_BELL);
        assert_eq!(entry.actions.len(), MAX_ACTIONS + 1);
        assert_eq!(entry.actions[0].key, "default");
        assert!(entry
            .actions
            .iter()
            .all(|action| action.key.len() <= crate::model::MAX_ACTION_KEY_BYTES));
        assert_eq!(
            entry.actions[1].label.chars().count(),
            crate::model::MAX_ACTION_LABEL_CHARS
        );

        let mut glyph = note(2, "glyph");
        glyph.icon = IconSource::Glyph("\u{f009a}".repeat(40));
        log.record(&glyph, &[], false);
        assert!(log.entries()[0].icon.value.len() <= crate::model::MAX_GLYPH_BYTES);
    }

    #[test]
    fn a_loaded_file_is_bounded_and_rewritten() {
        let scratch = Scratch::new();
        let path = scratch.path();
        let document = serde_json::json!({
            "version": 1,
            "entries": [{
                "id": 3,
                "app_name": "a".repeat(MAX_APP_BYTES * 2),
                "icon": {"kind": "glyph", "value": "g".repeat(500)},
                "summary": "s",
                "body": "b".repeat(MAX_BODY_BYTES * 2),
                "urgency": "u".repeat(100),
                "timestamp": 1,
                "actions": [],
                "dismissed": false
            }]
        });
        fs::write(&path, document.to_string()).unwrap();
        let log = HistoryLog::load(10, true, path.clone());
        let entry = &log.entries()[0];
        assert_eq!(entry.app_name.len(), MAX_APP_BYTES);
        assert_eq!(entry.body.len(), MAX_BODY_BYTES);
        assert_eq!(entry.urgency.len(), MAX_URGENCY_BYTES);
        assert_eq!(entry.icon.value.len(), crate::model::MAX_GLYPH_BYTES);
        let reloaded = HistoryLog::load(10, true, path);
        assert_eq!(reloaded.entries(), log.entries());
    }

    #[test]
    fn the_saved_list_fits_the_byte_budget() {
        let scratch = Scratch::new();
        let path = scratch.path();
        let mut log = HistoryLog::load(10_000, true, path.clone());
        let big = "x".repeat(MAX_BODY_BYTES);
        let count = (MAX_HISTORY_BYTES / MAX_BODY_BYTES) as u32 + 50;
        for id in 1..=count {
            let mut entry = note(id, "big");
            entry.body = big.clone();
            log.record(&entry, &[], false);
        }
        assert!(log.entries().len() < count as usize);
        assert_eq!(log.entries()[0].id, count);
        let total: usize = log.entries().iter().map(HistoryEntry::encoded_len).sum();
        assert_eq!(total, log.bytes);
        assert!(total <= MAX_HISTORY_BYTES);
        log.store();
        assert!(fs::metadata(&path).unwrap().len() <= MAX_HISTORY_BYTES as u64);
    }

    #[test]
    fn encoded_len_is_at_least_the_real_encoding() {
        let mut entry = note(9, "quote \" and \\ and \u{1}");
        entry.body = "line\nnext\t\u{0}".into();
        let mut log = HistoryLog::memory(10);
        log.record(&entry, &actions(), false);
        let saved = &log.entries()[0];
        let real = serde_json::to_vec_pretty(saved).unwrap().len();
        assert!(
            saved.encoded_len() >= real,
            "{} < {real}",
            saved.encoded_len()
        );
    }

    #[test]
    fn the_writer_saves_after_a_quiet_period_on_flush_and_on_drop() {
        let scratch = Scratch::new();
        let path = scratch.path();
        let log = Arc::new(Mutex::new(HistoryLog::load(10, true, path.clone())));
        let writer = HistoryWriter::spawn(Arc::clone(&log));
        let saved_ids = || -> Vec<u32> {
            let Ok(text) = fs::read_to_string(&path) else {
                return Vec::new();
            };
            let document: HistoryDocumentOwned = serde_json::from_str(&text).unwrap();
            document.entries.iter().map(|entry| entry.id).collect()
        };

        log.lock().unwrap().record(&note(1, "one"), &[], false);
        writer.mark_dirty();
        assert!(!path.exists(), "saved before the debounce");
        let deadline = Instant::now() + SAVE_MAX_DELAY + Duration::from_secs(3);
        while saved_ids() != vec![1] {
            assert!(Instant::now() < deadline, "debounced save never landed");
            std::thread::sleep(Duration::from_millis(20));
        }
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);

        log.lock().unwrap().record(&note(2, "two"), &[], false);
        writer.mark_dirty();
        writer.flush();
        assert_eq!(saved_ids(), vec![2, 1]);

        log.lock().unwrap().record(&note(3, "three"), &[], false);
        writer.mark_dirty();
        drop(writer);
        assert_eq!(saved_ids(), vec![3, 2, 1]);
    }

    #[test]
    fn the_writer_skips_a_log_that_does_not_persist() {
        let scratch = Scratch::new();
        let path = scratch.path();
        let log = Arc::new(Mutex::new(HistoryLog::load(10, false, path.clone())));
        let writer = HistoryWriter::spawn(Arc::clone(&log));
        log.lock().unwrap().record(&note(1, "one"), &[], false);
        writer.mark_dirty();
        writer.flush();
        drop(writer);
        assert!(!path.exists());
    }
}
