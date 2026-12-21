//! Creating a file that only its owner can read, with the mode in place BEFORE a byte of
//! the secret is in it.
//!
//! `fs::write` followed by `set_permissions` is the obvious way and it is wrong: between
//! the two calls the contents sit at whatever the umask allows, usually 0644, and any
//! local process can read them. That window was closed for the root CA key first, because
//! that key is the one secret here that lets someone mint certificates this machine
//! trusts. It lives in its own module because the CA key is not the only secret this app
//! writes: `config.json` holds the proxy password and the upstream proxy URL, which
//! carries credentials of its own, and it had the same two-step write for the same reason
//! (nobody noticed it was the same shape). The next file that holds a secret should reach
//! for this rather than rediscover the problem a third time.

use std::{fs, io::Write, path::Path};

use anyhow::Result;

/// Create (or truncate) a file only this user can read.
///
/// Both halves are load bearing. `mode` applies only when the file is CREATED, which
/// covers a first run; `set_permissions` on the open handle covers rewriting a file that
/// already exists with a wider mode, and it runs before the write for the same reason the
/// mode does.
#[cfg(unix)]
pub fn create(path: &Path) -> Result<fs::File> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let f = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    f.set_permissions(fs::Permissions::from_mode(0o600))?;
    Ok(f)
}

/// Windows has no mode bits, and an explicit ACL needs a dependency this app does not
/// carry. These files live in the per-user application data directory, which inherits an
/// ACL granting that user and administrators and nobody else, so they are not readable by
/// every account on the machine the way an unguarded 0644 is on Unix. Written down here
/// rather than left to be assumed from the `#[cfg(unix)]` above it.
#[cfg(not(unix))]
pub fn create(path: &Path) -> Result<fs::File> {
    Ok(fs::File::create(path)?)
}

/// Write `bytes` to a private file and flush them to disk.
pub fn write(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut f = create(path)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Only the mode tests need a path, and those are unix by nature.
    #[cfg(unix)]
    fn tmp(name: &str) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("{}-privfile-{}-{name}", crate::brand::ID, std::process::id()));
        let _ = fs::remove_file(&p);
        p
    }

    #[cfg(unix)]
    #[test]
    fn a_file_is_private_before_anything_is_written_into_it() {
        use std::os::unix::fs::PermissionsExt;
        let p = tmp("fresh");
        let f = create(&p).unwrap();
        // Checked with the handle still open and NOTHING written: the mode has to be
        // right at this instant, not once the secret is already on disk.
        let mode = fs::metadata(&p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "{p:?} was {mode:o} while still empty");
        drop(f);
        let _ = fs::remove_file(&p);
    }

    /// The window this module exists to close cannot be seen from a test that looks at
    /// the file afterwards: `fs::write` then `set_permissions` ends at 0600 too, and by
    /// the time anything can look, both have got there. The two differ only in whether
    /// the secret was readable in between, and that is not observable after the fact
    /// without racing the writer. So what is checked is the thing that is plainly true
    /// or false: whether the two-step pattern is in the source at all.
    ///
    /// The rule is that chmod happens in this module and nowhere else, because this is
    /// the one place it comes BEFORE the write. A module that reaches for
    /// `set_permissions` itself is, by construction, doing it after opening the file.
    ///
    /// Every `.rs` in all three crates, read at test time rather than from a list: a
    /// hand-written list of modules is a list that goes stale, and it had already, with
    /// nothing covering the CLI, the app, or most of the engine. Test code is excluded,
    /// since a test that sets a file wide open to check it gets tightened is the opposite
    /// of the problem; the cut is at the test MODULE, not at the first `#[cfg(test)]`,
    /// which is an attribute that can sit on any single item. That distinction is not
    /// pedantry: with the cut at the first attribute this rule covered 8% of session.rs
    /// and 45% of store.rs, the latter because putting `#[cfg(test)]` on `push_ws` moved
    /// the cut up 1100 lines. A guard that a nearby edit can silently shrink is not one.
    #[test]
    fn nothing_else_sets_a_mode_on_a_file_it_has_already_opened() {
        // Deliberate, and the reason for having an exception list at all rather than a
        // bare grep: this one makes a downloaded browser executable, which is not a
        // secret and has to be readable to be run.
        const ALLOWED: &[&str] = &["browser.rs"];

        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let trees = [root.join("src"), root.join("../ngintip-cli/src"), root.join("../../src-tauri/src")];

        let mut checked = 0usize;
        for tree in &trees {
            let entries = fs::read_dir(tree).unwrap_or_else(|e| panic!("cannot read {}: {e}", tree.display()));
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                    continue;
                }
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                if name == "private_file.rs" || ALLOWED.contains(&name.as_str()) {
                    continue;
                }
                // Line endings normalised first. Without this the cut below is a
                // no-op on any checkout that hands back CRLF, which is the default on
                // Windows (`core.autocrlf=true`, and this repo has no .gitattributes):
                // the pattern never matched, `production` became the whole file, and the
                // rule fired on config.rs for a chmod inside its own tests. It failed
                // loudly here, but the same miss could as easily have made the rule
                // cover nothing and say so by passing. Found by the Windows CI job, and
                // reproduced locally by converting config.rs to CRLF.
                let src = fs::read_to_string(&path).unwrap().replace("\r\n", "\n");
                // The test module, not the first `#[cfg(test)]` attribute.
                let production = match src.find("\n#[cfg(test)]\nmod ") {
                    Some(i) => &src[..i],
                    None => &src[..],
                };
                assert!(
                    !production.contains("set_permissions"),
                    "{name} sets a mode on a file it has already opened. If it is writing a secret, \
                     use private_file::write; if it is not, add it to ALLOWED with a reason.",
                );
                checked += 1;
            }
        }
        // The paths above are relative and a move would make them silently empty.
        assert!(checked > 30, "only {checked} files were checked, so the trees are not being found");
    }

    #[cfg(unix)]
    #[test]
    fn an_existing_world_readable_file_is_tightened_before_it_is_rewritten() {
        use std::os::unix::fs::PermissionsExt;
        let p = tmp("wideopen");
        fs::write(&p, b"a longer secret written by an older build").unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o644)).unwrap();

        // Tightened AND emptied before the new secret lands, which is the property the
        // CA's own test used to assert before this moved here. Without the truncate, the
        // tail of the old secret survives past the end of the new one.
        let f = create(&p).unwrap();
        assert_eq!(fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::metadata(&p).unwrap().len(), 0, "the old secret is still there");
        drop(f);

        write(&p, b"new secret").unwrap();
        let mode = fs::metadata(&p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "{p:?} stayed {mode:o} after being rewritten");
        assert_eq!(fs::read(&p).unwrap(), b"new secret");
        let _ = fs::remove_file(&p);
    }
}
