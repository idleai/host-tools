//! Local, bounded dispatch journal. Only the worker touches storage after open.

use super::{AuditEvent, AuditSink, OperationKind, Outcome};
use crate::{Error, Result};
use serde::Serialize;
use std::{
    collections::BTreeSet,
    fs::{self, File, Metadata, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    thread::{self, JoinHandle},
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::sync::mpsc::{self, Sender, error::TrySendError};

const SEGMENTS: usize = 8;
const SEGMENT_BYTES: u64 = 1024 * 1024;

/// A single-writer, best-effort audit sink for a private local Unix directory.
///
/// Each JSON line contains Unix milliseconds, BLAKE3 digests of the stable IDs
/// and fixed dispatch classifications. Treat digests as sensitive. Only lines
/// terminated by a newline are complete. Read files in numeric order.
///
/// The callback drops new events on overflow. The worker counts uncertain
/// writes and tries storage again on the next event, without replaying a
/// possibly committed write. Monitor the counters for each open journal.
/// A crash can lose queued events. This post-dispatch sink cannot gate writes.
///
/// Close or drop away from the dispatch thread. Both wait for the worker to
/// drain the queue and sync each write. Only explicit close reports loss.
#[derive(Debug)]
pub struct Journal {
    sender: Option<Sender<Entry>>,
    worker: Option<JoinHandle<()>>,
    full: AtomicU64,
    rejected: AtomicU64,
    delivery: Arc<Delivery>,
}

#[derive(Debug, Default)]
struct Delivery {
    written: AtomicU64,
    failed: AtomicU64,
    incomplete: AtomicU64,
}

impl Journal {
    /// Maximum waiting events, excluding the write in progress.
    pub const CAPACITY: usize = 256;

    /// Open or create a dedicated directory under a trusted parent.
    /// Retain up to eight 1 MiB segments, including the current one.
    ///
    /// # Errors
    /// Fails on unsupported platforms, unsafe permissions, competing writers,
    /// invalid segments, or storage and thread startup failures.
    pub fn open(directory: &Path) -> Result<Self> {
        let mut storage = Storage::open(directory)?;
        let mut active = storage.active_file()?;
        Self::start(move |entry, delivery| storage.append(&mut active, entry, delivery))
    }

    fn start(
        mut append: impl FnMut(&Entry, &Delivery) -> Result<()> + Send + 'static,
    ) -> Result<Self> {
        let (sender, mut receiver) = mpsc::channel(Self::CAPACITY);
        let delivery = Arc::new(Delivery::default());
        let counts = Arc::clone(&delivery);
        let worker = thread::Builder::new()
            .name("identity-audit".into())
            .spawn(move || {
                while let Some(entry) = receiver.blocking_recv() {
                    let counter = if append(&entry, &counts).is_ok() {
                        &counts.written
                    } else {
                        &counts.failed
                    };
                    let _previous = counter.fetch_add(1, Relaxed);
                }
            })?;
        Ok(Self {
            sender: Some(sender),
            worker: Some(worker),
            full: AtomicU64::default(),
            rejected: AtomicU64::default(),
            delivery,
        })
    }

    /// Currently reserved or waiting queue slots, excluding the active write.
    #[must_use]
    pub fn queued(&self) -> usize {
        self.sender
            .as_ref()
            .map_or(0, |sender| Self::CAPACITY.saturating_sub(sender.capacity()))
    }

    /// Events dropped because the queue was full.
    #[must_use]
    pub fn dropped_full(&self) -> u64 {
        self.full.load(Relaxed)
    }

    /// Events refused before enqueue due to clock, ID bounds or a stopped worker.
    #[must_use]
    pub fn rejected(&self) -> u64 {
        self.rejected.load(Relaxed)
    }

    /// Events confirmed by a successful file sync.
    #[must_use]
    pub fn written(&self) -> u64 {
        self.delivery.written.load(Relaxed)
    }

    /// Events whose durable storage could not be confirmed.
    #[must_use]
    pub fn failed(&self) -> u64 {
        self.delivery.failed.load(Relaxed)
    }

    /// Unterminated tails left intact when rolling to a new segment.
    #[must_use]
    pub fn incomplete_tails(&self) -> u64 {
        self.delivery.incomplete.load(Relaxed)
    }

    /// Drain the queue and release the directory lock.
    ///
    /// # Errors
    /// Returns a storage error if any delivery was lost or uncertain.
    pub fn close(mut self) -> Result<()> {
        self.finish()
    }

    fn finish(&mut self) -> Result<()> {
        drop(self.sender.take());
        if let Some(worker) = self.worker.take() {
            worker.join().map_err(|_panic| Error::Storage)?;
        }
        if self.dropped_full() != 0 || self.rejected() != 0 || self.failed() != 0 {
            return Err(Error::Storage);
        }
        Ok(())
    }
}

impl Drop for Journal {
    fn drop(&mut self) {
        let _result = self.finish();
    }
}

impl AuditSink for Journal {
    fn record(&self, event: AuditEvent<'_>) {
        if let Some(sender) = &self.sender {
            match sender.try_reserve() {
                Ok(slot) => {
                    if let Some(entry) = Entry::capture(&event) {
                        slot.send(entry);
                        return;
                    }
                }
                Err(TrySendError::Full(())) => {
                    let _previous = self.full.fetch_add(1, Relaxed);
                    return;
                }
                Err(TrySendError::Closed(())) => {}
            }
        }
        let _previous = self.rejected.fetch_add(1, Relaxed);
    }
}

#[derive(Serialize)]
struct Entry {
    unix_ms: u128,
    workspace_hash: String,
    actor_hash: Option<String>,
    operation: &'static str,
    outcome: &'static str,
    refusal: Option<Error>,
}

impl Entry {
    fn capture(event: &AuditEvent<'_>) -> Option<Self> {
        // Public ID wrappers can also be constructed outside authority validation.
        let workspace = &event.workspace.0;
        let actor = event.actor.map(|id| &id.0);
        if workspace.len() > 256 || actor.is_some_and(|id| id.len() > 256) {
            return None;
        }
        let (outcome, refusal) = match event.outcome {
            Outcome::Returned => ("returned", None),
            Outcome::MutationRefused => ("mutation_refused", None),
            Outcome::SourceRefused => ("source_refused", None),
            Outcome::Refused(error) => ("refused", Some(error)),
            Outcome::Interrupted => ("interrupted", None),
        };
        Some(Self {
            unix_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .ok()?
                .as_millis(),
            workspace_hash: blake3::hash(workspace.as_bytes()).to_hex().to_string(),
            actor_hash: actor.map(|id| blake3::hash(id.as_bytes()).to_hex().to_string()),
            operation: match event.operation {
                OperationKind::Bind => "bind",
                OperationKind::Checkout => "checkout",
                OperationKind::Preferences => "preferences",
                OperationKind::Roster => "roster",
                OperationKind::Acceptance => "acceptance",
                OperationKind::Mutation => "mutation",
                OperationKind::Source => "source",
                OperationKind::Unsupported => "unsupported",
            },
            outcome,
            refusal,
        })
    }
}

// The directory descriptor holds the writer lock. Check its identity on each
// append so a moved directory can't silently divert subsequent records.
struct Storage {
    path: PathBuf,
    directory: File,
    segments: BTreeSet<u64>,
}

impl Storage {
    fn open(path: &Path) -> Result<Self> {
        if !cfg!(unix) {
            return Err(Error::Version);
        }
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt as _;
            let _builder = builder.mode(0o700);
        }
        builder.recursive(true).create(path)?;
        let metadata = path.symlink_metadata()?;
        if !metadata.is_dir() {
            return Err(Error::Forbidden);
        }
        let directory = File::open(path)?;
        check_private(&metadata, &directory.metadata()?)?;
        directory.try_lock().map_err(|_error| Error::Busy)?;
        let mut storage = Self {
            path: path.canonicalize()?,
            directory,
            segments: BTreeSet::new(),
        };
        storage.check_directory()?;
        for entry in fs::read_dir(&storage.path)? {
            let entry = entry?;
            let Some(number) = entry.file_name().to_str().and_then(segment_number) else {
                continue;
            };
            storage.check_segment(&entry.path().symlink_metadata()?)?;
            if !storage.segments.insert(number) || storage.segments.len() > SEGMENTS {
                return Err(Error::Invalid);
            }
        }
        Ok(storage)
    }

    fn active_file(&mut self) -> Result<File> {
        let file = match self.segments.last() {
            Some(&last) => self.file(last, false)?,
            None => self.rotate()?,
        };
        self.directory.sync_all()?;
        // Persist the directory entry as well as the segment it contains.
        if let Some(parent) = self.path.parent() {
            File::open(parent)?.sync_all()?;
        }
        Ok(file)
    }

    fn check_directory(&self) -> Result<()> {
        check_private(&self.path.symlink_metadata()?, &self.directory.metadata()?)
    }

    fn check_segment(&self, metadata: &Metadata) -> Result<()> {
        if !metadata.is_file() || metadata.len() > SEGMENT_BYTES {
            return Err(Error::Invalid);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            if metadata.nlink() != 1
                || metadata.uid() != self.directory.metadata()?.uid()
                || metadata.mode() & 0o077 != 0
            {
                return Err(Error::Forbidden);
            }
        }
        Ok(())
    }

    fn file(&self, number: u64, create: bool) -> Result<File> {
        let path = self.path.join(segment_name(number));
        if !create {
            self.check_segment(&path.symlink_metadata()?)?;
        }
        let mut options = OpenOptions::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            let _options = options.mode(0o600);
        }
        let file = options
            .read(true)
            .append(true)
            .create_new(create)
            .open(&path)?;
        let metadata = file.metadata()?;
        self.check_segment(&metadata)?;
        check_private(&path.symlink_metadata()?, &metadata)?;
        Ok(file)
    }

    fn rotate(&mut self) -> Result<File> {
        let number = self
            .segments
            .last()
            .copied()
            .unwrap_or_default()
            .checked_add(1)
            .ok_or(Error::Storage)?;
        if self.segments.len() == SEGMENTS {
            let oldest = self.segments.first().copied().ok_or(Error::Storage)?;
            let path = self.path.join(segment_name(oldest));
            self.check_segment(&path.symlink_metadata()?)?;
            fs::remove_file(path)?;
            let _removed = self.segments.remove(&oldest);
            self.directory.sync_all()?;
        }
        let file = self.file(number, true)?;
        let _inserted = self.segments.insert(number);
        Ok(file)
    }

    fn append(&mut self, file: &mut File, entry: &Entry, delivery: &Delivery) -> Result<()> {
        let mut line = serde_json::to_vec(entry)?;
        line.push(b'\n');
        let bytes = u64::try_from(line.len()).map_err(|_error| Error::Invalid)?;
        if bytes > SEGMENT_BYTES {
            return Err(Error::Invalid);
        }
        self.check_directory()?;
        let last = self.segments.last().copied().ok_or(Error::Storage)?;
        let metadata = file.metadata()?;
        self.check_segment(&metadata)?;
        let path = self.path.join(segment_name(last));
        check_private(&path.symlink_metadata()?, &metadata)?;
        let size = metadata.len();
        if size != 0 {
            let mut tail = [0];
            let _offset = file.seek(SeekFrom::End(-1))?;
            file.read_exact(&mut tail)?;
            if tail != *b"\n" || size.saturating_add(bytes) > SEGMENT_BYTES {
                *file = self.rotate()?;
                if tail != *b"\n" {
                    let _previous = delivery.incomplete.fetch_add(1, Relaxed);
                }
            }
        }
        // Retry directory sync on an empty segment after any prior failure.
        if file.metadata()?.len() == 0 {
            self.directory.sync_all()?;
        }
        file.write_all(&line)?;
        file.sync_all()?;
        Ok(())
    }
}

