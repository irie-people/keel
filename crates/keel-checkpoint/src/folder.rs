//! Folders held open. Everything a copy reads and a rewind changes is reached
//! from the project's folder, one name at a time and never through a link, and
//! is then named within the folder that is open. Whatever another program does
//! to the names above meanwhile, nothing outside the project is read or changed.

use crate::files::{Rel, Stamp, folders, is_absent, is_too_deep};
use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags, RenameFlags, Stat};
use rustix::io::Errno;
use std::collections::HashMap;
use std::collections::hash_map::RandomState;
use std::fs::File;
use std::hash::{BuildHasher, Hasher};
use std::io::{self, ErrorKind, Write};
use std::os::fd::OwnedFd;
use std::path::Path;
use std::sync::Arc;

/// Folders in which other version control keeps its own files. Rewound file by
/// file, a repository would be damaged.
const REPOSITORIES: [&str; 7] = [".git", ".hg", ".svn", ".jj", ".bzr", "_darcs", ".pijul"];

pub(crate) fn is_repository_name(name: &[u8]) -> bool {
    REPOSITORIES
        .iter()
        .any(|r| name.eq_ignore_ascii_case(r.as_bytes()))
}

/// Whether a name is a repository's own, on any volume.
pub(crate) fn is_git_name(name: &[u8]) -> bool {
    name.eq_ignore_ascii_case(b".git")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    File,
    Link,
    Folder,
    Other,
}

/// What one look at a name tells.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Look {
    pub kind: Kind,
    pub stamp: Stamp,
    /// The permissions.
    pub mode: u32,
}

impl Look {
    // The types of these fields differ from system to system.
    #[allow(clippy::unnecessary_cast)]
    fn of(s: &Stat) -> Self {
        Self {
            kind: match FileType::from_raw_mode(s.st_mode) {
                FileType::RegularFile => Kind::File,
                FileType::Symlink => Kind::Link,
                FileType::Directory => Kind::Folder,
                _ => Kind::Other,
            },
            stamp: Stamp {
                len: u64::try_from(s.st_size).unwrap_or(0),
                modified: (s.st_mtime as i64, s.st_mtime_nsec as i64),
                changed: (s.st_ctime as i64, s.st_ctime_nsec as i64),
                file: (s.st_dev as u64, s.st_ino as u64),
            },
            // Not the setuid, setgid and sticky bits, on purpose: a rewind
            // makes a new file, of this user's and from a copy, and running a
            // program as its owner is a right to give again by hand.
            mode: u32::from(s.st_mode) & 0o777,
        }
    }

    pub fn of_open(file: &File) -> io::Result<Self> {
        Ok(Self::of(&rustix::fs::fstat(file)?))
    }

    /// Something a copy can hold.
    pub fn is_file_or_link(&self) -> bool {
        matches!(self.kind, Kind::File | Kind::Link)
    }
}

/// What stands at a path.
#[derive(Debug)]
pub(crate) enum Spot {
    Free,
    File(Look),
    Folder,
    /// Behind a link, or something that cannot be looked at.
    Blocked,
}

/// Which way the one step that puts a file in place went.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Moved {
    Done,
    /// What is there is not what was looked at; it stays.
    Changed,
}

#[derive(Debug)]
pub(crate) struct Folder(OwnedFd);

/// `NONBLOCK`: opening a pipe that took the name's place must not wait.
fn how() -> OFlags {
    OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK
}

fn folder_only() -> OFlags {
    how() | OFlags::RDONLY | OFlags::DIRECTORY
}

/// The names in a path. A path with a `..` or an empty name is refused.
pub(crate) fn parts(rel: &[u8]) -> io::Result<Vec<&[u8]>> {
    let inner = rel.strip_suffix(b"/").unwrap_or(rel);
    if inner.is_empty() {
        return Ok(Vec::new());
    }
    let all: Vec<&[u8]> = inner.split(|b| *b == b'/').collect();
    if all.iter().any(|p| matches!(*p, b"" | b"." | b"..")) {
        return Err(io::Error::new(ErrorKind::InvalidInput, "not a plain path"));
    }
    Ok(all)
}

