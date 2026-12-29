//! Listing the work tree: which files the project does not ignore, and what
//! stands beside them that a copy must not hold.
//!
//! keel goes through the folders itself, each held open and reached without
//! following a link, and nothing it opens can block. git has no part in it: a
//! project can be made so that git, looking for repositories in it, waits for
//! good or gives up.

use crate::GitCheckpoints;
use crate::error::Error;
use crate::files::{Rel, is_absent, is_too_deep};
use crate::folder::{Folder, Kind, Reader, is_git_name, is_repository_name};
use crate::project::own_folder;
use crate::repo::blocking;
use crate::rules::{Rules, above, text_in};
use rustix::io::Errno;
use std::collections::BTreeSet;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// A path longer than this is not followed further down.
const LONGEST: usize = 16 * 1024;
/// How much a copy may name as left out, in entries and in bytes of their
/// paths: every checkpoint's note has all of it.
const MOST_NAMED: usize = 10_000;
const LONGEST_NAMED: usize = 1024 * 1024;
/// How long listing the work tree may take.
pub(crate) const WALK_LIMIT: Duration = Duration::from_secs(60);

/// What stands in the work tree. Names are the disk's own bytes.
#[derive(Debug, Default)]
pub(crate) struct Listing {
    /// Files and links a copy may hold.
    pub files: BTreeSet<Rel>,
    /// Folders no copy holds, which were not gone through: repositories inside
    /// the work tree, and folders that, or whose rules, cannot be read.
    pub apart: BTreeSet<Rel>,
    /// Pipes and other special files that no rule ignores.
    pub unseen: BTreeSet<Rel>,
    /// What the project ignores: files, and with a slash the folders that are
    /// ignored as a whole.
    pub ignored: BTreeSet<Rel>,
}

/// Why there is no listing.
#[derive(Debug)]
pub(crate) enum Walked {
    Done(Listing),
    TooMany,
    /// Too much that a copy could only name as left out.
    TooOdd,
    TooSlow,
    /// The project's rules cannot be read.
    Closed,
    /// The machine failed, and not the folder: another time it may not.
    Failed(io::Error),
}

/// Tells work off the async threads to end when nobody waits for it any more.
struct Stop(Arc<AtomicBool>);

impl Drop for Stop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

struct Time {
    stop: Arc<AtomicBool>,
    until: Instant,
}

impl Time {
    fn is_over(&self) -> bool {
        self.stop.load(Ordering::Relaxed) || Instant::now() >= self.until
    }
}

/// A folder still to go through.
struct Next {
    rel: Rel,
    /// The way to it from the project's top, as the rules are asked about it.
    seen: Rel,
    /// Those of the folders above it.
    rules: Rules,
}

struct Walk {
    root: PathBuf,
    reader: Reader,
    /// keel's state. Copying it would copy the copies, and a rewind would take
    /// the session's own log back.
    own: Option<(u64, u64)>,
    limit: Option<usize>,
    time: Time,
    /// The bytes of what is named as left out.
    named: usize,
    listing: Listing,
    todo: Vec<Next>,
}

/// What became of one folder.
enum Gone {
    Through,
    /// Not gone through, and to be named.
    Apart,
    /// Nothing to say of it: it is no more, or keel's own.
    Past,
    /// The whole walk ends.
    End(Walked),
}

impl Gone {
    /// What an error on opening or reading a folder says of it. Only that it
    /// may not be read, or is a link by now, or what keel itself found wrong
    /// with it sets it apart. Too many open files, or a volume that does not
    /// answer, is no word about the folder: the copy would lack it although
    /// nothing is wrong with it.
    fn by(e: io::Error) -> Self {
        let is_link = e.raw_os_error() == Some(Errno::LOOP.raw_os_error());
        let is_shut = e.kind() == io::ErrorKind::PermissionDenied;
        if is_absent(e.kind()) {
            Gone::Past
        } else if is_shut || is_link || e.raw_os_error().is_none() {
            Gone::Apart
        } else {
            Gone::End(Walked::Failed(e))
        }
    }
}

impl Walk {
    fn run(mut self, folds: bool) -> Walked {
        let Ok((rules, seen)) = above(&self.root, folds) else {
            return Walked::Closed;
        };
        self.todo.push(Next {
            rel: Rel::new(),
            seen,
            rules,
        });
        while let Some(next) = self.todo.pop() {
            match self.folder(&next) {
                Gone::Through | Gone::Past => {}
                Gone::Apart if next.rel.is_empty() => return Walked::Closed,
                Gone::Apart => self.name(next.rel, true),
                Gone::End(why) => return why,
            }
            if self.listing.apart.len() + self.listing.unseen.len() > MOST_NAMED
                || self.named > LONGEST_NAMED
            {
                return Walked::TooOdd;
            }
        }
        Walked::Done(self.listing)
    }

    fn name(&mut self, rel: Rel, is_folder: bool) {
        self.named += rel.len();
        if is_folder {
            self.listing.apart.insert(rel);
        } else {
            self.listing.unseen.insert(rel);
        }
    }

