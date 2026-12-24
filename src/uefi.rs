use crate::acpi::AcpiRsdpStruct;
use crate::graphics::Bitmap;
use crate::result::Result;
use core::fmt;
use core::mem::offset_of;
use core::mem::size_of;
use core::ptr::null_mut;
use core::slice;

type EfiVoid = u8;
pub type EfiHandle = u64;

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct EfiGuid {
    pub data0: u32,
    pub data1: u16,
    pub data2: u16,
    pub data3: [u8; 8],
}

const EFI_GRAPHICS_OUTPUT_PROTOCOL_GUID: EfiGuid = EfiGuid {
    data0: 0x9042a9de,
    data1: 0x23dc,
    data2: 0x4a38,
    data3: [0x96, 0xfb, 0x7a, 0xde, 0xd0, 0x80, 0x51, 0x6a],
};

const EFI_LOADED_IMAGE_PROTOCOL_GUID: EfiGuid = EfiGuid {
    data0: 0x5B1B31A1,
    data1: 0x9562,
    data2: 0x11d2,
    data3: [0x8E, 0x3F, 0x00, 0xA0, 0xC9, 0x69, 0x72, 0x3B],
};

const EFI_SIMPLE_FILE_SYSTEM_PROTOCOL_GUID: EfiGuid = EfiGuid {
    data0: 0x964e5b22,
    data1: 0x6459,
    data2: 0x11d2,
    data3: [0x8e, 0x39, 0x00, 0xa0, 0xc9, 0x69, 0x72, 0x3b],
};

const EFI_ACPI_TABLE_GUID: EfiGuid = EfiGuid {
    data0: 0x8868e871,
    data1: 0xe4f1,
    data2: 0x11d3,
    data3: [0xbc, 0x22, 0x00, 0x80, 0xc7, 0x3c, 0x88, 0x81],
};

/// A status code that a function of the firmware returns. It is a
/// number as wide as a pointer, and the firmware returns many values
/// other than SUCCESS: every error code has the highest bit set.
#[derive(Debug, PartialEq, Eq, Copy, Clone)]
#[must_use]
#[repr(transparent)]
pub struct EfiStatus(usize);
impl EfiStatus {
    pub const SUCCESS: EfiStatus = EfiStatus(0);
}

#[repr(i64)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(non_camel_case_types)]
pub enum EfiMemoryType {
    RESERVED = 0,
    LOADER_CODE,
    LOADER_DATA,
    BOOT_SERVICES_CODE,
    BOOT_SERVICES_DATA,
    RUNTIME_SERVICES_CODE,
    RUNTIME_SERVICES_DATA,
    CONVENTIONAL_MEMORY,
    UNUSABLE_MEMORY,
    ACPI_RECLAIM_MEMORY,
    ACPI_MEMORY_NVS,
    MEMORY_MAPPED_IO,
    MEMORY_MAPPED_IO_PORT_SPACE,
    PAL_CODE,
    PERSISTENT_MEMORY,
}

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct EfiMemoryDescriptor {
    memory_type: EfiMemoryType,
    physical_start: u64,
    virtual_start: u64,
    number_of_pages: u64,
    attribute: u64,
}
impl EfiMemoryDescriptor {
    pub fn memory_type(&self) -> EfiMemoryType {
        self.memory_type
    }
    pub fn number_of_pages(&self) -> u64 {
        self.number_of_pages
    }
    pub fn physical_start(&self) -> u64 {
        self.physical_start
    }
}
impl fmt::Debug for EfiMemoryDescriptor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EfiMemoryDescriptor")
            .field(
                "phys",
                &format_args!(
                    "[{:#014X}-{:#014X})",
                    self.physical_start,
                    self.physical_start + self.number_of_pages * 4096,
                ),
            )
            .field("size", &format_args!("({:8} pages)", self.number_of_pages))
            .field("attr", &format_args!("{:#X}", self.attribute))
            .field("type", &format_args!("{:?}", self.memory_type))
            .finish()
    }
}