/// Whether keel may make what is at `rel`: nothing that is `.git`, no folder with
/// the name of other version control's own (a plain file may have that), and
/// nothing further down than a take goes.
pub(crate) fn may_be_made(rel: &[u8]) -> bool {
    let (folder, name) = if rel.ends_with(b"/") {
        (rel, &b""[..])
    } else {
        split(rel)
    };
    parts(rel).is_ok_and(|all| !all.is_empty())
        && !is_too_deep(rel)
        && !is_git_name(name)
        && parts(folder).is_ok_and(|all| !all.into_iter().any(is_repository_name))
}

/// The first folder, empty for the root, that files and folders of these paths
/// would make a repository of, as [`Folder::is_repository`] sees one. No take
/// copies such a folder. With `folds`, names that differ in case are one.
pub(crate) fn would_be_repository<'a>(
    paths: impl Iterator<Item = &'a Rel>,
    folds: bool,
) -> Option<Rel> {
    const NAMES: [(&[u8], u8); 4] = [
        (b"HEAD", 1),
        (b"commondir", 2),
        (b"objects/", 4),
        (b"refs/", 8),
    ];
    let mut seen: HashMap<Rel, u8> = HashMap::new();
    for path in paths {
        for part in folders(path).chain([path.as_slice()]) {
            let (at, name) = split(part);
            let whole = &part[at.len()..];
            for (is, bit) in NAMES {
                // Of either kind, as a look at `HEAD` takes it.
                let has = if bit == 1 { name } else { whole };
                if has == is || folds && has.eq_ignore_ascii_case(is) {
                    let one = if folds {
                        at.to_ascii_lowercase()
                    } else {
                        at.to_vec()
                    };
                    let all = seen.entry(one).or_default();
                    *all |= bit;
                    if *all & 13 == 13 || *all & 3 == 3 {
                        return Some(at.to_vec());
                    }
                }
            }
        }
    }
    None
}

fn not_ours() -> io::Error {
    io::Error::new(ErrorKind::PermissionDenied, "a repository's own files")
}

/// A path's folder (with its slash, or empty) and its last name.
pub(crate) fn split(rel: &[u8]) -> (&[u8], &[u8]) {
    let inner = rel.strip_suffix(b"/").unwrap_or(rel);
    let at = inner.iter().rposition(|b| *b == b'/').map_or(0, |i| i + 1);
    inner.split_at(at)
}

/// A name nobody can know beforehand.
fn random_name() -> Vec<u8> {
    let random = || RandomState::new().build_hasher().finish();
    format!(".keel-{:016x}{:016x}", random(), random()).into_bytes()
}

/// Whether the volume cannot do this kind of rename.
fn unsupported(e: Errno) -> bool {
    e == Errno::NOTSUP || e == Errno::INVAL || e == Errno::NOSYS || e == Errno::OPNOTSUPP
}

impl Folder {
    pub fn open(path: &Path) -> io::Result<Self> {
        Ok(Self(rustix::fs::open(path, folder_only(), Mode::empty())?))
    }

    pub fn enter(&self, name: &[u8]) -> io::Result<Self> {
        Ok(Self(rustix::fs::openat(
            &self.0,
            name,
            folder_only(),
            Mode::empty(),
        )?))
    }

    /// The folder `rel` below this one.
    pub fn reach(&self, rel: &[u8]) -> io::Result<Self> {
        let mut at = self.enter(b".")?;
        for part in parts(rel)? {
            at = at.enter(part)?;
        }
        Ok(at)
    }

    /// The same, for a change: refused when any folder on the way is or
    /// belongs to a repository.
    pub fn reach_to_change(&self, rel: &[u8]) -> io::Result<Self> {
        let mut at = self.enter(b".")?;
        for part in parts(rel)? {
            at = at.enter_to_change(part)?;
        }
        Ok(at)
    }

    pub fn enter_to_change(&self, name: &[u8]) -> io::Result<Self> {
        let next = self.enter(name)?;
        if is_repository_name(name) || next.is_repository() || self.as_git(name).is_some() {
            return Err(not_ours());
        }
        Ok(next)
    }

