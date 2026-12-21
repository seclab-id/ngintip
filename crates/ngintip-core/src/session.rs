//! An open project: the working copy, the document it came from, and everything that
//! has to be reloaded when one project is swapped for another.
//!
//! This is the half of the old command layer that is not about the window. It moved here
//! because the window is not the only thing that opens a project: a terminal does too,
//! and the working-copy model is the part that must not be reimplemented a second time.
//! A second implementation of "which file is live, and whose is it" is how two instances
//! end up writing one project's flows into another project's document.
//!
//! [`Session`] owns that state. Both front ends build one and then do nothing to the
//! store or the document path except through it.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use serde::Serialize;

use crate::{
    brand,
    config::{self, Config},
    extensions::ExtensionSpec,
    proxy,
    rules::Rule,
    store,
};

/// Every command answers the window with a string on failure, so the engine does too:
/// the message is the only thing either front end can show.
pub type CmdResult<T> = Result<T, String>;

/// What this process last saw at the document path: path, length, mtime.
pub type DocStamp = (PathBuf, u64, std::time::SystemTime);

/// Project setting holding this project's listeners. Listeners belong to a project (one
/// target may need a LAN bind, another only loopback), so they are saved with it and do
/// not follow the user into the next project. `config.listeners` stays the live working
/// set that [`status_list`] reports; this is the copy that survives a project switch.
pub const LISTENERS_KEY: &str = "listeners";

/// The listener set a fresh project starts with: the app default, one loopback listener.
/// Written by [`blank_project`] so a new project does not inherit the previous one's.
pub fn default_listeners() -> Vec<config::Listener> {
    config::Config::default().listeners
}

/// Of the listeners currently running, the ids the open project does not want up: it
/// either has no such listener at all (it belonged to the project before this one) or
/// has it saved as disabled. Everything else keeps running untouched, so switching
/// between projects that share a listener does not drop the socket.
pub fn stale_listener_ids(running: &[String], wanted: &[config::Listener]) -> Vec<String> {
    running
        .iter()
        .filter(|id| !wanted.iter().any(|l| &l.id == *id && l.enabled))
        .cloned()
        .collect()
}

/// Settings key holding the project's scope patterns.
pub const SCOPE_KEY: &str = "scope";

/// Settings key holding the project's Match & Replace rules.
pub const RULES_KEY: &str = "match_replace";

pub fn saved_rules(ctx: &proxy::Ctx) -> Vec<Rule> {
    ctx.store
        .get_setting(RULES_KEY)
        .ok()
        .flatten()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default()
}

/// Activate the open project's rules (invalid ones were never saved).
pub fn load_rules(ctx: &proxy::Ctx) {
    if let Err(e) = ctx.rules.set(&saved_rules(ctx)) {
        eprintln!("[rules] {e}");
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectInfo {
    path: String,
    name: String,
}

/// Build the search index for flows saved before it existed.
pub fn index_in_background(ctx: &std::sync::Arc<proxy::Ctx>) {
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        if let Err(e) = ctx.store.backfill_search_index() {
            eprintln!("[search] indexing failed: {e:#}");
        }
    });
}

/// Magic prefix for a compressed project (see [`crate::brand`]): the brand magic
/// + a version byte, then the compressed SQLite. Plain SQLite files
/// ("SQLite format 3\0") are still opened directly, so older uncompressed
/// projects keep working. A previous compressed format is not supported.
///
/// Version 1 = gzip (older saves, still read). Version 2 = zstd (current): faster to
/// save and smaller, with long-distance matching for cross-flow repeats.
const PROJECT_VERSION: u8 = 2;

const PROJECT_VERSION_GZIP: u8 = 1;

/// The magic that prefixes `bytes`, if it's a compressed project (current or a
/// legacy brand). Every magic is the same length, so this doubles as the header
/// magic length.
fn project_magic(bytes: &[u8]) -> Option<&'static [u8]> {
    std::iter::once(brand::MAGIC)
        .chain(brand::LEGACY_MAGICS.iter().copied())
        .find(|m| bytes.len() > m.len() && &bytes[..m.len()] == *m)
}

/// The document a working copy came from, recorded INSIDE the working copy.
///
/// `DOCUMENT_PTR` is one shared file in the app data dir that every instance rewrites on
/// every save, while `WORKING_PTR` is only rewritten when a project is opened. After a
/// two-instance session that pair routinely describes two different projects, and the
/// next startup then opens one project while believing it is another, which a later save
/// writes out over the wrong file. A working copy that carries its own document cannot
/// be mismatched with one: it travels with the data it describes.
const DOC_KEY: &str = "document_path";

/// Pointer files in the app data dir: the current working file and the document.
const WORKING_PTR: &str = "working_ptr";

const DOCUMENT_PTR: &str = "document_ptr";

/// Legacy (pre-compression) last-project pointer, read once for migration.
const LAST_PROJECT: &str = "last_project";

pub fn human_size(n: usize) -> String {
    const U: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 { format!("{n} B") } else { format!("{v:.1} {}", U[i]) }
}

// Production reads a project through `decompress_file_to`, which only ever looks at the
// header, so these two in-memory helpers are now the reference/round-trip counterparts
// exercised by the tests, exactly like `compress_bytes`.
pub fn is_compressed(bytes: &[u8]) -> bool {
    project_magic(bytes).is_some()
}

/// Whether the file at `path` is a project at all: a compressed one this version wrote,
/// or a plain SQLite one from before compression.
///
/// Used before destroying something. `delete` is handed a path by a human who may have
/// typed it, completed it or pasted it, and a `--yes` that will remove whatever is there
/// is a worse tool than one that first checks it was aimed at a project.
pub fn looks_like_project(path: &Path) -> bool {
    use std::io::Read;
    let Ok(mut f) = std::fs::File::open(path) else { return false };
    let mut head = [0u8; 16];
    let Ok(n) = f.read(&mut head) else { return false };
    let head = &head[..n];
    // SQLite writes this at offset 0 of every database it makes.
    is_compressed(head) || head.starts_with(b"SQLite format 3\0")
}

/// zstd level for saving. High enough to beat gzip's ratio comfortably, low enough
/// that multithreading keeps it faster than the old gzip-6 save on a typical machine.
const ZSTD_LEVEL: i32 = 12;

// In-memory compressor. Production Save now streams via `compress_file_to` (flat memory);
// this is kept as the reference/round-trip counterpart exercised by the tests.
#[cfg(test)]
pub fn compress_bytes(raw: &[u8]) -> Result<Vec<u8>, String> {
    use std::io::Write;
    let mut out = Vec::with_capacity(raw.len() / 3 + brand::MAGIC.len() + 1);
    out.extend_from_slice(brand::MAGIC);
    out.push(PROJECT_VERSION);

    let mut enc = zstd::stream::write::Encoder::new(&mut out, ZSTD_LEVEL).map_err(|e| format!("Failed to compress: {e}"))?;
    // Best-effort tuning; each returns Err only when unsupported, in which case we
    // just compress a little slower / larger rather than failing the save. Use every
    // core (capped at 16 for sanity): more workers = faster save on big projects.
    let workers = std::thread::available_parallelism().map(|n| n.get() as u32).unwrap_or(1).min(16);
    let _ = enc.multithread(workers);
    let _ = enc.long_distance_matching(true);
    let _ = enc.include_contentsize(true);
    enc.write_all(raw).map_err(|e| format!("Failed to compress: {e}"))?;
    enc.finish().map_err(|e| format!("Failed to compress: {e}"))?;
    Ok(out)
}

/// Stream `src` through the zstd encoder straight into `dest` (project MAGIC+version
/// header first), using a fixed buffer regardless of file size. The Save path uses this
/// instead of reading the whole SQLite file into a Vec and compressing it in RAM: a
/// multi-GB project no longer needs multi-GB of peak memory to save. The on-disk format
/// is byte-compatible with `compress_bytes` (same header + zstd stream), so
/// `decompress_file_to` reads either. Returns (uncompressed size, compressed size).
fn compress_file_to(src: &Path, dest: &Path) -> Result<(u64, u64), String> {
    use std::io::Write;
    let raw_len = std::fs::metadata(src).map_err(|e| format!("Failed to read project: {e}"))?.len();
    let mut rdr = std::fs::File::open(src).map_err(|e| format!("Failed to read project: {e}"))?;
    let mut dst = std::fs::File::create(dest).map_err(|e| format!("Failed to write {}: {e}", dest.display()))?;
    dst.write_all(brand::MAGIC).map_err(|e| format!("Failed to write: {e}"))?;
    dst.write_all(&[PROJECT_VERSION]).map_err(|e| format!("Failed to write: {e}"))?;

    let mut enc = zstd::stream::write::Encoder::new(&mut dst, ZSTD_LEVEL).map_err(|e| format!("Failed to compress: {e}"))?;
    let workers = std::thread::available_parallelism().map(|n| n.get() as u32).unwrap_or(1).min(16);
    let _ = enc.multithread(workers);
    let _ = enc.long_distance_matching(true);
    let _ = enc.include_contentsize(true);
    std::io::copy(&mut rdr, &mut enc).map_err(|e| format!("Failed to compress: {e}"))?;
    enc.finish().map_err(|e| format!("Failed to compress: {e}"))?;

    let comp_len = std::fs::metadata(dest).map(|m| m.len()).unwrap_or(0);
    Ok((raw_len, comp_len))
}

/// Expand a project document at `src` into an uncompressed SQLite file at `dest`, with a
/// fixed buffer regardless of how big either one is. The counterpart of
/// [`compress_file_to`], and the reason it exists is the same: opening a project used to
/// `fs::read` the whole document, decompress it into a second `Vec`, then write that out,
/// so a 426 MB document holding a 1.6 GB project needed about 2 GB of peak memory just to
/// be opened. Streaming it costs a few MB. Returns the uncompressed size.
///
/// `io::copy` is deliberately not used on its own: its default path copies through an
/// 8 KiB stack buffer, which for 1.6 GB is roughly 200,000 write syscalls. A `BufWriter`
/// is what gets std to use a large buffer, and it is also why `flush` must be explicit.
///
/// Every format the old path accepted still works: current zstd, legacy gzip, and a plain
/// SQLite file from before projects were compressed at all.
fn decompress_file_to(src: &Path, dest: &Path) -> Result<u64, String> {
    decompress_file_capped(src, dest, MAX_EXPANDED_BYTES)
}

/// How far a project document is allowed to expand.
///
/// Without a ceiling this function streams until the decoder stops, so a small crafted
/// `.ngintip` expands until the disk fills. The operator opened the file themselves and
/// nothing escapes the machine, which is why this is a low finding rather than an urgent
/// one, but "until the disk fills" is not a bound.
///
/// 64 GB is about 25 times the largest project ever measured for `docs/performance.html`
/// (2.4 GB), and the headroom is deliberate: the cost of a cap set too low is that
/// somebody cannot open their own work, which is worse than the thing being prevented.
/// A ratio against the compressed size would bound it tighter and is the wrong rule here,
/// because a mostly empty SQLite file is legitimately thousands of times smaller
/// compressed. The resource really being spent is free space rather than a number, and a
/// check against the destination's own free space would be better still; that needs a
/// dependency this app does not carry, so this is the simple version of it.
const MAX_EXPANDED_BYTES: u64 = 64 << 30;

