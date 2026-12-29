//! Changing the work tree. Every change is made within a folder held open,
//! reached without following a link, and every file is looked at once more in
//! the step that replaces or removes it: one that is not as the copy has it
//! stays.

use crate::files::{Rel, Stamp, folders};
use crate::folder::{Folder, Kind, Moved, Spot, may_be_made, only_folders, parts, split};
use crate::repo::Note;
use crate::store::{Blob, Blobs};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{self, ErrorKind, Read};
use std::sync::Arc;

/// What is to stand at a path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Make {
    File,
    Program,
    Link,
}

/// What to do to the work tree.
#[derive(Debug)]
pub(crate) struct Plan {
    pub root: Arc<Folder>,
    /// The files as the copy just before has them.
    pub held: BTreeMap<Rel, Stamp>,
    pub remove: Vec<Rel>,
    /// Each with the name of the object that has what it is to hold.
    pub write: Vec<(Rel, Make, String)>,
    /// The permissions of the state gone back to, and its empty folders.
    pub note: Note,
}

#[derive(Debug, Default)]
pub(crate) struct Done {
    pub restored: Vec<Rel>,
    pub removed: Vec<Rel>,
    pub skipped: BTreeSet<Rel>,
}

/// A folder that was made, and its number, by which it is known again.
type Made = (Rel, (u64, u64));

/// Files that have more than one name in the work tree. Taking one name away
/// moves the file's change time, by which its other names would then seem to be
/// changed by someone else.
#[derive(Debug, Default)]
struct Twins {
    /// The names not dealt with yet, by the file's number.
    names: HashMap<(u64, u64), BTreeSet<Rel>>,
    /// Such a file as the copy has it, and as it was left here since.
    left: HashMap<(u64, u64), (Stamp, Stamp)>,
}

impl Twins {
    fn of(held: &BTreeMap<Rel, Stamp>) -> Self {
        let mut names: HashMap<_, BTreeSet<Rel>> = HashMap::new();
        for (rel, stamp) in held {
            names.entry(stamp.file).or_default().insert(rel.clone());
        }
        names.retain(|_, all| all.len() > 1);
        Self {
            names,
            left: HashMap::new(),
        }
    }

    /// The file as it should be found now, when the copy has it as `held`.
    fn now(&self, held: &Stamp) -> Stamp {
        match self.left.get(&held.file) {
            Some((copy, now)) if copy == held => *now,
            _ => *held,
        }
    }

    /// The name `rel` was just taken from the file `held`. See by another name
    /// how that left it; one that does not hold the same any more is not ours.
    fn took(&mut self, top: &Folder, rel: &Rel, held: &Stamp) {
        let Some(names) = self.names.get_mut(&held.file) else {
            return;
        };
        names.remove(rel);
        let look = |rel: &Rel| {
            let (folder, name) = split(rel);
            let now = top.reach(folder).and_then(|at| at.look(name)).ok()?.stamp;
            now.is_same_but_moved(held).then_some(now)
        };
        match names.iter().find_map(look) {
            Some(now) => self.left.insert(held.file, (*held, now)),
            None => self.left.remove(&held.file),
        };
    }
}

impl Plan {
    /// Do it. `blobs` gives what each file to write holds, in their order.
    pub fn carry_out(self, mut blobs: Blobs<impl Read>) -> Done {
        let mut done = Done::default();
        let mut twins = Twins::of(&self.held);
        for rel in &self.remove {
            if self.remove_one(rel, &mut twins) {
                done.removed.push(rel.clone());
            } else {
                done.skipped.insert(rel.clone());
            }
        }
        let mut made = Vec::new();
        for (rel, make, object) in &self.write {
            let before = made.len();
            let wrote = blobs
                .next(object)
                .and_then(|blob| self.write_one(rel, *make, blob, &mut made, &mut twins));
            if matches!(wrote, Ok(true)) {
                done.restored.push(rel.clone());
                continue;
            }
            if let Err(e) = wrote {
                tracing::warn!(error = %e, "a file could not be put back");
            }
            done.skipped.insert(rel.clone());
            // The folders made for it alone are empty.
            for (folder, _) in made.drain(before..).rev() {
                let _ = self.remove_empty(&folder);
            }
        }
        for folder in self.note.folders() {
            if let Err(e) = self.make_folders(&folder, &mut made) {
                tracing::warn!(error = %e, "an empty folder could not be put back");
                done.skipped.insert(folder);
            }
        }
        // Last, and inside out: a folder may allow nothing to be written.
        for (folder, number) in made.iter().rev() {
            if let Err(e) = self.set_mode(folder, *number) {
                tracing::warn!(error = %e, "a folder put back has other permissions than before");
            }
        }
        done
    }

