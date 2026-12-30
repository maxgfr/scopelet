use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufWriter, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

pub const MAX_INPUT: usize = 32 * 1024 * 1024;
pub const MAX_STORE_FILE: usize = 256 * 1024 * 1024;
pub(crate) const TEMP_PREFIX: &str = ".scopelet-write-";

struct HashWriter<W> {
    inner: W,
    hash: Sha256,
    len: usize,
}
impl<W: Write> Write for HashWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > MAX_STORE_FILE.saturating_sub(self.len) {
            return Err(std::io::Error::other("artifact exceeds storage item limit"));
        }
        let n = self.inner.write(bytes)?;
        self.hash.update(&bytes[..n]);
        self.len += n;
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

fn hash_json(value: &impl serde::Serialize, output: impl Write) -> Result<String> {
    let mut writer = HashWriter {
        inner: output,
        hash: Sha256::new(),
        len: 0,
    };
    {
        let mut buffer = BufWriter::with_capacity(65536, &mut writer);
        serde_json::to_writer(&mut buffer, value)?;
        buffer.flush()?;
    }
    Ok(format!("{:x}", writer.hash.finalize()))
}

/// Keep saved observations out of ordinary repository searches and Git staging.
/// Each marker is local to a storage directory; never change existing rules.
pub(crate) fn ignore_cached_evidence(directory: &Path) -> Result<()> {
    for name in [".ignore", ".gitignore"] {
        let path = directory.join(name);
        if fs::symlink_metadata(&path).is_ok() {
            continue;
        }
        let marker = tempfile::Builder::new()
            .prefix(TEMP_PREFIX)
            .rand_bytes(12)
            .tempfile_in(directory);
        let mut marker = match marker {
            Ok(marker) => marker,
            // Existing read-only caches must remain readable during migration.
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ReadOnlyFilesystem
                ) =>
            {
                continue;
            }
            Err(error) => return Err(error.into()),
        };
        marker.write_all(b"*\n")?;
        if let Err(error) = marker.persist_noclobber(&path)
            && error.error.kind() != std::io::ErrorKind::AlreadyExists
        {
            return Err(error.error).context("create cache search-exclusion marker");
        }
    }
    Ok(())
}

/// Flush written data to the device before the rename publishes the item.
/// A full disk-cache flush (F_FULLFSYNC, which std uses for both sync calls on
/// Apple platforms) costs milliseconds per item; the temporary-plus-rename
/// publication and the hash check on every read already guarantee that an
/// interrupted write yields a missing or rejected item, never a wrong one.
fn flush(file: &fs::File) -> std::io::Result<()> {
    #[cfg(target_vendor = "apple")]
    {
        use std::os::fd::AsRawFd;
        // SAFETY: fsync on a valid open descriptor has no memory effects.
        match unsafe { libc::fsync(file.as_raw_fd()) } {
            0 => Ok(()),
            _ => Err(std::io::Error::last_os_error()),
        }
    }
    #[cfg(not(target_vendor = "apple"))]
    {
        file.sync_data()
    }
}

/// Blobs named by artifact bytes: snapshots and records (schema 1), or
/// snapshots and the records' source (schema 2).
fn references_in(bytes: &[u8]) -> Result<Vec<String>> {
    use crate::model::{Dataset, DatasetRef};
    Ok(match artifact_schema(bytes)? {
        1 => {
            let data: Dataset = read_artifact(bytes)?;
            data.snapshots
                .into_iter()
                .map(|s| s.blob)
                .chain(data.records.into_iter().filter_map(|r| r.blob))
                .collect()
        }
        2 => {
            let data: DatasetRef = read_artifact(bytes)?;
            data.snapshots
                .into_iter()
                .map(|s| s.blob)
                .chain([data.records_from.blob])
                .collect()
        }
        version => bail!("unsupported artifact schema {version}"),
    })
}

/// Levels of nesting an artifact may have: those of a JSON original, which
/// `serde_json` limits to 128, inside those the artifact and the operations add.
const ARTIFACT_DEPTH: usize = 160;

/// Parse an artifact. A record can be nested as deep as an original may be, so
/// the artifact around it may be deeper than `serde_json` reads by default: it
/// is then read again, within a bound that keeps the parser's stack small.
fn read_artifact<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    let error = match serde_json::from_slice(bytes) {
        Ok(value) => return Ok(value),
        Err(error) => error,
    };
    if !(128..=ARTIFACT_DEPTH).contains(&nesting(bytes)) {
        return Err(error.into());
    }
    let mut parser = serde_json::Deserializer::from_slice(bytes);
    parser.disable_recursion_limit();
    let value = T::deserialize(&mut parser)?;
    parser.end()?;
    Ok(value)
}

