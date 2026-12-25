//! The stack of the OS.
//!
//! The firmware calls efi_main() on a stack of its own. The UEFI
//! specification promises only 128 KiB of it (2.3.4 x64 Platforms),
//! and the OS needs more than that: nested async functions and the
//! code that prints take hundreds of KiB in the debug build. So the
//! OS has a stack in its own image and moves to it first of all.

use crate::x86::PAGE_SIZE;
use core::arch::asm;
use core::mem::size_of;
use core::ops::Range;
use core::ptr::addr_of;
use core::ptr::addr_of_mut;

pub const OS_STACK_SIZE: usize = 1024 * 1024;

#[repr(C, align(4096))]
struct OsStack {
    // init_paging() makes this page impossible to access. A stack
    // that grows past its bottom gets a page fault there, before it
    // overwrites what lies below.
    guard_page: [u8; PAGE_SIZE],
    stack: [u64; OS_STACK_SIZE / size_of::<u64>()],
}

// All zero at first, so the words that are still zero show how much
// of the stack has never been used.
static mut OS_STACK: OsStack = OsStack {
    guard_page: [0; PAGE_SIZE],
    stack: [0; OS_STACK_SIZE / size_of::<u64>()],
};

/// The addresses that the stack of the OS takes.
pub fn os_stack_range() -> Range<u64> {
    let bottom = unsafe { addr_of!(OS_STACK.stack) } as u64;
    bottom..bottom + OS_STACK_SIZE as u64
}

/// The addresses of the page just below the stack of the OS.
pub fn os_stack_guard_page() -> Range<u64> {
    let bottom = unsafe { addr_of!(OS_STACK.guard_page) } as u64;
    bottom..bottom + PAGE_SIZE as u64
}

/// Moves to the stack of the OS and calls `f` there. This does not
/// return: what is on the stack of the caller is left behind, so `f`
/// has nowhere to return to either.
pub fn run_on_os_stack<F: FnOnce()>(f: F) -> ! {
    extern "sysv64" fn call<F: FnOnce()>(f: *mut Option<F>) -> ! {
        // SAFETY: run_on_os_stack() passes a pointer to its own
        // variable, which stays where it is since nothing returns.
        let f = unsafe { (*f).take() };
        f.expect("run_on_os_stack() passes Some")();
        panic!("The function on the stack of the OS has returned")
    }
    let mut f = Some(f);
    let call: extern "sysv64" fn(*mut Option<F>) -> ! = call::<F>;
    // SAFETY: The whole stack of the OS is free at this point, and
    // its top is aligned to 16 bytes as the calling convention needs.
    unsafe {
        asm!(
            "mov rsp, {top}",
            "call {call}",
            top = in(reg) os_stack_range().end,
            call = in(reg) call,
            in("rdi") addr_of_mut!(f),
            options(noreturn),
        )
    }
}

/// Returns how many bytes of the stack of the OS have been used at
/// most so far.
pub fn os_stack_used() -> usize {
    // SAFETY: This only reads. A word that changes while it is read
    // is in the used part either way.
    let stack = unsafe { &*addr_of!(OS_STACK.stack) };
    let unused = stack.iter().take_while(|word| **word == 0).count();
    OS_STACK_SIZE - unused * size_of::<u64>()
}

#[test_case]
fn tests_run_on_the_stack_of_the_os() {
    let local = 0u64;
    let rsp = addr_of!(local) as u64;
    let stack = os_stack_range();
    assert!(stack.contains(&rsp), "{rsp:#x} is not in {stack:#x?}");
    let used = os_stack_used();
    assert!(used as u64 >= stack.end - rsp, "used = {used}");
    // The lowest word is still zero: the stack has not been used up.
    assert!(used < OS_STACK_SIZE, "used = {used}");
    assert_eq!(os_stack_guard_page().end, stack.start);
}