fn decompress_file_capped(src: &Path, dest: &Path, limit: u64) -> Result<u64, String> {
    use std::io::{BufWriter, Write};

    let mut file = std::fs::File::open(src).map_err(|e| format!("Failed to read {}: {e}", src.display()))?;
    // Only the header is read up front, so nothing here depends on the file's size.
    let mut head = vec![0u8; brand::MAGIC.len() + 1];
    let read = read_header(&mut file, &mut head).map_err(|e| format!("Failed to read {}: {e}", src.display()))?;
    let head = &head[..read];

    let Some(magic) = project_magic(head) else {
        // A plain SQLite project (or anything else): copy it as-is. `fs::copy` rather
        // than a stream, because on APFS that is a copy-on-write clone instead of moving
        // the bytes, and it preserves the previous behaviour of writing the file through
        // unchanged. No ceiling here on purpose: an uncompressed file already occupies
        // the space it would be copied into, so there is nothing to expand.
        return std::fs::copy(src, dest).map_err(|e| format!("Failed to open project: {e}"));
    };
    let version = head[magic.len()];

    // Rewind past nothing: the header has been consumed, so the reader is already
    // positioned at the compressed body.
    use std::io::Seek;
    file.seek(std::io::SeekFrom::Start((magic.len() + 1) as u64))
        .map_err(|e| format!("Failed to read {}: {e}", src.display()))?;

    let out = std::fs::File::create(dest).map_err(|e| format!("Failed to write {}: {e}", dest.display()))?;
    let mut out = BufWriter::with_capacity(1 << 20, out);
    let expanded = match version {
        PROJECT_VERSION => {
            zstd::stream::read::Decoder::new(file)
                .map_err(|e| format!("Failed to decompress: {e}"))
                .and_then(|dec| copy_capped(dec, &mut out, limit))
        }
        // Projects saved by older versions use gzip.
        PROJECT_VERSION_GZIP => copy_capped(flate2::read::GzDecoder::new(file), &mut out, limit),
        v => Err(format!("Unsupported .{} format version {v}", brand::PROJECT_EXT)),
    };
    let written = match expanded {
        Ok(n) => n,
        Err(e) => {
            // Whatever was expanded before the failure is exactly the damage the ceiling
            // exists to stop, so it does not get to stay on disk. Dropped first because
            // Windows will not delete a file that is still open.
            drop(out);
            let _ = std::fs::remove_file(dest);
            return Err(e);
        }
    };
    // Both of these have to be checked: a BufWriter dropped unflushed swallows the error
    // and leaves a short file that SQLite would then be handed.
    out.flush().map_err(|e| format!("Failed to write {}: {e}", dest.display()))?;
    out.into_inner()
        .map_err(|e| format!("Failed to write {}: {e}", dest.display()))?
        .sync_all()
        .map_err(|e| format!("Failed to write {}: {e}", dest.display()))?;
    Ok(written)
}

/// `io::copy` with a ceiling on what may come out of the reader.
///
/// `take(limit + 1)` rather than `take(limit)`, so a file that expands to exactly the
/// limit is read whole and accepted: `io::copy` ending at the limit cannot otherwise be
/// told apart from a stream that had more to give. At most one byte past the ceiling ever
/// reaches the writer.
fn copy_capped(r: impl std::io::Read, out: &mut impl std::io::Write, limit: u64) -> Result<u64, String> {
    let mut capped = r.take(limit.saturating_add(1));
    let n = std::io::copy(&mut capped, out).map_err(|e| format!("Failed to decompress: {e}"))?;
    if n > limit {
        // Said as what it is rather than as a write error: nothing the operator can do to
        // the file will help, and a project this app wrote never reaches here.
        return Err(format!(
            "This .{} file expands past {}, which no real project does. It is corrupt or crafted, and was not opened.",
            brand::PROJECT_EXT,
            human_size(limit as usize)
        ));
    }
    Ok(n)
}

/// Fill `buf` from `r`, tolerating a file shorter than the header. Returns how much was read.
fn read_header(r: &mut impl std::io::Read, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..])? {
            0 => break,
            k => n += k,
        }
    }
    Ok(n)
}

#[cfg(test)]
pub fn decompress_bytes(bytes: &[u8]) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let Some(magic) = project_magic(bytes) else {
        return Err(format!("Not a {} project file", brand::NAME));
    };
    let header = magic.len() + 1;
    let version = bytes[magic.len()];
    let body = &bytes[header..];
    match version {
        PROJECT_VERSION => zstd::stream::decode_all(body).map_err(|e| format!("Failed to decompress: {e}")),
        PROJECT_VERSION_GZIP => {
            // Projects saved by older versions use gzip.
            let mut dec = flate2::read::GzDecoder::new(body);
            let mut raw = Vec::new();
            dec.read_to_end(&mut raw).map_err(|e| format!("Failed to decompress: {e}"))?;
            Ok(raw)
        }
        v => Err(format!("Unsupported .{} format version {v}", brand::PROJECT_EXT)),
    }
}

pub fn read_ptr(dir: &Path, name: &str) -> Option<PathBuf> {
    std::fs::read_to_string(dir.join(name))
        .ok()
        .map(|s| PathBuf::from(s.trim()))
        .filter(|p| !p.as_os_str().is_empty())
}

pub fn write_ptr(dir: &Path, name: &str, path: &Path) {
    let _ = std::fs::write(dir.join(name), path.to_string_lossy().as_ref());
}

fn working_dir(dir: &Path) -> PathBuf {
    dir.join("working")
}

pub fn fresh_working_path(dir: &Path) -> PathBuf {
    let wd = working_dir(dir);
    let _ = std::fs::create_dir_all(&wd);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    wd.join(format!("{}-{}.{}", std::process::id(), nanos, crate::brand::PROJECT_EXT))
}

fn remove_working_file(path: &Path) {
    let _ = std::fs::remove_file(path);
    for suf in ["-wal", "-shm"] {
        let mut s = path.as_os_str().to_owned();
        s.push(suf);
        let _ = std::fs::remove_file(PathBuf::from(s));
    }
}

/// Whether a working file belongs to a process that is still running.
///
/// Working files are named `<pid>-<nanos>.<ext>` (see [`fresh_working_path`]), so the
/// owner is already in the name: the nanosecond stamp alone cannot collide inside one
/// process, which is the whole reason the pid is there. It names an owner, not a serial
/// number. [`crate::browser::cleanup_orphan_browsers`] does exactly this check for
/// throwaway Chrome profiles, and says why in its doc comment: several Ngintip
/// instances coexist, and one must never sweep another's live state.
///
/// Our own pid is NOT live for this purpose: our previous working file is ours to
/// delete. Anything unparseable is treated as live, because "existence is not
/// ownership" cuts both ways and a file we cannot prove is garbage is kept.
fn owner_is_live(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else { return true };
    let Some((pid, _)) = name.split_once('-') else { return true };
    let Ok(pid) = pid.parse::<i32>() else { return true };
    if pid as u32 == std::process::id() {
        return false;
    }
    pid_alive(pid)
}

#[cfg(unix)]
fn pid_alive(pid: i32) -> bool {
    if pid <= 0 {
        return false; // 0 and negatives address process GROUPS, never a single process
    }
    // `kill(pid, 0) == 0` means the process exists and we may signal it. EPERM means it
    // exists and we may NOT (it belongs to another user, e.g. a root-owned daemon),
    // which is still very much alive. Only ESRCH means there is no such process. Reading
    // success alone would report every process we do not own as dead and delete its file.
    let rc = unsafe { libc::kill(pid, 0) };
    rc == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// Windows refuses to unlink a SQLite file another process holds open, so the
/// destructive case cannot arise there and the sweep stays as it was. Reporting every
/// owner as dead keeps crashed runs from leaving their working files behind forever.
#[cfg(not(unix))]
fn pid_alive(_pid: i32) -> bool {
    false
}

/// Delete working files left over from previous runs, keeping `keep` (and its
/// WAL sidecars, which share its path prefix).
///
/// "Previous runs" is the precondition this used to assert and never check: it deleted
/// every entry it was not keeping, including the live database of another running
/// instance, WAL and all. That instance then went on capturing into an unlinked inode
/// and lost everything the moment it exited.
pub fn clean_stray_working(dir: &Path, keep: Option<&Path>) {
    let Ok(entries) = std::fs::read_dir(working_dir(dir)) else { return };
    for entry in entries.flatten() {
        let p = entry.path();
        if let Some(k) = keep {
            if p.to_string_lossy().starts_with(k.to_string_lossy().as_ref()) {
                continue;
            }
        }
        if owner_is_live(&p) {
            continue; // another live instance is using it
        }
        let _ = std::fs::remove_file(&p);
    }
}

/// Identity of the file at `path` as this process last saw it: path, length, mtime.
/// Cheap (one `stat`) and good enough to catch another writer; a content hash would
/// mean reading a 400 MB project on every save to protect against a change that kept
/// both the length and the mtime.
/// The document this working copy was loaded from or last saved to, if it still exists.
pub fn document_of(store: &store::Store) -> Option<PathBuf> {
    let v = store.get_setting(DOC_KEY).ok()??;
    let p = PathBuf::from(v.as_str()?);
    p.is_file().then_some(p)
}

pub fn doc_stamp(path: &Path) -> Option<(PathBuf, u64, std::time::SystemTime)> {
    let m = std::fs::metadata(path).ok()?;
    Some((path.to_path_buf(), m.len(), m.modified().ok()?))
}

/// Error prefix the UI matches on to offer Overwrite instead of just reporting a
/// failure. A sentinel rather than a typed error because a command returns a String.
pub const STALE_DOC: &str = "DOCUMENT_CHANGED";

/// How long a save waits for queued capture to reach the database before giving up on it
/// and saying so. Long enough for a burst of traffic to commit (the writer batches 512
/// flows per transaction), short enough that a wedged writer cannot turn Ctrl-C into a
/// hang with the project still unwritten.
const FLUSH_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

fn stale_against(known: Option<&(PathBuf, u64, std::time::SystemTime)>, path: &Path) -> bool {
    let Some((known_path, len, mtime)) = known else { return false };
    if known_path != path {
        return false; // Save As somewhere else: the file dialog already asked
    }
    match std::fs::metadata(path) {
        Ok(m) => m.len() != *len || m.modified().ok().is_some_and(|t| t != *mtime),
        Err(_) => false,
    }
}

/// Open the store at startup: reuse the last working file if it's still there
/// (so unsaved edits survive a restart), otherwise load the document (or migrate
/// the legacy last-project) into a fresh working copy.
pub fn open_startup(dir: &Path) -> anyhow::Result<(store::Store, Option<PathBuf>)> {
    open_startup_from(dir, &Startup::Resume)
}

/// As [`open_startup`], but for a caller that was told what to open.
pub fn open_startup_from(dir: &Path, startup: &Startup) -> anyhow::Result<(store::Store, Option<PathBuf>)> {
    // A fresh working copy, with or without a file expanded into it. No pointer is
    // followed and no previous working copy is reused: a terminal that was handed a
    // project (or none) must get that project and nothing else.
    //
    // It also writes no pointer and sweeps nothing, which is the part that is easy to get
    // wrong by copying the lines below. WORKING_PTR means "what the window should resume
    // when it starts", and the sweep deletes every working copy no live process owns. A
    // terminal doing either would, with the app merely closed, delete the unsaved session
    // the app left behind and then point the app at its own copy instead. The working
    // file's name carries this pid, so a live run is still spared by the app's sweep, and
    // a run that ends leaves a file the next sweep is entitled to collect.
    if let Startup::Blank | Startup::Document(_) = startup {
        let wp = fresh_working_path(dir);
        let document = match startup {
            Startup::Document(doc) => {
                decompress_file_to(doc, &wp).map_err(|e| anyhow::anyhow!("{e}"))?;
                Some(doc.clone())
            }
            _ => None,
        };
        let store = store::Store::open(&wp)?;
        return Ok((store, document));
    }

    let document = read_ptr(dir, DOCUMENT_PTR)
        .or_else(|| read_ptr(dir, LAST_PROJECT))
        .filter(|p| p.is_file());

    // Reuse the previous run's working file, but only when no live process owns it.
    // `is_file()` alone asked whether the file exists, not whose it is, so a second
    // instance attached to the first's live SQLite database: both then mint flow ids
    // from one `MAX(id)` seed and replace each other's rows through INSERT OR REPLACE,
    // with no delete and no rename needed. A live owner means we start our own copy
    // from the document instead, below.
    if let Some(wp) = read_ptr(dir, WORKING_PTR).filter(|p| p.is_file() && !owner_is_live(p)) {
        clean_stray_working(dir, Some(&wp));
        let store = store::Store::open(&wp)?;
        // The working copy names its own document, so a DOCUMENT_PTR another instance
        // rewrote cannot make us open this project under a different file's name and
        // then save over it. The pointer is only the fallback for working copies made
        // before this was recorded.
        let document = document_of(&store).or(document);
        return Ok((store, document));
    }

    let wp = fresh_working_path(dir);
    if let Some(doc) = &document {
        // Streamed for the same reason as `open_project`: a 1.6 GB project no longer
        // needs ~2 GB of memory to be loaded. No window exists yet at this point, so
        // here it is purely about memory, not responsiveness.
        decompress_file_to(doc, &wp).map_err(|e| anyhow::anyhow!("{e}"))?;
    }
    let store = store::Store::open(&wp)?;
    write_ptr(dir, WORKING_PTR, &wp);
    clean_stray_working(dir, Some(&wp));
    Ok((store, document))
}

/// Held for the whole of a project swap; see [`AppState::swapping`]. Releases on drop, so
/// an early return or a panic cannot leave the app refusing to open anything again.
struct SwapGuard<'a>(&'a std::sync::atomic::AtomicBool);