    /// What stands at `name` if the volume takes that name for `.git`: some
    /// drop characters from a name.
    pub fn as_git(&self, name: &[u8]) -> Option<Look> {
        let git = self.look(b".git").ok()?;
        let look = self.look(name).ok()?;
        (git.stamp.file == look.stamp.file).then_some(look)
    }

    /// Whether this folder holds a git repository's own files, whatever its
    /// name: a bare repository, or the `.git` of a linked work tree.
    pub fn is_repository(&self) -> bool {
        let is = |name: &str, kind: FileType| {
            rustix::fs::statat(&self.0, name, AtFlags::empty())
                .is_ok_and(|s| FileType::from_raw_mode(s.st_mode) == kind)
        };
        self.look(b"HEAD").is_ok()
            && ((is("objects", FileType::Directory) && is("refs", FileType::Directory))
                // A link there counts wherever it leads now.
                || self.look(b"commondir").is_ok_and(|l| l.kind != Kind::Folder))
    }

    /// Whether git, started here, would take this very folder for a
    /// repository. It looks for a `.git` first.
    pub fn is_bare(&self) -> bool {
        self.is_repository() && self.look(b".git").is_err()
    }

    pub fn look(&self, name: &[u8]) -> io::Result<Look> {
        let stat = rustix::fs::statat(&self.0, name, AtFlags::SYMLINK_NOFOLLOW)?;
        Ok(Look::of(&stat))
    }

    pub fn look_here(&self) -> io::Result<Look> {
        Ok(Look::of(&rustix::fs::fstat(&self.0)?))
    }

    pub fn spot(&self, name: &[u8]) -> Spot {
        match self.look(name) {
            Ok(l) if l.kind == Kind::Folder => Spot::Folder,
            Ok(l) if l.is_file_or_link() => Spot::File(l),
            Err(e) if e.kind() == ErrorKind::NotFound => Spot::Free,
            Ok(_) | Err(_) => Spot::Blocked,
        }
    }

    /// The names in this folder; `None` where the system does not say of what
    /// kind one is.
    pub fn names(&self) -> io::Result<Vec<(Rel, Option<Kind>)>> {
        self.entries()?.collect()
    }

    /// The same, one by one as they come.
    pub fn entries(&self) -> io::Result<impl Iterator<Item = io::Result<(Rel, Option<Kind>)>>> {
        Ok(Dir::read_from(&self.0)?.filter_map(|entry| {
            let entry = match entry {
                Ok(entry) => entry,
                Err(e) => return Some(Err(e.into())),
            };
            let name = entry.file_name().to_bytes();
            if matches!(name, b"." | b"..") {
                return None;
            }
            let kind = match entry.file_type() {
                FileType::RegularFile => Some(Kind::File),
                FileType::Symlink => Some(Kind::Link),
                FileType::Directory => Some(Kind::Folder),
                FileType::Unknown => self.look(name).ok().map(|l| l.kind),
                _ => Some(Kind::Other),
            };
            Some(Ok((name.to_vec(), kind)))
        }))
    }

    /// Open a file to read. Anything else in its place is an error.
    pub fn read(&self, name: &[u8]) -> io::Result<File> {
        let flags = how() | OFlags::RDONLY;
        let file = File::from(rustix::fs::openat(&self.0, name, flags, Mode::empty())?);
        if Look::of_open(&file)?.kind == Kind::File {
            Ok(file)
        } else {
            Err(io::Error::new(ErrorKind::InvalidInput, "not a file"))
        }
    }

    pub fn read_link(&self, name: &[u8]) -> io::Result<Vec<u8>> {
        Ok(rustix::fs::readlinkat(&self.0, name, Vec::new())?.into_bytes())
    }

    /// Open the lock file, made when it is not there yet. In two steps: asked
    /// to open or make a file that others are just making, macOS can say that
    /// there is none.
    pub fn lock_file(&self, name: &str) -> io::Result<File> {
        let open = |more: OFlags| {
            let flags = how() | OFlags::RDWR | more;
            rustix::fs::openat(&self.0, name, flags, Mode::from(0o600)).map(File::from)
        };
        let file = loop {
            match open(OFlags::empty()) {
                Err(Errno::NOENT) => {}
                other => break other?,
            }
            match open(OFlags::CREATE | OFlags::EXCL) {
                Err(Errno::EXIST) => {}
                other => break other?,
            }
        };
        if Look::of_open(&file)?.kind == Kind::File {
            Ok(file)
        } else {
            Err(io::Error::new(ErrorKind::InvalidInput, "not a file"))
        }
    }

