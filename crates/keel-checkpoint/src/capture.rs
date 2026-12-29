//! The work tree as it stands, as a git tree in keel's repository.
//!
//! An ordinary copy depends on the files alone, never on what earlier ones
//! held: a file the project ignores today is not in today's copy even if an
//! older one has it. The copy taken before a rewind also holds each file the
//! rewind may overwrite, and nothing the target of the rewind says was ignored.

use crate::GitCheckpoints;
use crate::error::Error;
use crate::files::{Rel, Stamp, cover, folders};
use crate::folder::{Folder, Kind, Look, Reader, Spot, is_repository_name, only_folders, split};
use crate::repo::{INDEX, Note, blocking};
use crate::rules::Closed;
use crate::store::Stored;
use crate::walk::{Listing, WALK_LIMIT, Walked};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::time::{Duration, SystemTime};

/// What a rewind or a comparison is about to go back to.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Target<'a> {
    /// Every file that checkpoint holds.
    pub held: &'a BTreeSet<Rel>,
    /// What was there and is not in it, such as an ignored file.
    pub was_there: &'a BTreeSet<Rel>,
}

/// Why a work tree is not copied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Limit {
    Files(usize),
    Megabytes(u64),
    /// What a copy can only name.
    LeftOut,
    /// Not a property of the folder: a busy machine is enough.
    Time,
}

/// How long nobody looks again after a look that cost much.
pub(crate) const AGAIN: Duration = Duration::from_secs(600);

impl Limit {
    /// How long to wait before the folder is looked at again. A listing that
    /// ends at a limit costs no more than one that does not. A take comes to
    /// the others only after a minute, or once every file was looked at.
    pub fn pause(self) -> Duration {
        match self {
            Limit::Files(_) | Limit::LeftOut => Duration::ZERO,
            Limit::Megabytes(_) | Limit::Time => AGAIN,
        }
    }
}

impl std::fmt::Display for Limit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Limit::Files(n) => write!(f, "it has more than {n} files (checkpoints.max_files)"),
            Limit::Megabytes(n) => {
                write!(
                    f,
                    "its files come to more than {n} MB (checkpoints.max_total_mb)"
                )
            }
            Limit::LeftOut => write!(
                f,
                "it has too many repositories, unreadable folders and special files, which no copy can hold"
            ),
            Limit::Time => write!(
                f,
                "listing its files took more than {} seconds",
                WALK_LIMIT.as_secs()
            ),
        }
    }
}

#[derive(Debug)]
pub(crate) enum Captured {
    Done(State),
    Past(Limit),
}

/// The work tree as it stands: its git tree, and what that does not say.
#[derive(Clone, Debug)]
pub(crate) struct State {
    pub tree: String,
    /// Each file the tree holds, as it was just before it was read.
    pub held: BTreeMap<Rel, Stamp>,
    pub note: Note,
    /// What the project ignores.
    pub ignored: BTreeSet<Rel>,
    /// The listing took too long: what is there beside the target's files was
    /// not looked through.
    pub blind: bool,
}

/// How much one copy may hold.
#[derive(Clone, Copy, Debug)]
struct Limits {
    files: usize,
    file_bytes: u64,
    total_mb: u64,
}

/// The files of the work tree, sorted into what a copy holds and what it only
/// notes as being there.
#[derive(Debug, Default)]
struct Sorted {
    held: BTreeMap<Rel, Stamp>,
    left_out: BTreeSet<Rel>,
    /// The permissions of the held files and of their folders.
    modes: BTreeMap<Rel, u32>,
    links: BTreeSet<Rel>,
    /// Empty folders where the target of a rewind has a file.
    folders: BTreeSet<Rel>,
    /// Where the target has a file and none stands.
    free: BTreeSet<Rel>,
    /// Where the target has a file and the way there is not one of folders.
    blocked: Vec<Rel>,
    bytes: u64,
}

