//! Puts functions of ours in place of the title's: every place of a group is compared with the
//! code it was written for before the first is changed, and a failure gives the group back.
//! The writing is performed via `larp_loader`.

use larp_loader::DetourError;
use std::fmt;
use std::sync::atomic::{AtomicUsize, Ordering};

/// A function replaced whole: its first bytes are `expected`.
pub struct Entry<'a> {
    pub name: &'a str,
    pub at: usize,
    pub expected: &'a [u8],
    pub with: usize,
}

/// One direct call aimed elsewhere: `expected` is `E8` and its displacement.
pub struct Call<'a> {
    pub name: &'a str,
    pub at: usize,
    pub expected: [u8; 5],
    pub with: usize,
}

#[derive(Debug)]
pub enum ReplaceError {
    /// The title's code is as it was.
    Refused { name: String, why: DetourError },
    /// Part of the group is in and could not be taken out again: the title must not start.
    NotPutBack { name: String, at: usize },
}

impl fmt::Display for ReplaceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused { name, why } => write!(f, "{name}: {why}"),
            Self::NotPutBack { name, at } => write!(f, "{name}: the title's code at {at:#x} is half changed"),
        }
    }
}

impl std::error::Error for ReplaceError {}

static PLACED: AtomicUsize = AtomicUsize::new(0);

/// How many places of the title's code were changed.
pub fn placed() -> usize {
    PLACED.load(Ordering::Relaxed)
}

unsafe fn bytes<'a>(at: usize, len: usize) -> &'a [u8] {
    // SAFETY: mapped code, by the callers' contract.
    unsafe { std::slice::from_raw_parts(at as *const u8, len) }
}

struct Step<'a> {
    name: &'a str,
    at: usize,
    old: Vec<u8>,
    write: Box<dyn Fn() -> Result<(), DetourError> + 'a>,
}

unsafe fn all(steps: &[Step<'_>]) -> Result<(), ReplaceError> {
    let refused = |step: &Step, why| ReplaceError::Refused { name: step.name.to_owned(), why };
    for step in steps {
        // SAFETY: mapped code, by the callers' contract.
        if unsafe { bytes(step.at, step.old.len()) } != step.old {
            return Err(refused(step, DetourError::OtherCode(step.at)));
        }
    }
    for (i, step) in steps.iter().enumerate() {
        let Err(why) = (step.write)() else { continue };
        for done in steps[..=i].iter().rev() {
            // SAFETY: as above; nothing runs these bytes yet, and they are the title's own again.
            let back = unsafe {
                let now = bytes(done.at, done.old.len()).to_vec();
                now == done.old || larp_loader::patch(done.at, &now, &done.old).is_ok()
            };
            if !back {
                return Err(ReplaceError::NotPutBack { name: done.name.to_owned(), at: done.at });
            }
        }
        return Err(refused(step, why));
    }
    Ok(())
}

/// [`all`], and counts them.
unsafe fn place(steps: &[Step<'_>]) -> Result<(), ReplaceError> {
    // SAFETY: the callers' contract.
    unsafe { all(steps) }?;
    PLACED.fetch_add(steps.len(), Ordering::Relaxed);
    Ok(())
}

/// # Safety
/// Every place is mapped code no thread runs yet, each `with` has the signature of what it stands
/// in for, and no branch of the title enters an entry's `expected` bytes but at the first.
pub unsafe fn replace_all(entries: &[Entry], calls: &[Call]) -> Result<(), ReplaceError> {
    let mut steps = Vec::with_capacity(entries.len() + calls.len());
    for e in entries {
        // SAFETY: this function's contract.
        let write = Box::new(|| unsafe { larp_loader::replace(e.at, e.expected, e.with) });
        steps.push(Step { name: e.name, at: e.at, old: e.expected.to_vec(), write });
    }
    for c in calls {
        // SAFETY: as above.
        let write = Box::new(|| unsafe { larp_loader::call_site(c.at, &c.expected, c.with) });
        steps.push(Step { name: c.name, at: c.at, old: c.expected.to_vec(), write });
    }
    // SAFETY: as above.
    unsafe { place(&steps) }
}

/// Writes each new operand over what is there now.
///
/// # Safety
/// As [`replace_all`]; each place with its new bytes is an instruction that may stand there.
pub unsafe fn patch_group<'a>(
    name: &str,
    changes: impl IntoIterator<Item = (usize, &'a [u8])>,
) -> Result<(), ReplaceError> {
    let steps: Vec<Step> = changes
        .into_iter()
        .map(|(at, new)| {
            // SAFETY: this function's contract.
            let old = unsafe { bytes(at, new.len()) }.to_vec();
            let was = old.clone();
            // SAFETY: as above.
            Step { name, at, old, write: Box::new(move || unsafe { larp_loader::patch(at, &was, new) }) }
        })
        .collect();
    // SAFETY: as above.
    unsafe { place(&steps) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_group_goes_in_whole_or_not_at_all() {
        let code = [1u8, 2, 3, 4, 5, 6, 7, 8];
        let at = code.as_ptr() as usize;
        let step = |i: usize, old: u8, works: bool| Step {
            name: "test",
            at: at + i,
            old: vec![old],
            write: Box::new(move || {
                // SAFETY: a byte of ours.
                unsafe { larp_loader::patch(at + i, &[old], &[0xEE]) }?;
                if works { Ok(()) } else { Err(DetourError::Protect(at + i)) }
            }),
        };
        let now = || unsafe { bytes(at, code.len()) }.to_vec();
        // One place holds something else: nothing is written.
        assert!(matches!(unsafe { all(&[step(0, 1, true), step(1, 9, true)]) }, Err(ReplaceError::Refused { .. })));
        assert_eq!(now(), [1, 2, 3, 4, 5, 6, 7, 8]);
        // The last write fails: the first ones are taken back.
        assert!(matches!(unsafe { all(&[step(0, 1, true), step(1, 2, false)]) }, Err(ReplaceError::Refused { .. })));
        assert_eq!(now(), [1, 2, 3, 4, 5, 6, 7, 8]);
        assert!(unsafe { all(&[step(0, 1, true), step(1, 2, true)]) }.is_ok());
        assert_eq!(now(), [0xEE, 0xEE, 3, 4, 5, 6, 7, 8]);
    }
}
