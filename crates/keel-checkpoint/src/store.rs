//! What files hold, on its way into git and back. keel opens the files itself,
//! within folders it holds open; git only ever sees a pipe.

use crate::GitCheckpoints;
use crate::error::Error;
use crate::files::{Rel, Stamp, is_absent};
use crate::folder::{Kind, Look, Reader, split};
use crate::git::CHUNK;
use crate::repo::blocking;
use std::collections::{BTreeMap, HashMap};
use std::io::{self, BufRead, BufReader, ErrorKind, Read};
use tokio::sync::mpsc::{Receiver, Sender, channel};

/// Where git writes the names of the objects it made.
const MARKS: &str = "marks";
/// The objects of the files as last read, so that one which did not change
/// need not be read again. Only a memory: without it all are.
const KNOWN: &str = "known";
/// How many chunks may wait for the other side.
const AHEAD: usize = 4;
/// A file that changed this shortly before it was read may change once more
/// without its times showing it, where the volume counts in whole seconds.
const SETTLED: i64 = 2;

/// What came of reading one file.
#[derive(Debug)]
enum Sending {
    /// It is in the stream, as it was when this was seen.
    Sent(Look),
    Gone,
    /// It became shorter while it was read.
    Cut,
    Refused,
}

#[derive(Debug)]
pub(crate) enum Stored {
    As(Look, String),
    Gone,
    Refused,
}

/// Files whose objects are known, by path.
pub(crate) type Known = HashMap<Rel, (Stamp, String)>;

impl GitCheckpoints {
    /// Put what these files hold into the repository. Needs the lock. No file
    /// larger than `most` bytes is read, unless it already was larger than
    /// that when it was chosen.
    pub(crate) async fn store(
        &self,
        files: Vec<(Rel, u64)>,
        most: u64,
    ) -> Result<BTreeMap<Rel, Stored>, Error> {
        let mut out = BTreeMap::new();
        let mut todo = files;
        // A file cut short while it was read is worth another try or two.
        for _ in 0..3 {
            if todo.is_empty() {
                break;
            }
            for stale in [MARKS.to_string(), format!("{MARKS}.lock")] {
                self.clear_own(&stale)?;
            }
            let (tx, rx) = channel(AHEAD);
            let (reader, all) = (self.reader()?, std::mem::take(&mut todo));
            let read = blocking(move || Ok(send_all(reader, all, most, &tx)));
            let marks = format!("--export-marks={}", self.repo().join(MARKS).display());
            let args = ["fast-import", "--quiet", "--done", "--depth=0", &marks];
            let (read, wrote) = tokio::join!(read, self.git.feed(self.call(&args, Vec::new()), rx));
            wrote?;
            let marks = self.read_own(MARKS)?.unwrap_or_default();
            self.clear_own(MARKS)?;
            let marks = String::from_utf8_lossy(&marks).into_owned();
            let objects: HashMap<&str, &str> = marks
                .lines()
                .filter_map(|l| l.strip_prefix(':')?.split_once(' '))
                .collect();
            for (n, ((rel, size), read)) in (1..).zip(read?) {
                let stored = match read {
                    Sending::Sent(look) => match objects.get(n.to_string().as_str()) {
                        Some(object) => Stored::As(look, (*object).to_string()),
                        None => return Err(Error::Git("fast-import left out a file".into())),
                    },
                    Sending::Cut => {
                        todo.push((rel.clone(), size));
                        Stored::Refused
                    }
                    Sending::Gone => Stored::Gone,
                    Sending::Refused => Stored::Refused,
                };
                out.insert(rel, stored);
            }
        }
        Ok(out)
    }

    pub(crate) fn known(&self) -> Known {
        let text = self.read_own(KNOWN).ok().flatten().unwrap_or_default();
        let mut parts = text.split(|b| *b == 0);
        let mut out = Known::new();
        while let (Some(head), Some(path)) = (parts.next(), parts.next()) {
            let head = String::from_utf8_lossy(head);
            let mut words = head.split(' ');
            let Some(object) = words.next() else { break };
            let numbers: Vec<i64> = words.filter_map(|w| w.parse().ok()).collect();
            let [len, m, mn, c, cn, dev, ino] = numbers[..] else {
                break;
            };
            let stamp = Stamp {
                len: len.cast_unsigned(),
                modified: (m, mn),
                changed: (c, cn),
                file: (dev.cast_unsigned(), ino.cast_unsigned()),
            };
            out.insert(path.to_vec(), (stamp, object.to_string()));
        }
        out
    }