    /// Make a folder that only this user may enter, and open it.
    pub fn make(&self, name: &[u8]) -> io::Result<Self> {
        rustix::fs::mkdirat(&self.0, name, Mode::from(0o700))?;
        self.enter(name)
    }

    /// The same in the project, where it may not become a repository's.
    pub fn make_in_project(&self, name: &[u8]) -> io::Result<Self> {
        if is_repository_name(name) {
            return Err(not_ours());
        }
        let was_one = self.is_bare();
        let next = self.make(name)?;
        // By a look, for the volume may take one name for another.
        if self.as_git(name).is_some() || !was_one && self.is_bare() {
            self.remove_folder(name)?;
            return Err(not_ours());
        }
        Ok(next)
    }

    pub fn set_mode(&self, mode: u32) -> io::Result<()> {
        Ok(rustix::fs::fchmod(
            &self.0,
            Mode::from_bits_truncate(mode as _),
        )?)
    }

    /// Remove a folder, which the system refuses unless it is empty.
    pub fn remove_folder(&self, name: &[u8]) -> io::Result<()> {
        Ok(rustix::fs::unlinkat(&self.0, name, AtFlags::REMOVEDIR)?)
    }

    fn unlink(&self, name: &[u8]) -> io::Result<()> {
        Ok(rustix::fs::unlinkat(&self.0, name, AtFlags::empty())?)
    }

    /// Remove the file `rel` when there is one.
    pub fn clear(&self, rel: &str) -> io::Result<()> {
        let (folder, name) = split(rel.as_bytes());
        match self.reach(folder).and_then(|f| f.unlink(name)) {
            Err(e) if !is_absent(e.kind()) => Err(e),
            _ => Ok(()),
        }
    }

    fn rename(&self, from: &[u8], to: &[u8], flags: RenameFlags) -> Result<(), Errno> {
        rustix::fs::renameat_with(&self.0, from, &self.0, to, flags)
    }

    /// Remove the file `name` if it is still the one that was `seen`. It is
    /// moved aside first: what is then in hand is what gets looked at, so a
    /// file another program saves in between is given back, not lost.
    pub fn remove(&self, name: &[u8], seen: &Stamp) -> io::Result<Moved> {
        if self.look(name)?.stamp != *seen {
            return Ok(Moved::Changed);
        }
        let aside = random_name();
        match self.rename(name, &aside, RenameFlags::NOREPLACE) {
            Ok(()) => {}
            Err(e) if unsupported(e) => {
                self.unlink(name)?;
                return Ok(Moved::Done);
            }
            Err(e) => return Err(e.into()),
        }
        if self.look(&aside)?.stamp.is_same_but_moved(seen) {
            self.unlink(&aside)?;
            return Ok(Moved::Done);
        }
        self.rename(&aside, name, RenameFlags::NOREPLACE)
            .map_err(|e| stranded(&aside, e))?;
        Ok(Moved::Changed)
    }

    /// Start a new file here, under a name of its own.
    pub fn draft(&self) -> io::Result<(Draft<'_>, File)> {
        let name = random_name();
        let flags = how() | OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL;
        let file = rustix::fs::openat(&self.0, name.as_slice(), flags, Mode::from(0o600))?;
        Ok((Draft::new(self, name), File::from(file)))
    }

    pub fn draft_link(&self, target: &[u8]) -> io::Result<Draft<'_>> {
        let name = random_name();
        rustix::fs::symlinkat(target, &self.0, name.as_slice())?;
        Ok(Draft::new(self, name))
    }

    /// Write a small file of keel's own, whole or not at all.
    pub fn write_if_other(&self, name: &str, content: &[u8]) -> io::Result<()> {
        use std::io::Read;
        let mut now = Vec::new();
        let most = content.len() as u64 + 1;
        if let Ok(file) = self.read(name.as_bytes())
            && file.take(most).read_to_end(&mut now).is_ok()
            && now == content
        {
            return Ok(());
        }
        let (mut draft, mut file) = self.draft()?;
        file.write_all(content)?;
        rustix::fs::renameat(&self.0, draft.name.as_slice(), &self.0, name)?;
        draft.live = false;
        Ok(())
    }
}