/// The deepest nesting of arrays and objects in JSON bytes.
fn nesting(bytes: &[u8]) -> usize {
    let (mut depth, mut deepest) = (0usize, 0);
    let (mut quoted, mut escaped) = (false, false);
    for byte in bytes {
        match byte {
            _ if escaped => escaped = false,
            b'\\' if quoted => escaped = true,
            b'"' => quoted = !quoted,
            b'[' | b'{' if !quoted => {
                depth += 1;
                deepest = deepest.max(depth);
            }
            b']' | b'}' if !quoted => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    deepest
}

/// The schema version of dataset artifact bytes, read before their body.
pub fn artifact_schema(bytes: &[u8]) -> Result<u32> {
    // Scopelet serializes the version first; anything else is parsed whole.
    for version in [1, 2] {
        if bytes.starts_with(format!("{{\"schema_version\":{version},").as_bytes()) {
            return Ok(version);
        }
    }
    #[derive(serde::Deserialize)]
    struct Probe {
        schema_version: u32,
    }
    Ok(serde_json::from_slice::<Probe>(bytes)
        .context("invalid dataset artifact")?
        .schema_version)
}

/// The directory an environment variable names, made absolute: hooks written
/// with it run in any folder. An empty variable is an unset one.
pub(crate) fn directory_in(variable: &str) -> Option<PathBuf> {
    let path = std::env::var_os(variable).filter(|path| !path.is_empty())?;
    std::path::absolute(path).ok()
}

/// An XDG base directory. A relative one is invalid and ignored, as the
/// specification says and the launcher does.
pub(crate) fn xdg_directory(variable: &str) -> Option<PathBuf> {
    std::env::var_os(variable)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

/// The cache directory: `path`, else `SCOPELET_CACHE_DIR`, else
/// `$XDG_CACHE_HOME/scopelet`, else `~/.cache/scopelet`. Nothing is created.
pub fn cache_root(path: Option<PathBuf>) -> PathBuf {
    path.or_else(|| directory_in("SCOPELET_CACHE_DIR"))
        .unwrap_or_else(|| {
            let base = xdg_directory("XDG_CACHE_HOME")
                .or_else(|| directory_in("HOME").map(|h| h.join(".cache")))
                .unwrap_or_else(std::env::temp_dir);
            base.join("scopelet")
        })
}

pub fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// Cache items are named by their content hash, in the lowercase hex
/// `digest` writes; anything else is not ours to read or remove. Nor is a file
/// of that name removed before its content is recognised (`is_item`).
pub(crate) fn content_hash_name(name: &str) -> bool {
    name.len() == 64 && name.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

/// How every artifact begins, whatever its schema: Scopelet serializes the
/// version first. A damaged one is still told by it.
const ARTIFACT_HEAD: &[u8] = b"{\"schema_version\":";

/// Whether the file at `path`, named as an item is, holds one: the bytes its
/// name is the hash of, or those `head` begins with.
fn is_item(path: &Path, name: &str, head: Option<&[u8]>) -> bool {
    let read = || -> std::io::Result<bool> {
        let mut file = fs::File::open(path)?;
        if file.metadata()?.len() > MAX_STORE_FILE as u64 {
            return Ok(false);
        }
        if let Some(head) = head {
            let mut start = vec![0; head.len()];
            if file.read_exact(&mut start).is_ok() && start == head {
                return Ok(true);
            }
            file.seek(std::io::SeekFrom::Start(0))?;
        }
        let mut hash = Sha256::new();
        std::io::copy(&mut file, &mut hash)?;
        Ok(format!("{:x}", hash.finalize()) == name)
    };
    read().unwrap_or(false)
}

/// None for a file that is gone: other processes rename their temporaries into
/// place and clean up too, between the moment a folder is listed and the one a
/// file of it is looked at.
pub(crate) fn unless_gone<T>(result: std::io::Result<T>) -> std::io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Discard an aged leftover from a write that was killed before it persisted;
/// the bytes it held when it was removed.
pub(crate) fn reap_temporary(
    item: &fs::DirEntry,
    name: &str,
    now: SystemTime,
    age: Duration,
) -> Result<Option<u64>> {
    let suffix = name.strip_prefix(TEMP_PREFIX).unwrap_or("");
    let Some(metadata) = unless_gone(item.metadata())? else {
        return Ok(None);
    };
    if suffix.len() != 12
        || !suffix.bytes().all(|c| c.is_ascii_alphanumeric())
        || now.duration_since(metadata.modified()?).unwrap_or_default() < age
    {
        return Ok(None);
    }
    Ok(unless_gone(fs::remove_file(item.path()))?.map(|()| metadata.len()))
}

pub fn read_bounded(path: &Path, limit: usize) -> Result<Vec<u8>> {
    // Checked before opening: opening a FIFO blocks until something writes
    // to it, and nothing short of SIGKILL interrupts that. The opened file is
    // checked again, since the path can be replaced in between.
    let regular = |metadata: fs::Metadata| -> Result<()> {
        ensure!(metadata.is_file(), "not a regular file: {}", path.display());
        Ok(())
    };
    regular(fs::metadata(path).with_context(|| format!("read {}", path.display()))?)?;
    let file = fs::File::open(path).with_context(|| format!("read {}", path.display()))?;
    regular(file.metadata()?)?;
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= limit,
        "input exceeds {limit} bytes: {}",
        path.display()
    );
    Ok(bytes)
}

/// Whether a file holds exactly `bytes`.
fn same_bytes(path: &Path, bytes: &[u8]) -> Result<bool> {
    let mut file = fs::File::open(path)?;
    let mut buffer = [0; 65536];
    let mut rest = bytes;
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            return Ok(rest.is_empty());
        }
        let Some(tail) = rest.strip_prefix(&buffer[..n]) else {
            return Ok(false);
        };
        rest = tail;
    }
}

/// Publish a complete temporary under its name. An item already there (one
/// another process published meanwhile, or a damaged one) stays only when it
/// is `intact`; it is replaced by a rename, so a reader never misses it.
fn publish(
    temp: tempfile::NamedTempFile,
    path: &Path,
    intact: impl Fn() -> Result<bool>,
) -> Result<()> {
    flush(temp.as_file())?;
    if let Err(error) = temp.persist_noclobber(path) {
        if error.error.kind() != std::io::ErrorKind::AlreadyExists {
            return Err(error.error.into());
        }
        if !intact()? {
            error.file.persist(path)?;
        }
    }
    Ok(())
}

/// Automatic cleanup: how often a cache is looked at, how long an item stays
/// unused before it goes, and past which size one goes sooner, unused for a
/// week at least. An item in use (a view just written, an evidence expanded)
/// is never old, and an original stays as long as any artifact that names it.
const AUTO_EVERY: Duration = Duration::from_secs(86400);
pub const AUTO_DAYS: u64 = 30;
pub const AUTO_SIZE: u64 = 2 << 30;
const AUTO_SPARE: Duration = Duration::from_secs(7 * 86400);
/// Time an automatic cleanup may take; what is left waits for the next one.
/// Reading artifacts takes half of it at most, so that some is left to remove.
const AUTO_TIME: Duration = Duration::from_secs(1);
/// Its last pass: the modification time says when, the text what it removed.
const LAST_CLEAN: &str = "last-clean";

/// What the passes of the automatic cleanup have read, so that each goes on
/// where the last one stopped: the bytes of an item never change, and reading
/// all those in use again every day would leave no time to remove any.
const CLEAN_INDEX: &str = "clean-index";

#[derive(Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct CleanIndex {
    /// The originals each artifact names, by the hash of both.
    artifacts: BTreeMap<String, Vec<String>>,
    /// Files with the name of an item that hold none, by folder and name, with
    /// their size and modification time when they were read.
    foreign: BTreeMap<String, (u64, u64)>,
    /// The hash of both. An original is removed when no reference names it, so
    /// one damaged on disk must not be believed.
    #[serde(default)]
    check: String,
    #[serde(skip)]
    changed: bool,
}