    /// Remember the objects of files read since `began`, in seconds.
    pub(crate) fn remember<'a>(
        &self,
        files: impl Iterator<Item = (&'a Rel, &'a Stamp, &'a String)>,
        began: i64,
    ) -> Result<(), Error> {
        let mut text = Vec::new();
        for (path, s, object) in files {
            if s.changed.0 >= began - SETTLED {
                continue;
            }
            let head = format!(
                "{object} {} {} {} {} {} {} {}\0",
                s.len.cast_signed(),
                s.modified.0,
                s.modified.1,
                s.changed.0,
                s.changed.1,
                s.file.0.cast_signed(),
                s.file.1.cast_signed(),
            );
            text.extend_from_slice(head.as_bytes());
            text.extend_from_slice(path);
            text.push(0);
        }
        self.write_own(".", KNOWN, &text)
    }

    pub(crate) fn forget_known(&self) -> Result<(), Error> {
        self.clear_own(KNOWN)
    }
}

/// Send every file as a blob whose mark is its place in the list, from one. The answer is
/// shorter than the list when git stopped listening.
fn send_all(
    mut reader: Reader,
    files: Vec<(Rel, u64)>,
    most: u64,
    to: &Sender<Vec<u8>>,
) -> Vec<((Rel, u64), Sending)> {
    let mut out = Vec::with_capacity(files.len());
    let mut chunk = Vec::with_capacity(CHUNK);
    for (n, file) in (1..).zip(files) {
        let most = most.max(file.1);
        let Ok(read) = send(&mut reader, &file.0, n, most, &mut chunk, to) else {
            return out;
        };
        out.push((file, read));
    }
    chunk.extend_from_slice(b"done\n");
    let _ = to.blocking_send(chunk);
    out
}

/// The error is that nobody listens any more.
fn send(
    reader: &mut Reader,
    rel: &Rel,
    n: usize,
    most: u64,
    chunk: &mut Vec<u8>,
    to: &Sender<Vec<u8>>,
) -> Result<Sending, ()> {
    let (folder, name) = split(rel);
    let open = |reader: &mut Reader| -> io::Result<(Look, u64, Box<dyn Read>)> {
        let at = reader.folder(folder)?;
        let look = at.look(name)?;
        if look.kind == Kind::Link {
            let target = at.read_link(name)?;
            return Ok((look, target.len() as u64, Box::new(io::Cursor::new(target))));
        }
        let file = at.read(name)?;
        let look = Look::of_open(&file)?;
        Ok((look, look.stamp.len, Box::new(file)))
    };
    let (look, size, mut from) = match open(reader) {
        Ok(open) => open,
        Err(e) if is_absent(e.kind()) => return Ok(Sending::Gone),
        Err(_) => return Ok(Sending::Refused),
    };
    if size > most {
        return Ok(Sending::Refused);
    }
    chunk.extend_from_slice(format!("blob\nmark :{n}\ndata {size}\n").as_bytes());
    let mut left = size;
    let mut whole = true;
    while left > 0 {
        if chunk.len() >= CHUNK {
            let full = std::mem::replace(chunk, Vec::with_capacity(CHUNK));
            to.blocking_send(full).map_err(|_| ())?;
        }
        let want = left.min((CHUNK - chunk.len()) as u64);
        let before = chunk.len();
        if whole {
            // Some may have come before an error did.
            let _ = (&mut from).take(want).read_to_end(chunk);
            whole = chunk.len() > before;
        } else {
            // git was told how much comes: fill up what is not there.
            chunk.resize(before + usize::try_from(want).unwrap_or(0), 0);
        }
        left -= (chunk.len() - before) as u64;
    }
    chunk.push(b'\n');
    if chunk.len() >= CHUNK {
        let full = std::mem::replace(chunk, Vec::with_capacity(CHUNK));
        to.blocking_send(full).map_err(|_| ())?;
    }
    Ok(if whole {
        Sending::Sent(look)
    } else {
        Sending::Cut
    })
}

/// Reads what an async sender sends, off the async threads.
pub(crate) struct FromChannel {
    from: Receiver<Vec<u8>>,
    chunk: io::Cursor<Vec<u8>>,
}

impl FromChannel {
    pub fn new() -> (Sender<Vec<u8>>, Self) {
        let (tx, from) = channel(AHEAD);
        let chunk = io::Cursor::default();
        (tx, Self { from, chunk })
    }
}

impl Read for FromChannel {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        loop {
            let got = self.chunk.read(out)?;
            if got > 0 || out.is_empty() {
                return Ok(got);
            }
            match self.from.blocking_recv() {
                Some(chunk) => self.chunk = io::Cursor::new(chunk),
                None => return Ok(0),
            }
        }
    }
}

/// The answers of `git cat-file --batch`, one after another.
pub(crate) struct Blobs<R> {
    from: BufReader<R>,
    /// What is left of the present one, with the line's end after it.
    left: u64,
    /// git said something else than it was asked for: nothing after that can
    /// be told apart from what files hold.
    lost: bool,
}