    /// Remove a file, and every folder that leaves empty.
    fn remove_one(&self, rel: &Rel, twins: &mut Twins) -> bool {
        if parts(rel).is_err() {
            return false;
        }
        let (folder, name) = split(rel);
        let gone = match self.root.reach_to_change(folder) {
            Ok(at) => match (at.spot(name), self.held.get(rel)) {
                (Spot::Free, _) => return true,
                (Spot::File(_), Some(held)) => {
                    let gone = at.remove(name, &twins.now(held));
                    if matches!(gone, Ok(Moved::Done)) {
                        twins.took(&self.root, rel, held);
                    }
                    gone
                }
                _ => return false,
            },
            Err(e) => return e.kind() == ErrorKind::NotFound,
        };
        match gone {
            Ok(Moved::Done) => {}
            Ok(Moved::Changed) => return false,
            Err(e) => {
                tracing::warn!(error = %e, "a file could not be removed");
                return false;
            }
        }
        let mut all: Vec<&[u8]> = folders(rel).collect();
        while let Some(folder) = all.pop()
            && self.remove_empty(folder).is_ok()
        {}
        true
    }

    fn remove_empty(&self, folder: &[u8]) -> io::Result<()> {
        let (parent, name) = split(folder);
        self.root.reach_to_change(parent)?.remove_folder(name)
    }

    /// Open the folder `rel`, making what is not there of it.
    fn make_folders(&self, rel: &[u8], made: &mut Vec<Made>) -> io::Result<Folder> {
        // Each is entered by itself below, where a `..` would lead out.
        parts(rel)?;
        let mut at = self.root.enter(b".")?;
        for folder in folders(rel).chain((!rel.is_empty()).then_some(rel)) {
            let (_, name) = split(folder);
            at = match at.enter(name) {
                Ok(_) => at.enter_to_change(name)?,
                Err(e) if e.kind() == ErrorKind::NotFound => {
                    let next = at.make_in_project(name)?;
                    made.push((folder.to_vec(), next.look_here()?.stamp.file));
                    next
                }
                Err(e) => return Err(e),
            };
        }
        Ok(at)
    }

    fn set_mode(&self, folder: &[u8], number: (u64, u64)) -> io::Result<()> {
        let at = self.root.reach(folder)?;
        if at.look_here()?.stamp.file != number {
            return Err(io::Error::other("another folder has taken its place"));
        }
        at.set_mode(self.note.mode(folder, false) & 0o777)
    }