impl CleanIndex {
    fn digest(&self) -> Option<String> {
        let both = serde_json::to_vec(&(&self.artifacts, &self.foreign));
        both.ok().map(|bytes| digest(&bytes))
    }
    /// None when a file of that name is not one: it is left alone. One cut
    /// short (a full disk, before the write was checked), damaged or written
    /// without its hash starts over.
    fn read(root: &Path) -> Option<Self> {
        let path = root.join(CLEAN_INDEX);
        match fs::symlink_metadata(&path) {
            Ok(found) if !found.is_file() => None,
            Ok(_) => {
                let bytes = read_bounded(&path, MAX_STORE_FILE).ok()?;
                match serde_json::from_slice::<Self>(&bytes) {
                    Ok(index) if index.digest().as_ref() == Some(&index.check) => Some(index),
                    Ok(_) => Some(Self {
                        changed: true,
                        ..Self::default()
                    }),
                    Err(error)
                        if error.is_eof()
                            && (bytes.is_empty() || bytes.starts_with(br#"{"artifacts":{"#)) =>
                    {
                        Some(Self {
                            changed: true,
                            ..Self::default()
                        })
                    }
                    Err(_) => None,
                }
            }
            Err(_) => Some(Self::default()),
        }
    }
    /// Best effort: without it the next pass reads again.
    fn save(&mut self, root: &Path) {
        if !std::mem::take(&mut self.changed) {
            return;
        }
        let Some(check) = self.digest() else {
            return;
        };
        self.check = check;
        let write = || -> Result<()> {
            let mut temp = tempfile::Builder::new()
                .prefix(TEMP_PREFIX)
                .rand_bytes(12)
                .tempfile_in(root)?;
            let mut out = BufWriter::new(temp.as_file_mut());
            serde_json::to_writer(&mut out, self)?;
            out.flush()?;
            drop(out);
            temp.persist(root.join(CLEAN_INDEX))?;
            Ok(())
        };
        let _ = write();
    }
    /// Forget what is gone.
    fn prune(&mut self, root: &Path, listed: impl Fn(&str) -> bool) {
        let known = self.artifacts.len() + self.foreign.len();
        self.artifacts.retain(|name, _| listed(name));
        self.foreign.retain(|name, _| root.join(name).exists());
        self.changed |= self.artifacts.len() + self.foreign.len() != known;
    }
    fn stamp(metadata: &fs::Metadata) -> (u64, u64) {
        let modified = metadata
            .modified()
            .ok()
            .and_then(|at| at.duration_since(SystemTime::UNIX_EPOCH).ok());
        (metadata.len(), modified.map_or(0, |d| d.as_nanos() as u64))
    }
    /// Whether the file is known to be no item, by its size alone or because
    /// it was read and has not changed since.
    fn is_foreign(&self, path: &Path, metadata: &fs::Metadata) -> bool {
        metadata.len() > MAX_STORE_FILE as u64
            || self.foreign.get(&in_folder(path)) == Some(&Self::stamp(metadata))
    }
    fn add_foreign(&mut self, path: &Path) {
        if let Ok(metadata) = fs::symlink_metadata(path) {
            self.foreign.insert(in_folder(path), Self::stamp(&metadata));
            self.changed = true;
        }
    }
}

/// An item's folder and name: `blobs/HASH`.
fn in_folder(path: &Path) -> String {
    let folder = path.parent().and_then(Path::file_name).unwrap_or_default();
    let name = path.file_name().unwrap_or_default();
    Path::new(folder).join(name).to_string_lossy().into_owned()
}

/// Whether `path` is a directory itself, and no link to one: a cleanup never
/// removes anything outside the cache.
fn own_directory(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir())
}

/// What a cleanup removes, and how far it goes.
struct Limits {
    age: Duration,
    max_size: Option<u64>,
    /// Items modified this recently are never evicted for the size.
    spare: Duration,
    /// When an automatic pass stops reading artifacts, and when it stops. At
    /// least one is read and one removed whatever the time, so a slow disk
    /// delays the cleanup and never prevents it.
    until: Option<(std::time::Instant, std::time::Instant)>,
}

/// Where the latest automatic view of each conversation is recorded, one file
/// per short context key, and the file of those of no known conversation.
const LAST_RUNS: &str = "last-runs";
const NO_SESSION: &str = "none";

/// One automatic compression, as `last` remembers it.
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
pub struct LastRun {
    pub artifact: String,
    /// The program that printed the output, when it is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
    /// Milliseconds since the Unix epoch; 0 when unknown.
    #[serde(default)]
    pub at: u64,
}

/// The name of a record of `last-runs`: a short context key, as `session::short`
/// gives it, or `NO_SESSION`.
fn run_name(name: &str) -> bool {
    name == NO_SESSION
        || name.len() == crate::session::PREFIX
            && name.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Write a record of `folder`, created with the first one. Another process may
/// create it first, which is as good.
fn record_in(folder: &Path, key: &str, write: impl Fn(PathBuf) -> Result<()>) {
    if write(folder.join(key)).is_err() {
        let _ = fs::create_dir(folder);
        let _ = write(folder.join(key));
    }
}

fn read_run(path: &Path) -> Option<LastRun> {
    serde_json::from_slice(&read_bounded(path, 4096).ok()?).ok()
}

/// Which conversation the view `last` names belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Whose {
    /// The one asking.
    Session,
    /// Not the one asking, which has recorded none.
    Other,
    /// The one asking is not known.
    Unknown,
}

#[derive(Clone, Debug)]
pub struct Last {
    pub run: LastRun,
    pub whose: Whose,
}

impl Last {
    /// One sentence saying which run `last` names: an answer, an empty one
    /// above all, says nothing before its reader knows of what.
    pub fn note(&self) -> String {
        let id = self.run.artifact.split_once(':').map_or("", |(_, h)| h);
        let output = match &self.run.program {
            Some(program) => format!("output of `{program}`"),
            None => "an output of unknown origin".into(),
        };
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64);
        let age = match (self.run.at, now.saturating_sub(self.run.at) / 1000) {
            (0, _) => String::new(),
            (_, s) if s < 120 => format!(", {s} s ago"),
            (_, s) if s < 7200 => format!(", {} min ago", s / 60),
            (_, s) => format!(", {} h ago", s / 3600),
        };
        let whose = match self.whose {
            Whose::Session => "of this session, its subagents included",
            Whose::Other => "NOT of this session, which has recorded none",
            Whose::Unknown => "of an unknown session: a parallel one may have recorded it",
        };
        format!(
            "last = {}: {output}{age}, {whose}. Use a view's own ID to read another.",
            &id[..id.len().min(12)]
        )
    }
}