#[cfg(test)]
mod memory_descriptor_tests {
    extern crate alloc;

    use super::*;
    use alloc::format;

    #[test_case]
    fn debug_format_shows_the_range_of_addresses() {
        // One of the ranges that QEMU reports: 159 pages from 0x1000.
        let desc = EfiMemoryDescriptor {
            memory_type: EfiMemoryType::CONVENTIONAL_MEMORY,
            physical_start: 0x1000,
            virtual_start: 0,
            number_of_pages: 159,
            attribute: 0xf,
        };
        assert_eq!(
            format!("{desc:?}"),
            "EfiMemoryDescriptor { phys: [0x000000001000-0x0000000A0000), \
             size: (     159 pages), attr: 0xF, type: CONVENTIONAL_MEMORY }"
        );
    }
}

const MEMORY_MAP_BUFFER_SIZE: usize = 0x8000;

#[derive(Clone)]
pub struct MemoryMapHolder {
    memory_map_buffer: [u8; MEMORY_MAP_BUFFER_SIZE],
    memory_map_size: usize,
    map_key: usize,
    descriptor_size: usize,
    descriptor_version: u32,
}
impl MemoryMapHolder {
    pub const fn new() -> MemoryMapHolder {
        MemoryMapHolder {
            memory_map_buffer: [0; MEMORY_MAP_BUFFER_SIZE],
            memory_map_size: MEMORY_MAP_BUFFER_SIZE,
            map_key: 0,
            descriptor_size: 0,
            descriptor_version: 0,
        }
    }
    pub fn iter(&self) -> MemoryMapIterator {
        MemoryMapIterator { map: self, ofs: 0 }
    }
}
impl Default for MemoryMapHolder {
    fn default() -> Self {
        Self::new()
    }
}

pub struct MemoryMapIterator<'a> {
    map: &'a MemoryMapHolder,
    ofs: usize,
}
impl<'a> Iterator for MemoryMapIterator<'a> {
    type Item = &'a EfiMemoryDescriptor;
    fn next(&mut self) -> Option<&'a EfiMemoryDescriptor> {
        if self.ofs >= self.map.memory_map_size {
            None
        } else {
            let e: &EfiMemoryDescriptor = unsafe {
                &*(self.map.memory_map_buffer.as_ptr().add(self.ofs)
                    as *const EfiMemoryDescriptor)
            };
            self.ofs += self.map.descriptor_size;
            Some(e)
        }
    }
}

#[repr(C)]
pub struct EfiBootServicesTable {
    _reserved0: [u64; 7],
    get_memory_map: extern "win64" fn(
        memory_map_size: *mut usize,
        memory_map: *mut u8,
        map_key: *mut usize,
        descriptor_size: *mut usize,
        descriptor_version: *mut u32,
    ) -> EfiStatus,
    allocate_pool: extern "win64" fn(
        pool_type: EfiMemoryType,
        size: usize,
        buffer: *mut *mut u8,
    ) -> EfiStatus,
    _reserved2: [u64; 10],
    handle_protocol: extern "win64" fn(
        handle: EfiHandle,
        protocol: *const EfiGuid,
        interface: *mut *mut EfiVoid,
    ) -> EfiStatus,
    _reserved1: [u64; 9],
    exit_boot_services:
        extern "win64" fn(image_handle: EfiHandle, map_key: usize) -> EfiStatus,

