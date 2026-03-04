extern crate alloc;

use crate::acpi::AcpiRsdpStruct;
use crate::acpi::RebootParams;
use crate::allocator::ALLOCATOR;
use crate::graphics::draw_test_pattern;
use crate::graphics::fill_rect;
use crate::graphics::Bitmap;
use crate::hpet::set_global_hpet;
use crate::hpet::Hpet;
use crate::info;
use crate::mutex::Mutex;
use crate::pci::Pci;
use crate::result::Result;
use crate::stack::os_stack_guard_page;
use crate::uefi::exit_from_efi_boot_services;
use crate::uefi::EfiHandle;
use crate::uefi::EfiMemoryType;
use crate::uefi::EfiMemoryType::*;
use crate::uefi::EfiSystemTable;
use crate::uefi::MemoryMapHolder;
use crate::uefi::VramBufferInfo;
use crate::warn;
use crate::x86::write_cr3;
use crate::x86::LocalApic;
use crate::x86::PageAttr;
use crate::x86::PAGE_SIZE;
use crate::x86::PML4;
use alloc::boxed::Box;
use core::cmp::max;

pub static EFI_MEMORY_MAP: Mutex<Option<MemoryMapHolder>> = Mutex::new(None);

pub fn init_basic_runtime(
    image_handle: EfiHandle,
    efi_system_table: &EfiSystemTable,
) -> MemoryMapHolder {
    let mut memory_map = MemoryMapHolder::new();
    exit_from_efi_boot_services(
        image_handle,
        efi_system_table,
        &mut memory_map,
    );
    ALLOCATOR.init_with_mmap(&memory_map);
    *EFI_MEMORY_MAP.lock() = Some(memory_map.clone());
    memory_map
}

#[test_case]
fn memory_map_is_kept_for_later_use() {
    // The tests start after init_basic_runtime() has run.
    let memory_map = EFI_MEMORY_MAP.lock();
    let memory_map = memory_map.as_ref().expect("EFI_MEMORY_MAP is not set");
    // The memory that the allocator hands out is in the map.
    assert!(memory_map
        .iter()
        .any(|e| e.memory_type() == CONVENTIONAL_MEMORY));
}

pub fn init_paging(memory_map: &MemoryMapHolder) {
    let mut table = PML4::new();
    let mut end_of_mem = 0x1_0000_0000u64;
    for e in memory_map.iter() {
        match e.memory_type() {
            CONVENTIONAL_MEMORY | LOADER_CODE | LOADER_DATA => {
                end_of_mem = max(
                    end_of_mem,
                    e.physical_start()
                        + e.number_of_pages() * (PAGE_SIZE as u64),
                );
            }
            _ => (),
        }
    }
    table
        .create_mapping(0, end_of_mem, 0, PageAttr::ReadWriteKernel)
        .expect("Failed to create initial page mapping");
    // Unmap page 0 to detect null ptr dereference
    table
        .create_mapping(0, 4096, 0, PageAttr::NotPresent)
        .expect("Failed to unmap page 0");
    // Unmap the page below the stack of the OS to detect that the
    // stack is used up
    let guard_page = os_stack_guard_page();
    table
        .create_mapping(
            guard_page.start,
            guard_page.end,
            guard_page.start,
            PageAttr::NotPresent,
        )
        .expect("Failed to unmap the guard page of the stack");
    unsafe {
        write_cr3(Box::into_raw(table));
    }
}

pub fn init_hpet(acpi: &AcpiRsdpStruct) {
    let hpet = acpi.hpet().expect("Failed to get HPET from ACPI");
    let hpet = hpet
        .base_address()
        .expect("Failed to get HPET base address");
    info!("HPET is at {hpet:#p}");
    let hpet = Hpet::new(hpet);
    set_global_hpet(hpet);
}

pub fn init_allocator(memory_map: &MemoryMapHolder) {
    let mut total_memory_pages = 0;
    for e in memory_map.iter() {
        if e.memory_type() != EfiMemoryType::CONVENTIONAL_MEMORY {
            continue;
        }
        total_memory_pages += e.number_of_pages();
        info!("{e:?}");
    }
    let total_memory_size_mib = total_memory_pages * 4096 / 1024 / 1024;
    info!("Total: {total_memory_pages} pages = {total_memory_size_mib} MiB");
}

pub fn init_display(vram: &mut VramBufferInfo) {
    let vw = vram.width();
    let vh = vram.height();
    fill_rect(vram, 0x000000, 0, 0, vw, vh).expect("fill_rect failed");
    draw_test_pattern(vram);
}

pub fn init_pci(acpi: &AcpiRsdpStruct) {
    if let Some(mcfg) = acpi.mcfg() {
        for i in 0..mcfg.num_of_entries() {
            if let Some(e) = mcfg.entry(i) {
                info!("{}", e)
            }
        }
        let mut pci = Pci::new(mcfg);
        pci.probe_devices();
    }
}

pub static REBOOT_PARAMS: Mutex<Option<RebootParams>> = Mutex::new(None);

pub fn init_acpi(acpi: &AcpiRsdpStruct) {
    if let Some(fadt) = acpi.fadt() {
        info!("FADT found: {fadt:?}");
        match fadt.reset_params() {
            Ok(params) => {
                info!("RESET_PARAMS={params:?}");
                (*REBOOT_PARAMS.lock()) = Some(params)
            }
            Err(e) => {
                warn!("Failed to get reset params: {e:?}")
            }
        }
    } else {
        info!("FADT not found");
    }
}

pub fn init_apic() -> Result<()> {
    let bsp_local_apic = LocalApic::new()?;
    info!("{bsp_local_apic:?}");
    bsp_local_apic.init_timer_interrupt();
    LocalApic::set_bsp_local_apic(bsp_local_apic);
    Ok(())
}