fn stranded(aside: &[u8], e: Errno) -> io::Error {
    let name = String::from_utf8_lossy(aside);
    io::Error::other(format!(
        "a file changed meanwhile is now called {name}: {e}"
    ))
}

/// A file being made beside the place it is for; removed again when it does
/// not get there.
#[derive(Debug)]
pub(crate) struct Draft<'a> {
    at: &'a Folder,
    name: Vec<u8>,
    live: bool,
}

impl<'a> Draft<'a> {
    fn new(at: &'a Folder, name: Vec<u8>) -> Self {
        Self {
            at,
            name,
            live: true,
        }
    }

    /// Move it to `name` in one step: to a free place, or over the file that
    /// was `seen` there. The two trade places, so that a file saved over that
    /// one in between is given back, not lost.
    pub fn put(mut self, name: &[u8], seen: Option<&Stamp>) -> io::Result<Moved> {
        let at = self.at;
        let Some(seen) = seen else {
            return match at.rename(&self.name, name, RenameFlags::NOREPLACE) {
                Ok(()) => self.is_put(),
                Err(Errno::EXIST) => Ok(Moved::Changed),
                Err(e) if unsupported(e) => {
                    if !matches!(at.spot(name), Spot::Free) {
                        return Ok(Moved::Changed);
                    }
                    rustix::fs::renameat(&at.0, self.name.as_slice(), &at.0, name)?;
                    self.is_put()
                }
                Err(e) => Err(e.into()),
            };
        };
        if at.look(name)?.stamp != *seen {
            return Ok(Moved::Changed);
        }
        match at.rename(&self.name, name, RenameFlags::EXCHANGE) {
            Ok(()) => {}
            // Where the volume cannot trade two names (HFS+), the look just
            // now has to do.
            Err(e) if unsupported(e) => {
                rustix::fs::renameat(&at.0, self.name.as_slice(), &at.0, name)?;
                return self.is_put();
            }
            Err(e) => return Err(e.into()),
        }
        // From here on the draft's name is the user's file.
        self.live = false;
        if at.look(&self.name)?.stamp.is_same_but_moved(seen) {
            at.unlink(&self.name)?;
            return Ok(Moved::Done);
        }
        at.rename(&self.name, name, RenameFlags::EXCHANGE)
            .map_err(|e| stranded(&self.name, e))?;
        self.live = true;
        Ok(Moved::Changed)
    }

    fn is_put(&mut self) -> io::Result<Moved> {
        self.live = false;
        Ok(Moved::Done)
    }
}

impl Drop for Draft<'_> {
    fn drop(&mut self) {
        if self.live {
            let _ = self.at.unlink(&self.name);
        }
    }
}

/// Of the folders on the way down, each so many-th is kept open. With `DEEPEST`
/// that is 13 at the most: a process may have as few as 256.
const RUNG: usize = 16;

/// How deep empty folders may lie in one another and still make way for a file.
const EMPTIES: usize = 32;

/// The empty folders that the folder `at`, called `rel`, consists of; `None`
/// when there is anything else in it, or it goes further down than a copy can
/// name.
pub(crate) fn only_folders(at: &Folder, rel: &[u8]) -> Option<Vec<Rel>> {
    fn go(at: &Folder, rel: &[u8], depth: usize) -> Option<Vec<Rel>> {
        if depth > EMPTIES || is_too_deep(rel) {
            return None;
        }
        let names = at.names().ok()?;
        if names.is_empty() {
            return Some(vec![rel.to_vec()]);
        }
        let mut all = Vec::new();
        for (name, kind) in names {
            if kind != Some(Kind::Folder) {
                return None;
            }
            let inner = [rel, &name, b"/"].concat();
            all.extend(go(&at.enter(&name).ok()?, &inner, depth + 1)?);
        }
        Some(all)
    }
    go(at, rel, 0)
}