    _reserved4: [u64; 10],
    locate_protocol: extern "win64" fn(
        protocol: *const EfiGuid,
        registration: *const EfiVoid,
        interface: *mut *mut EfiVoid,
    ) -> EfiStatus,
}
impl EfiBootServicesTable {
    pub fn get_memory_map(&self, map: &mut MemoryMapHolder) -> EfiStatus {
        // The firmware takes the size of the buffer here and puts back
        // the size of the map, so set it again on every call.
        map.memory_map_size = MEMORY_MAP_BUFFER_SIZE;
        (self.get_memory_map)(
            &mut map.memory_map_size,
            map.memory_map_buffer.as_mut_ptr(),
            &mut map.map_key,
            &mut map.descriptor_size,
            &mut map.descriptor_version,
        )
    }
    /// Allocates memory that the OS can keep after it has left the boot
    /// services: the memory map reports it as LOADER_DATA, and the
    /// allocator of the OS takes only CONVENTIONAL_MEMORY.
    pub fn allocate_loader_data(
        &self,
        size: usize,
    ) -> Result<&'static mut [u8]> {
        if size == 0 {
            return Ok(&mut []);
        }
        let mut buf = null_mut::<u8>();
        let status =
            (self.allocate_pool)(EfiMemoryType::LOADER_DATA, size, &mut buf);
        if status != EfiStatus::SUCCESS {
            return Err("Failed to allocate memory from the firmware");
        }
        Ok(unsafe {
            buf.write_bytes(0, size);
            slice::from_raw_parts_mut(buf, size)
        })
    }
}
const _: () = assert!(offset_of!(EfiBootServicesTable, get_memory_map) == 56);
const _: () = assert!(offset_of!(EfiBootServicesTable, allocate_pool) == 64);
const _: () = assert!(offset_of!(EfiBootServicesTable, handle_protocol) == 152);
const _: () =
    assert!(offset_of!(EfiBootServicesTable, exit_boot_services) == 232);
const _: () = assert!(offset_of!(EfiBootServicesTable, locate_protocol) == 320);

#[repr(C)]
#[derive(Copy, Clone)]
pub struct EfiConfigurationTable {
    vendor_guid: EfiGuid,
    pub vendor_table: *const u8,
}

#[repr(C)]
pub struct EfiSystemTable {
    _reserved0: [u64; 12],
    boot_services: &'static EfiBootServicesTable,
    number_of_table_entries: usize,
    configuration_table: *const EfiConfigurationTable,
}
const _: () = assert!(offset_of!(EfiSystemTable, boot_services) == 96);
impl EfiSystemTable {
    pub fn boot_services(&self) -> &EfiBootServicesTable {
        self.boot_services
    }
    fn lookup_config_table(
        &self,
        guid: &EfiGuid,
    ) -> Option<EfiConfigurationTable> {
        for i in 0..self.number_of_table_entries {
            let ct = unsafe { &*self.configuration_table.add(i) };
            if ct.vendor_guid == *guid {
                return Some(*ct);
            }
        }
        None
    }
    pub fn acpi_table(&self) -> Option<&'static AcpiRsdpStruct> {
        self.lookup_config_table(&EFI_ACPI_TABLE_GUID)
            .map(|t| unsafe { &*(t.vendor_table as *const AcpiRsdpStruct) })
    }
}

#[repr(C)]
#[derive(Debug)]
struct EfiGraphicsOutputProtocolPixelInfo {
    version: u32,
    pub horizontal_resolution: u32,
    pub vertical_resolution: u32,
    _padding0: [u32; 5],
    pub pixels_per_scan_line: u32,
}
const _: () = assert!(size_of::<EfiGraphicsOutputProtocolPixelInfo>() == 36);

#[repr(C)]
#[derive(Debug)]
struct EfiGraphicsOutputProtocolMode<'a> {
    pub max_mode: u32,
    pub mode: u32,
    pub info: &'a EfiGraphicsOutputProtocolPixelInfo,
    pub size_of_info: u64,
    pub frame_buffer_base: usize,
    pub frame_buffer_size: usize,
}

