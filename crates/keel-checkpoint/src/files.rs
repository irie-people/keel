//! Paths and what is known of a file. Paths are bytes relative to the root, as
//! the disk has them: a trailing slash means a folder.

use crate::error::Error;
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

pub(crate) type Rel = Vec<u8>;

pub(crate) fn path_of(rel: &[u8]) -> PathBuf {
    PathBuf::from(OsStr::from_bytes(rel))
}

/// Paths as git reads them with `-z --stdin`.
pub(crate) fn nul_list<'a>(paths: impl IntoIterator<Item = &'a Rel>) -> Vec<u8> {
    let mut out = Vec::new();
    for path in paths {
        out.extend_from_slice(path);
        out.push(0);
    }
    out
}

/// The folders `path` lies in, outermost first, each with its slash.
pub(crate) fn folders(path: &[u8]) -> impl Iterator<Item = &[u8]> {
    let inner = path.strip_suffix(b"/").unwrap_or(path);
    inner
        .iter()
        .enumerate()
        .filter(|(_, b)| **b == b'/')
        .map(|(i, _)| &path[..=i])
}

/// How many folders in one another keel goes down. git writes a tree of any
/// depth and reads none below `core.maxTreeDepth` (2048), so one copy of a
/// deeper folder would end every rewind; and each step costs more the deeper it
/// is taken. No project that people work in comes near this.
pub(crate) const DEEPEST: usize = 200;

/// Whether `path` lies further down than keel goes: no take copies what does,
/// and no rewind makes it.
pub(crate) fn is_too_deep(path: &[u8]) -> bool {
    path.iter().filter(|b| **b == b'/').count() > DEEPEST
}

/// The one of `entries` that is `path` or a folder it lies in.
pub(crate) fn cover<'a>(entries: &'a BTreeSet<Rel>, path: &[u8]) -> Option<&'a Rel> {
    folders(path)
        .find_map(|f| entries.get(f))
        .or_else(|| entries.get(path))
}

/// The first few paths, for a message.
pub(crate) fn names<'a>(paths: impl IntoIterator<Item = &'a Rel>) -> String {
    let all: Vec<&Rel> = paths.into_iter().collect();
    let shown: Vec<_> = all.iter().take(5).map(|p| lossy(p)).collect();
    match all.len() - shown.len() {
        0 => shown.join(", "),
        more => format!("{} and {more} more", shown.join(", ")),
    }
}

/// A path as text that cannot steer a terminal or turn a line around.
fn lossy(path: &[u8]) -> String {
    let mut out = String::new();
    for c in String::from_utf8_lossy(path).chars() {
        let turns = matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
        if c.is_control() || turns {
            out.extend(c.escape_unicode());
        } else {
            out.push(c);
        }
    }
    out
}

/// What tells one state of a file from another without reading it. The change
/// time moves with every write, and no program can set it back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Stamp {
    pub len: u64,
    pub modified: (i64, i64),
    pub changed: (i64, i64),
    /// The volume and the file's number on it.
    pub file: (u64, u64),
}

impl Stamp {
    /// Whether this is the file `then` was of, under another name since: a
    /// rename moves the change time and nothing else.
    pub fn is_same_but_moved(&self, then: &Stamp) -> bool {
        (self.len, self.modified, self.file) == (then.len, then.modified, then.file)
    }
}

pub(crate) fn is_absent(kind: ErrorKind) -> bool {
    matches!(kind, ErrorKind::NotFound | ErrorKind::NotADirectory)
}

/// Whether `dir` holds a git repository's own files, whatever its name: a
/// bare repository, or the `.git` of a linked work tree.
pub(crate) fn is_git_dir(dir: &Path) -> bool {
    dir.join("HEAD").symlink_metadata().is_ok()
        && ((dir.join("objects").is_dir() && dir.join("refs").is_dir())
            || dir
                .join("commondir")
                .symlink_metadata()
                .is_ok_and(|m| !m.is_dir()))
}

/// The most a file that git only reads settings from may hold.
pub(crate) const SMALL: u64 = 1024 * 1024;

/// Read a small settings file of the project's. The project may come from
/// anyone: a pipe in its place would never end, nor would a device.
pub(crate) fn read_small(path: &Path) -> Result<Option<Vec<u8>>, Error> {
    // Looked at once it is open, which does not wait for a pipe's other end.
    let open = File::options()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as _)
        .open(path);
    let file = match open {
        Ok(file) => file,
        Err(e) if is_absent(e.kind()) => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    if !file.metadata()?.is_file() {
        return Ok(None);
    }
    let mut text = Vec::new();
    file.take(SMALL + 1).read_to_end(&mut text)?;
    if text.len() as u64 > SMALL {
        return Err(Error::Io(format!(
            "{} is too large to read",
            path.display()
        )));
    }
    Ok(Some(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_entry_with_a_slash_covers_what_is_in_it() {
        let entries: BTreeSet<Rel> = [b"big.bin".to_vec(), b"sub/".to_vec()].into();
        assert_eq!(cover(&entries, b"big.bin"), Some(&b"big.bin".to_vec()));
        assert_eq!(cover(&entries, b"sub/deep/file"), Some(&b"sub/".to_vec()));
        assert_eq!(cover(&entries, b"sub/"), Some(&b"sub/".to_vec()));
        assert_eq!(cover(&entries, b"submarine"), None);
        assert_eq!(cover(&entries, b"other/big.bin"), None);
    }

    #[test]
    fn a_name_in_a_message_cannot_steer_the_terminal() {
        let odd: Vec<Rel> = vec![b"a\x1b[2Jb\n".to_vec(), "x\u{202e}y".into()];
        assert_eq!(names(&odd), "a\\u{1b}[2Jb\\u{a}, x\\u{202e}y");
    }

    #[test]
    fn a_settings_file_is_read_only_when_it_is_a_small_file() {
        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join("exclude");
        std::os::unix::fs::symlink("/dev/zero", &link).unwrap();
        assert!(read_small(&link).unwrap().is_none());
        assert!(read_small(&dir.path().join("none")).unwrap().is_none());
        let big = dir.path().join("big");
        std::fs::write(&big, vec![b'#'; SMALL as usize + 1]).unwrap();
        assert!(read_small(&big).is_err(), "half the rules would be wrong");
    }
}