#[derive(Clone)]
pub struct Store {
    pub root: PathBuf,
}

impl Store {
    /// Serialize once to a bounded, hashed temporary; publish only a complete item.
    pub fn put_json(&self, value: &impl serde::Serialize) -> Result<String> {
        let temporary = tempfile::Builder::new()
            .prefix(TEMP_PREFIX)
            .rand_bytes(12)
            .tempfile_in(self.root.join("artifacts"));
        let mut temp = match temporary {
            Ok(temp) => temp,
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ReadOnlyFilesystem
                ) =>
            {
                // Existing artifacts remain reusable in a read-only directory.
                let id = format!("artifact:{}", hash_json(value, std::io::sink())?);
                self.verify(&id)?;
                self.touch(&id);
                return Ok(id);
            }
            Err(error) => return Err(error.into()),
        };
        let hash = hash_json(value, temp.as_file_mut())?;
        let id = format!("artifact:{hash}");
        let path = self.location(&id)?;
        let intact = || self.intact(&id);
        if !self.reuse(&path, temp.as_file().metadata()?.len(), intact)? {
            publish(temp, &path, intact)?;
        }
        Ok(id)
    }

    /// Reuse an already published item when it is `intact`.
    ///
    /// A damaged file (cut short, or altered at the same length) is not the
    /// item its name says: every read rejects it, so a view that named it
    /// would have no original although its bytes are at hand. The caller then
    /// publishes the item again in its place.
    fn reuse(&self, path: &Path, length: u64, intact: impl Fn() -> Result<bool>) -> Result<bool> {
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error.into()),
        };
        ensure!(
            !metadata.file_type().is_symlink(),
            "cache item is a symlink"
        );
        ensure!(metadata.is_file(), "cache item is not a regular file");
        if metadata.len() != length || !intact()? {
            return Ok(false);
        }
        fs::File::open(path)?.set_modified(SystemTime::now())?;
        Ok(true)
    }

    fn verify(&self, id: &str) -> Result<()> {
        ensure!(self.intact(id)?, "cache integrity mismatch for {id}");
        Ok(())
    }

    /// Whether a stored item has the bytes its name is the hash of.
    fn intact(&self, id: &str) -> Result<bool> {
        let path = self.location(id)?;
        ensure!(
            !fs::symlink_metadata(&path)?.file_type().is_symlink(),
            "cache item is a symlink"
        );
        let file = fs::File::open(path)?;
        ensure!(
            file.metadata()?.is_file(),
            "cache item is not a regular file"
        );
        let mut reader = file.take(MAX_STORE_FILE as u64 + 1);
        let mut hash = Sha256::new();
        let mut count = 0;
        let mut buf = [0; 65536];
        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            count += n;
            ensure!(count <= MAX_STORE_FILE, "stored item exceeds limit");
            hash.update(&buf[..n]);
        }
        Ok(id.ends_with(&format!("{:x}", hash.finalize())))
    }
    pub fn open(path: Option<PathBuf>) -> Result<Self> {
        let root = cache_root(path);
        for dir in [&root, &root.join("blobs"), &root.join("artifacts")] {
            if let Ok(meta) = fs::symlink_metadata(dir) {
                ensure!(
                    !meta.file_type().is_symlink(),
                    "cache directory must not be a symlink"
                );
            }
            let mut builder = fs::DirBuilder::new();
            builder.recursive(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            builder.create(dir)?;
        }
        for directory in [root.join("blobs"), root.join("artifacts")] {
            ignore_cached_evidence(&directory)?;
        }
        Ok(Self { root })
    }

    fn location(&self, id: &str) -> Result<PathBuf> {
        let (kind, hash) = id
            .split_once(':')
            .context("expected blob:<sha256> or artifact:<sha256>")?;
        ensure!(content_hash_name(hash), "invalid content hash");
        let folder = match kind {
            "blob" => "blobs",
            "artifact" => "artifacts",
            _ => bail!("unknown reference type"),
        };
        Ok(self.root.join(folder).join(hash))
    }

    pub fn put(&self, kind: &str, bytes: &[u8]) -> Result<String> {
        ensure!(
            bytes.len() <= MAX_STORE_FILE,
            "artifact exceeds storage item limit"
        );
        let id = format!("{kind}:{}", digest(bytes));
        let path = self.location(&id)?;
        // Compared with the bytes at hand, which the name is the hash of:
        // as strict as hashing the file, for a fraction of its cost.
        let intact = || same_bytes(&path, bytes);
        if self.reuse(&path, bytes.len() as u64, intact)? {
            return Ok(id);
        }
        let mut temp = tempfile::Builder::new()
            .prefix(TEMP_PREFIX)
            .rand_bytes(12)
            .tempfile_in(path.parent().unwrap())?;
        temp.write_all(bytes)?;
        publish(temp, &path, intact)?;
        Ok(id)
    }

    pub fn get(&self, id: &str) -> Result<Vec<u8>> {
        let path = self.location(id)?;
        ensure!(
            !fs::symlink_metadata(&path)?.file_type().is_symlink(),
            "cache item is a symlink"
        );
        let bytes = read_bounded(&path, MAX_STORE_FILE)?;
        ensure!(
            id.ends_with(&digest(&bytes)),
            "cache integrity mismatch for {id}"
        );
        Ok(bytes)
    }

    /// A verified dataset artifact with its records. Schema 1 stores them;
    /// schema 2 names the blob they are parsed from, which is read, verified
    /// and parsed again here. The dataset returned carries its records, so
    /// it is schema 1 whatever the artifact's schema: saving it (a query over
    /// it, a search of it) stores a self-contained artifact.
    pub fn dataset(&self, id: &str) -> Result<crate::model::Dataset> {
        self.load_dataset(id, true)
    }

    /// A verified dataset artifact without its records: metadata, notes and
    /// snapshots. A schema-2 artifact's blob is not read.
    pub fn dataset_head(&self, id: &str) -> Result<crate::model::Dataset> {
        self.load_dataset(id, false)
    }

    fn load_dataset(&self, id: &str, records: bool) -> Result<crate::model::Dataset> {
        ensure!(
            id.starts_with("artifact:"),
            "expected an artifact reference"
        );
        self.parse_dataset(&self.get(id)?, records)
    }

    /// `dataset` of an artifact whose verified bytes `get` already returned.
    pub fn dataset_from(&self, bytes: &[u8]) -> Result<crate::model::Dataset> {
        self.parse_dataset(bytes, true)
    }

    fn parse_dataset(&self, bytes: &[u8], records: bool) -> Result<crate::model::Dataset> {
        use crate::model::{Dataset, DatasetRef};
        match artifact_schema(bytes)? {
            1 => {
                let mut data: Dataset = read_artifact(bytes).context("invalid dataset artifact")?;
                if !records {
                    data.records.clear();
                }
                Ok(data)
            }
            2 => {
                let head: DatasetRef = read_artifact(bytes).context("invalid dataset artifact")?;
                let from = &head.records_from;
                let records = if records {
                    ensure!(
                        from.blob.starts_with("blob:"),
                        "artifact records must come from a blob"
                    );
                    let text = String::from_utf8(self.get(&from.blob)?)
                        .context("artifact records blob is not UTF-8")?;
                    crate::sources::Parsed::parse(text, from.format, &from.source)?
                        .records(&from.source, from.blob.clone())
                } else {
                    Vec::new()
                };
                Ok(Dataset {
                    schema_version: 1,
                    scan_complete: head.scan_complete,
                    examined: head.examined,
                    skipped: head.skipped,
                    notes: head.notes,
                    snapshots: head.snapshots,
                    records,
                })
            }
            version => bail!("unsupported artifact schema {version}"),
        }
    }

    /// Blobs a verified artifact refers to, without parsing its records again.
    pub fn references(&self, id: &str) -> Result<Vec<String>> {
        references_in(&self.get(id)?)
    }

    /// Whether an item is present (without verifying its bytes).
    pub fn contains(&self, id: &str) -> bool {
        self.location(id).is_ok_and(|path| path.is_file())
    }

    /// Mark an item as used so age-based cleanup does not drop it mid-session.
    /// Best effort: a read-only cache stays readable, it only ages.
    pub fn touch(&self, id: &str) {
        if let Ok(path) = self.location(id)
            && let Ok(file) = fs::File::open(path)
        {
            let _ = file.set_modified(SystemTime::now());
        }
    }

    /// Record the artifact of the latest automatic compression for
    /// `expand last`. Best effort, atomic: a reader sees a whole ID or none.
    pub fn set_last(&self, artifact: &str) {
        self.record_last(artifact, None);
    }

    /// `set_last` that also remembers the program whose output it is, and
    /// records it for each conversation this process belongs to: hosts work
    /// side by side in one cache, and the latest view of all is often
    /// another's.
    pub fn record_last(&self, artifact: &str, program: Option<&str>) {
        let write = |path: PathBuf, bytes: &[u8]| -> Result<()> {
            let mut temp = tempfile::Builder::new()
                .prefix(TEMP_PREFIX)
                .rand_bytes(12)
                .tempfile_in(&self.root)?;
            temp.write_all(bytes)?;
            temp.persist(path)?;
            Ok(())
        };
        // The bare reference is what versions up to 1.2 read.
        let _ = write(self.root.join("last"), artifact.as_bytes());
        let run = LastRun {
            artifact: artifact.to_owned(),
            program: program.map(str::to_owned),
            at: SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as u64),
        };
        let Ok(bytes) = serde_json::to_vec(&run) else {
            return;
        };
        let folder = self.root.join(LAST_RUNS);
        let mut keys = crate::session::current();
        if keys.is_empty() {
            keys.push(NO_SESSION.to_owned());
        }
        for key in keys {
            record_in(&folder, &key, |path| write(path, &bytes));
        }
    }

    /// What `last` names: the latest automatic view of this conversation when
    /// it is known and has one, else the latest of the cache.
    pub fn last(&self) -> Result<Last> {
        let folder = self.root.join(LAST_RUNS);
        let keys = crate::session::current();
        let own = keys.iter().filter_map(|key| read_run(&folder.join(key)));
        let (run, whose) = if let Some(run) = own.max_by_key(|run| run.at) {
            (run, Whose::Session)
        } else {
            let artifact = fs::read_to_string(self.root.join("last"))
                .context("no automatic compression recorded yet in this cache")?;
            let run = fs::read_dir(&folder)
                .into_iter()
                .flatten()
                .flatten()
                .filter_map(|entry| read_run(&entry.path()))
                .filter(|run| run.artifact == artifact)
                .max_by_key(|run| run.at)
                .unwrap_or(LastRun {
                    artifact,
                    program: None,
                    at: 0,
                });
            let whose = if keys.is_empty() {
                Whose::Unknown
            } else {
                Whose::Other
            };
            (run, whose)
        };
        self.location(&run.artifact)?;
        Ok(Last { run, whose })
    }

    /// The full reference for what a user typed: `artifact:<sha256>` or
    /// `blob:<sha256>`; a bare 64-character hash (an artifact first); a
    /// unique prefix of at least 8 hex characters, bare or behind its type
    /// (`blob:03f71fe1942b`, as the journal records it); or `last` (see
    /// `Store::last`).
    pub fn resolve(&self, text: &str) -> Result<String> {
        let text = text.trim();
        if text == "last" {
            return Ok(self.last()?.run.artifact);
        }
        let mut kinds: &[(&str, &str)] = &[("artifact", "artifacts"), ("blob", "blobs")];
        let mut hash = text;
        if let Some((kind, rest)) = text.split_once(':') {
            if content_hash_name(rest) || !matches!(kind, "artifact" | "blob") {
                self.location(text)?;
                return Ok(text.to_owned());
            }
            kinds = if kind == "blob" {
                &kinds[1..]
            } else {
                &kinds[..1]
            };
            hash = rest;
        }
        let hash = hash.to_ascii_lowercase();
        ensure!(
            hash.len() >= 8 && hash.len() <= 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
            "expected artifact:<sha256>, blob:<sha256>, a hash or a prefix of at least 8 hex characters, or last"
        );
        let mut found = Vec::new();
        for &(kind, folder) in kinds {
            if hash.len() == 64 {
                if self.root.join(folder).join(&hash).is_file() {
                    // A full hash names one item: the artifact when both exist.
                    return Ok(format!("{kind}:{hash}"));
                }
                continue;
            }
            let entries = match fs::read_dir(self.root.join(folder)) {
                Ok(entries) => entries,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
            };
            for entry in entries {
                let name = entry?.file_name().to_string_lossy().into_owned();
                if content_hash_name(&name) && name.starts_with(&hash) {
                    found.push(format!("{kind}:{name}"));
                }
            }
        }
        match found.len() {
            1 => Ok(found.pop().unwrap()),
            0 => bail!("no cached artifact or blob matches {text}"),
            n => bail!("{text} matches {n} cached items; give more characters"),
        }
    }

    /// Age-based cleanup; the number of items removed. See `clean_with`.
    pub fn clean(&self, older_days: u64) -> Result<usize> {
        Ok(self.clean_with(older_days, None)?.removed_items)
    }

    /// Remove cache items older than `older_days`, then, while the cache
    /// holds more than `max_size` bytes, the least recently used ones that
    /// were not modified within the last hour.
    ///
    /// A file named as an item that holds none stays, and is not counted
    /// against `max_size`: removing items would not make it any smaller.
    ///
    /// A surviving artifact whose bytes do not match its name is removed and
    /// counted as corrupt. One that is intact but cannot be read (a schema
    /// from a newer release, unreadable permissions) is kept, and no original
    /// is removed in this pass, because the originals it names are unknown.
    /// Originals named by a surviving artifact are never removed by age, and
    /// size eviction only removes an original once no surviving artifact
    /// names it.
    pub fn clean_with(&self, older_days: u64, max_size: Option<u64>) -> Result<CleanReport> {
        self.sweep(&Limits {
            age: Duration::from_secs(older_days.saturating_mul(86400)),
            max_size,
            spare: Duration::from_secs(3600),
            until: None,
        })
    }

    /// The cleanup nobody has to ask for, at most once a day: items unused for
    /// `AUTO_DAYS` and, in a cache over `AUTO_SIZE`, the least recently used
    /// ones down to that size, unused for a week at least. None when it is not
    /// due, when `SCOPELET_AUTO_CLEAN=0`, or when the cache does not exist or
    /// cannot be written. A cache seen for the first time is left alone for a
    /// day, so an upgrade never starts by removing anything.
    pub fn clean_automatically(path: Option<PathBuf>) -> Option<CleanReport> {
        if std::env::var_os("SCOPELET_AUTO_CLEAN").is_some_and(|value| value == "0") {
            return None;
        }
        let store = Self {
            root: cache_root(path),
        };
        let folders = [
            &store.root,
            &store.root.join("artifacts"),
            &store.root.join("blobs"),
        ];
        if !folders.into_iter().all(|folder| own_directory(folder)) {
            return None;
        }
        let stamp = store.root.join(LAST_CLEAN);
        let now = SystemTime::now();
        let Ok(last) = fs::symlink_metadata(&stamp) else {
            fs::File::create_new(&stamp).ok()?;
            return None;
        };
        // A date ahead of the clock is no reason never to clean again.
        let since = last.modified().ok()?.elapsed().unwrap_or(AUTO_EVERY);
        if !last.is_file() || since < AUTO_EVERY {
            return None;
        }
        // It is about to be overwritten: only if it is a report, or still empty.
        let written = read_bounded(&stamp, 4096).ok()?;
        if !written.is_empty() && serde_json::from_slice::<CleanReport>(&written).is_err() {
            return None;
        }
        // Marked first: parallel processes find it done.
        fs::File::options()
            .write(true)
            .open(&stamp)
            .and_then(|file| file.set_modified(now))
            .ok()?;
        let started = std::time::Instant::now();
        let report = store
            .sweep(&Limits {
                age: Duration::from_secs(AUTO_DAYS * 86400),
                max_size: Some(AUTO_SIZE),
                spare: AUTO_SPARE,
                until: Some((started + AUTO_TIME / 2, started + AUTO_TIME)),
            })
            .ok()?;
        let _ = fs::write(&stamp, serde_json::to_vec(&report).ok()?);
        Some(report)
    }

    fn sweep(&self, limits: &Limits) -> Result<CleanReport> {
        let Limits { age, max_size, .. } = *limits;
        let past = |at: std::time::Instant| std::time::Instant::now() >= at;
        let now = SystemTime::now();
        let aged = |modified: SystemTime| now.duration_since(modified).unwrap_or_default() >= age;
        let mut report = CleanReport::default();
        // An explicit cleanup verifies every artifact, whatever was read before.
        let saved = limits.until.and_then(|_| CleanIndex::read(&self.root));
        let persistent = saved.is_some();
        let mut index = saved.unwrap_or_default();
        let mut foreign_bytes = 0;
        let mut tried = false;
        let mut remove = |path: &Path,
                          bytes: u64,
                          report: &mut CleanReport,
                          index: &mut CleanIndex|
         -> Result<Removal> {
            if std::mem::replace(&mut tried, true) && limits.until.is_some_and(|(_, at)| past(at)) {
                return Ok(Removal::Spared);
            }
            let folder = path.parent().and_then(Path::file_name);
            let head = folder
                .is_some_and(|f| f == "artifacts")
                .then_some(ARTIFACT_HEAD);
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            // A view written as another user, say: whether it is one, and which
            // originals it names, cannot be told. It stays, and so do they.
            if head.is_some()
                && fs::File::open(path)
                    .is_err_and(|error| error.kind() == std::io::ErrorKind::PermissionDenied)
            {
                return Ok(Removal::Spared);
            }
            if !is_item(path, name, head) && path.exists() {
                index.add_foreign(path);
                foreign_bytes += bytes;
                return Ok(Removal::Foreign);
            }
            // Another process may have used it since it was listed, or have
            // removed it.
            match fs::symlink_metadata(path) {
                Ok(metadata) if metadata.modified()? > now => return Ok(Removal::Spared),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    return Ok(Removal::Gone);
                }
                _ => {}
            }
            if unless_gone(fs::remove_file(path))?.is_none() {
                return Ok(Removal::Gone);
            }
            report.removed_items += 1;
            report.removed_bytes += bytes;
            Ok(Removal::Gone)
        };
        let mut too_large = 0;
        // The files of a folder named as items are, those known to hold none
        // left out.
        let mut items = |folder: &str, index: &CleanIndex, report: &mut CleanReport| {
            let mut items = Vec::new();
            for item in fs::read_dir(self.root.join(folder))? {
                let item = item?;
                if !unless_gone(item.file_type())?.is_some_and(|t| t.is_file()) {
                    continue;
                }
                let name = item.file_name().to_string_lossy().into_owned();
                let Some(metadata) = unless_gone(item.metadata())? else {
                    continue;
                };
                if !content_hash_name(&name) {
                    // Foreign files are never cache items: leave them where they are.
                    report.reaped(reap_temporary(&item, &name, now, age)?);
                } else if index.is_foreign(&item.path(), &metadata) {
                    too_large += metadata.len();
                } else {
                    items.push((name, Kept::new(&item, &metadata)?));
                }
            }
            anyhow::Ok(items)
        };
        // Items that survive the age pass, for size eviction, and how many of
        // the artifacts among them may name any original.
        let mut kept: Vec<Kept> = Vec::new();
        let mut unknown = 0usize;
        let mut referenced: BTreeMap<String, usize> = BTreeMap::new();
        let artifacts = items("artifacts", &index, &mut report)?;
        let present: std::collections::HashSet<&str> =
            artifacts.iter().map(|(name, _)| name.as_str()).collect();
        index.prune(&self.root, |name| present.contains(name));
        // What is old goes first: nothing has to be read to be certain of it.
        let mut surviving = Vec::new();
        for (name, item) in artifacts {
            if !aged(item.modified)
                || remove(&item.path, item.bytes, &mut report, &mut index)? == Removal::Spared
            {
                surviving.push((name, item));
            }
        }
        let mut read = false;
        let mut unread = false;
        for (name, mut item) in surviving {
            if limits.until.is_some() && index.artifacts.contains_key(&name) {
                item.blobs = index.artifacts.get(&name).cloned();
            } else if std::mem::replace(&mut read, true)
                && limits.until.is_some_and(|(reading, _)| past(reading))
            {
                // Its turn comes in a later pass.
                unread = true;
            } else {
                let Ok(bytes) = read_bounded(&item.path, MAX_STORE_FILE) else {
                    unknown += 1;
                    report.kept_bytes += item.bytes;
                    continue;
                };
                if digest(&bytes) != name {
                    match remove(&item.path, item.bytes, &mut report, &mut index)? {
                        Removal::Gone => report.corrupt += 1,
                        Removal::Foreign => {}
                        Removal::Spared => report.kept_bytes += item.bytes,
                    }
                    continue;
                }
                let Ok(mut blobs) = references_in(&bytes) else {
                    // Intact but unreadable here: keep it and its originals.
                    unknown += 1;
                    report.kept_bytes += item.bytes;
                    continue;
                };
                blobs.sort_unstable();
                blobs.dedup();
                index.artifacts.insert(name, blobs.clone());
                index.changed = true;
                item.blobs = Some(blobs);
            }
            match &item.blobs {
                Some(blobs) => {
                    for blob in blobs {
                        *referenced.entry(blob.clone()).or_default() += 1;
                    }
                }
                None => unknown += 1,
            }
            kept.push(item);
        }
        if persistent {
            // Before anything else, in case this process is stopped.
            index.save(&self.root);
        }
        for (name, mut item) in items("blobs", &index, &mut report)? {
            let id = format!("blob:{name}");
            if unknown == 0 && !referenced.contains_key(&id) && aged(item.modified) {
                if remove(&item.path, item.bytes, &mut report, &mut index)? == Removal::Spared {
                    report.kept_bytes += item.bytes;
                }
            } else {
                item.original = Some(id);
                kept.push(item);
            }
        }
        // `last` is published through a temporary in the root itself: one
        // left by a killed write is reaped here, everything else stays.
        for item in fs::read_dir(&self.root)? {
            let item = item?;
            if unless_gone(item.file_type())?.is_some_and(|t| t.is_file()) {
                let name = item.file_name().to_string_lossy().into_owned();
                report.reaped(reap_temporary(&item, &name, now, age)?);
            }
        }
        // What each conversation last recorded names an artifact, no more: a
        // record is of no use once that artifact can be gone by age.
        let runs = self.root.join(LAST_RUNS);
        let runs = own_directory(&runs).then(|| fs::read_dir(runs));
        for item in runs.into_iter().flatten().flatten() {
            let item = item?;
            let name = item.file_name();
            if name.to_str().is_some_and(run_name)
                && let Some(metadata) = unless_gone(item.metadata())?
                && metadata.is_file()
                && aged(metadata.modified()?)
                && read_run(&item.path()).is_some_and(|run| run.artifact.starts_with("artifact:"))
            {
                unless_gone(fs::remove_file(item.path()))?;
            }
        }
        // The offset indexes earlier versions cached are no longer read.
        let (items, bytes) = crate::line_index::clean(&self.root, now, age)?;
        report.removed_items += items;
        report.removed_bytes += bytes;
        // Artifacts that cannot be evicted, being unreadable, still count
        // against the limit.
        let mut total: u64 = report.kept_bytes + kept.iter().map(|k| k.bytes).sum::<u64>();
        // While views are still to be read no original can go, and removing views
        // alone would take far more of them than the size asks for: it waits for
        // the pass that has read them all.
        let postponed = persistent && unread;
        if let Some(limit) = max_size.filter(|_| !postponed) {
            // Least recently used first. An original still named by a kept
            // artifact, or that one not read may name, waits until it goes.
            kept.sort_by_key(|k| k.modified);
            let mut waiting: BTreeMap<String, usize> = BTreeMap::new();
            for i in 0..kept.len() {
                let unused = now.duration_since(kept[i].modified).unwrap_or_default();
                if total <= limit || unused < limits.spare {
                    break;
                }
                if let Some(id) = &kept[i].original
                    && (unknown > 0 || referenced.get(id).is_some_and(|&n| n > 0))
                {
                    waiting.insert(id.clone(), i);
                    continue;
                }
                if remove(&kept[i].path, kept[i].bytes, &mut report, &mut index)? == Removal::Spared
                {
                    continue;
                }
                total -= kept[i].bytes;
                if kept[i].original.is_some() {
                    continue;
                }
                // Originals freed by this artifact are older: they go first.
                let mut freed = Vec::new();
                match std::mem::take(&mut kept[i].blobs) {
                    Some(blobs) => {
                        for blob in blobs {
                            let Some(n) = referenced.get_mut(&blob) else {
                                continue;
                            };
                            *n -= 1;
                            if *n == 0 && unknown == 0 {
                                freed.extend(waiting.remove(&blob));
                            }
                        }
                    }
                    None => {
                        unknown -= 1;
                        if unknown == 0 {
                            waiting.retain(|id, &mut at| {
                                let named = referenced.get(id).is_some_and(|&n| n > 0);
                                if !named {
                                    freed.push(at);
                                }
                                named
                            });
                        }
                    }
                }
                freed.sort_unstable();
                for at in freed {
                    if total > limit
                        && remove(&kept[at].path, kept[at].bytes, &mut report, &mut index)?
                            != Removal::Spared
                    {
                        total -= kept[at].bytes;
                    }
                }
            }
        }
        if persistent {
            index.save(&self.root);
        }
        report.kept_bytes = total + foreign_bytes + too_large;
        Ok(report)
    }
}

