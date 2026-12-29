//! Global allocator for the Rustix-targeted `rustz` binary.
//!
//! `rustix_user::UserAllocator` serves only blocks up to 2048 bytes, while the
//! compiler allocates source text, token/AST vectors, and ELF output far
//! larger than that. This bump allocator obtains zeroed page-aligned regions
//! from the kernel's `mmap_region` syscall as needed and retains them until
//! process exit; the compiler is a short-lived process, so `dealloc` is a
//! no-op. Requests larger than one chunk get a dedicated region sized to fit.

use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;
use core::ptr::null_mut;
use core::sync::atomic::{AtomicBool, Ordering};

const PAGE_SIZE: usize = 4096;
/// Region size requested when an allocation fits in a shared chunk.
const DEFAULT_CHUNK: usize = 64 * 1024;
/// Maximum anonymous region the bounded Rustix ABI maps in one call
/// (`rustix_user::MAX_USER_ANONYMOUS_REGION_BYTES`).
const MAX_REGION: usize = 1024 * 1024;
/// Total bytes the allocator may retain across all chunks. The compiler is a
/// short-lived process; this bound turns unbounded growth into an allocation
/// failure instead of exhausting the address space silently.
const MAX_TOTAL_BYTES: usize = 256 * 1024 * 1024;

/// A bump allocator over kernel anonymous mappings.
pub struct RustixBumpAllocator {
    locked: AtomicBool,
    cursor: UnsafeCell<usize>,
    end: UnsafeCell<usize>,
    total: UnsafeCell<usize>,
}

// SAFETY: `cursor`, `end`, and `total` are only accessed while `locked` is
// held, and `dealloc` touches no state.
unsafe impl Sync for RustixBumpAllocator {}

impl RustixBumpAllocator {
    pub const fn new() -> Self {
        Self {
            locked: AtomicBool::new(false),
            cursor: UnsafeCell::new(0),
            end: UnsafeCell::new(0),
            total: UnsafeCell::new(0),
        }
    }

    fn lock(&self) {
        while self
            .locked
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
    }

    fn unlock(&self) {
        self.locked.store(false, Ordering::Release);
    }

    /// Allocates `size` bytes aligned to `align`.
    ///
    /// # Safety
    /// The caller must hold `self.locked`.
    unsafe fn allocate_locked(&self, size: usize, align: usize) -> *mut u8 {
        // SAFETY: the lock is held and this is the only accessor.
        let cursor = unsafe { *self.cursor.get() };
        // SAFETY: the lock is held and this is the only accessor.
        let end = unsafe { *self.end.get() };
        if let Some(aligned) = align_up(cursor, align)
            && aligned != 0
            && aligned <= end
            && size <= end - aligned
        {
            // SAFETY: the lock is held and the range [aligned, aligned + size)
            // lies in the retained mapping.
            unsafe { *self.cursor.get() = aligned + size };
            return aligned as *mut u8;
        }

        let Some(needed) = size.checked_add(align) else {
            return null_mut();
        };
        let chunk = needed.max(DEFAULT_CHUNK);
        let Some(chunk) = chunk
            .checked_add(PAGE_SIZE - 1)
            .map(|value| value & !(PAGE_SIZE - 1))
        else {
            return null_mut();
        };
        if chunk > MAX_REGION {
            return null_mut();
        }
        // SAFETY: the lock is held and this is the only accessor.
        let total = unsafe { *self.total.get() };
        let Some(new_total) = total.checked_add(chunk) else {
            return null_mut();
        };
        if new_total > MAX_TOTAL_BYTES {
            return null_mut();
        }
        let region = match rustix_user::mmap_region(chunk) {
            Ok(region) => region,
            Err(_) => return null_mut(),
        };
        let base = region.as_mut_ptr() as usize;
        let region_end = base + region.length();
        let Some(aligned) = align_up(base, align) else {
            return null_mut();
        };
        if aligned == 0
            || aligned
                .checked_add(size)
                .is_none_or(|allocation_end| allocation_end > region_end)
        {
            return null_mut();
        }
        // SAFETY: the lock is held; the mapping stays live until process exit.
        unsafe {
            *self.cursor.get() = aligned + size;
            *self.end.get() = region_end;
            *self.total.get() = new_total;
        }
        aligned as *mut u8
    }
}

fn align_up(value: usize, align: usize) -> Option<usize> {
    let mask = align.checked_sub(1)?;
    value.checked_add(mask).map(|value| value & !mask)
}

// SAFETY: `alloc` returns suitably aligned, zeroed, exclusively owned memory
// from anonymous mappings and `dealloc` intentionally retains it until process
// exit, which satisfies the GlobalAlloc contract.
unsafe impl GlobalAlloc for RustixBumpAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        self.lock();
        // SAFETY: the lock is held for the duration of the allocation.
        let pointer = unsafe { self.allocate_locked(layout.size().max(1), layout.align().max(1)) };
        self.unlock();
        pointer
    }

    unsafe fn dealloc(&self, _pointer: *mut u8, _layout: Layout) {}
}