impl<'a> SwapGuard<'a> {
    fn acquire(flag: &'a std::sync::atomic::AtomicBool) -> Result<Self, String> {
        use std::sync::atomic::Ordering;
        flag.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .map(|_| SwapGuard(flag))
            .map_err(|_| "A project is already being opened".to_string())
    }
}

impl Drop for SwapGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Result of saving a project: sizes so the UI can show the compression win.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveResult {
    pub name: String,
    pub path: String,
    pub raw_size: usize,
    pub compressed_size: usize,
    pub percent: usize,
    /// Ready to print: `"1.2 GB -> 310 MB (74% smaller)"`.
    pub summary: String,
}

pub fn make_save_result(path: &Path, raw_len: usize, out_len: usize) -> SaveResult {
    let percent = if raw_len == 0 { 0 } else { 100 - (out_len * 100 / raw_len).min(100) };
    SaveResult {
        name: path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default(),
        path: path.display().to_string(),
        raw_size: raw_len,
        compressed_size: out_len,
        percent,
        summary: format!("{} -> {} ({percent}% smaller)", human_size(raw_len), human_size(out_len)),
    }
}

/// VACUUM the project to a temp file, then stream-compress it straight to `dest` via a
/// sibling temp + atomic rename. Streaming keeps peak memory flat (a multi-GB project no
/// longer loads wholesale into RAM to save), and the rename means a failure or crash
/// mid-write never corrupts the user's existing project file. Returns (raw size, bytes).
pub fn snapshot_compress_to(ctx: &proxy::Ctx, dest: &Path) -> Result<(u64, u64), String> {
    let stamp = format!(
        "{}-{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0),
    );
    // 1. Defragmented copy of the live DB to a temp file (VACUUM INTO).
    let vac = std::env::temp_dir().join(format!("{}-snapshot-{stamp}.{}", brand::ID, brand::PROJECT_EXT));
    ctx.store.save_as(&vac).map_err(|e| format!("Failed to read project: {e:#}"))?;
    // 2. Compress it into a sibling temp, then atomically swap it in.
    let out_tmp = dest.with_file_name(format!(
        ".{}.{stamp}.part",
        dest.file_name().and_then(|s| s.to_str()).unwrap_or("project"),
    ));
    let res = compress_file_to(&vac, &out_tmp);
    let _ = std::fs::remove_file(&vac);
    match res {
        Ok(sizes) => match std::fs::rename(&out_tmp, dest) {
            Ok(()) => Ok(sizes),
            Err(e) => {
                let _ = std::fs::remove_file(&out_tmp);
                Err(format!("Failed to write {}: {e}", dest.display()))
            }
        },
        Err(e) => {
            let _ = std::fs::remove_file(&out_tmp);
            Err(e)
        }
    }
}

/// Settings keys holding the project's extensions and everything that belongs with
/// them: the master on/off state, the Python interpreter, the custom venv directory
/// and the debug console. These all live in the project (so they travel in the
/// .ngintip and a blank project starts clean), matching the per-extension on/off state
/// that already rides inside each spec.
pub const EXTENSIONS_KEY: &str = "extensions";

pub const EXTENSIONS_ENABLED_KEY: &str = "extensions_enabled";

pub const PYTHON_PATH_KEY: &str = "python_path";

pub const VENV_PATH_KEY: &str = "venv_path";

pub const EXTENSION_LOGS_KEY: &str = "extension_logs";

/// A non-empty, trimmed string setting from the open project, or None.
pub fn project_setting_string(ctx: &proxy::Ctx, key: &str) -> Option<String> {
    ctx.store
        .get_setting(key)
        .ok()
        .flatten()
        .and_then(|v| v.as_str().map(str::to_string))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Point the extension manager at the open project's folder (the default venv location)
/// and apply this project's saved Python interpreter and custom venv path. The script
/// list, on/off state and debug console come separately via `load_extensions_into`.
pub fn apply_project_python_venv(ctx: &proxy::Ctx, base_dir: &Path, doc: Option<&Path>) {
    let venv = project_setting_string(ctx, VENV_PATH_KEY).map(PathBuf::from);
    ctx.extensions.configure(base_dir.to_path_buf(), doc.map(|p| p.to_path_buf()), venv);
    ctx.extensions.set_python(project_setting_string(ctx, PYTHON_PATH_KEY));
}

/// Save the current debug-console lines into the project so they travel in the .ngintip
/// and come back when it is reopened.
pub fn persist_extension_logs(ctx: &proxy::Ctx) {
    if let Ok(v) = serde_json::to_value(ctx.extensions.logs()) {
        let _ = ctx.store.put_setting(EXTENSION_LOGS_KEY, &v);
    }
}

/// The extensions saved in the current project (with their embedded script copies).
pub fn stored_extensions(ctx: &proxy::Ctx) -> Vec<ExtensionSpec> {
    ctx.store
        .get_setting(EXTENSIONS_KEY)
        .ok()
        .flatten()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default()
}

/// Load the current project's extensions (list + on/off) into the running manager.
/// Called on startup and on every project open/blank so the set is per-project.
///
/// Nothing is started. An extension travels inside the project file, body and enabled
/// flag together (see `ExtensionSpec::body`), so honouring that flag on open would mean
/// a file somebody sent you runs their Python on your machine with no prompt and no
/// second click. The set is loaded HELD: the UI asks, and `approve_extensions` or
/// `decline_extensions` answers.
pub fn load_extensions_into(ctx: &proxy::Ctx) {
    let specs = stored_extensions(ctx);
    let enabled = ctx
        .store
        .get_setting(EXTENSIONS_ENABLED_KEY)
        .ok()
        .flatten()
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let logs: Vec<String> = ctx
        .store
        .get_setting(EXTENSION_LOGS_KEY)
        .ok()
        .flatten()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    ctx.extensions.load(specs, enabled, logs, true);
}

/// Persist the extension list into the project and apply it. Each spec's embedded
/// script copy is refreshed from its live file when that file still exists (so the
/// project always carries the latest source); when the file is gone, the previously
/// stored copy is kept (the frontend never sends the body back).
pub fn persist_extensions(ctx: &proxy::Ctx, incoming: Vec<ExtensionSpec>) -> CmdResult<()> {
    let prev = stored_extensions(ctx);
    let merged: Vec<ExtensionSpec> = incoming
        .into_iter()
        .map(|mut spec| {
            if !spec.path.is_empty() {
                if let Ok(src) = std::fs::read_to_string(&spec.path) {
                    spec.body = src;
                }
            }
            if spec.body.is_empty() {
                if let Some(p) = prev.iter().find(|p| p.id == spec.id) {
                    spec.body = p.body.clone();
                }
            }
            spec
        })
        .collect();
    let value = serde_json::to_value(&merged).map_err(|e| e.to_string())?;
    ctx.store.put_setting(EXTENSIONS_KEY, &value).map_err(|e| e.to_string())?;
    ctx.extensions.set_extensions(merged);
    Ok(())
}

/// Before saving, re-read each extension's live script into its stored copy, so the
/// saved project carries the latest source even if the file was edited without any
/// UI change (a no-op when nothing changed).
pub fn refresh_extension_bodies(ctx: &proxy::Ctx) {
    let mut specs = stored_extensions(ctx);
    let mut changed = false;
    for s in &mut specs {
        if !s.path.is_empty() {
            if let Ok(src) = std::fs::read_to_string(&s.path) {
                if src != s.body {
                    s.body = src;
                    changed = true;
                }
            }
        }
    }
    if changed {
        if let Ok(v) = serde_json::to_value(&specs) {
            let _ = ctx.store.put_setting(EXTENSIONS_KEY, &v);
        }
    }
}

/// One-time move of any globally-configured extensions (old `config.json`) into the
/// currently open project, then clear them from config so they stop being global.
/// After this, extensions live only in projects.
pub fn migrate_config_extensions(ctx: &proxy::Ctx, config_path: &Path, config: &mut Config) {
    let mut config_changed = false;

    // The extension list + master on/off moved from config into the open project.
    if !config.extensions.is_empty() || config.extensions_enabled {
        // Only seed a project that has no extensions of its own yet (so the move happens
        // exactly once, into whatever project is open at upgrade time).
        let already = ctx.store.get_setting(EXTENSIONS_KEY).ok().flatten().is_some();
        if !already {
            let mut specs = config.extensions.clone();
            for s in &mut specs {
                if s.body.is_empty() && !s.path.is_empty() {
                    if let Ok(src) = std::fs::read_to_string(&s.path) {
                        s.body = src;
                    }
                }
            }
            if let Ok(v) = serde_json::to_value(&specs) {
                let _ = ctx.store.put_setting(EXTENSIONS_KEY, &v);
            }
            let _ = ctx.store.put_setting(EXTENSIONS_ENABLED_KEY, &serde_json::json!(config.extensions_enabled));
        }
        config.extensions.clear();
        config.extensions_enabled = false;
        config_changed = true;
    }

    // The interpreter + custom venv moved from config into the open project too; seed
    // them once (only if the project has none yet), then clear them from the config.
    if !config.python_path.is_empty() {
        if ctx.store.get_setting(PYTHON_PATH_KEY).ok().flatten().is_none() {
            let _ = ctx.store.put_setting(PYTHON_PATH_KEY, &serde_json::json!(config.python_path));
        }
        config.python_path.clear();
        config_changed = true;
    }
    if !config.venv_path.is_empty() {
        if ctx.store.get_setting(VENV_PATH_KEY).ok().flatten().is_none() {
            let _ = ctx.store.put_setting(VENV_PATH_KEY, &serde_json::json!(config.venv_path));
        }
        config.venv_path.clear();
        config_changed = true;
    }

    if config_changed {
        let _ = config::save(config_path, config);
    }
}

/// The per-user directory holding the CA, working copies and the pointers, mirroring
/// Tauri's `app_data_dir` for this bundle on each platform.
///
/// Duplicated from the window layer once, which was a latent bug waiting for one of the
/// two copies to be edited: a terminal that computed a different directory would create
/// its own CA, and the user would be asked to install a second root certificate to proxy
/// through the same machine. There is one copy now and both front ends call it.
pub fn default_data_dir() -> Option<PathBuf> {
    let base = if cfg!(target_os = "macos") {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Application Support"))
    } else if cfg!(target_os = "windows") {
        std::env::var_os("APPDATA").map(PathBuf::from)
    } else {
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
    };
    Some(base?.join(brand::BUNDLE_ID))
}

/// A project file opened to be read, and nothing else.
///
/// Deliberately not a [`Session`]: it creates no CA, writes no pointer and sweeps no
/// working copies, so `ngintip project info` cannot disturb a window that happens to be
/// closed. The expanded copy goes to the system temp directory and is removed on drop.
pub struct ReadOnlyProject {
    pub store: store::Store,
    /// Declared AFTER `store`, and that order is the fix rather than a detail. Fields
    /// drop in declaration order, so the SQLite connection closes before this removes
    /// the file. A `Drop` on the struct itself runs BEFORE any field is dropped, which
    /// is what the first version did, and on Windows deleting a file that still has an
    /// open handle fails: every `ngintip project info` left a full expanded copy of the
    /// project in the temp directory, which for a 2 GB project is 2 GB per run. Unix
    /// unlinks an open file happily, so the whole thing passed here and was caught by
    /// the Windows CI job on the first push that ran it.
    temp: TempCopy,
}

/// A path that stops existing when this goes out of scope.
///
/// Its own type so that the removal is ordered by the compiler instead of remembered,
/// and so an early return from `open` cleans up without a branch saying so.
struct TempCopy(PathBuf);

impl Drop for TempCopy {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

impl ReadOnlyProject {
    pub fn open(path: &Path) -> CmdResult<Self> {
        // Built before anything can fail, so every `?` below removes the copy on the way
        // out. The version that cleaned up in one match arm had to be right once per
        // error path; this one cannot be wrong.
        let temp = TempCopy(std::env::temp_dir().join(format!(
            "{}-read-{}-{}.{}",
            brand::ID,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0),
            brand::PROJECT_EXT,
        )));
        decompress_file_to(path, &temp.0)?;
        let store = store::Store::open(&temp.0).map_err(|e| format!("Not a readable project: {e:#}"))?;
        Ok(Self { store, temp })
    }
}

// --- Session -----------------------------------------------------------------

/// What a session starts from.
///
/// The window resumes: reopening it must find the unsaved work the last run left behind.
/// A terminal must not, because `ngintip proxy` resuming whatever project the window had
/// open last would silently record a new engagement's traffic into an old one's file.
pub enum Startup {
    /// Reuse this directory's working copy when no live process owns it, otherwise load
    /// the recorded document into a fresh one. What the window does.
    Resume,
    /// A fresh, empty working copy and no document.
    Blank,
    /// A fresh working copy expanded from this `.ngintip` file, which becomes the
    /// document.
    Document(PathBuf),
}

/// Whether the Python a project carries may start.
///
/// There is no safe default that is also convenient, so there is no default. An
/// extension is Python saved inside the project file, which means a project somebody
/// else made runs code here with the caller's permissions. The window can ask; a
/// terminal cannot, so a terminal has to be told.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExtensionPolicy {
    /// Load the set but start nothing until something approves it. What the window does:
    /// the held state is what its consent prompt is asking about.
    Hold,
    /// Start them. Only ever from an explicit instruction, never from a default.
    Allow,
}