fn check_private(path: &Metadata, opened: &Metadata) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        if path.mode() & 0o077 != 0 || path.dev() != opened.dev() || path.ino() != opened.ino() {
            return Err(Error::Forbidden);
        }
    }
    if path.file_type() != opened.file_type() {
        return Err(Error::Forbidden);
    }
    Ok(())
}

fn segment_name(number: u64) -> String {
    format!("audit-{number:020}.jsonl")
}

fn segment_number(name: &str) -> Option<u64> {
    let digits = name.strip_prefix("audit-")?.strip_suffix(".jsonl")?;
    if digits.len() != 20 || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

#[cfg(all(test, unix))]
mod tests {
    use super::{
        AuditEvent, AuditSink, Error, Journal, OperationKind, Outcome, SEGMENT_BYTES, SEGMENTS,
        segment_name,
    };
    use std::{
        fs::{self, OpenOptions, Permissions},
        io::Write as _,
        os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _, symlink},
        sync::mpsc,
        thread,
        time::{Duration, Instant, SystemTime, UNIX_EPOCH},
    };

    fn record(journal: &Journal) {
        journal.record(AuditEvent {
            workspace: &"private-workspace".into(),
            actor: Some(&"private-member".into()),
            operation: OperationKind::Roster,
            outcome: Outcome::Refused(Error::Forbidden),
        });
    }

    fn wait_for(condition: impl Fn() -> bool) {
        let start = Instant::now();
        while !condition() {
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "audit worker stalled"
            );
            thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn stalled_storage_drops_only_overflow_without_waiting() {
        let (started, ready) = mpsc::channel();
        let (release, blocked) = mpsc::channel();
        let mut first = true;
        let journal = Journal::start(move |_, _| {
            if first {
                first = false;
                started.send(()).unwrap();
                blocked.recv_timeout(Duration::from_secs(5)).unwrap();
            }
            Ok(())
        })
        .unwrap();
        record(&journal);
        ready.recv_timeout(Duration::from_secs(5)).unwrap();
        for _ in 0..=Journal::CAPACITY {
            record(&journal);
        }
        assert_eq!(journal.queued(), Journal::CAPACITY);
        assert_eq!(journal.dropped_full(), 1);
        assert_eq!(journal.written(), 0);
        release.send(()).unwrap();
        let accepted = u64::try_from(Journal::CAPACITY).unwrap().saturating_add(1);
        wait_for(|| journal.written() == accepted);
        assert_eq!(journal.close(), Err(Error::Storage));
    }

    #[test]
    fn close_and_drop_drain_private_timestamped_records_across_restart() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("private-audit");
        let segment = path.join(segment_name(1));
        let before = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis();
        let journal = Journal::open(&path).unwrap();
        assert_eq!(Journal::open(&path).unwrap_err(), Error::Busy);
        record(&journal);
        assert!(!format!("{journal:?}").contains("private"));
        journal.close().unwrap();
        let first = fs::read_to_string(&segment).unwrap();
        assert!(first.ends_with('\n'));
        assert!(!first.contains("private"));
        let row: serde_json::Value = serde_json::from_str(&first).unwrap();
        assert_eq!(row.get("operation").unwrap(), "roster");
        assert_eq!(row.get("outcome").unwrap(), "refused");
        assert_eq!(row.get("refusal").unwrap(), "forbidden");
        assert_eq!(
            row.get("actor_hash").unwrap(),
            &blake3::hash(b"private-member").to_hex().to_string()
        );
        let timestamp = row.get("unix_ms").unwrap().as_u64().unwrap();
        assert!(u128::from(timestamp) >= before);
        let journal = Journal::open(&path).unwrap();
        record(&journal);
        drop(journal);
        let contents = fs::read_to_string(&segment).unwrap();
        assert!(contents.starts_with(&first));
        assert_eq!(contents.lines().count(), 2);
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&segment).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn restart_isolates_partial_tail_and_retains_only_bounded_segments() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("journal");
        Journal::open(&path).unwrap().close().unwrap();
        let unrelated = path.join("audit-unrelated.jsonl");
        fs::write(&unrelated, b"keep").unwrap();
        let last = u64::try_from(SEGMENTS).unwrap();
        for number in 1..=last {
            let mut file = OpenOptions::new()
                .append(true)
                .create(true)
                .mode(0o600)
                .open(path.join(segment_name(number)))
                .unwrap();
            file.write_all(b"{}\n{").unwrap();
        }
        let journal = Journal::open(&path).unwrap();
        record(&journal);
        wait_for(|| journal.written() == 1);
        assert_eq!(journal.incomplete_tails(), 1);
        journal.close().unwrap();
        assert_eq!(fs::read(&unrelated).unwrap(), b"keep");
        assert!(!path.join(segment_name(1)).exists());
        assert_eq!(fs::read(path.join(segment_name(last))).unwrap(), b"{}\n{");
        let next = last.saturating_add(1);
        let full = path.join(segment_name(next));
        let line = fs::read_to_string(&full).unwrap();
        assert!(serde_json::from_str::<serde_json::Value>(&line).is_ok());
        let mut file = OpenOptions::new().append(true).open(&full).unwrap();
        file.set_len(SEGMENT_BYTES.saturating_sub(1)).unwrap();
        file.write_all(b"\n").unwrap();
        let journal = Journal::open(&path).unwrap();
        record(&journal);
        journal.close().unwrap();
        assert!(!path.join(segment_name(2)).exists());
        assert_eq!(fs::metadata(full).unwrap().len(), SEGMENT_BYTES);
        assert!(path.join(segment_name(next.saturating_add(1))).is_file());
    }

    #[test]
    fn storage_outage_is_visible_and_delivery_resumes_without_replay() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("journal");
        let moved = temp.path().join("offline");
        let journal = Journal::open(&path).unwrap();
        fs::rename(&path, &moved).unwrap();
        record(&journal);
        wait_for(|| journal.failed() == 1);
        fs::rename(&moved, &path).unwrap();
        record(&journal);
        wait_for(|| journal.written() == 1);
        assert_eq!(journal.failed(), 1);
        assert_eq!(journal.close(), Err(Error::Storage));
        let contents = fs::read_to_string(path.join(segment_name(1))).unwrap();
        assert_eq!(contents.lines().count(), 1);
    }

    #[test]
    fn replacing_the_active_segment_cannot_redirect_writes() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("journal");
        let segment = path.join(segment_name(1));
        let original = path.join("original");
        let journal = Journal::open(&path).unwrap();
        fs::rename(&segment, &original).unwrap();
        fs::write(&segment, b"unrelated\n").unwrap();
        fs::set_permissions(&segment, Permissions::from_mode(0o600)).unwrap();
        record(&journal);
        wait_for(|| journal.failed() == 1);
        assert_eq!(fs::read(&segment).unwrap(), b"unrelated\n");
        assert_eq!(fs::metadata(&original).unwrap().len(), 0);
        fs::rename(&original, &segment).unwrap();
        record(&journal);
        wait_for(|| journal.written() == 1);
        assert_eq!(journal.close(), Err(Error::Storage));
    }

    #[test]
    fn refuses_unsafe_paths_and_oversized_events() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("journal");
        let segment = path.join(segment_name(1));
        let journal = Journal::open(&path).unwrap();
        journal.record(AuditEvent {
            workspace: &"x".repeat(257).as_str().into(),
            actor: None,
            operation: OperationKind::Bind,
            outcome: Outcome::Interrupted,
        });
        assert_eq!(journal.rejected(), 1);
        assert_eq!(journal.close(), Err(Error::Storage));
        assert_eq!(fs::metadata(&segment).unwrap().len(), 0);
        let alias = temp.path().join("alias");
        symlink(&path, &alias).unwrap();
        assert!(Journal::open(&alias).is_err());
        let target = temp.path().join("target");
        fs::hard_link(&segment, &target).unwrap();
        assert!(Journal::open(&path).is_err());
        fs::remove_file(&segment).unwrap();
        symlink(&target, &segment).unwrap();
        assert!(Journal::open(&path).is_err());
        fs::remove_file(&segment).unwrap();
        fs::rename(target, &segment).unwrap();
        fs::set_permissions(&segment, Permissions::from_mode(0o644)).unwrap();
        assert_eq!(Journal::open(&path).unwrap_err(), Error::Forbidden);
        fs::set_permissions(&segment, Permissions::from_mode(0o600)).unwrap();
        fs::set_permissions(&path, Permissions::from_mode(0o755)).unwrap();
        assert_eq!(Journal::open(&path).unwrap_err(), Error::Forbidden);
    }
}