impl Sorted {
    /// Hold a file, unless that would pass a limit, which is then the answer.
    fn hold(&mut self, rel: &Rel, look: &Look, limits: Limits) -> Option<Limit> {
        let bytes = self.bytes.saturating_add(look.stamp.len);
        if self.held.len() >= limits.files {
            return Some(Limit::Files(limits.files));
        }
        if bytes > limits.total_mb.saturating_mul(1024 * 1024) {
            return Some(Limit::Megabytes(limits.total_mb));
        }
        self.bytes = bytes;
        self.set(rel, look);
        None
    }

    fn set(&mut self, rel: &Rel, look: &Look) {
        self.held.insert(rel.clone(), look.stamp);
        if look.kind == Kind::Link {
            self.links.insert(rel.clone());
            self.modes.remove(rel);
        } else {
            self.links.remove(rel);
            self.modes.insert(rel.clone(), look.mode);
        }
    }

    fn drop_file(&mut self, rel: &Rel) {
        self.held.remove(rel);
        self.links.remove(rel);
        self.modes.remove(rel);
    }

    /// No file stands below a file or a link, so a blocked place below one that
    /// is held is free: a rewind takes that away and puts a file there, and the
    /// undo must know to take it back. To be asked once it is known what the
    /// copy holds; what it does not hold a rewind leaves, and the place blocked.
    fn free_what_is_below_a_file(&mut self) {
        let mut blocked = std::mem::take(&mut self.blocked);
        blocked.retain(|rel| {
            folders(rel).any(|f| {
                f.split_last()
                    .is_some_and(|(_, f)| self.held.contains_key(f))
            })
        });
        self.free.extend(blocked);
    }

    /// git's own mode for a held file.
    fn git_mode(&self, rel: &Rel) -> &'static str {
        if self.links.contains(rel) {
            "120000"
        } else if self.modes.get(rel).is_some_and(|m| m & 0o100 != 0) {
            "100755"
        } else {
            "100644"
        }
    }
}

/// Names that git takes into no tree, whatever they hold.
fn git_refuses(rel: &[u8], look: &Look) -> bool {
    let (_, name) = split(rel);
    rel.split(|b| *b == b'/')
        .any(|n| n.eq_ignore_ascii_case(b".git"))
        || look.kind == Kind::Link && name.eq_ignore_ascii_case(b".gitmodules")
}

impl GitCheckpoints {
    /// Copy the work tree's files into the repository. Needs the lock.
    ///
    /// Without a `target`, a work tree past the limits is not copied. With one,
    /// the copy holds that one's files first, whatever the ignore rules and the
    /// size of one file say, then as many others as the limits allow, and notes
    /// the rest as left out. A listing that takes too long does not stop it
    /// either: whatever holds it up, the target's files can be put back.
    pub(crate) async fn capture(&self, target: Option<Target<'_>>) -> Result<Captured, Error> {
        let limit = target.is_none().then_some(self.config.max_files);
        let mut blind = false;
        let listing = match self.walk(limit).await? {
            Walked::Done(listing) => listing,
            Walked::TooMany => return Ok(Captured::Past(Limit::Files(self.config.max_files))),
            Walked::TooOdd => return Ok(Captured::Past(Limit::LeftOut)),
            Walked::Closed => return Err(Closed.into()),
            Walked::TooSlow if target.is_none() => return Ok(Captured::Past(Limit::Time)),
            Walked::Failed(e) if target.is_none() => return Err(e.into()),
            why @ (Walked::TooSlow | Walked::Failed(_)) => {
                tracing::warn!(
                    ?why,
                    "no listing of the files; going by the checkpoint's own"
                );
                blind = true;
                self.unseen().await?
            }
        };
        let mut staged = self.stage(&listing, target).await;
        if let Err(Error::Git(said)) = &staged {
            // What was remembered may be of objects that a crash lost.
            tracing::debug!(error = %said, "reading all files afresh");
            self.forget_known()?;
            staged = self.stage(&listing, target).await;
        }
        let (tree, mut sorted) = match staged? {
            Ok(staged) => staged,
            Err(limit) => return Ok(Captured::Past(limit)),
        };
        sorted.left_out.extend(listing.apart);
        sorted.left_out.extend(listing.unseen);
        Ok(Captured::Done(State {
            tree,
            note: Note::new(
                &sorted.left_out,
                &sorted.folders,
                &sorted.free,
                sorted.modes,
            ),
            held: sorted.held,
            ignored: listing.ignored,
            blind,
        }))
    }