/// One open project: the live working copy, the document it came from, and the
/// processes that belong to it.
///
/// Everything here is shared by both front ends. The fields are public because the
/// command layer reads them to answer the window; the project *swap* is not, and only
/// happens through the methods below, because its steps have an order that a caller
/// cannot be trusted to remember (see [`Session::release`]).
pub struct Session {
    pub ctx: Arc<proxy::Ctx>,
    /// Where working copies, the CA and the pointers live.
    pub data_dir: PathBuf,
    /// The `.ngintip` document the project is saved to/from (None until saved).
    pub document: Mutex<Option<PathBuf>>,
    /// What this process believes is on disk at the document path. A save compares the
    /// file against this before replacing it, so a document another instance (or a sync
    /// client, or the user in Finder) changed underneath is never silently overwritten.
    pub doc_stamp: Mutex<Option<DocStamp>>,
    /// Browsers this process launched (wired to the proxy), so they can be closed
    /// instead of being left running against a project that is no longer open.
    pub browsers: Mutex<Vec<std::process::Child>>,
    /// Set while a project swap is in progress, so a second one cannot start on top of
    /// it. Two overlapping swaps can end with the store holding one project's data while
    /// `document` names another project's file, and the next save writing the first
    /// project's flows over the second project's document.
    swapping: AtomicBool,
    /// Whether this session's working copy is the one a later run should resume.
    ///
    /// True for the window. False for a terminal, whose working copy is scratch space
    /// between opening a project and saving it back: see [`open_startup_from`] for what
    /// a terminal claiming the pointer would do to the window's unsaved work.
    resumable: bool,
}

impl Session {
    /// Open the data directory: CA, working copy, proxy context, and everything the
    /// open project says about scope and rules.
    ///
    /// Extensions are deliberately NOT started here; see [`Session::adopt_extensions`].
    /// The caller finishes that step, because the window has one more thing to do first
    /// (migrating a pre-per-project extension config) and because what is allowed to run
    /// is not a decision this function can make.
    pub fn open(data_dir: &Path, events: Box<dyn proxy::Events>, startup: Startup) -> anyhow::Result<Arc<Self>> {
        std::fs::create_dir_all(data_dir)?;
        let ca = Arc::new(crate::ca::CertAuthority::load_or_create(data_dir)?);
        let resumable = matches!(startup, Startup::Resume);
        let (store, document) = open_startup_from(data_dir, &startup)?;
        let ctx = Arc::new(proxy::Ctx::new(events, ca, store)?);
        ctx.scope.set(ctx.store.get_list(SCOPE_KEY)?);
        load_rules(&ctx);
        index_in_background(&ctx);
        Ok(Arc::new(Self {
            doc_stamp: Mutex::new(document.as_deref().and_then(doc_stamp)),
            document: Mutex::new(document),
            ctx,
            data_dir: data_dir.to_path_buf(),
            browsers: Mutex::new(Vec::new()),
            swapping: AtomicBool::new(false),
            resumable,
        }))
    }

    /// Point the extension manager at this project and load its set under `policy`.
    pub fn adopt_extensions(&self, policy: ExtensionPolicy) {
        let doc = self.document.lock().unwrap().clone();
        apply_project_python_venv(&self.ctx, &self.data_dir, doc.as_deref());
        load_extensions_into(&self.ctx);
        if policy == ExtensionPolicy::Allow {
            self.ctx.extensions.approve_held();
        }
    }

    /// Name and path of the open project, for whichever front end is asking.
    pub fn info(&self) -> ProjectInfo {
        let path = self.document.lock().unwrap().clone().unwrap_or_else(|| self.ctx.store.path());
        ProjectInfo {
            name: path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default(),
            path: path.display().to_string(),
        }
    }

    /// Kill every browser this process launched. Terminates the tracked children AND
    /// anything using the throwaway profile, so orphans (from a crash or an older build)
    /// are cleaned up too.
    pub fn kill_browsers(&self) {
        let tracked = if let Ok(mut list) = self.browsers.lock() {
            let n = list.len();
            for mut child in list.drain(..) {
                crate::browser::terminate(&mut child);
            }
            n
        } else {
            0
        };
        crate::browser::kill_profile_browsers();
        if tracked > 0 {
            eprintln!("[browser] closed {tracked} launched browser(s)");
        }
    }

    /// Let go of everything belonging to the project being closed, BEFORE the store is
    /// swapped to the next one.
    ///
    /// The order is the entire point, and getting it backwards is worse than not doing
    /// it. Draining the intercept queue forwards the held messages, and the flows that
    /// produces are recorded into whichever store is current: drain after the swap and
    /// the previous client's traffic is filed in the new client's project file. The
    /// launched browser is the same hazard with a longer fuse, since it stays
    /// authenticated to the previous target and keeps fetching through the proxy until
    /// it is closed.
    ///
    /// Held messages are DROPPED, not forwarded, and intercept is left off. A held
    /// request has not reached the target yet, so dropping it costs the client's system
    /// nothing, while forwarding would send a request to their production system after
    /// the operator left that engagement and could not be filed anywhere afterwards.
    fn release(&self) {
        self.ctx.intercept.drain_dropped();
        self.ctx.ws_intercept.drain_dropped();
        self.kill_browsers();
    }

    /// Point the live store at a new working file, remembering it and deleting the
    /// previous one.
    fn switch_working(&self, wp: &Path) -> CmdResult<()> {
        let previous = self.ctx.store.path();
        let old = self.resumable.then(|| read_ptr(&self.data_dir, WORKING_PTR)).flatten();
        self.ctx.store.switch(wp).map_err(|e| format!("Failed to open project: {e:#}"))?;
        if self.resumable {
            write_ptr(&self.data_dir, WORKING_PTR, wp);
        } else {
            // Nothing else names this one, so it is ours alone to collect.
            if previous != wp {
                remove_working_file(&previous);
            }
        }
        if let Some(old) = old {
            // The pointer is shared, so `old` can name a file this process never created:
            // the same liveness rule as the startup sweep decides whether it is ours to
            // delete. Patching only the sweep would leave this site destroying live data.
            if old != wp && !owner_is_live(&old) {
                remove_working_file(&old);
            }
        }
        Ok(())
    }

    /// Reload scope, Match & Replace rules, extensions and the search index from the
    /// live store, so everything reflects the project that was just opened.
    ///
    /// Nothing in here may return early, which is why it cannot fail. By the time it runs
    /// the store has already been switched and the document already set: the previous
    /// project is gone and there is nothing to go back to. It used to begin with a `?` on
    /// the scope read, and a store that opened but would not answer that one query left
    /// the new project open while the engine still held the PREVIOUS engagement's scope,
    /// rules and running Python, with no index. The window, which reads scope from the
    /// store, would meanwhile show the new project's, so the pane and the engine
    /// disagreed with nothing to suggest it. Each piece is loaded on its own terms now
    /// and a failure clears that piece rather than abandoning the rest.
    fn adopt(&self, policy: ExtensionPolicy) {
        match self.ctx.store.get_list(SCOPE_KEY) {
            Ok(scope) => self.ctx.scope.set(scope),
            Err(e) => {
                // Empty scope means "everything is in scope", which is not right either.
                // What matters is that the last client's host list does not survive into
                // this project, and that the engine matches the empty pane the user is
                // looking at rather than quietly keeping a list nobody can see.
                self.ctx.scope.set(Vec::new());
                self.ctx.log_error(
                    "project",
                    format!("scope could not be read from this project, so it is now empty: {e}"),
                );
            }
        }
        load_rules(&self.ctx);
        load_extensions_into(&self.ctx);
        if policy == ExtensionPolicy::Allow {
            self.ctx.extensions.approve_held();
        }
        index_in_background(&self.ctx);
    }