/// Reads many paths in turn. It keeps the last folder open, and a few of those
/// it lies in: files that lie together cost one walk, a chain of folders one
/// step each, and the way back up does not start at the top each time.
#[derive(Debug)]
pub(crate) struct Reader {
    top: Arc<Folder>,
    /// Each lies in the one before it; the last is the one last asked for.
    open: Vec<(Rel, Folder)>,
}

impl Reader {
    pub fn new(top: Arc<Folder>) -> Self {
        Self {
            top,
            open: Vec::new(),
        }
    }

    /// The folder `rel`, which ends with a slash; empty is the top.
    pub fn folder(&mut self, rel: &[u8]) -> io::Result<&Folder> {
        if rel.is_empty() {
            return Ok(&self.top);
        }
        // Each is entered by itself below, where a `..` would lead out.
        parts(rel)?;
        if is_too_deep(rel) {
            return Err(io::Error::other("too many folders in one another"));
        }
        while self.open.pop_if(|(at, _)| !rel.starts_with(at)).is_some() {}
        let known = self.open.last().map_or(0, |(at, _)| at.len());
        for (n, way) in (1usize..).zip(folders(rel).chain([rel])) {
            if way.len() <= known {
                continue;
            }
            let next = self.last().enter(split(way).1)?;
            // The one before `way` stays when it is a rung.
            if (n - 1) % RUNG != 0 {
                self.open.pop();
            }
            self.open.push((way.to_vec(), next));
        }
        Ok(self.last())
    }

    fn last(&self) -> &Folder {
        self.open.last().map_or(&*self.top, |(_, folder)| folder)
    }

    pub fn look(&mut self, rel: &[u8]) -> io::Result<Look> {
        let (folder, name) = split(rel);
        self.folder(folder)?.look(name)
    }

    pub fn spot(&mut self, rel: &[u8]) -> Spot {
        let (folder, name) = split(rel);
        match self.folder(folder) {
            Ok(folder) => folder.spot(name),
            Err(e) if e.kind() == ErrorKind::NotFound => Spot::Free,
            Err(_) => Spot::Blocked,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::DEEPEST;
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::process::Command;

    fn pipe(at: &Path) {
        assert!(Command::new("mkfifo").arg(at).status().unwrap().success());
    }

    #[test]
    fn a_path_behind_a_link_is_blocked() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("real")).unwrap();
        fs::write(dir.path().join("real/file"), "x").unwrap();
        symlink("real", dir.path().join("link")).unwrap();
        pipe(&dir.path().join("pipe"));
        let mut at = Reader::new(Arc::new(Folder::open(dir.path()).unwrap()));
        assert!(matches!(at.spot(b"real/file"), Spot::File(_)));
        assert!(matches!(at.spot(b"link"), Spot::File(_)));
        assert!(matches!(at.spot(b"link/file"), Spot::Blocked));
        assert!(matches!(at.spot(b"real/file/x"), Spot::Blocked));
        assert!(matches!(at.spot(b"pipe"), Spot::Blocked));
        assert!(matches!(at.spot(b"pipe/x"), Spot::Blocked));
        assert!(matches!(at.spot(b"real"), Spot::Folder));
        assert!(matches!(at.spot(b"none/file"), Spot::Free));
        for odd in [&b"../x"[..], b"real/../x", b"/etc/x", b"real//file"] {
            assert!(matches!(at.spot(odd), Spot::Blocked), "{odd:?}");
        }
    }

    #[test]
    fn a_pipe_or_a_link_is_not_read_as_a_file_and_does_not_hang() {
        let dir = tempfile::tempdir().unwrap();
        pipe(&dir.path().join("pipe"));
        fs::write(dir.path().join("file"), "x").unwrap();
        symlink("file", dir.path().join("link")).unwrap();
        let top = Folder::open(dir.path()).unwrap();
        assert!(top.read(b"pipe").is_err());
        assert!(top.read(b"link").is_err());
        assert!(top.read(b"file").is_ok());
        assert!(top.lock_file("link").is_err());
        assert!(top.lock_file("pipe").is_err());
    }