/// What became of an item a cleanup went to remove.
#[derive(PartialEq, Eq)]
enum Removal {
    Gone,
    /// Not a file Scopelet can recognise as its own: it stays.
    Foreign,
    /// Used meanwhile, not readable, or the time is up.
    Spared,
}

/// What `Store::clean_with` did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct CleanReport {
    pub removed_items: usize,
    pub removed_bytes: u64,
    /// Bytes of cache items left in place.
    pub kept_bytes: u64,
    /// Artifacts removed because their bytes no longer match their name.
    pub corrupt: usize,
}

impl CleanReport {
    /// Count a temporary `reap_temporary` removed, if it did.
    fn reaped(&mut self, bytes: Option<u64>) {
        if let Some(bytes) = bytes {
            self.removed_items += 1;
            self.removed_bytes += bytes;
        }
    }
}

/// A cache item, as listed.
struct Kept {
    path: PathBuf,
    modified: SystemTime,
    bytes: u64,
    /// Its reference when it is an original.
    original: Option<String>,
    /// Originals an artifact names, once it was read.
    blobs: Option<Vec<String>>,
}

impl Kept {
    fn new(item: &fs::DirEntry, metadata: &fs::Metadata) -> Result<Self> {
        Ok(Self {
            path: item.path(),
            modified: metadata.modified()?,
            bytes: metadata.len(),
            original: None,
            blobs: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: u64 = 86400;

    fn age(path: &Path, days: u64) {
        let file = fs::File::options().write(true).open(path).unwrap();
        file.set_modified(SystemTime::now() - Duration::from_secs(days * DAY))
            .unwrap();
    }

    /// A view and its original of a kilobyte, both last used `days` ago.
    fn view(store: &Store, name: &str, days: u64) -> [PathBuf; 2] {
        let blob = store.put("blob", name.repeat(1000).as_bytes()).unwrap();
        let data = crate::model::Dataset {
            snapshots: vec![crate::model::Snapshot {
                source: "f".into(),
                blob: blob.clone(),
                bytes: 0,
                local_path: None,
            }],
            ..Default::default()
        };
        let artifact = store.put_json(&data).unwrap();
        [artifact, blob].map(|id| {
            let path = store.location(&id).unwrap();
            age(&path, days);
            path
        })
    }

    /// Of two processes that record their first view at once, one creates the
    /// folder: the other's record is written as well.
    #[test]
    fn a_record_is_kept_when_another_process_creates_its_folder() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join(LAST_RUNS);
        let first = std::cell::Cell::new(true);
        record_in(&folder, "none", |path| {
            let written = fs::write(path, b"{}");
            if first.replace(false) {
                assert!(written.is_err());
                fs::create_dir(&folder).unwrap();
            }
            Ok(written?)
        });
        assert_eq!(fs::read(folder.join("none")).unwrap(), b"{}");
    }

    fn size(store: &Store) -> u64 {
        ["artifacts", "blobs"]
            .iter()
            .flat_map(|folder| fs::read_dir(store.root.join(folder)).unwrap())
            .map(|item| item.unwrap())
            .filter(|item| content_hash_name(&item.file_name().to_string_lossy()))
            .map(|item| item.metadata().unwrap().len())
            .sum()
    }

    /// However little a pass has time for, the next one goes on from there:
    /// what is old goes, then the cache shrinks to its limit, although no pass
    /// has the time to read what is in use.
    #[test]
    fn a_starved_cleanup_shrinks_the_cache_to_its_limit_over_its_passes() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(Some(dir.path().join("cache"))).unwrap();
        let used: Vec<_> = (0..3)
            .map(|i| view(&store, &format!("used {i}"), 1))
            .collect();
        let unused: Vec<_> = (0..6)
            .map(|i| view(&store, &format!("unused {i}"), 10 + i))
            .collect();
        let old: Vec<_> = (0..4)
            .map(|i| view(&store, &format!("old {i}"), 40))
            .collect();
        // Named by a view in use, though older than any other.
        age(&used[0][1], 60);
        // Its name is an item's and its bytes are not: read once, not each day.
        let damaged = store.root.join("blobs").join("d".repeat(64));
        fs::write(&damaged, b"mine").unwrap();
        age(&damaged, 90);
        let limit = 2 * size(&store) / 5;
        let pass = |store: &Store| {
            let now = std::time::Instant::now();
            store
                .sweep(&Limits {
                    age: Duration::from_secs(30 * DAY),
                    max_size: Some(limit),
                    spare: Duration::from_secs(7 * DAY),
                    until: Some((now, now)),
                })
                .unwrap()
        };
        let mut passes = 0;
        while old.iter().flatten().any(|path| path.exists()) || size(&store) > limit {
            let before = size(&store);
            let report = pass(&store);
            passes += 1;
            assert!(report.removed_items <= 1, "out of time: {report:?}");
            // Reading all nine in use takes nine passes; the old views go
            // meanwhile, and each pass after removes something.
            assert!(passes <= 40, "no end: {before} bytes, limit {limit}");
        }
        for path in used.iter().flatten() {
            assert!(path.exists(), "in use");
        }
        assert!(damaged.exists());
        assert!(unused[0][0].exists(), "the least recently used goes first");
        for [artifact, original] in &unused {
            assert!(original.exists() || !artifact.exists(), "named by a view");
        }
        // Nothing is left to do.
        assert_eq!(pass(&store).removed_items, 0);
        assert_eq!(pass(&store).removed_items, 0);
    }
}
