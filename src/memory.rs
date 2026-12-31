//! Large pieces of memory on a Mac come directly from the system and go back to it at once.
//!
//! macOS keeps what a program frees for the next time it asks. With photos of different sizes hardly any
//! piece fits again, and half a gigabyte piled up during exports: 12 of 24 to 33 MP peaked at 1320 MB
//! instead of 750, and were no faster.

use std::{
    alloc::{GlobalAlloc, Layout, System},
    ptr,
};

/// From here on it is worth asking the system, which only has whole pages of 16 KB.
const LARGE: usize = 1 << 20;
/// What every page is aligned to, also on Macs with Intel's processors.
const PAGE: usize = 4096;

pub struct Memory;

#[global_allocator]
static MEMORY: Memory = Memory;

/// The same answer when a piece is made and when it goes.
fn is_large(layout: &Layout) -> bool {
    layout.size() >= LARGE && layout.align() <= PAGE
}

/// Full of zeros. Nothing if there is no memory left.
fn map(size: usize) -> *mut u8 {
    let (use_it, private) = (libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANON);
    // SAFETY: a new piece somewhere, so nothing that exists changes.
    let new = unsafe { libc::mmap(ptr::null_mut(), size, use_it, private, -1, 0) };
    if new == libc::MAP_FAILED { ptr::null_mut() } else { new.cast() }
}

// SAFETY: a piece is as large as asked for, aligned, and nobody else has it. Its layout says who made it.
unsafe impl GlobalAlloc for Memory {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller promises the same as `System` asks for, here and below.
        if is_large(&layout) { map(layout.size()) } else { unsafe { System.alloc(layout) } }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if is_large(&layout) { map(layout.size()) } else { unsafe { System.alloc_zeroed(layout) } }
    }

    unsafe fn dealloc(&self, old: *mut u8, layout: Layout) {
        if is_large(&layout) {
            // SAFETY: it came from `map` with this size.
            unsafe { libc::munmap(old.cast(), layout.size()) };
        } else {
            unsafe { System.dealloc(old, layout) }
        }
    }

    unsafe fn realloc(&self, old: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        // SAFETY: the caller promises that this size is possible.
        let wanted = unsafe { Layout::from_size_align_unchecked(size, layout.align()) };
        if !is_large(&layout) && !is_large(&wanted) {
            return unsafe { System.realloc(old, layout, size) };
        }
        // SAFETY: both are at least as large as what is copied, and the old one is only freed after that.
        unsafe {
            let new = self.alloc(wanted);
            if !new.is_null() {
                ptr::copy_nonoverlapping(old, new, layout.size().min(size));
                self.dealloc(old, layout);
            }
            new
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn pieces_keep_their_contents_while_they_grow_and_shrink() {
        let mut all: Vec<u32> = Vec::new();
        (0..3_000_000).for_each(|i| all.push(i));
        all.truncate(300_000);
        all.shrink_to_fit(); // still large
        all.truncate(1000);
        all.shrink_to_fit();
        assert!(all.iter().zip(0..).all(|(a, b)| *a == b) && all.len() == 1000);
        all.reserve_exact(600_000);
        assert!(all.iter().zip(0..).all(|(a, b)| *a == b));
        assert!(vec![0u8; 5 << 20].iter().all(|v| *v == 0));
    }
}