impl<R: Read> Blobs<R> {
    pub fn new(from: R) -> Self {
        Self {
            from: BufReader::new(from),
            left: 0,
            lost: false,
        }
    }

    /// Go on to the next one, whatever was read of the one before. It has to
    /// be `object`; anything else ends the stream.
    pub fn next(&mut self, object: &str) -> io::Result<Blob<'_, R>> {
        if self.lost {
            return Err(io::Error::other("lost its place in what cat-file printed"));
        }
        let left = std::mem::take(&mut self.left);
        if io::copy(&mut (&mut self.from).take(left), &mut io::sink())? < left {
            return Err(ErrorKind::UnexpectedEof.into());
        }
        let mut head = Vec::new();
        (&mut self.from).take(256).read_until(b'\n', &mut head)?;
        let head = String::from_utf8_lossy(&head).into_owned();
        // `object type size`, or `object missing` with nothing after it.
        let said = head
            .strip_suffix('\n')
            .and_then(|h| h.strip_prefix(object)?.strip_prefix(' '));
        let size = said.and_then(|s| s.strip_prefix("blob ")?.parse::<u64>().ok());
        let Some(size) = size else {
            self.lost = said != Some("missing");
            let head = head.trim();
            return Err(io::Error::other(format!(
                "asked for {object}, cat-file printed {head:?}"
            )));
        };
        self.left = size.saturating_add(1);
        Ok(Blob { of: self, size })
    }
}

pub(crate) struct Blob<'a, R> {
    of: &'a mut Blobs<R>,
    size: u64,
}

impl<R: Read> Blob<'_, R> {
    /// Write all of it, or fail.
    pub fn write_to(self, out: &mut impl io::Write) -> io::Result<()> {
        let mut from = (&mut self.of.from).take(self.size);
        let wrote = io::copy(&mut from, out);
        // What came out of the pipe counts, whether or not it could be
        // written: the next one starts after all of it.
        self.of.left -= self.size - from.limit();
        if wrote? == self.size {
            Ok(())
        } else {
            Err(ErrorKind::UnexpectedEof.into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_blob_is_read_to_its_own_end_even_when_one_was_not_wanted() {
        let said = b"aa blob 3\na\nb\nbb blob 0\n\ncc blob 2\nhi\ndd missing\nee blob 1\n!\n";
        let mut blobs = Blobs::new(&said[..]);
        blobs.next("aa").unwrap();
        let mut out = Vec::new();
        blobs.next("bb").unwrap().write_to(&mut out).unwrap();
        assert!(out.is_empty());
        blobs.next("cc").unwrap().write_to(&mut out).unwrap();
        assert_eq!(out, b"hi");
        assert!(blobs.next("dd").is_err(), "missing");
        blobs.next("ee").unwrap().write_to(&mut out).unwrap();
        assert_eq!(out, b"hi!");
        let mut cut = Blobs::new(&b"aa blob 9\nabc"[..]);
        assert!(cut.next("aa").unwrap().write_to(&mut out).is_err());
    }

    /// Takes some bytes and then no more, like a disk that is full.
    struct Full(usize);

    impl io::Write for Full {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if self.0 == 0 {
                return Err(ErrorKind::StorageFull.into());
            }
            let took = bytes.len().min(self.0);
            self.0 -= took;
            Ok(took)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_blob_that_could_not_be_written_costs_only_itself() {
        let big = 100_000;
        let mut said = format!("aa blob {big}\n").into_bytes();
        said.extend(b"bb blob 3\n".repeat(big / 10));
        said.extend(b"\nbb blob 2\nhi\n");
        for room in [0, 1, 9_999, big - 1] {
            let mut blobs = Blobs::new(&said[..]);
            let full = blobs.next("aa").unwrap().write_to(&mut Full(room));
            assert_eq!(full.unwrap_err().kind(), ErrorKind::StorageFull);
            let mut out = Vec::new();
            blobs.next("bb").unwrap().write_to(&mut out).unwrap();
            assert_eq!(out, b"hi", "{room}");
        }
    }

    #[test]
    fn an_object_nobody_asked_for_ends_the_stream() {
        for odd in [
            "bb blob 2",
            "aa tree 2",
            "aa blob x",
            "aaa blob 2",
            "bb missing",
            "",
        ] {
            let said = format!("{odd}\nhi\naa blob 2\nhi\n");
            let mut blobs = Blobs::new(said.as_bytes());
            assert!(blobs.next("aa").is_err(), "{odd:?}");
            assert!(blobs.next("hi").is_err() && blobs.next("aa").is_err());
        }
    }
}
