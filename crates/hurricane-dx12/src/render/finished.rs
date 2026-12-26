//! Which pipelines are finished for this program (`docs/PC_RENDER.md`, "Pipelines before play").
//!
//! What [`super::compiled`] keeps is the first half of the compiler's work. The other half, the code the card runs, the driver gives to Windows, which keeps
//! it in a folder that belongs to the path of the program ([`Place`]) and says nowhere what it has. So the names of those that are finished are written
//! down here, one file for each such folder. It begins with the card, its driver and the time Windows' file was made: if somebody empties the folder,
//! as Windows offers when it tidies up, there is another file afterwards, and everything is finished once more.
//!
//! AMD's driver keeps that code itself ([`Beside`]). Its files are written down in a list of their own, for there can be more of them at any time; if one of them is
//! gone, nothing counts as finished either. (What the driver has still, it is through with in a millisecond.)
use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use super::compiled::{HEAD, Name};
use super::driver::{Beside, Place};

const TAG: &[u8; 8] = b"HPCDONE1";
const EACH: usize = size_of::<Name>();

/// See the module.
pub(super) struct Finished {
    /// The file, written at its end only, and what stands in it.
    known: Mutex<(File, HashSet<Name>)>,
}

impl Finished {
    /// `folder`: where the first halves are kept, `head`: what theirs begin with ([`super::compiled::card`]).
    pub(super) fn open(folder: &Path, head: &[u8; HEAD], place: &Place) -> std::io::Result<Finished> {
        let begins = [&TAG[..], head, &place.made.to_le_bytes()].concat();
        let lost = Self::lost(folder, place);
        let mut file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(folder.join(format!("finished-{}.bin", place.name)))?;
        let (mut have, mut known) = (Vec::new(), HashSet::new());
        file.read_to_end(&mut have)?;
        if let Some(names) = have.strip_prefix(&begins[..]).filter(|_| !lost) {
            known.extend(names.as_chunks::<EACH>().0.iter().map(|name| Name::from_le_bytes(*name)));
            // (The last one may have been cut short.)
            let whole = (begins.len() + names.len() / EACH * EACH) as u64;
            file.set_len(whole)?;
            file.seek(SeekFrom::Start(whole))?;
        } else {
            file.set_len(0)?;
            file.seek(SeekFrom::Start(0))?;
            file.write_all(&begins)?;
        }
        // (Behind that: broken off in between, all is done once more.)
        Self::note(folder, place)?;
        Ok(Finished { known: Mutex::new((file, known)) })
    }

    fn list(folder: &Path, place: &Place) -> PathBuf {
        folder.join(format!("driver-files-{}.txt", place.name))
    }

    /// The driver's files of the last time, if anybody wrote them down.
    fn noted(folder: &Path, place: &Place) -> Option<Beside> {
        Beside::of_lines(&std::fs::read_to_string(Self::list(folder, place)).ok()?)
    }

    /// Whether some of what was finished may be lost with files of the driver's.
    fn lost(folder: &Path, place: &Place) -> bool {
        // (Nobody has written them down: it is not known. But most drivers have none.)
        let Some(noted) = Self::noted(folder, place) else { return !place.beside.is_empty() };
        let gone = noted.gone();
        if !gone.is_empty() {
            tracing::info!("PC renderer: files the driver had finished code in are gone, so all of it is looked at again: {}", gone.join("; "));
        }
        !gone.is_empty()
    }

    /// Nothing counts as finished any more for the next one who opens this. (Whether that could be done.)
    pub(super) fn forget(folder: &Path, place: &Place) -> bool {
        std::fs::remove_file(folder.join(format!("finished-{}.bin", place.name))).is_ok()
    }

    /// Writes down which files the driver has now.
    pub(super) fn note(folder: &Path, place: &Place) -> std::io::Result<()> {
        if place.beside.is_empty() {
            return Ok(());
        }
        let before = Self::noted(folder, place).unwrap_or_default();
        std::fs::write(Self::list(folder, place), place.beside.clone().with(&before).lines())
    }

    pub(super) fn has(&self, name: Name) -> bool {
        self.known.lock().unwrap_or_else(PoisonError::into_inner).1.contains(&name)
    }

    /// The driver has finished it. (If that cannot be written down, it is done once more at another start.)
    pub(super) fn add(&self, name: Name) {
        let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        if known.1.insert(name) {
            let _ = known.0.write_all(&name.to_le_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::compiled::tests::folder;

    #[test]
    fn what_is_finished_is_known_the_next_time_for_the_same_driver_and_place() {
        let at = folder("finished");
        std::fs::create_dir_all(&at).unwrap();
        let place = |name: &str, made| Place { name: name.into(), made, ..Place::default() };
        let open = |head: u8, place: &Place| Finished::open(&at, &[head; HEAD], place).unwrap();
        let here = place("5b2c", 100);
        let first = open(1, &here);
        assert!(!first.has(7));
        [7, 8, 7, u128::MAX].into_iter().for_each(|name| first.add(name));
        assert!(first.has(7) && first.has(u128::MAX) && !first.has(9));
        drop(first);
        let file = at.join("finished-5b2c.bin");
        let len = || std::fs::metadata(&file).unwrap().len();
        assert_eq!(len() as usize, 8 + HEAD + 8 + 3 * EACH, "each once");
        // Another program's are its own.
        assert!(!open(1, &place("77", 100)).has(7));
        // Killed while it wrote the last one.
        OpenOptions::new().write(true).open(&file).unwrap().set_len(len() - 1).unwrap();
        let again = open(1, &here);
        assert!(again.has(7) && again.has(8) && !again.has(u128::MAX));
        again.add(9);
        drop(again);
        let again = open(1, &here);
        assert!(again.has(8) && again.has(9));
        drop(again);
        // Another driver, or the folder was emptied: nothing is.
        assert!(!open(2, &here).has(7));
        open(2, &here).add(7);
        assert!(open(2, &here).has(7) && !open(2, &place("5b2c", 101)).has(7));
        let _ = std::fs::remove_dir_all(&at);
    }

    #[test]
    fn nothing_is_finished_when_a_file_of_the_drivers_is_gone() {
        let at = folder("finished-beside");
        std::fs::create_dir_all(&at).unwrap();
        // (Files nobody has: what is written down of them is gone at once.)
        let gone = Beside::of_lines("5 AMD\\DxcCache\\nobody.0.parc\n").unwrap();
        let place = |beside: &Beside| Place { name: "5b2c".into(), made: 100, bytes: 0, beside: beside.clone() };
        let open = |beside: &Beside| Finished::open(&at, &[1; HEAD], &place(beside)).unwrap();
        // Another maker's driver, and a version that did not write them down.
        open(&Beside::default()).add(7);
        assert!(open(&Beside::default()).has(7) && !at.join("driver-files-5b2c.txt").exists());
        assert!(!open(&gone).has(7), "nobody knows which files it was in");
        open(&gone).add(7);
        assert!(!open(&gone).has(7), "the file is gone");
        open(&gone).add(7);
        assert!(!open(&Beside::default()).has(7), "it is gone, and the driver has not opened another one yet");
        // Written down, and none is gone.
        open(&gone).add(7);
        std::fs::write(at.join("driver-files-5b2c.txt"), "").unwrap();
        assert!(open(&gone).has(7));
        let _ = std::fs::remove_dir_all(&at);
    }
}