    /// Go through one folder. What is in it counts only once all its names were
    /// read: one that holds a `.git` is a repository's, whatever that is, and
    /// has nothing in the listing but itself.
    fn folder(&mut self, next: &Next) -> Gone {
        if self.time.is_over() {
            return Gone::End(Walked::TooSlow);
        }
        let is_root = next.rel.is_empty();
        if next.rel.len() > LONGEST || is_too_deep(&next.rel) {
            return Gone::Apart;
        }
        let at = match self.reader.folder(&next.rel) {
            Ok(at) => at,
            Err(e) => return Gone::by(e),
        };
        if self.own.is_some() && at.look_here().ok().map(|l| l.stamp.file) == self.own {
            return Gone::Past;
        }
        // Whether it is a repository is seen by a look at it and in no other
        // way: a `.git` file elsewhere that names it may say anything.
        // By this name the volume may know an entry that has another.
        let git = at.look(b".git").ok().map(|l| l.stamp.file);
        if !is_root && (git.is_some() || at.is_repository()) {
            return Gone::Apart;
        }
        let text = match text_in(at) {
            Ok(text) => text,
            Err(e) => return Gone::by(e),
        };
        let Ok(rules) = next.rules.with(&text, &next.seen) else {
            return Gone::Apart;
        };
        let entries = match at.entries() {
            Ok(entries) => entries,
            Err(e) => return Gone::by(e),
        };
        let mut found = Vec::new();
        let mut files = 0;
        let mut has_git = false;
        for (n, entry) in entries.enumerate() {
            if n % 256 == 255 && self.time.is_over() {
                return Gone::End(Walked::TooSlow);
            }
            let (name, kind) = match entry {
                Ok(entry) => entry,
                Err(e) => return Gone::by(e),
            };
            if is_git_name(&name) {
                if !is_root {
                    return Gone::Apart;
                }
                has_git = true;
                continue;
            }
            let kind = match kind {
                Some(kind) => kind,
                None => match at.look(&name) {
                    Ok(look) => look.kind,
                    Err(e) if is_absent(e.kind()) => continue,
                    Err(_) => Kind::Other,
                },
            };
            let mut seen = [next.seen.as_slice(), &rules.seen(&name)].concat();
            let is_folder = kind == Kind::Folder;
            let is_ignored = rules.ignore(&seen, is_folder);
            if is_folder {
                seen.push(b'/');
            }
            files += usize::from(!is_ignored && matches!(kind, Kind::File | Kind::Link));
            if self
                .limit
                .is_some_and(|max| self.listing.files.len() + files > max)
            {
                return Gone::End(Walked::TooMany);
            }
            found.push((name, seen, kind, is_ignored));
        }
        if let Some(git) = git.filter(|_| !has_git) {
            // It is there by a name that the volume takes for this one.
            found.retain(|(name, ..)| at.look(name).ok().map(|l| l.stamp.file) != Some(git));
        }
        for (name, seen, kind, is_ignored) in found {
            let mut rel = [next.rel.as_slice(), &name].concat();
            if kind == Kind::Folder {
                rel.push(b'/');
            }
            match kind {
                _ if is_ignored => {
                    self.listing.ignored.insert(rel);
                }
                Kind::File | Kind::Link => {
                    self.listing.files.insert(rel);
                }
                Kind::Other => self.name(rel, false),
                Kind::Folder if is_repository_name(&name) => self.name(rel, true),
                Kind::Folder => self.todo.push(Next {
                    rel,
                    seen,
                    rules: rules.clone(),
                }),
            }
        }
        Gone::Through
    }
}

impl GitCheckpoints {
    /// List the work tree; at most `limit` files of it. Needs the lock.
    ///
    /// Without a limit, a project whose own ignore rules cannot be read is not
    /// an error, nor is one with too much that no copy can hold: all in it is
    /// then unseen, so that a rewind still can put back what the checkpoint
    /// holds.
    pub(crate) async fn walk(&self, limit: Option<usize>) -> Result<Walked, Error> {
        let stop = Arc::new(AtomicBool::new(false));
        // Dropped with this call, when its time is over or nobody waits.
        let _stop = Stop(stop.clone());
        let (root, state) = (self.real_root.clone(), self.state_dir.clone());
        let (reader, folds) = (self.reader()?, self.folds_case);
        let until = Instant::now() + self.walk_limit;
        let work = blocking(move || {
            let walk = Walk {
                own: own_folder(&root, &state),
                root,
                reader,
                limit,
                time: Time { stop, until },
                named: 0,
                listing: Listing::default(),
                todo: Vec::new(),
            };
            Ok(walk.run(folds))
        });
        // One open that takes for ever, as on a network's volume, is not
        // waited for either.
        let walked = match tokio::time::timeout(self.walk_limit, work).await {
            Ok(walked) => walked?,
            Err(_) => Walked::TooSlow,
        };
        match walked {
            Walked::Closed | Walked::TooOdd if limit.is_none() => {
                self.unseen().await.map(Walked::Done)
            }
            other => Ok(other),
        }
    }

    /// The listing of a work tree that cannot be gone through.
    pub(crate) async fn unseen(&self) -> Result<Listing, Error> {
        let top = self.top()?;
        blocking(move || all_unseen(&top)).await
    }
}

/// A listing for a project whose rules cannot be read. What a folder holds is
/// not told: nobody could say what of it should have been ignored.
fn all_unseen(top: &Folder) -> Result<Listing, Error> {
    let mut listing = Listing::default();
    for (mut name, kind) in top.names()? {
        if is_git_name(&name) {
            continue;
        }
        if kind == Some(Kind::Folder) {
            name.push(b'/');
            listing.apart.insert(name);
        } else {
            listing.unseen.insert(name);
        }
    }
    Ok(listing)
}

#[cfg(test)]
#[path = "walk_tests.rs"]
mod tests;