    fn write_one(
        &self,
        rel: &Rel,
        make: Make,
        blob: Blob<'_, impl Read>,
        made: &mut Vec<Made>,
        twins: &mut Twins,
    ) -> io::Result<bool> {
        if !may_be_made(rel) {
            return Err(io::Error::other("no path for a file of the project"));
        }
        let (folder, name) = split(rel);
        let at = self.make_folders(folder, made)?;
        let held = match at.spot(name) {
            Spot::Free => None,
            Spot::File(_) => match self.held.get(rel) {
                Some(held) => Some(held),
                None => return Ok(false),
            },
            Spot::Folder => {
                // Only as far as the copy could note them.
                let is_empty = |f| only_folders(&f, &[rel, &b"/"[..]].concat()).is_some();
                if !at.enter(name).is_ok_and(is_empty) {
                    return Ok(false);
                }
                remove_folders(&at, name)?;
                None
            }
            Spot::Blocked => return Ok(false),
        };
        let draft = if make == Make::Link {
            let mut target = Vec::new();
            blob.write_to(&mut target)?;
            at.draft_link(&target)?
        } else {
            let (draft, mut file) = at.draft()?;
            blob.write_to(&mut file)?;
            // Before it has its name: a private file is never readable to
            // others, not even for a moment.
            let mode = self.note.mode(rel, make == Make::Program) & 0o777;
            file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(mode))?;
            draft
        };
        let seen = held.map(|held| twins.now(held));
        let was_one = at.is_bare();
        let is_put = draft.put(name, seen.as_ref())? == Moved::Done;
        // By a look, for the volume may take one name for another, and what the
        // file needs to make a repository may be there already.
        if is_put && held.is_none() && (at.as_git(name).is_some() || !was_one && at.is_bare()) {
            at.remove(name, &at.look(name)?.stamp)?;
            return Err(io::Error::other("with it the folder would be a repository"));
        }
        if let Some(held) = held.filter(|_| is_put) {
            twins.took(&self.root, rel, held);
        }
        Ok(is_put)
    }
}