#[repr(C)]
#[derive(Debug)]
struct EfiGraphicsOutputProtocol<'a> {
    reserved: [u64; 3],
    pub mode: &'a EfiGraphicsOutputProtocolMode<'a>,
}
fn locate_graphic_protocol<'a>(
    efi_system_table: &EfiSystemTable,
) -> Result<&'a EfiGraphicsOutputProtocol<'a>> {
    let mut graphic_output_protocol = null_mut::<EfiGraphicsOutputProtocol>();
    let status = (efi_system_table.boot_services.locate_protocol)(
        &EFI_GRAPHICS_OUTPUT_PROTOCOL_GUID,
        null_mut::<EfiVoid>(),
        &mut graphic_output_protocol as *mut *mut EfiGraphicsOutputProtocol
            as *mut *mut EfiVoid,
    );
    if status != EfiStatus::SUCCESS {
        return Err("Failed to locate graphics output protocol");
    }
    Ok(unsafe { &*graphic_output_protocol })
}

#[repr(C)]
pub struct EfiLoadedImageProtocol {
    _reserved0: [u64; 3],
    device_handle: EfiHandle,
    _reserved1: [u64; 4],
    pub image_base: u64,
    pub image_size: u64,
}
const _: () = assert!(offset_of!(EfiLoadedImageProtocol, device_handle) == 24);
const _: () = assert!(offset_of!(EfiLoadedImageProtocol, image_base) == 64);

pub fn locate_loaded_image_protocol(
    image_handle: EfiHandle,
    efi_system_table: &EfiSystemTable,
) -> Result<&EfiLoadedImageProtocol> {
    let mut graphic_output_protocol = null_mut::<EfiLoadedImageProtocol>();
    let status = (efi_system_table.boot_services.handle_protocol)(
        image_handle,
        &EFI_LOADED_IMAGE_PROTOCOL_GUID,
        &mut graphic_output_protocol as *mut *mut EfiLoadedImageProtocol
            as *mut *mut EfiVoid,
    );
    if status != EfiStatus::SUCCESS {
        return Err("Failed to locate graphics output protocol");
    }
    Ok(unsafe { &*graphic_output_protocol })
}

#[repr(C)]
struct EfiFileProtocol {
    _revision: u64,
    _open: u64,
    close: extern "win64" fn(this: *mut EfiFileProtocol) -> EfiStatus,
}
const _: () = assert!(offset_of!(EfiFileProtocol, close) == 16);

/// A file or a directory that the firmware has opened. The firmware
/// keeps it open until Close() is called, so call it on drop.
pub struct EfiFileHandle {
    protocol: *mut EfiFileProtocol,
}
impl Drop for EfiFileHandle {
    fn drop(&mut self) {
        // Close() closes the handle in all cases: there is no error to
        // handle here.
        let _ = unsafe { ((*self.protocol).close)(self.protocol) };
    }
}

#[repr(C)]
struct EfiSimpleFileSystemProtocol {
    _revision: u64,
    open_volume: extern "win64" fn(
        this: *mut EfiSimpleFileSystemProtocol,
        root: *mut *mut EfiFileProtocol,
    ) -> EfiStatus,
}

/// Opens the root directory of the volume that the OS was loaded from.
pub fn open_root_dir(
    image_handle: EfiHandle,
    efi_system_table: &EfiSystemTable,
) -> Result<EfiFileHandle> {
    let loaded_image =
        locate_loaded_image_protocol(image_handle, efi_system_table)?;
    let mut volume = null_mut::<EfiSimpleFileSystemProtocol>();
    let status = (efi_system_table.boot_services.handle_protocol)(
        loaded_image.device_handle,
        &EFI_SIMPLE_FILE_SYSTEM_PROTOCOL_GUID,
        &mut volume as *mut *mut EfiSimpleFileSystemProtocol
            as *mut *mut EfiVoid,
    );
    if status != EfiStatus::SUCCESS {
        return Err("Failed to locate simple file system protocol");
    }
    let mut root_dir = null_mut::<EfiFileProtocol>();
    let status = unsafe { ((*volume).open_volume)(volume, &mut root_dir) };
    if status != EfiStatus::SUCCESS {
        return Err("Failed to open the volume");
    }
    Ok(EfiFileHandle { protocol: root_dir })
}

