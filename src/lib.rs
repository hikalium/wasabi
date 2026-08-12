#![no_std]
#![feature(asm_const)]
#![feature(offset_of)]
#![feature(custom_test_frameworks)]
#![feature(sync_unsafe_cell)]
#![feature(const_caller_location)]
#![feature(const_location_fields)]
#![feature(option_get_or_insert_default)]
#![feature(iter_advance_by)]
#![test_runner(crate::test_runner::test_runner)]
#![reexport_test_harness_main = "run_unit_tests"]
#![no_main]
pub mod acpi;
pub mod allocator;
pub mod app;
pub mod arp;
pub mod bitmap;
pub mod bits;
pub mod boot;
pub mod checksum;
pub mod cui;
pub mod dhcp;
pub mod dns;
pub mod elf;
pub mod eth;
pub mod executor;
pub mod font;
pub mod fs;
pub mod graphics;
pub mod gui;
pub mod hpet;
pub mod http;
pub mod icmp;
pub mod ime;
pub mod init;
pub mod input;
pub mod ip;
pub mod keyboard;
pub mod lpss_uart;
pub mod mmio;
pub mod mutex;
pub mod ncm;
pub mod net;
pub mod nic;
pub mod pci;
pub mod print;
pub mod ps2kbd;
pub mod qemu;
pub mod range;
pub mod result;
pub mod serial;
pub mod slice;
pub mod stack;
pub mod syscall;
pub mod tablet;
pub mod tcp;
pub mod udp;
pub mod uefi;
pub mod usb;
pub mod volatile;
pub mod x86;
pub mod xhci;

#[cfg(test)]
pub mod test_runner;

#[cfg(test)]
#[no_mangle]
fn efi_main(
    image_handle: uefi::EfiHandle,
    efi_system_table: &uefi::EfiSystemTable,
) {
    stack::run_on_os_stack(|| {
        fs::init_root_files(image_handle, efi_system_table);
        ime::load_dict();
        let memory_map =
            init::init_basic_runtime(image_handle, efi_system_table);
        // The tests of the code for apps change the attributes of pages,
        // which works only on the page table that the OS has made.
        let _descriptor_tables = x86::init_exceptions();
        x86::init_syscall();
        init::init_paging(&memory_map);
        run_unit_tests()
    })
}