    async fn stage(
        &self,
        listing: &Listing,
        target: Option<Target<'_>>,
    ) -> Result<Result<(String, Sorted), Limit>, Error> {
        let limits = Limits {
            files: self.config.max_files,
            file_bytes: self.config.max_file_mb.saturating_mul(1024 * 1024),
            total_mb: self.config.max_total_mb,
        };
        let began = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs().cast_signed());
        let (this, reader, listed) = (self.clone(), self.reader()?, listing.files.clone());
        let target = target.map(|t| (t.held.clone(), t.was_there.clone()));
        let sorted = blocking(move || {
            let target = target
                .as_ref()
                .map(|(held, was_there)| Target { held, was_there });
            let sorted = sort(reader, &listed, target, limits);
            Ok(sorted.map(|s| (s, this.known())))
        })
        .await?;
        let (mut sorted, known) = match sorted {
            Ok(sorted) => sorted,
            Err(limit) => return Ok(Err(limit)),
        };

        let mut objects: BTreeMap<Rel, String> = BTreeMap::new();
        let mut unread = Vec::new();
        for (rel, stamp) in &sorted.held {
            match known.get(rel) {
                Some((then, object)) if then == stamp => {
                    objects.insert(rel.clone(), object.clone());
                }
                _ => unread.push((rel.clone(), stamp.len)),
            }
        }
        for (rel, stored) in self.store(unread, limits.file_bytes).await? {
            match stored {
                Stored::As(look, object) => {
                    sorted.set(&rel, &look);
                    objects.insert(rel, object);
                }
                Stored::Gone => sorted.drop_file(&rel),
                Stored::Refused => {
                    sorted.drop_file(&rel);
                    sorted.left_out.insert(rel);
                }
            }
        }

        let mut entries = Vec::new();
        for (rel, object) in &objects {
            let head = format!("{} {object}\t", sorted.git_mode(rel));
            entries.extend_from_slice(head.as_bytes());
            entries.extend_from_slice(rel);
            entries.push(0);
        }
        for old in [INDEX.to_string(), format!("{INDEX}.lock")] {
            self.clear_own(&old)?;
        }
        if !entries.is_empty() {
            let args = ["update-index", "--add", "--replace", "-z", "--index-info"];
            self.git(&args, entries).await?;
            // A file and a folder of one name, listed one after the other
            // while they traded places, cannot both be in a tree.
            let said = self
                .git(&["ls-files", "-z", "--cached"], Vec::new())
                .await?;
            let took: HashSet<&[u8]> = said.parts().collect();
            objects.retain(|rel, _| {
                let is_in = took.contains(rel.as_slice());
                if !is_in {
                    sorted.drop_file(rel);
                    sorted.left_out.insert(rel.clone());
                }
                is_in
            });
        }
        let tree = self.git(&["write-tree"], Vec::new()).await?.line();
        self.clear_own(INDEX)?;
        let files = objects
            .iter()
            .filter_map(|(rel, object)| Some((rel, sorted.held.get(rel)?, object)));
        self.remember(files, began)?;
        sorted.free_what_is_below_a_file();
        Ok(Ok((tree, sorted)))
    }
}

/// The names in each folder that was asked about.
type Names = HashMap<Rel, HashSet<Rel>>;