#[derive(Clone, Copy)]
pub struct VramBufferInfo {
    buf: *mut u8,
    width: i64,
    height: i64,
    pixels_per_line: i64,
}
impl VramBufferInfo {
    pub const fn null() -> Self {
        Self {
            buf: null_mut(),
            width: 0,
            height: 0,
            pixels_per_line: 0,
        }
    }
}
impl Bitmap for VramBufferInfo {
    fn bytes_per_pixel(&self) -> i64 {
        4
    }
    fn pixels_per_line(&self) -> i64 {
        self.pixels_per_line
    }
    fn width(&self) -> i64 {
        self.width
    }
    fn height(&self) -> i64 {
        self.height
    }
    fn buf_mut(&mut self) -> *mut u8 {
        self.buf
    }
}
#[cfg(test)]
mod vram_buffer_info_tests {
    use super::VramBufferInfo;
    use crate::graphics::fill_rect;
    use crate::graphics::Bitmap;

    #[test_case]
    fn null_vram_has_no_pixel_to_draw_on() {
        let mut vram = VramBufferInfo::null();
        assert!(vram.pixel_at_mut(0, 0).is_none());
        assert!(fill_rect(&mut vram, 0xffffff, 0, 0, 1, 1).is_err());
    }
}

pub fn init_vram(efi_system_table: &EfiSystemTable) -> Result<VramBufferInfo> {
    let gp = locate_graphic_protocol(efi_system_table)?;
    Ok(VramBufferInfo {
        buf: gp.mode.frame_buffer_base as *mut u8,
        width: gp.mode.info.horizontal_resolution as i64,
        height: gp.mode.info.vertical_resolution as i64,
        pixels_per_line: gp.mode.info.pixels_per_scan_line as i64,
    })
}