/// Only ever removes empty folders, whatever came into them since.
fn remove_folders(at: &Folder, name: &[u8]) -> io::Result<()> {
    let folder = at.enter(name)?;
    for (inner, kind) in folder.names()? {
        if kind == Some(Kind::Folder) {
            remove_folders(&folder, &inner)?;
        }
    }
    at.remove_folder(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::path_of;
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::path::{Path, PathBuf};

    struct Lab {
        dir: tempfile::TempDir,
        root: PathBuf,
    }

    impl Lab {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("work");
            fs::create_dir(&root).unwrap();
            fs::create_dir(dir.path().join("outside")).unwrap();
            Self { dir, root }
        }

        fn outside(&self) -> PathBuf {
            self.dir.path().join("outside")
        }

        fn plan(&self, held: &[&str], remove: &[&str], write: &[&str]) -> Plan {
            let root = Arc::new(Folder::open(&self.root).unwrap());
            let rel = |n: &&str| n.as_bytes().to_vec();
            let stamp = |n: &&str| {
                let (folder, name) = split(n.as_bytes());
                let look = root.reach(folder).unwrap().look(name).unwrap();
                (n.as_bytes().to_vec(), look.stamp)
            };
            Plan {
                held: held.iter().map(stamp).collect(),
                remove: remove.iter().map(rel).collect(),
                write: write
                    .iter()
                    .map(|n| (rel(n), Make::File, "aa".into()))
                    .collect(),
                note: Note::default(),
                root: root.clone(),
            }
        }
    }

    /// `old` for each file, as git would answer.
    fn old(plan: &Plan) -> Blobs<io::Cursor<Vec<u8>>> {
        Blobs::new(io::Cursor::new(
            b"aa blob 3\nold\n".repeat(plan.write.len()),
        ))
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut all: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        all.sort();
        all
    }

    #[test]
    fn a_file_changed_since_the_copy_is_neither_replaced_nor_removed() {
        let lab = Lab::new();
        let held = ["same", "edited", "gone", "edited-too"];
        for name in held {
            fs::write(lab.root.join(name), "before").unwrap();
        }
        let plan = lab.plan(&held, &["gone", "edited-too"], &["same", "edited", "new"]);
        // Another program saves files while the rewind is under way; one
        // keeps the length and another did not exist.
        for name in ["edited", "edited-too", "new"] {
            fs::write(lab.root.join(name), "saved!").unwrap();
        }
        let blobs = old(&plan);
        let done = plan.carry_out(blobs);
        assert_eq!(done.restored, [b"same".to_vec()]);
        assert_eq!(done.removed, [b"gone".to_vec()]);
        let left = ["edited", "edited-too", "new"];
        assert_eq!(done.skipped, left.map(|n| n.as_bytes().to_vec()).into());
        for name in left {
            assert_eq!(fs::read_to_string(lab.root.join(name)).unwrap(), "saved!");
        }
        assert_eq!(names(&lab.root), ["edited", "edited-too", "new", "same"]);
    }

    /// The link stands at the first, the middle or the last folder on the way,
    /// and each time all that is asked for is done: write, remove, make.
    #[test]
    fn a_link_at_any_depth_leads_nowhere() {
        for depth in 0..3 {
            let lab = Lab::new();
            fs::create_dir_all(lab.root.join("a/b/c")).unwrap();
            fs::write(lab.root.join("a/b/c/old"), "x").unwrap();
            let mut plan = lab.plan(
                &["a/b/c/old"],
                &["a/b/c/old"],
                &["a/b/c/new", "a/b/c/d/e/new"],
            );
            plan.note = Note::new(
                &BTreeSet::new(),
                &[b"a/b/c/empty/".to_vec()].into(),
                &BTreeSet::new(),
                BTreeMap::new(),
            );
            // The same file waits behind the link, by the same number.
            let at = lab.root.join(["a", "a/b", "a/b/c"][depth]);
            let moved = lab.outside().join("moved");
            fs::rename(&at, &moved).unwrap();
            symlink(&moved, &at).unwrap();
            let below = moved.join(["b/c", "c", ""][depth]);
            let blobs = old(&plan);
            let done = plan.carry_out(blobs);
            assert_eq!(names(&below), ["old"], "depth {depth}: {done:?}");
            assert!(done.restored.is_empty() && done.removed.is_empty());
            assert_eq!(done.skipped.len(), 4);
        }
    }

    #[test]
    fn a_pipe_or_a_file_in_a_folders_place_is_named() {
        let lab = Lab::new();
        let pipe = lab.root.join("p");
        let made = std::process::Command::new("mkfifo").arg(&pipe).status();
        assert!(made.unwrap().success());
        fs::write(lab.root.join("f"), "mine").unwrap();
        let plan = lab.plan(&[], &["p/x", "f/x"], &["p/y", "f/y", "p"]);
        let blobs = old(&plan);
        let done = plan.carry_out(blobs);
        assert!(done.restored.is_empty() && done.removed.is_empty());
        assert_eq!(done.skipped.len(), 5);
        assert_eq!(names(&lab.root), ["f", "p"]);
    }

    /// git ends in the middle, as when it is stopped for taking too long.
    #[test]
    fn a_file_whose_bytes_do_not_all_come_leaves_nothing_behind() {
        let lab = Lab::new();
        fs::write(lab.root.join("b"), "now").unwrap();
        let plan = lab.plan(&["b"], &[], &["a", "b", "new/deep/c"]);
        let done = plan.carry_out(Blobs::new(&b"aa blob 3\nold\naa blob 9\nol"[..]));
        assert_eq!(done.restored, [b"a".to_vec()]);
        assert_eq!(done.skipped.len(), 2);
        assert_eq!(fs::read_to_string(lab.root.join("b")).unwrap(), "now");
        assert_eq!(names(&lab.root), ["a", "b"]);
    }

    #[test]
    fn a_folder_made_for_a_file_that_then_cannot_be_put_there_goes_again() {
        let lab = Lab::new();
        let plan = lab.plan(&[], &[], &["x/y/bad", "x/good"]);
        let blobs = Blobs::new(&b"aa missing\naa blob 3\nold\n"[..]);
        let done = plan.carry_out(blobs);
        assert_eq!(done.restored, [b"x/good".to_vec()]);
        assert_eq!(names(&lab.root.join("x")), ["good"]);
    }

    /// Both sides of a file with three names: all are rewound, unless another
    /// program writes to the file after the first of them was.
    #[test]
    fn the_other_names_of_a_file_are_rewound_until_someone_else_writes_to_it() {
        /// Gives one answer at a time, and saves the file before the second.
        struct Slowly {
            given: usize,
            saves: Option<PathBuf>,
        }
        impl Read for Slowly {
            fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
                self.given += 1;
                if self.given == 2
                    && let Some(file) = &self.saves
                {
                    fs::write(file, "saved!")?;
                }
                let one = b"aa blob 3\nold\n";
                out[..one.len()].copy_from_slice(one);
                Ok(one.len())
            }
        }
        for saved in [false, true] {
            let lab = Lab::new();
            let all = ["a", "b", "c"];
            fs::write(lab.root.join("a"), "after!").unwrap();
            for other in ["b", "c"] {
                fs::hard_link(lab.root.join("a"), lab.root.join(other)).unwrap();
            }
            let plan = lab.plan(&all, &[], &all);
            let blobs = Blobs::new(Slowly {
                given: 0,
                saves: saved.then(|| lab.root.join("c")),
            });
            let done = plan.carry_out(blobs);
            let now = all.map(|n| fs::read_to_string(lab.root.join(n)).unwrap());
            if saved {
                assert_eq!(now, ["old", "saved!", "saved!"], "{done:?}");
                assert_eq!(done.skipped, [b"b".to_vec(), b"c".to_vec()].into());
            } else {
                assert_eq!(now, ["old", "old", "old"], "{done:?}");
            }
            assert_eq!(names(&lab.root), all);
        }
    }

    /// Empty folders make way for a file as far as the copy can note them.
    #[test]
    fn empty_folders_further_down_than_the_copy_notes_do_not_make_way() {
        for (levels, goes) in [(32, true), (33, false)] {
            let lab = Lab::new();
            let way = format!("f{}", "/e".repeat(levels));
            fs::create_dir_all(lab.root.join(&way)).unwrap();
            let plan = lab.plan(&[], &[], &["f"]);
            let blobs = old(&plan);
            let done = plan.carry_out(blobs);
            assert_eq!(done.restored.len() == 1, goes, "{levels}: {done:?}");
            assert_eq!(done.skipped.is_empty(), goes);
            assert_eq!(lab.root.join(&way).is_dir(), !goes);
        }
    }

    #[test]
    fn a_path_that_is_not_plain_changes_nothing() {
        let lab = Lab::new();
        let odd = ["../x", "a/../../x", "a//x", "./x", "a/..", "/x", ".."];
        let mut plan = lab.plan(&[], &odd, &odd);
        plan.note = Note::new(
            &BTreeSet::new(),
            &[b"../e/".to_vec(), b"a/../../e/".to_vec()].into(),
            &BTreeSet::new(),
            BTreeMap::new(),
        );
        let blobs = old(&plan);
        let done = plan.carry_out(blobs);
        assert!(done.restored.is_empty() && done.removed.is_empty());
        assert!(names(&lab.root).is_empty());
        assert_eq!(names(lab.dir.path()), ["outside", "work"]);
    }

    #[test]
    fn a_private_file_and_a_link_come_as_they_were() {
        let lab = Lab::new();
        let mut plan = lab.plan(&[], &[], &["secret", "link"]);
        plan.write[1].1 = Make::Link;
        let modes = [(b"secret".to_vec(), 0o600), (b"other".to_vec(), 0o644)];
        plan.note = Note::new(
            &BTreeSet::new(),
            &BTreeSet::new(),
            &BTreeSet::new(),
            modes.into(),
        );
        let blobs = old(&plan);
        plan.carry_out(blobs);
        let mode = fs::metadata(lab.root.join("secret")).unwrap().permissions();
        assert_eq!(mode.mode() & 0o777, 0o600);
        assert_eq!(
            fs::read_link(lab.root.join("link")).unwrap(),
            path_of(b"old")
        );
        assert_eq!(names(&lab.root), ["link", "secret"]);
    }
}
