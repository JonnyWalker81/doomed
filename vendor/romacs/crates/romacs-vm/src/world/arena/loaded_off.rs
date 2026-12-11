//! The loader's objects off Linux: Mach-O images carry no ELF program
//! headers or build ids, so nothing is known of them. `libraries` answers
//! None, as for an inventory that overflowed, which a world capture
//! refuses; `executable` answers None, which the arena's guard reads as
//! unknown.
use std::ffi::CStr;

/// A loaded library: never made off Linux.
#[derive(Clone, Copy, Debug)]
pub struct Library {
    pub name: &'static [u8],
    never: std::convert::Infallible,
}

impl Library {
    pub fn build_id(&self) -> Option<&'static [u8]> { match self.never {} }
    pub fn address(&self) -> usize { match self.never {} }
    pub fn text_relocations(&self) -> bool { match self.never {} }
    pub fn constant_segments(&self) -> Option<Vec<(u64, &'static [u8])>> { match self.never {} }
}

pub(super) fn take_inventory() {}

pub fn libraries() -> Option<Vec<Library>> { None }

/// # Safety
/// None: no library is ever found here.
#[must_use]
pub unsafe fn find_library(_name: &CStr) -> Option<Library> { None }

pub(super) fn executable() -> Option<(usize, std::ops::Range<usize>)> { None }

#[must_use]
pub fn executable_base() -> usize { 0 }