    /// Record the current document path (or clear it) in memory and on disk.
    fn set_document(&self, doc: Option<&Path>) {
        *self.document.lock().unwrap() = doc.map(|p| p.to_path_buf());
        // Interpreter + venv are per-project (in the project's settings): point the
        // manager at this project's folder and apply its saved interpreter/venv.
        apply_project_python_venv(&self.ctx, &self.data_dir, doc);
        // The stamp is taken AFTER the file exists, so it describes what we just wrote
        // or opened; that is the thing a later save compares against.
        *self.doc_stamp.lock().unwrap() = doc.and_then(doc_stamp);
        let _ = match doc {
            Some(p) => self.ctx.store.put_setting(DOC_KEY, &serde_json::json!(p.to_string_lossy())),
            None => self.ctx.store.put_setting(DOC_KEY, &serde_json::Value::Null),
        };
        match doc {
            Some(p) => write_ptr(&self.data_dir, DOCUMENT_PTR, p),
            None => {
                let _ = std::fs::remove_file(self.data_dir.join(DOCUMENT_PTR));
            }
        }
    }

    /// Whether `path` is this session's document AND the file there is no longer the one
    /// we wrote or opened.
    ///
    /// The save path ends in an unconditional `std::fs::rename`, which is what makes a
    /// stale pointer or a second instance able to replace a project wholesale with no
    /// warning. A missing file is NOT stale: writing it back is what the user asked for.
    pub fn document_is_stale(&self, path: &Path) -> bool {
        stale_against(self.doc_stamp.lock().unwrap().as_ref(), path)
    }

    /// Start a fresh, empty project (no document until it is saved).
    pub fn blank(&self, policy: ExtensionPolicy) -> CmdResult<ProjectInfo> {
        // Takes the same guard as `open_project`, because the hazard is two swaps
        // overlapping, not two opens. Stays synchronous: it writes no file, so there is
        // nothing to keep a window waiting for.
        let _swap = SwapGuard::acquire(&self.swapping)?;
        self.release();
        let wp = fresh_working_path(&self.data_dir);
        self.switch_working(&wp)?;
        // Listeners belong to the project. Write the default set into this brand-new
        // store so `sync_listeners` has something to find: without it the project would
        // be treated as a pre-per-project one and inherit whatever the last project left
        // running.
        if let Ok(v) = serde_json::to_value(default_listeners()) {
            let _ = self.ctx.store.put_setting(LISTENERS_KEY, &v);
        }
        self.set_document(None);
        // Goes through `adopt` rather than reimplementing it. The inline copy is how the
        // listeners default above had to be written by hand in the first place: a
        // per-project field added to one path and missed in the other.
        self.adopt(policy);
        Ok(self.info())
    }

    /// Open a project file (compressed `.ngintip` or a legacy plain SQLite one) by
    /// loading it into a fresh working copy.
    ///
    /// `async` on purpose, and this is the whole reason the swap guard exists. The file
    /// work happens on the blocking pool so a window keeps painting while a 1.6 GB
    /// project expands. What that buys has to be paid for once: with the caller's thread
    /// free, a second open can start while this one is still expanding its file.
    pub async fn open_project(&self, path: &str, policy: ExtensionPolicy) -> CmdResult<ProjectInfo> {
        let _swap = SwapGuard::acquire(&self.swapping)?;
        let wp = fresh_working_path(&self.data_dir);

        // Streamed on the blocking pool: the whole point of being async. Nothing can
        // adopt `wp` yet, because WORKING_PTR is only rewritten inside `switch_working`
        // after the store has actually been switched to it, and `open_startup` follows
        // only the pointer.
        let src = PathBuf::from(path);
        let target = wp.clone();
        let expanded = tokio::task::spawn_blocking(move || {
            decompress_file_to(&src, &target).and_then(|_| {
                // Opened and queried before anything is torn down, so a truncated or
                // corrupt file is caught HERE. Without the probe, streaming straight to
                // the working path would have weakened the guarantee below: a
                // half-written file would be handed to `switch_working` with the previous
                // project already released.
                let probe = store::Store::open(&target).map_err(|e| format!("Failed to open project: {e:#}"))?;
                // `stats` counts without materialising a row, so this stays cheap on a
                // 39K-flow project while still reading the flows table rather than only
                // the database header.
                probe.stats().map(|_| ()).map_err(|e| format!("Not a readable project: {e}"))
            })
        })
        .await
        .map_err(|e| e.to_string())?;

        // After the file has been read and expanded, so an unreadable project fails
        // without having torn down the one that is still open.
        if let Err(e) = expanded {
            remove_working_file(&wp);
            return Err(e);
        }

        // One straight-line block from here down, with no `await` in it: the swap must
        // not be interleaved, and nothing holding a `std::sync::MutexGuard` may cross an
        // await.
        self.release();
        self.switch_working(&wp)?;
        // Point the manager at the project folder + its saved interpreter/venv FIRST, so
        // the extension set that `adopt` loads starts its workers with the right
        // interpreter.
        self.set_document(Some(Path::new(path)));
        self.adopt(policy);
        self.ctx.log_info("project", format!("opened project {path}"));
        Ok(self.info())
    }

    /// Snapshot the live project, compress it, and write it to `path` as the document.
    pub async fn save_to(&self, path: &Path, force: bool) -> CmdResult<SaveResult> {
        if !force && self.document_is_stale(path) {
            return Err(format!(
                "{STALE_DOC}: {} changed on disk since this window opened or last saved it. \
                 Saving now would replace whatever is there. Another {} instance, a sync \
                 client or an editor may have written it.",
                path.display(),
                brand::NAME,
            ));
        }
        // Capture the latest script text (in case a file was edited without a UI change)
        // so the saved project carries a current, portable copy, and the debug console so
        // it travels with the project too.
        refresh_extension_bodies(&self.ctx);
        persist_extension_logs(&self.ctx);
        // Snapshot + compress off the calling thread so a big project does not freeze a
        // window.
        let ctx = self.ctx.clone();
        let dest = path.to_path_buf();
        let (raw_len, comp_len) = tokio::task::spawn_blocking(move || {
            // Capture is written by background threads, and a project is saved by
            // snapshotting the database, which can only see rows that have landed. Wait
            // for the queue to drain first, inside this same blocking task so the wait is
            // off the runtime. A request answered a second before a save is exactly the
            // flow most likely to still be in flight.
            let left = ctx.flush_writes(FLUSH_WAIT);
            if left > 0 {
                ctx.log_warn(
                    "project",
                    format!(
                        "{left} captured message(s) were still being written after {}s and are not in this save",
                        FLUSH_WAIT.as_secs()
                    ),
                );
            }
            snapshot_compress_to(&ctx, &dest)
        })
        .await
        .map_err(|e| e.to_string())??;
        self.set_document(Some(path));
        self.ctx.log_info("project", format!("saved project to {}", path.display()));
        Ok(make_save_result(path, raw_len as usize, comp_len as usize))
    }