pub fn exit_from_efi_boot_services(
    image_handle: EfiHandle,
    efi_system_table: &EfiSystemTable,
    memory_map: &mut MemoryMapHolder,
) {
    loop {
        let status = efi_system_table.boot_services.get_memory_map(memory_map);
        assert_eq!(status, EfiStatus::SUCCESS);
        let status = (efi_system_table.boot_services.exit_boot_services)(
            image_handle,
            memory_map.map_key,
        );
        if status == EfiStatus::SUCCESS {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::ptr::addr_of_mut;
    use core::ptr::null;
    use core::sync::atomic::AtomicUsize;
    use core::sync::atomic::Ordering;

    const EFI_INVALID_PARAMETER: EfiStatus = EfiStatus(0x8000_0000_0000_0002);
    const EFI_UNSUPPORTED: EfiStatus = EfiStatus(0x8000_0000_0000_0003);
    const EFI_BUFFER_TOO_SMALL: EfiStatus = EfiStatus(0x8000_0000_0000_0005);
    const EFI_OUT_OF_RESOURCES: EfiStatus = EfiStatus(0x8000_0000_0000_0009);
    const FAKE_POOL_SIZE: usize = 16;
    const FAKE_DISK_IMAGE_HANDLE: EfiHandle = 1;
    const FAKE_DISK_HANDLE: EfiHandle = 2;
    const FAKE_NETWORK_IMAGE_HANDLE: EfiHandle = 3;
    const FAKE_NETWORK_HANDLE: EfiHandle = 4;
    static NEWEST_MAP_KEY: AtomicUsize = AtomicUsize::new(0);
    static ROOT_DIR_CLOSE_COUNT: AtomicUsize = AtomicUsize::new(0);

    // Stands in for the firmware: every call hands out a new map key,
    // and reports the size of the map, which is one descriptor.
    extern "win64" fn fake_get_memory_map(
        memory_map_size: *mut usize,
        _memory_map: *mut u8,
        map_key: *mut usize,
        descriptor_size: *mut usize,
        _descriptor_version: *mut u32,
    ) -> EfiStatus {
        unsafe {
            if *memory_map_size < MEMORY_MAP_BUFFER_SIZE {
                return EFI_BUFFER_TOO_SMALL;
            }
            *memory_map_size = size_of::<EfiMemoryDescriptor>();
            *descriptor_size = size_of::<EfiMemoryDescriptor>();
            *map_key = NEWEST_MAP_KEY.fetch_add(1, Ordering::SeqCst) + 1;
        }
        EfiStatus::SUCCESS
    }
    // Stands in for the firmware: has one small pool of LOADER_DATA,
    // which holds what the last user left in it.
    extern "win64" fn fake_allocate_pool(
        pool_type: EfiMemoryType,
        size: usize,
        buffer: *mut *mut u8,
    ) -> EfiStatus {
        static mut POOL: [u8; FAKE_POOL_SIZE] = [0xAA; FAKE_POOL_SIZE];
        if pool_type != EfiMemoryType::LOADER_DATA || size > FAKE_POOL_SIZE {
            return EFI_OUT_OF_RESOURCES;
        }
        unsafe {
            *buffer = addr_of_mut!(POOL) as *mut u8;
        }
        EfiStatus::SUCCESS
    }
    // Stands in for the firmware: refuses the first map key, as if the
    // memory map had changed after the OS read it.
    extern "win64" fn fake_exit_boot_services(
        _image_handle: EfiHandle,
        map_key: usize,
    ) -> EfiStatus {
        if map_key == 1 {
            EFI_INVALID_PARAMETER
        } else {
            EfiStatus::SUCCESS
        }
    }
    extern "win64" fn fake_close_root_dir(
        _this: *mut EfiFileProtocol,
    ) -> EfiStatus {
        ROOT_DIR_CLOSE_COUNT.fetch_add(1, Ordering::SeqCst);
        EfiStatus::SUCCESS
    }
    static FAKE_ROOT_DIR: EfiFileProtocol = EfiFileProtocol {
        _revision: 0,
        _open: 0,
        close: fake_close_root_dir,
    };
    extern "win64" fn fake_open_volume(
        _this: *mut EfiSimpleFileSystemProtocol,
        root: *mut *mut EfiFileProtocol,
    ) -> EfiStatus {
        unsafe {
            *root = &FAKE_ROOT_DIR as *const EfiFileProtocol as *mut _;
        }
        EfiStatus::SUCCESS
    }
    static FAKE_VOLUME: EfiSimpleFileSystemProtocol =
        EfiSimpleFileSystemProtocol {
            _revision: 0,
            open_volume: fake_open_volume,
        };
    const fn fake_image_loaded_from(
        device_handle: EfiHandle,
    ) -> EfiLoadedImageProtocol {
        EfiLoadedImageProtocol {
            _reserved0: [0; 3],
            device_handle,
            _reserved1: [0; 4],
            image_base: 0,
            image_size: 0,
        }
    }
    static FAKE_DISK_IMAGE: EfiLoadedImageProtocol =
        fake_image_loaded_from(FAKE_DISK_HANDLE);
    static FAKE_NETWORK_IMAGE: EfiLoadedImageProtocol =
        fake_image_loaded_from(FAKE_NETWORK_HANDLE);
    // Stands in for the firmware: knows one image that was loaded from
    // a disk with a file system, and one that came from the network.
    extern "win64" fn fake_handle_protocol(
        handle: EfiHandle,
        protocol: *const EfiGuid,
        interface: *mut *mut EfiVoid,
    ) -> EfiStatus {
        let found = match (handle, unsafe { *protocol }) {
            (FAKE_DISK_IMAGE_HANDLE, EFI_LOADED_IMAGE_PROTOCOL_GUID) => {
                &FAKE_DISK_IMAGE as *const _ as *mut EfiVoid
            }
            (FAKE_NETWORK_IMAGE_HANDLE, EFI_LOADED_IMAGE_PROTOCOL_GUID) => {
                &FAKE_NETWORK_IMAGE as *const _ as *mut EfiVoid
            }
            (FAKE_DISK_HANDLE, EFI_SIMPLE_FILE_SYSTEM_PROTOCOL_GUID) => {
                &FAKE_VOLUME as *const _ as *mut EfiVoid
            }
            _ => return EFI_UNSUPPORTED,
        };
        unsafe {
            *interface = found;
        }
        EfiStatus::SUCCESS
    }
    extern "win64" fn fake_locate_protocol(
        _protocol: *const EfiGuid,
        _registration: *const EfiVoid,
        _interface: *mut *mut EfiVoid,
    ) -> EfiStatus {
        EFI_INVALID_PARAMETER
    }
    static FAKE_BOOT_SERVICES: EfiBootServicesTable = EfiBootServicesTable {
        _reserved0: [0; 7],
        get_memory_map: fake_get_memory_map,
        allocate_pool: fake_allocate_pool,
        _reserved2: [0; 10],
        handle_protocol: fake_handle_protocol,
        _reserved1: [0; 9],
        exit_boot_services: fake_exit_boot_services,
        _reserved4: [0; 10],
        locate_protocol: fake_locate_protocol,
    };

    fn fake_system_table() -> EfiSystemTable {
        EfiSystemTable {
            _reserved0: [0; 12],
            boot_services: &FAKE_BOOT_SERVICES,
            number_of_table_entries: 0,
            configuration_table: null(),
        }
    }

    #[test_case]
    fn efi_status_tells_an_error_from_success() {
        assert_eq!(EfiStatus(0), EfiStatus::SUCCESS);
        assert_ne!(EFI_INVALID_PARAMETER, EfiStatus::SUCCESS);
    }
    #[test_case]
    fn exit_from_efi_boot_services_tries_again_with_a_new_map_key() {
        let mut memory_map = MemoryMapHolder::new();
        exit_from_efi_boot_services(0, &fake_system_table(), &mut memory_map);
        assert_eq!(memory_map.map_key, 2);
        assert_eq!(memory_map.memory_map_size, memory_map.descriptor_size);
    }
    #[test_case]
    fn allocate_loader_data_gives_zeroed_memory_of_the_size() {
        let buf = FAKE_BOOT_SERVICES.allocate_loader_data(FAKE_POOL_SIZE);
        assert_eq!(buf, Ok([0u8; FAKE_POOL_SIZE].as_mut_slice()));
        let buf = FAKE_BOOT_SERVICES.allocate_loader_data(0);
        assert_eq!(buf, Ok([].as_mut_slice()));
    }
    #[test_case]
    fn allocate_loader_data_fails_when_the_firmware_has_no_memory() {
        let buf = FAKE_BOOT_SERVICES.allocate_loader_data(FAKE_POOL_SIZE + 1);
        assert!(buf.is_err());
    }
    #[test_case]
    fn open_root_dir_opens_the_volume_that_the_image_came_from() {
        let root_dir =
            open_root_dir(FAKE_DISK_IMAGE_HANDLE, &fake_system_table())
                .expect("the image came from a disk with a file system");
        assert_eq!(
            root_dir.protocol as *const EfiFileProtocol,
            &FAKE_ROOT_DIR as *const EfiFileProtocol
        );
        let close_count = ROOT_DIR_CLOSE_COUNT.load(Ordering::SeqCst);
        drop(root_dir);
        assert_eq!(
            ROOT_DIR_CLOSE_COUNT.load(Ordering::SeqCst),
            close_count + 1
        );
    }
    #[test_case]
    fn open_root_dir_fails_when_the_image_did_not_come_from_a_volume() {
        let root_dir =
            open_root_dir(FAKE_NETWORK_IMAGE_HANDLE, &fake_system_table());
        assert!(root_dir.is_err());
    }
}