/// Whether `rel` is only another way to write the name of a listed file, as
/// where names do not differ by case. Held under both names, the file would be
/// lost when one of them is removed. `names` keeps what each folder holds, so
/// that none is read twice.
fn is_other_name(reader: &mut Reader, names: &mut Names, rel: &[u8]) -> bool {
    let as_written = folders(rel).chain([rel]).all(|path| {
        let (folder, name) = split(path);
        if !names.contains_key(folder) {
            let all = reader.folder(folder).and_then(Folder::names);
            let all = all.unwrap_or_default().into_iter().map(|(n, _)| n);
            names.insert(folder.to_vec(), all.collect());
        }
        names.get(folder).is_some_and(|all| all.contains(name))
    });
    !as_written
}

/// Sort the listed files. One is left out when it is too large. Past the
/// limits the answer is an error, or with a target the rest is left out.
fn sort(
    mut reader: Reader,
    listed: &BTreeSet<Rel>,
    target: Option<Target<'_>>,
    limits: Limits,
) -> Result<Sorted, Limit> {
    let mut out = Sorted::default();
    let none = BTreeSet::new();
    let (held, was_there) = target.map_or((&none, &none), |t| (t.held, t.was_there));
    let mut repositories: HashMap<Rel, bool> = HashMap::new();
    let mut numbers: Option<HashSet<(u64, u64)>> = None;
    let mut names = Names::new();
    for rel in held {
        // Never a repository's own files, though a folder that once was not
        // one may have become it.
        let in_repository = folders(rel).any(|f| {
            *repositories.entry(f.to_vec()).or_insert_with(|| {
                is_repository_name(split(f).1) || reader.folder(f).is_ok_and(Folder::is_repository)
            })
        });
        if in_repository {
            continue;
        }
        match reader.spot(rel) {
            Spot::File(look) => {
                if !listed.contains(rel) && is_other_name(&mut reader, &mut names, rel) {
                    let numbers = numbers.get_or_insert_with(|| {
                        let of = |p: &Rel| Some(reader.look(p).ok()?.stamp.file);
                        listed.iter().filter_map(of).collect()
                    });
                    if numbers.contains(&look.stamp.file) {
                        continue;
                    }
                }
                if git_refuses(rel, &look) || out.hold(rel, &look, limits).is_some() {
                    out.left_out.insert(rel.clone());
                }
            }
            Spot::Folder => {
                let folder = [rel.as_slice(), b"/"].concat();
                let at = reader.folder(&folder);
                if let Some(empty) = at.ok().and_then(|at| only_folders(at, &folder)) {
                    out.folders.extend(empty);
                    out.free.insert(rel.clone());
                }
            }
            Spot::Free => {
                out.free.insert(rel.clone());
            }
            Spot::Blocked => out.blocked.push(rel.clone()),
        }
    }
    for rel in listed {
        if held.contains(rel) {
            continue;
        }
        let look = match reader.spot(rel) {
            Spot::File(look) => look,
            Spot::Free | Spot::Folder => continue,
            Spot::Blocked => {
                out.left_out.insert(rel.clone());
                continue;
            }
        };
        if look.stamp.len > limits.file_bytes
            || git_refuses(rel, &look)
            || cover(was_there, rel).is_some()
        {
            out.left_out.insert(rel.clone());
        } else if let Some(limit) = out.hold(rel, &look, limits) {
            if target.is_none() {
                return Err(limit);
            }
            out.left_out.insert(rel.clone());
        }
    }
    let within: BTreeSet<Rel> = out
        .held
        .keys()
        .chain(&out.folders)
        .flat_map(|rel| folders(rel).map(<[u8]>::to_vec))
        .chain(out.folders.iter().cloned())
        .collect();
    for folder in within {
        if let Ok(look) = reader.folder(&folder).and_then(Folder::look_here) {
            out.modes.insert(folder, look.mode);
        }
    }
    Ok(out)
}