    /// Save to a chosen path, creating a missing parent folder so a new project can go
    /// straight into a folder that does not exist yet.
    pub async fn save_as(&self, path: &Path) -> CmdResult<SaveResult> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(|e| format!("Failed to create {}: {e}", parent.display()))?;
        }
        // Save As is an explicit choice of destination, and a file dialog already asks
        // before replacing an existing file, so it does not re-ask here.
        self.save_to(path, true).await
    }

    /// Give up this session's working copy.
    ///
    /// Only for a session that is not the resumable one: the window's working copy is
    /// what survives a restart and must outlive the process. A terminal's is scratch, and
    /// leaving it behind would grow the data directory one file per run. A crash skips
    /// this, which is what the window's startup sweep is for.
    pub fn close(&self) {
        if !self.resumable {
            remove_working_file(&self.ctx.store.path());
        }
    }

    /// Save to the existing document path.
    pub async fn save(&self, force: bool) -> CmdResult<SaveResult> {
        let doc = self
            .document
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| "No project file yet. Use Save Project As first.".to_string())?;
        self.save_to(&doc, force).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::logs::*;
    use crate::net::*;
    use crate::opener::*;

    /// GHSA-8gjv-9rx3-7232. The payload from the report still passes validation, and
    /// that is deliberate: `&` separates query parameters, so a checker that rejected
    /// it would break ordinary links while doing nothing for the actual problem. What
    /// makes the payload harmless is that `open_url` no longer puts a command
    /// interpreter between the string and the browser. If someone ever reaches for a
    /// blocklist here, this test is the note explaining why it is the wrong lever.
    #[test]
    fn the_reported_payload_is_not_defused_by_validation() {
        assert!(check_openable_url("https://a&calc.exe").is_ok());
        assert!(check_openable_url("https://seclab.id/x?a=1&b=2&c=3").is_ok());
    }

    #[test]
    fn only_http_and_https_can_be_opened() {
        for url in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "mailto:someone@example.test",
            "smb://host/share",
            "ftp://host/f",
            "//example.test/x",
            "example.test",
            "",
        ] {
            assert!(check_openable_url(url).is_err(), "accepted {url}");
        }
        assert!(check_openable_url("https://example.test/").is_ok());
        assert!(check_openable_url("http://127.0.0.1:8080/ca").is_ok());
        // A scheme is case insensitive, and a note is written by a human.
        assert!(check_openable_url("HTTPS://Example.test/").is_ok());
    }

    /// Neither is legal in a URL, and both are what a splitter downstream keys on.
    #[test]
    fn whitespace_and_control_characters_are_refused() {
        for url in [
            "https://a calc.exe",
            "https://a\ncalc.exe",
            "https://a\tb",
            "https://a\u{0}b",
            "https://a\u{7f}b",
        ] {
            assert!(check_openable_url(url).is_err(), "accepted {url:?}");
        }
    }

    #[test]
    fn a_scheme_with_no_host_is_refused() {
        for url in ["https://", "http://", "https:///path", "http:////"] {
            assert!(check_openable_url(url).is_err(), "accepted {url}");
        }
    }

    /// A working file belonging to another RUNNING instance must survive both sweeps.
    /// Before this, a second instance deleted the first's live SQLite database on
    /// startup; the victim kept capturing into an unlinked inode and lost everything
    /// when it exited. pid 1 always exists on unix, so it stands in for a live peer.
    #[test]
    #[cfg(unix)]
    fn the_working_sweep_spares_a_live_instance() {
        let dir = std::env::temp_dir().join(format!("ngintip-sweep-{}", std::process::id()));
        let wd = working_dir(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&wd).unwrap();

        let mine = wd.join(format!("{}-1.ngintip", std::process::id()));
        let live = wd.join("1-2.ngintip"); // pid 1 is running on every unix
        let live_wal = wd.join("1-2.ngintip-wal");
        let dead = wd.join("999999999-3.ngintip"); // past any real pid
        let odd = wd.join("not-a-pid.ngintip");
        for p in [&mine, &live, &live_wal, &dead, &odd] {
            std::fs::write(p, b"x").unwrap();
        }

        clean_stray_working(&dir, None);

        assert!(live.exists(), "deleted the live database of another instance");
        assert!(live_wal.exists(), "deleted another instance's WAL, which loses committed rows");
        assert!(odd.exists(), "deleted a file whose owner could not be read; unproven is not garbage");
        assert!(!dead.exists(), "kept a dead run's leftover, so the sweep stopped sweeping");
        assert!(!mine.exists(), "kept our own stale working file");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `owner_is_live` reads the pid out of `<pid>-<nanos>.<ext>`, treats our own as
    /// not-live (ours to delete) and anything unparseable as live.
    #[test]
    #[cfg(unix)]
    fn ownership_is_read_from_the_working_filename() {
        assert!(owner_is_live(Path::new("/w/1-123.ngintip")));
        assert!(owner_is_live(Path::new("/w/1-123.ngintip-shm")));
        assert!(owner_is_live(Path::new("/w/nonsense.ngintip")));
        assert!(owner_is_live(Path::new("/w/-5-123.ngintip")), "a name with no readable pid must be kept");
        assert!(!owner_is_live(Path::new("/w/999999999-123.ngintip")));
        assert!(!owner_is_live(&PathBuf::from(format!("/w/{}-123.ngintip", std::process::id()))));
    }

    /// A save refuses only when the file at THIS session's document path is no longer
    /// the one we wrote or opened. A different path, or no stamp at all, is not stale.
    #[test]
    fn a_document_changed_underneath_is_detected() {
        let path = std::env::temp_dir().join(format!("ngintip-stale-{}.ngintip", std::process::id()));
        std::fs::write(&path, b"original").unwrap();
        let stamp = doc_stamp(&path).expect("stamped");

        assert!(!stale_against(Some(&stamp), &path), "unchanged file reported as stale");
        assert!(!stale_against(None, &path), "no stamp means nothing to compare against");
        assert!(!stale_against(Some(&stamp), Path::new("/elsewhere.ngintip")), "another path is not this document");

        std::fs::write(&path, b"replaced by another instance").unwrap();
        assert!(stale_against(Some(&stamp), &path), "a rewritten document was not detected");

        // A file that is gone is not stale: writing it back is exactly what Save means.
        std::fs::remove_file(&path).unwrap();
        assert!(!stale_against(Some(&stamp), &path));
    }

    /// Startup must take the document from the working copy it is opening, not from the
    /// shared DOCUMENT_PTR, which any other instance rewrites on any save (including an
    /// auto-save). With the pointer believed, this project would open under another
    /// file's name and the next save would write it over that file.
    /// What the window left behind when it was closed: a working copy with unsaved
    /// edits, and the pointer that says to resume it.
    fn window_left_a_session_behind(dir: &Path) -> PathBuf {
        let _ = std::fs::remove_dir_all(dir);
        std::fs::create_dir_all(working_dir(dir)).unwrap();
        // A pid past any real one, which is what "the window is not running" looks like
        // to `owner_is_live`.
        let wp = working_dir(dir).join(format!("999999999-1.{}", brand::PROJECT_EXT));
        { store::Store::open(&wp).unwrap(); }
        write_ptr(dir, WORKING_PTR, &wp);
        wp
    }

    /// A session with nowhere to send events, for testing the engine without a front end.
    struct Nowhere;
    impl proxy::Events for Nowhere {
        fn emit_json(&self, _event: &str, _payload: serde_json::Value) {}
    }

    #[test]
    fn a_blank_project_is_given_its_own_listener_set_not_the_last_one() {
        // `blank` is the only thing that writes this, and both front ends go through it
        // for exactly that reason. A project saved without the setting is read by the app
        // as one from before listeners were per-project, so it inherits whatever was last
        // running and listens on an address nobody picked for it.
        let dir = std::env::temp_dir().join(format!("ngintip-blank-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let session = Session::open(&dir, Box::new(Nowhere), Startup::Blank).unwrap();

        assert!(
            session.ctx.store.get_setting(LISTENERS_KEY).unwrap().is_none(),
            "a bare working copy already had a listener set, so this test proves nothing",
        );

        session.blank(ExtensionPolicy::Hold).unwrap();

        let saved: Vec<config::Listener> =
            serde_json::from_value(session.ctx.store.get_setting(LISTENERS_KEY).unwrap().expect(
                "a blank project saved no listener set, so the app will make it inherit the last one",
            ))
            .unwrap();
        assert_eq!(saved, default_listeners());
        session.close();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A project whose `scope` setting is not a list of strings: the setting is there,
    /// the store opens, and the one query `adopt` starts with fails. `adopt` used to
    /// return on that `?`, leaving the NEW project open with the PREVIOUS engagement's
    /// scope still live in the engine while the window read the new project's from the
    /// store and showed that. The pane and the proxy disagreed with nothing to say so.
    ///
    /// Reachable without a corrupt file, which is why it is worth a test: a setting is
    /// JSON, and anything that writes `scope` with the wrong shape puts a project in this
    /// state permanently.
    #[tokio::test]
    async fn a_project_whose_scope_will_not_parse_does_not_inherit_the_last_one() {
        let dir = std::env::temp_dir().join(format!("ngintip-adopt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let session = Session::open(&dir, Box::new(Nowhere), Startup::Blank).unwrap();

        // The engagement being left: a scope naming one client's hosts.
        session.ctx.scope.set(vec!["bank.example".into(), "api.bank.example".into()]);
        assert!(session.ctx.scope.contains("bank.example"));
        assert!(!session.ctx.scope.contains("unrelated.example"), "an empty scope matches everything");

        // The project being opened, with a scope setting of the wrong shape.
        let doc = dir.join(format!("next.{}", brand::PROJECT_EXT));
        {
            let wp = dir.join(format!("build.{}", brand::PROJECT_EXT));
            let st = store::Store::open(&wp).unwrap();
            st.put_setting(SCOPE_KEY, &serde_json::json!({ "not": "a list" })).unwrap();
            assert!(st.get_list(SCOPE_KEY).is_err(), "get_list accepted it, so this test proves nothing");
            drop(st);
            compress_file_to(&wp, &doc).unwrap();
        }

        session.open_project(doc.to_str().unwrap(), ExtensionPolicy::Hold).await.unwrap();

        assert!(
            !session.ctx.scope.contains("bank.example") || session.ctx.scope.get().is_empty(),
            "the previous engagement's scope is still live in this project",
        );
        assert!(
            session.ctx.scope.get().is_empty(),
            "scope should be empty here, and it is {:?}",
            session.ctx.scope.get(),
        );
        session.close();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Capture is queued and written by a background thread; a project is saved by
    /// snapshotting the database, which can only see rows. A save in that window used to
    /// write a project missing the newest flow, and for a terminal run, which deletes its
    /// working copy on the way out, that file is the only copy left.
    #[tokio::test]
    async fn a_save_waits_for_capture_that_is_still_being_written() {
        let dir = std::env::temp_dir().join(format!("ngintip-flush-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let session = Session::open(&dir, Box::new(Nowhere), Startup::Blank).unwrap();
        let doc = dir.join(format!("saved.{}", brand::PROJECT_EXT));

        // Stand in for a flow that has been queued and not yet committed. The real
        // writer registers exactly this way, around the insert.
        session.ctx.note_queued(1);
        let ctx = session.ctx.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(400));
            let uri: http::Uri = "http://late.example/late".parse().unwrap();
            let flow = store::Flow::request(
                ctx.store.next_id(),
                &http::Method::GET,
                &uri,
                http::Version::HTTP_11,
                &http::HeaderMap::new(),
                bytes::Bytes::new(),
            );
            let _ = ctx.store.push(flow);
            ctx.note_written(1);
        });

        // No sleep here on purpose: this is the save racing the writer, which is the
        // whole situation. It must come back with the flow in it.
        session.save_to(&doc, true).await.unwrap();

        let reopened = ReadOnlyProject::open(&doc).unwrap();
        let hosts: Vec<String> = reopened.store.all().unwrap().into_iter().map(|f| f.summary.host).collect();
        assert!(
            hosts.iter().any(|h| h == "late.example"),
            "the saved project is missing capture that was in flight: {hosts:?}",
        );
        session.close();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// And the wait is bounded, so a wedged writer cannot turn Ctrl-C into a hang with
    /// the project still unwritten. What is outstanding is reported rather than waited on
    /// forever.
    #[test]
    fn the_wait_for_a_writer_gives_up_and_says_what_it_is_missing() {
        let dir = std::env::temp_dir().join(format!("ngintip-flush-cap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let session = Session::open(&dir, Box::new(Nowhere), Startup::Blank).unwrap();

        assert_eq!(session.ctx.flush_writes(std::time::Duration::from_millis(50)), 0, "nothing queued");

        session.ctx.note_queued(3);
        let started = std::time::Instant::now();
        let left = session.ctx.flush_writes(std::time::Duration::from_millis(120));
        assert_eq!(left, 3, "the caller was not told what it is missing");
        assert!(started.elapsed() < std::time::Duration::from_secs(2), "it waited past its own deadline");

        session.ctx.note_written(3);
        assert_eq!(session.ctx.flush_writes(std::time::Duration::from_millis(50)), 0);
        session.close();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_terminal_run_leaves_the_window_a_session_to_come_back_to() {
        // The hazard, in full: the app is closed, so its working copy has no live owner.
        // A terminal that followed the window's startup path would sweep that copy away
        // and then write WORKING_PTR to its own, so the next launch of the app would
        // resume the terminal's project and the unsaved work would be gone. Both halves
        // are checked, because either one alone is enough to lose it.
        let dir = std::env::temp_dir().join(format!("ngintip-cli-ptr-{}", std::process::id()));
        let left_behind = window_left_a_session_behind(&dir);

        let (store, document) = open_startup_from(&dir, &Startup::Blank).unwrap();
        assert!(document.is_none(), "a blank start adopted a document");
        assert_ne!(store.path(), left_behind, "a blank start reused the window's working copy");

        assert!(left_behind.exists(), "the terminal swept away the window's unsaved session");
        assert_eq!(
            read_ptr(&dir, WORKING_PTR).as_deref(),
            Some(left_behind.as_path()),
            "the terminal took over the pointer the window resumes from",
        );
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_terminal_told_which_project_to_open_opens_that_one_and_only_that_one() {
        let dir = std::env::temp_dir().join(format!("ngintip-cli-doc-{}", std::process::id()));
        let left_behind = window_left_a_session_behind(&dir);

        // A real project file: made the way a save makes one, so this also pins that a
        // terminal reads what the window writes.
        let doc = dir.join(format!("engagement.{}", brand::PROJECT_EXT));
        let raw = dir.join("raw.sqlite");
        {
            let s = store::Store::open(&raw).unwrap();
            s.put_setting("marker", &serde_json::json!("from the document")).unwrap();
        }
        compress_file_to(&raw, &doc).unwrap();

        let (store, document) = open_startup_from(&dir, &Startup::Document(doc.clone())).unwrap();
        assert_eq!(document.as_deref(), Some(doc.as_path()));
        assert_eq!(
            store.get_setting("marker").unwrap(),
            Some(serde_json::json!("from the document")),
            "opened something other than the file it was handed",
        );
        assert!(left_behind.exists(), "the terminal swept away the window's unsaved session");
        assert_eq!(read_ptr(&dir, WORKING_PTR).as_deref(), Some(left_behind.as_path()));
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reading_a_project_does_not_touch_the_data_directory_at_all() {
        // `project info` and `project export` only look. If they went through the
        // working-copy machinery they would carry the same hazard as above, for a command
        // that changes nothing.
        let dir = std::env::temp_dir().join(format!("ngintip-ro-{}", std::process::id()));
        let left_behind = window_left_a_session_behind(&dir);
        let before: Vec<_> = std::fs::read_dir(working_dir(&dir)).unwrap().flatten().map(|e| e.path()).collect();

        let doc = dir.join(format!("read.{}", brand::PROJECT_EXT));
        let raw = dir.join("raw.sqlite");
        {
            let s = store::Store::open(&raw).unwrap();
            s.put_setting("marker", &serde_json::json!("read me")).unwrap();
        }
        compress_file_to(&raw, &doc).unwrap();

        let temp_copy;
        {
            let ro = ReadOnlyProject::open(&doc).unwrap();
            assert_eq!(ro.store.get_setting("marker").unwrap(), Some(serde_json::json!("read me")));
            temp_copy = ro.temp.0.clone();
            assert!(temp_copy.exists());
            assert!(
                !temp_copy.starts_with(working_dir(&dir)),
                "the expanded copy went into the shared working directory",
            );
        }
        assert!(!temp_copy.exists(), "the expanded copy outlived the read");

        let after: Vec<_> = std::fs::read_dir(working_dir(&dir)).unwrap().flatten().map(|e| e.path()).collect();
        assert_eq!(before, after, "reading a project added or removed a working copy");
        assert!(left_behind.exists());
        assert_eq!(read_ptr(&dir, WORKING_PTR).as_deref(), Some(left_behind.as_path()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unreadable_project_leaves_no_temporary_copy_behind() {
        let dir = std::env::temp_dir().join(format!("ngintip-ro-bad-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let doc = dir.join("not-a-project.ngintip");
        std::fs::write(&doc, b"nope").unwrap();

        assert!(ReadOnlyProject::open(&doc).is_err());
        // Counted by name, not by how many files the temp directory holds: every other
        // test writes there too, and in parallel, so a count is a coin toss.
        let prefix = format!("{}-read-{}-", brand::ID, std::process::id());
        let left = std::fs::read_dir(std::env::temp_dir())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(&prefix))
            .count();
        assert_eq!(left, 0, "a failed read left its expanded copy in the temp directory");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_working_copy_names_its_own_document_not_the_shared_pointer() {
        let dir = std::env::temp_dir().join(format!("ngintip-ptr-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(working_dir(&dir)).unwrap();

        let mine = format!("{}-1.{}", std::process::id(), brand::PROJECT_EXT);
        let wp = working_dir(&dir).join(mine);
        let ours = dir.join("ours.ngintip");
        let theirs = dir.join("theirs.ngintip");
        std::fs::write(&ours, b"a").unwrap();
        std::fs::write(&theirs, b"b").unwrap();

        {
            let store = store::Store::open(&wp).unwrap();
            store.put_setting(DOC_KEY, &serde_json::json!(ours.to_string_lossy())).unwrap();
        }
        write_ptr(&dir, WORKING_PTR, &wp);
        write_ptr(&dir, DOCUMENT_PTR, &theirs); // what another instance's save left behind

        let (_store, document) = open_startup(&dir).unwrap();
        assert_eq!(document.as_deref(), Some(ours.as_path()), "startup believed the shared pointer over the project it actually opened");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn nics() -> Vec<(String, String)> {
        vec![
            ("lo0".into(), "127.0.0.1".into()),
            ("en0".into(), "192.168.1.20".into()),
            ("bridge100".into(), "192.168.64.1".into()),
            ("utun4".into(), "10.8.0.6".into()),
            ("OpenVPN TAP-Windows6".into(), "10.9.0.2".into()),
        ]
    }

    #[test]
    fn only_a_wildcard_or_tunnel_bind_counts_as_surprising_exposure() {
        let n = nics();
        // Wildcards reach every interface, including ones not up yet.
        for host in ["0.0.0.0", "::", "[::]", "", "  ", "*", "0:0:0:0:0:0:0:0"] {
            assert_eq!(exposure_of(host, &n), Exposure::All, "{host:?}");
        }
        // A VPN address: the far side is someone else's network.
        assert_eq!(exposure_of("10.8.0.6", &n), Exposure::Tunnel);
        assert_eq!(exposure_of("10.9.0.2", &n), Exposure::Tunnel);
        // A deliberate LAN bind is normal work (driving the proxy from a phone).
        assert_eq!(exposure_of("192.168.1.20", &n), Exposure::Lan);
        assert_eq!(exposure_of("192.168.64.1", &n), Exposure::Lan);
        // Loopback reaches nobody.
        for host in ["127.0.0.1", "127.0.0.53", "::1", "[::1]", "localhost", "LocalHost"] {
            assert_eq!(exposure_of(host, &n), Exposure::Local, "{host:?}");
        }
        // An address that is on no interface here: the bind would fail, so do not
        // escalate it to a tunnel warning.
        assert_eq!(exposure_of("203.0.113.9", &n), Exposure::Lan);
    }

    #[test]
    fn tunnel_interface_names_are_recognised_without_catching_ethernet() {
        for name in ["utun0", "utun12", "tun0", "tap0", "wg0", "ipsec1", "ppp0", "zt5u4", "nebula1", "tailscale0", "OpenVPN TAP-Windows6", "Corp VPN"] {
            assert!(is_tunnel_interface(name), "{name} should be a tunnel");
        }
        for name in ["en0", "eth0", "wlan0", "bridge100", "lo0", "awdl0", "Ethernet", "Wi-Fi", "docker0"] {
            assert!(!is_tunnel_interface(name), "{name} should not be a tunnel");
        }
    }

    fn listener(id: &str, port: u16, enabled: bool) -> config::Listener {
        config::Listener { id: id.into(), host: "127.0.0.1".into(), port, enabled }
    }

    #[test]
    fn a_new_project_starts_with_one_loopback_listener() {
        // The whole point of the per-project move: a new project must not inherit the
        // previous one's extra listeners.
        let d = default_listeners();
        assert_eq!(d.len(), 1, "a fresh project gets exactly one listener");
        assert_eq!(d[0].host, "127.0.0.1", "and it is loopback, not exposed to the LAN");
        assert!(d[0].enabled);
    }

    #[test]
    fn switching_projects_stops_only_the_listeners_the_new_one_does_not_want() {
        let running = ["a".to_string(), "b".to_string(), "c".to_string()];
        let wanted = vec![
            listener("a", 8080, true),  // shared and enabled: keep the socket
            listener("b", 8081, false), // saved as disabled: take it down
            // "c" is absent: it belonged to the previous project
            listener("d", 8083, true),  // not running yet: started afterwards, not here
        ];
        assert_eq!(stale_listener_ids(&running, &wanted), vec!["b".to_string(), "c".to_string()]);
    }

    #[test]
    fn a_project_with_no_listeners_of_its_own_stops_everything() {
        let running = ["a".to_string(), "b".to_string()];
        assert_eq!(stale_listener_ids(&running, &[]), vec!["a".to_string(), "b".to_string()]);
    }

    #[test]
    fn listeners_round_trip_through_a_project_setting() {
        // What makes them per-project: the set has to come back out of the project store
        // exactly as it went in, including a disabled one and a LAN bind.
        let path = std::env::temp_dir().join(format!("intip-listeners-{}.intip", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let store = crate::store::Store::open(&path).unwrap();

        let saved = vec![
            listener("default", 8080, true),
            config::Listener { id: "lan".into(), host: "0.0.0.0".into(), port: 8081, enabled: false },
        ];
        store.put_setting(LISTENERS_KEY, &serde_json::to_value(&saved).unwrap()).unwrap();

        let back: Vec<config::Listener> =
            serde_json::from_value(store.get_setting(LISTENERS_KEY).unwrap().unwrap()).unwrap();
        assert_eq!(back, saved);

        // A project that never saved a set is distinguishable from one that saved none,
        // which is what decides between "inherit once" and "stop everything".
        assert!(store.get_setting("listeners_other").unwrap().is_none());

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn app_log_accepts_only_the_levels_the_ui_filters_on() {
        for ok in ["error", "warn", "info", "debug"] {
            assert_eq!(log_level(ok), Some(ok));
        }
        // Anything else would be stored but invisible behind every level tab.
        for bad in ["trace", "INFO", "fatal", "", "info "] {
            assert_eq!(log_level(bad), None, "{bad:?} should be rejected");
        }
    }

    #[test]
    fn app_log_caps_its_inputs_without_splitting_a_char() {
        assert_eq!(truncate_chars("short", 32), "short");
        assert_eq!(truncate_chars("abcdef", 3), "abc");
        // Multi-byte: cutting by bytes here would produce invalid UTF-8 and panic.
        assert_eq!(truncate_chars("ngintip -> cegat", 7), "ngintip");
        assert_eq!(truncate_chars("\u{e9}\u{e9}\u{e9}", 2), "\u{e9}\u{e9}");
        assert_eq!(truncate_chars("", 8), "");
    }

    #[test]
    fn compress_round_trips_and_is_zstd() {
        // Repetitive, SQLite-like bytes so compression actually kicks in.
        let raw: Vec<u8> = b"SQLite format 3\0".iter().copied().cycle().take(200_000).collect();
        let packed = compress_bytes(&raw).unwrap();
        assert!(is_compressed(&packed), "has the project magic");
        assert_eq!(packed[brand::MAGIC.len()], PROJECT_VERSION, "stamped as the current (zstd) version");
        assert!(packed.len() < raw.len() / 4, "clearly smaller: {} -> {}", raw.len(), packed.len());
        assert_eq!(decompress_bytes(&packed).unwrap(), raw, "round-trips");
    }

    #[test]
    fn stream_compress_file_round_trips() {
        // The streaming Save path must produce the same on-disk format as compress_bytes.
        let raw: Vec<u8> = b"SQLite format 3\0".iter().copied().cycle().take(300_000).collect();
        let stamp = format!(
            "{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0),
        );
        let src = std::env::temp_dir().join(format!("ngintip-test-src-{stamp}"));
        let dst = std::env::temp_dir().join(format!("ngintip-test-dst-{stamp}"));
        std::fs::write(&src, &raw).unwrap();
        let (raw_len, comp_len) = compress_file_to(&src, &dst).unwrap();
        assert_eq!(raw_len as usize, raw.len(), "reports the uncompressed size");
        assert!(comp_len > 0 && (comp_len as usize) < raw.len() / 4, "clearly smaller");
        let packed = std::fs::read(&dst).unwrap();
        assert!(is_compressed(&packed), "has the project magic");
        assert_eq!(packed[brand::MAGIC.len()], PROJECT_VERSION, "stamped as the current version");
        assert_eq!(decompress_bytes(&packed).unwrap(), raw, "streamed output round-trips");
        let _ = std::fs::remove_file(&src);
        let _ = std::fs::remove_file(&dst);
    }

    /// Unique temp path per call, so these tests can run in parallel.
    fn tmp(tag: &str) -> std::path::PathBuf {
        let stamp = format!(
            "{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0),
        );
        std::env::temp_dir().join(format!("ngintip-test-{tag}-{stamp}"))
    }

    #[test]
    fn stream_decompress_round_trips_without_loading_the_file() {
        // The open path must read back exactly what the Save path wrote, byte for byte.
        let raw: Vec<u8> = b"SQLite format 3\0".iter().copied().cycle().take(900_000).collect();
        let src = tmp("dec-src");
        let doc = tmp("dec-doc");
        let out = tmp("dec-out");
        std::fs::write(&src, &raw).unwrap();
        compress_file_to(&src, &doc).unwrap();
        let n = decompress_file_to(&doc, &out).unwrap();
        assert_eq!(n as usize, raw.len(), "reports the uncompressed size");
        assert_eq!(std::fs::read(&out).unwrap(), raw, "round-trips through the streaming path");
        // And the in-memory helper agrees with it, so the two cannot drift apart.
        assert_eq!(decompress_bytes(&std::fs::read(&doc).unwrap()).unwrap(), raw);
        for p in [&src, &doc, &out] {
            let _ = std::fs::remove_file(p);
        }
    }

    #[test]
    fn stream_decompress_still_reads_legacy_gzip() {
        use std::io::Write;
        // A project saved before zstd (version 1) must still open through the new path.
        let raw = b"SQLite format 3\0 legacy project bytes".repeat(400);
        let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::new(6));
        enc.write_all(&raw).unwrap();
        let gz = enc.finish().unwrap();
        let mut legacy = Vec::new();
        legacy.extend_from_slice(brand::MAGIC);
        legacy.push(PROJECT_VERSION_GZIP);
        legacy.extend_from_slice(&gz);
        let doc = tmp("gz-doc");
        let out = tmp("gz-out");
        std::fs::write(&doc, &legacy).unwrap();
        assert_eq!(decompress_file_to(&doc, &out).unwrap() as usize, raw.len());
        assert_eq!(std::fs::read(&out).unwrap(), raw);
        let _ = std::fs::remove_file(&doc);
        let _ = std::fs::remove_file(&out);
    }

    #[test]
    fn stream_decompress_passes_through_a_plain_sqlite_project() {
        // Projects from before compression existed are plain SQLite and are copied as-is.
        let raw = b"SQLite format 3\0 an uncompressed project".to_vec();
        let doc = tmp("plain-doc");
        let out = tmp("plain-out");
        std::fs::write(&doc, &raw).unwrap();
        assert_eq!(decompress_file_to(&doc, &out).unwrap() as usize, raw.len());
        assert_eq!(std::fs::read(&out).unwrap(), raw);
        let _ = std::fs::remove_file(&doc);
        let _ = std::fs::remove_file(&out);
    }

    #[test]
    fn stream_decompress_refuses_a_truncated_or_unknown_project() {
        // A document cut off mid-stream must be reported, not handed to SQLite as if it
        // were whole. This is what the probe in `open_project` exists to catch.
        let raw: Vec<u8> = b"SQLite format 3\0".iter().copied().cycle().take(500_000).collect();
        let src = tmp("bad-src");
        let doc = tmp("bad-doc");
        let out = tmp("bad-out");
        std::fs::write(&src, &raw).unwrap();
        compress_file_to(&src, &doc).unwrap();
        let packed = std::fs::read(&doc).unwrap();
        std::fs::write(&doc, &packed[..packed.len() / 2]).unwrap();
        assert!(decompress_file_to(&doc, &out).is_err(), "a half document is not a project");

        // An unknown format version is refused rather than guessed at.
        let mut bad = Vec::new();
        bad.extend_from_slice(brand::MAGIC);
        bad.push(99);
        bad.extend_from_slice(b"whatever follows");
        std::fs::write(&doc, &bad).unwrap();
        assert!(decompress_file_to(&doc, &out).is_err(), "unknown version");

        // A file too short to even hold the header is refused, not panicked on.
        std::fs::write(&doc, b"NG").unwrap();
        let short = decompress_file_to(&doc, &out);
        // Two bytes are not the magic, so this takes the plain-SQLite passthrough and
        // copies them. What matters is that it does not panic and does not claim to have
        // decompressed anything.
        assert_eq!(short.unwrap(), 2);

        for p in [&src, &doc, &out] {
            let _ = std::fs::remove_file(p);
        }
    }

    #[test]
    fn a_document_that_expands_past_the_ceiling_is_refused_and_leaves_nothing_behind() {
        // The shape of a decompression bomb, in miniature: 8 MiB of zeros is a few
        // hundred bytes once compressed. The ceiling is a parameter of the inner
        // function precisely so this test does not have to write 64 GB to prove the rule.
        let raw = vec![0u8; 8 << 20];
        let src = tmp("bomb-src");
        let doc = tmp("bomb-doc");
        let out = tmp("bomb-out");
        std::fs::write(&src, &raw).unwrap();
        let (_, packed) = compress_file_to(&src, &doc).unwrap();
        assert!(packed < 64 * 1024, "the document is tiny and what it holds is not: {packed} bytes");

        let err = decompress_file_capped(&doc, &out, 64 * 1024).unwrap_err();
        assert!(err.contains("expands past"), "says what is wrong with the file: {err}");
        assert!(!out.exists(), "the partial expansion is removed, not left filling the disk");

        // The same document opens when the ceiling is above what it holds, so what was
        // refused is the size and not the file.
        assert_eq!(decompress_file_capped(&doc, &out, (16 << 20) as u64).unwrap() as usize, raw.len());

        for p in [&src, &doc, &out] {
            let _ = std::fs::remove_file(p);
        }
    }

    #[test]
    fn a_document_that_expands_to_exactly_the_ceiling_still_opens() {
        // The off-by-one that a cap of this kind invites: `take(limit)` would end the
        // copy at the limit with bytes still unread and be indistinguishable from a
        // stream that ran over.
        let raw: Vec<u8> = b"SQLite format 3\0".iter().copied().cycle().take(4096).collect();
        let src = tmp("edge-src");
        let doc = tmp("edge-doc");
        let out = tmp("edge-out");
        std::fs::write(&src, &raw).unwrap();
        compress_file_to(&src, &doc).unwrap();

        assert_eq!(decompress_file_capped(&doc, &out, 4096).unwrap(), 4096, "exactly at the ceiling is fine");
        assert_eq!(std::fs::read(&out).unwrap(), raw);
        assert!(decompress_file_capped(&doc, &out, 4095).is_err(), "one byte over is not");

        for p in [&src, &doc, &out] {
            let _ = std::fs::remove_file(p);
        }
    }

    #[test]
    fn the_ceiling_bounds_the_write_rather_than_noticing_after_it() {
        use std::io::Read;
        // The property that matters, and the one the file-level tests cannot see because
        // they delete the evidence: the ceiling has to stop the copy, not count what it
        // let through. A version that checked the total afterwards would write all 8 MiB
        // of this to disk first, which for a real bomb is the disk filling exactly as
        // before.
        let mut sink: Vec<u8> = Vec::new();
        let err = copy_capped(std::io::repeat(0u8).take(8 << 20), &mut sink, 4096).unwrap_err();
        assert!(err.contains("expands past"), "{err}");
        assert!(sink.len() <= 4097, "a 4096 byte ceiling let {} bytes through", sink.len());
    }

    #[test]
    fn a_legacy_gzip_document_is_capped_too() {
        use std::io::Write;
        // gzip is the format that made decompression bombs famous, and it is still a
        // format this app opens, so the ceiling cannot live on the zstd arm alone.
        let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::new(9));
        enc.write_all(&vec![0u8; 4 << 20]).unwrap();
        let gz = enc.finish().unwrap();
        let mut legacy = Vec::new();
        legacy.extend_from_slice(brand::MAGIC);
        legacy.push(PROJECT_VERSION_GZIP);
        legacy.extend_from_slice(&gz);
        let doc = tmp("gzbomb-doc");
        let out = tmp("gzbomb-out");
        std::fs::write(&doc, &legacy).unwrap();

        let err = decompress_file_capped(&doc, &out, 32 * 1024).unwrap_err();
        assert!(err.contains("expands past"), "{err}");
        assert!(!out.exists());

        let _ = std::fs::remove_file(&doc);
        let _ = std::fs::remove_file(&out);
    }

    #[test]
    fn stream_decompress_does_not_touch_the_destination_of_a_failed_read() {
        // The source does not exist, so the destination must be left exactly as it was:
        // `open_project` streams into a fresh working path and only then releases the
        // project that is still open.
        let doc = tmp("missing-doc");
        let out = tmp("missing-out");
        std::fs::write(&out, b"previous contents").unwrap();
        assert!(decompress_file_to(&doc, &out).is_err());
        assert_eq!(std::fs::read(&out).unwrap(), b"previous contents", "left alone");
        let _ = std::fs::remove_file(&out);
    }

    #[test]
    fn one_project_swap_at_a_time() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let flag = AtomicBool::new(false);
        {
            let first = SwapGuard::acquire(&flag).expect("the first swap starts");
            assert!(flag.load(Ordering::SeqCst), "marked as in progress");
            // A second swap starting while the first is still expanding its file is the
            // case that could leave the store on one project and the document name on
            // another. It is refused, not queued.
            assert!(SwapGuard::acquire(&flag).is_err(), "a second swap is refused");
            drop(first);
        }
        assert!(!flag.load(Ordering::SeqCst), "released on drop");
        // And the next swap can proceed, so a refusal is not permanent.
        assert!(SwapGuard::acquire(&flag).is_ok(), "the guard is reusable");
    }

    #[test]
    fn still_reads_legacy_gzip_projects() {
        use std::io::Write;
        // A project saved by an older version (version 1 = gzip) must still open.
        let raw = b"SQLite format 3\0 legacy project bytes".repeat(50);
        let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::new(6));
        enc.write_all(&raw).unwrap();
        let gz = enc.finish().unwrap();
        let mut legacy = Vec::new();
        legacy.extend_from_slice(brand::MAGIC);
        legacy.push(PROJECT_VERSION_GZIP);
        legacy.extend_from_slice(&gz);
        assert_eq!(decompress_bytes(&legacy).unwrap(), raw);
    }

    #[tokio::test]
    async fn bind_proxy_rolls_to_the_next_free_port() {
        // Take an OS-assigned free port, then ask for it again: it is in use, so the
        // bind must roll forward to a different (nearby) port.
        let (l1, p1) = bind_proxy("127.0.0.1", 0).await.unwrap();
        let (l2, p2) = bind_proxy("127.0.0.1", p1).await.unwrap();
        assert_ne!(p1, p2, "second instance got a different port");
        assert!(p2 > p1 && p2 <= p1 + 19, "rolled to a nearby port: {p1} -> {p2}");
        drop((l1, l2));
    }

    #[test]
    fn rejects_unknown_version_and_non_project() {
        assert!(decompress_bytes(b"SQLite format 3\0 plain").is_err(), "not a project");
        let mut bad = Vec::new();
        bad.extend_from_slice(brand::MAGIC);
        bad.push(99);
        bad.extend_from_slice(b"garbage");
        assert!(decompress_bytes(&bad).is_err(), "unknown version");
    }
}

#[cfg(test)]
mod version_agreement {
    /// The engine's version and `package.json` must say the same thing.
    ///
    /// Not tidiness. `BRAND.version` in the UI and the update check come from
    /// `package.json`, while HAR exports, Burp XML, the browser user agent and crash
    /// reports are stamped with the crate version. A mismatch means an installed copy
    /// tells the user one number, writes another into every file it exports, and
    /// compares a third against the latest release.
    ///
    /// 0.5.0 shipped with `package-lock.json` still at 0.4.0 for exactly this reason:
    /// the list of files to bump lived only in a document nobody could run.
    #[test]
    fn package_json_and_the_crate_agree() {
        let manifest = include_str!("../../../package.json");
        let value: serde_json::Value = serde_json::from_str(manifest).expect("package.json is not JSON");
        let js = value["version"].as_str().expect("package.json has no version");
        assert_eq!(
            js,
            env!("CARGO_PKG_VERSION"),
            "package.json says {js} and the crate says {}. Bump both, and package-lock.json too.",
            env!("CARGO_PKG_VERSION"),
        );
    }

    /// And the lockfile, which is the one that was missed.
    #[test]
    fn package_lock_agrees_too() {
        let lock = include_str!("../../../package-lock.json");
        let value: serde_json::Value = serde_json::from_str(lock).expect("package-lock.json is not JSON");
        let top = value["version"].as_str().expect("package-lock.json has no version");
        let root = value["packages"][""]["version"].as_str().unwrap_or(top);
        assert_eq!(top, env!("CARGO_PKG_VERSION"), "package-lock.json: run `npm install --package-lock-only`");
        assert_eq!(root, env!("CARGO_PKG_VERSION"), "package-lock.json packages.\"\": stale");
    }
}