    /// The way back up gives the folder itself, whatever was open before, and no
    /// more folders are open than a process may have.
    #[test]
    fn a_reader_finds_each_folder_of_a_long_way_in_any_order() {
        let dir = tempfile::tempdir().unwrap();
        let path = |n: usize| "d/".repeat(n);
        fs::create_dir_all(dir.path().join(path(DEEPEST + 1))).unwrap();
        let mut at = Reader::new(Arc::new(Folder::open(dir.path()).unwrap()));
        let all = [
            DEEPEST, 0, 40, 33, 32, 31, 17, 16, 15, 1, 2, 48, 100, 99, DEEPEST,
        ];
        for n in all {
            use std::os::unix::fs::MetadataExt;
            let is = fs::metadata(dir.path().join(path(n))).unwrap().ino();
            let look = at.folder(path(n).as_bytes()).unwrap().look_here().unwrap();
            assert_eq!(look.stamp.file.1, is, "{n}");
            assert!(at.open.len() <= DEEPEST / RUNG + 1, "{}", at.open.len());
        }
        assert!(at.folder(path(DEEPEST + 1).as_bytes()).is_err());
        assert!(at.folder(b"d/none/").is_err());
        assert!(at.folder(b"d/").is_ok(), "an error leaves it usable");
    }

    #[test]
    fn paths_that_would_make_a_repository_are_known_by_all_its_parts() {
        let is = |paths: &[&str], folds| {
            let all: Vec<Rel> = paths.iter().map(|p| p.as_bytes().to_vec()).collect();
            would_be_repository(all.iter(), folds).map(|p| String::from_utf8(p).unwrap())
        };
        let whole = ["a/HEAD", "a/objects/x", "a/refs/y/z"];
        assert_eq!(is(&whole, false), Some("a/".into()));
        assert_eq!(is(&["refs/", "objects/", "HEAD"], false), Some("".into()));
        assert_eq!(
            is(&["a/b/HEAD", "a/b/commondir"], false),
            Some("a/b/".into())
        );
        assert_eq!(is(&["HEAD/x", "commondir"], false), Some("".into()));
        let odd = ["a/head", "a/Objects/x", "a/REFS/x"];
        assert_eq!((is(&odd, false), is(&odd, true)), (None, Some("a/".into())));
        for none in [
            &whole[..2],
            &["a/HEAD", "b/objects/x", "a/refs/x"],
            &["a/HEAD", "a/objects", "a/refs"],
            &["a/HEAD", "a/commondir/x"],
        ] {
            assert_eq!(is(none, true), None, "{none:?}");
        }
    }

    /// What `put` and `remove` have looked at is not what is there any more.
    #[test]
    fn what_was_saved_since_the_look_stays_and_no_draft_is_left() {
        let dir = tempfile::tempdir().unwrap();
        let at = |n: &str| dir.path().join(n);
        let top = Folder::open(dir.path()).unwrap();
        fs::write(at("f"), "old").unwrap();
        let seen = top.look(b"f").unwrap().stamp;
        fs::remove_file(at("f")).unwrap();
        fs::write(at("f"), "new").unwrap();
        assert_eq!(top.remove(b"f", &seen).unwrap(), Moved::Changed);
        for seen in [None, Some(&seen)] {
            let (draft, _) = top.draft().unwrap();
            assert_eq!(draft.put(b"f", seen).unwrap(), Moved::Changed);
        }
        // A folder or a pipe there is no file either.
        fs::create_dir(at("d")).unwrap();
        pipe(&at("p"));
        for name in [b"d", b"p"] {
            let (draft, _) = top.draft().unwrap();
            assert_eq!(draft.put(name, None).unwrap(), Moved::Changed);
        }
        assert_eq!(fs::read_to_string(at("f")).unwrap(), "new");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
    }

    #[test]
    fn a_link_made_in_a_new_folders_place_is_not_entered() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let top = Folder::open(dir.path()).unwrap();
        symlink(outside.path(), dir.path().join("d")).unwrap();
        assert!(top.make(b"d").is_err());
        assert!(top.enter(b"d").is_err());
        assert!(top.remove_folder(b"d").is_err());
        std::fs::write(outside.path().join("x"), "x").unwrap();
        // An error or not: the link's target is not looked at.
        let _ = top.clear("d/x");
        assert!(outside.path().join("x").exists());
        assert!(dir.path().join("d").is_symlink());
    }
}
