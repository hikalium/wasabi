//! The memory allocator of an app, which is what makes Vec, String
//! and the other types of the alloc crate usable.
use core::alloc::GlobalAlloc;
use core::alloc::Layout;
use core::cell::Cell;
use core::cell::UnsafeCell;
use core::ptr::null_mut;

/// An allocator that hands out its `N` bytes from the start, and
/// never takes them back: dealloc() does nothing. All it has to
/// remember is how far it has come.
pub struct WaterMarkAllocator<const N: usize> {
    heap: UnsafeCell<[u8; N]>,
    // How many bytes from the start of `heap` are handed out.
    used: Cell<usize>,
}
impl<const N: usize> WaterMarkAllocator<N> {
    pub const fn new() -> Self {
        Self {
            heap: UnsafeCell::new([0; N]),
            used: Cell::new(0),
        }
    }
    pub fn used(&self) -> usize {
        self.used.get()
    }
}
impl<const N: usize> Default for WaterMarkAllocator<N> {
    fn default() -> Self {
        Self::new()
    }
}
// SAFETY: An app of WasabiOS has only one thread, so no two calls
// run at the same time.
unsafe impl<const N: usize> Sync for WaterMarkAllocator<N> {}
unsafe impl<const N: usize> GlobalAlloc for WaterMarkAllocator<N> {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let heap = self.heap.get() as *mut u8;
        // The address must be a multiple of the alignment, so skip
        // the bytes up to the next such address.
        let next = heap as usize + self.used.get();
        let padding = next.next_multiple_of(layout.align()) - next;
        let start = self.used.get() + padding;
        match start.checked_add(layout.size()) {
            Some(end) if end <= N => {
                self.used.set(end);
                unsafe { heap.add(start) }
            }
            _ => null_mut(),
        }
    }
    unsafe fn dealloc(&self, _ptr: *mut u8, _layout: Layout) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(size: usize, align: usize) -> Layout {
        Layout::from_size_align(size, align).expect("invalid layout")
    }
    #[test]
    fn memory_is_aligned_and_does_not_overlap() {
        let allocator = WaterMarkAllocator::<64>::new();
        let a = unsafe { allocator.alloc(layout(1, 1)) };
        let b = unsafe { allocator.alloc(layout(8, 8)) };
        let c = unsafe { allocator.alloc(layout(3, 1)) };
        let d = unsafe { allocator.alloc(layout(16, 16)) };
        assert!(!a.is_null());
        assert_eq!(b as usize % 8, 0);
        assert_eq!(d as usize % 16, 0);
        assert!((a as usize) < b as usize);
        assert_eq!(b as usize + 8, c as usize);
        assert!(c as usize + 3 <= d as usize);
        assert_eq!(allocator.used(), d as usize + 16 - a as usize);
    }
    #[test]
    fn memory_runs_out_and_does_not_come_back() {
        let allocator = WaterMarkAllocator::<64>::new();
        assert!(unsafe { allocator.alloc(layout(65, 1)) }.is_null());
        assert_eq!(allocator.used(), 0);
        let a = unsafe { allocator.alloc(layout(60, 1)) };
        assert!(!a.is_null());
        assert!(unsafe { allocator.alloc(layout(5, 1)) }.is_null());
        // What was handed out stays handed out.
        unsafe { allocator.dealloc(a, layout(60, 1)) };
        assert!(unsafe { allocator.alloc(layout(5, 1)) }.is_null());
        assert!(!unsafe { allocator.alloc(layout(4, 1)) }.is_null());
        assert_eq!(allocator.used(), 64);
    }
}
