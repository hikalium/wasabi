extern crate alloc;

use crate::error;
use crate::info;
use crate::mmio::IoBox;
use crate::mmio::Mmio;
use crate::mutex::Mutex;
use crate::result::Result;
use crate::syscall::handle_syscall;
use alloc::boxed::Box;
use core::arch::asm;
use core::arch::global_asm;
use core::fmt;
use core::marker::PhantomData;
use core::mem::offset_of;
use core::mem::size_of;
use core::mem::size_of_val;
use core::mem::ManuallyDrop;
use core::mem::MaybeUninit;
use core::ops::Range;
use core::pin::Pin;
use core::ptr::addr_of;
use core::ptr::read_volatile;
use core::ptr::write_volatile;

pub fn hlt() {
    unsafe { asm!("hlt") }
}

pub fn disable_interrupt() {
    unsafe { asm!("cli") }
}

pub fn enable_interrupt() {
    unsafe { asm!("sti") }
}

pub fn busy_loop_hint() {
    unsafe { asm!("pause") }
}

pub fn read_io_port_u8(port: u16) -> u8 {
    let mut data: u8;
    unsafe {
        asm!("in al, dx",
            out("al") data,
            in("dx") port)
    }
    data
}
pub fn write_io_port_u8(port: u16, data: u8) {
    unsafe {
        asm!("out dx, al",
            in("al") data,
            in("dx") port)
    }
}

pub fn read_cr3() -> *mut PML4 {
    let mut cr3: *mut PML4;
    unsafe {
        asm!("mov rax, cr3",
            out("rax") cr3)
    }
    cr3
}

pub const PAGE_SIZE: usize = 4096;
const ATTR_MASK: u64 = 0xFFF;
const ATTR_PRESENT: u64 = 1 << 0;
const ATTR_WRITABLE: u64 = 1 << 1;
const ATTR_USER: u64 = 1 << 2;
const ATTR_WRITE_THROUGH: u64 = 1 << 3;
const ATTR_CACHE_DISABLE: u64 = 1 << 4;

pub fn round_up_to_multiple_of_page_size(num_bytes: usize) -> Option<usize> {
    if usize::MAX - num_bytes < PAGE_SIZE - 1 {
        None
    } else {
        // Note: the order of calc matters to avoid overflow
        Some((num_bytes + (PAGE_SIZE - 1)) & !(PAGE_SIZE - 1))
    }
}

#[test_case]
fn correctly_round_up_to_page_size_multiple() {
    assert_eq!(round_up_to_multiple_of_page_size(0), Some(0));
    assert_eq!(round_up_to_multiple_of_page_size(1), Some(PAGE_SIZE));
    assert_eq!(
        round_up_to_multiple_of_page_size(PAGE_SIZE - 1),
        Some(PAGE_SIZE)
    );
    assert_eq!(
        round_up_to_multiple_of_page_size(PAGE_SIZE),
        Some(PAGE_SIZE)
    );
    assert_eq!(
        round_up_to_multiple_of_page_size(PAGE_SIZE + 1),
        Some(PAGE_SIZE * 2)
    );
    assert_eq!(
        round_up_to_multiple_of_page_size(PAGE_SIZE * 2 - 1),
        Some(PAGE_SIZE * 2)
    );
    assert_eq!(
        round_up_to_multiple_of_page_size(PAGE_SIZE * 2),
        Some(PAGE_SIZE * 2)
    );
    assert_eq!(
        round_up_to_multiple_of_page_size(PAGE_SIZE * 2 + 1),
        Some(PAGE_SIZE * 3)
    );
    assert_eq!(
        round_up_to_multiple_of_page_size(usize::MAX - PAGE_SIZE),
        Some(usize::MAX - PAGE_SIZE + 1)
    );
    assert_eq!(
        round_up_to_multiple_of_page_size(usize::MAX - PAGE_SIZE + 1),
        Some(usize::MAX - PAGE_SIZE + 1)
    );
    assert_eq!(
        round_up_to_multiple_of_page_size(usize::MAX - PAGE_SIZE + 2),
        None
    );
    assert_eq!(round_up_to_multiple_of_page_size(usize::MAX), None);
}

#[derive(Debug, Copy, Clone)]
#[repr(u64)]
pub enum PageAttr {
    NotPresent = 0,
    ReadWriteKernel = ATTR_PRESENT | ATTR_WRITABLE,
    ReadWriteUser = ATTR_PRESENT | ATTR_WRITABLE | ATTR_USER,
    ReadWriteIo =
        ATTR_PRESENT | ATTR_WRITABLE | ATTR_WRITE_THROUGH | ATTR_CACHE_DISABLE,
}
#[derive(Debug, Eq, PartialEq)]
pub enum TranslationResult {
    PageMapped4K { phys: u64 },
    PageMapped2M { phys: u64 },
    PageMapped1G { phys: u64 },
}

#[repr(transparent)]
pub struct Entry<const LEVEL: usize, NEXT> {
    value: u64,
    next_type: PhantomData<NEXT>,
}
impl<const LEVEL: usize, NEXT> Entry<LEVEL, NEXT> {
    fn read_value(&self) -> u64 {
        self.value
    }
    fn is_present(&self) -> bool {
        (self.read_value() & (1 << 0)) != 0
    }
    fn is_writable(&self) -> bool {
        (self.read_value() & (1 << 1)) != 0
    }
    fn is_user(&self) -> bool {
        (self.read_value() & (1 << 2)) != 0
    }
    fn format(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(
            f,
            "L{}Entry @ {:#p} {{ {:#018X} {}{}{} ",
            LEVEL,
            self,
            self.read_value(),
            if self.is_present() { "P" } else { "N" },
            if self.is_writable() { "W" } else { "R" },
            if self.is_user() { "U" } else { "S" }
        )?;
        write!(f, " }}")
    }
    fn table(&self) -> Result<&NEXT> {
        if self.is_present() {
            Ok(unsafe { &*((self.value & !ATTR_MASK) as *const NEXT) })
        } else {
            Err("Page Not Found")
        }
    }
    fn table_mut(&mut self) -> Result<&mut NEXT> {
        if self.is_present() {
            Ok(unsafe { &mut *((self.value & !ATTR_MASK) as *mut NEXT) })
        } else {
            Err("Page Not Found")
        }
    }
    fn set_page(&mut self, phys: u64, attr: PageAttr) -> Result<()> {
        if phys & ATTR_MASK != 0 {
            Err("phys is not aligned")
        } else {
            self.value = phys | attr as u64;
            Ok(())
        }
    }
    fn populate(&mut self) -> Result<&mut Self> {
        if self.is_present() {
            Err("Page is already populated")
        } else {
            let next: Box<NEXT> =
                Box::new(unsafe { MaybeUninit::zeroed().assume_init() });
            // Code in ring 3 can use a page only if every entry on
            // the way to it has the user bit. Entries that point to
            // the next table allow it, so that the entry of each page
            // alone decides.
            self.value =
                Box::into_raw(next) as u64 | PageAttr::ReadWriteUser as u64;
            Ok(self)
        }
    }
    fn ensure_populated(&mut self) -> Result<&mut Self> {
        if self.is_present() {
            Ok(self)
        } else {
            self.populate()
        }
    }
}
impl<const LEVEL: usize, NEXT> fmt::Display for Entry<LEVEL, NEXT> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        self.format(f)
    }
}
impl<const LEVEL: usize, NEXT> fmt::Debug for Entry<LEVEL, NEXT> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        self.format(f)
    }
}

#[repr(align(4096))]
pub struct Table<const LEVEL: usize, NEXT> {
    entry: [Entry<LEVEL, NEXT>; 512],
}
impl<const LEVEL: usize, NEXT: core::fmt::Debug> Table<LEVEL, NEXT> {
    fn format(&self, f: &mut fmt::Formatter) -> fmt::Result {
        writeln!(f, "L{}Table @ {:#p} {{", LEVEL, self)?;
        for i in 0..512 {
            let e = &self.entry[i];
            if !e.is_present() {
                continue;
            }
            writeln!(f, "  entry[{:3}] = {:?}", i, e)?;
        }
        writeln!(f, "}}")
    }
    const fn index_shift() -> usize {
        (LEVEL - 1) * 9 + 12
    }
    pub fn next_level(&self, index: usize) -> Option<&NEXT> {
        self.entry.get(index).and_then(|e| e.table().ok())
    }
    fn calc_index(&self, addr: u64) -> usize {
        ((addr >> Self::index_shift()) & 0b1_1111_1111) as usize
    }
    /// The entry for `addr`, if code in ring 3 may go through it.
    fn user_entry(&self, addr: u64) -> Option<&Entry<LEVEL, NEXT>> {
        let e = &self.entry[self.calc_index(addr)];
        (e.is_present() && e.is_user()).then_some(e)
    }
}
impl<const LEVEL: usize, NEXT: fmt::Debug> fmt::Debug for Table<LEVEL, NEXT> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        self.format(f)
    }
}

pub type PT = Table<1, [u8; PAGE_SIZE]>;
pub type PD = Table<2, PT>;
pub type PDPT = Table<3, PD>;
pub type PML4 = Table<4, PDPT>;

impl PML4 {
    pub fn new() -> Box<Self> {
        Box::new(Self::default())
    }
    /// True when code in ring 3 may use the page that has `addr`.
    pub fn is_user_page(&self, addr: u64) -> bool {
        let walk = || {
            let pdpt = self.user_entry(addr)?.table().ok()?;
            let pd = pdpt.user_entry(addr)?.table().ok()?;
            let pt = pd.user_entry(addr)?.table().ok()?;
            pt.user_entry(addr)
        };
        // The tables translate the lower 48 bits only.
        addr < (1 << 47) && walk().is_some()
    }
    fn default() -> Self {
        // This is safe since entries filled with 0 is valid.
        unsafe { MaybeUninit::zeroed().assume_init() }
    }
    pub fn create_mapping(
        &mut self,
        virt_start: u64,
        virt_end: u64,
        phys: u64,
        attr: PageAttr,
    ) -> Result<()> {
        let table = self;
        let mut addr = virt_start;
        loop {
            let index = table.calc_index(addr);
            let table = table.entry[index].ensure_populated()?.table_mut()?;
            loop {
                let index = table.calc_index(addr);
                let table =
                    table.entry[index].ensure_populated()?.table_mut()?;
                loop {
                    let index = table.calc_index(addr);
                    let table =
                        table.entry[index].ensure_populated()?.table_mut()?;
                    loop {
                        let index = table.calc_index(addr);
                        let pte = &mut table.entry[index];
                        let phys_addr = phys + addr - virt_start;
                        pte.set_page(phys_addr, attr)?;
                        addr = addr.wrapping_add(PAGE_SIZE as u64);
                        if index + 1 >= (1 << 9) || addr >= virt_end {
                            break;
                        }
                    }
                    if index + 1 >= (1 << 9) || addr >= virt_end {
                        break;
                    }
                }
                if index + 1 >= (1 << 9) || addr >= virt_end {
                    break;
                }
            }
            if index + 1 >= (1 << 9) || addr >= virt_end {
                break;
            }
        }
        Ok(())
    }
}

/// # Safety
/// Anything can happen if the given selector is invalid.
pub unsafe fn write_es(selector: u16) {
    asm!(
	"mov es, ax",
                in("ax") selector)
}
/// # Safety
/// Anything can happen if the CS given is invalid.
pub unsafe fn write_cs(cs: u16) {
    // The MOV instruction CANNOT be used to load the CS register.
    // Use far-jump(ljmp) instead.
    asm!(
	"lea rax, [rip + 2f]", // Target address (label 1 below)
	"push cx", // Construct a far pointer on the stack
	"push rax",
	"ljmp [rsp]",
        "2:",
        "add rsp, 8 + 2", // Cleanup the far pointer on the stack
                in("cx") cs)
}
/// # Safety
/// Anything can happen if the given selector is invalid.
pub unsafe fn write_ss(selector: u16) {
    asm!(
	"mov ss, ax",
                in("ax") selector)
}
/// # Safety
/// Anything can happen if the given selector is invalid.
pub unsafe fn write_ds(ds: u16) {
    asm!(
	"mov ds, ax",
                in("ax") ds)
}
/// # Safety
/// Anything can happen if the given selector is invalid.
pub unsafe fn write_fs(selector: u16) {
    asm!(
	"mov fs, ax",
                in("ax") selector)
}
/// # Safety
/// Anything can happen if the given selector is invalid.
pub unsafe fn write_gs(selector: u16) {
    asm!(
	"mov gs, ax",
                in("ax") selector)
}

#[allow(dead_code)]
#[repr(C)]
#[derive(Clone, Copy)]
struct FPUContenxt {
    data: [u8; 512],
}
#[allow(dead_code)]
#[repr(C)]
#[derive(Clone, Copy)]
struct GeneralRegisterContext {
    rax: u64,
    rdx: u64,
    rbx: u64,
    rbp: u64,
    rsi: u64,
    rdi: u64,
    r8: u64,
    r9: u64,
    r10: u64,
    r11: u64,
    r12: u64,
    r13: u64,
    r14: u64,
    r15: u64,
    rcx: u64,
}
const _: () = assert!(size_of::<GeneralRegisterContext>() == (16 - 1) * 8);
#[allow(dead_code)]
#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct InterruptContext {
    rip: u64,
    cs: u64,
    rflags: u64,
    rsp: u64,
    ss: u64,
}
const _: () = assert!(size_of::<InterruptContext>() == 8 * 5);
#[allow(dead_code)]
#[repr(C)]
#[derive(Clone, Copy)]
struct InterruptInfo {
    // This struct is placed at top of the interrupt stack.
    // Should be aligned on 16-byte boundaries to pass the
    // alignment checks done by FXSAVE / FXRSTOR
    fpu_context: FPUContenxt, // used by FXSAVE / FXRSTOR
    _dummy: u64,
    greg: GeneralRegisterContext,
    error_code: u64,
    ctx: InterruptContext,
}
const _: () = assert!(size_of::<InterruptInfo>() == (16 + 4 + 1) * 8 + 8 + 512);
impl fmt::Debug for InterruptInfo {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(
            f,
            "
        {{
            rip: {:#018X}, CS: {:#06X},
            rsp: {:#018X}, SS: {:#06X},
            rbp: {:#018X},

            rflags:     {:#018X},
            error_code: {:#018X},

            rax: {:#018X}, rcx: {:#018X},
            rdx: {:#018X}, rbx: {:#018X},
            rsi: {:#018X}, rdi: {:#018X},
            r8:  {:#018X}, r9:  {:#018X},
            r10: {:#018X}, r11: {:#018X},
            r12: {:#018X}, r13: {:#018X},
            r14: {:#018X}, r15: {:#018X},
        }}",
            self.ctx.rip,
            self.ctx.cs,
            self.ctx.rsp,
            self.ctx.ss,
            self.greg.rbp,
            self.ctx.rflags,
            self.error_code,
            //
            self.greg.rax,
            self.greg.rcx,
            self.greg.rdx,
            self.greg.rbx,
            //
            self.greg.rsi,
            self.greg.rdi,
            //
            self.greg.r8,
            self.greg.r9,
            self.greg.r10,
            self.greg.r11,
            self.greg.r12,
            self.greg.r13,
            self.greg.r14,
            self.greg.r15,
        )
    }
}

// SDM Vol.3: 6.14.2 64-Bit Mode Stack Frame
// In IA-32e mode, the RSP is aligned to a 16-byte boundary
// before pushing the stack frame

/// This generates interrupt_entrypointN()
/// Generated asm will be looks like this:
/// ```
/// .global interrupt_entrypointN
///    interrupt_entrypointN:
///    push 0 // No error code
///    push rcx // Save rcx first to reuse
///    mov rcx, N // INT#
///    jmp inthandler_common
/// ```
macro_rules! interrupt_entrypoint {
    ($index:literal) => {
        global_asm!(concat!(
            ".global interrupt_entrypoint",
            stringify!($index),
            "\n",
            "interrupt_entrypoint",
            stringify!($index),
            ":\n",
            "push 0 // No error code\n",
            "push rcx // Save rcx first to reuse\n",
            "mov rcx, ",
            stringify!($index),
            "\n",
            "jmp inthandler_common"
        ));
    };
}
macro_rules! interrupt_entrypoint_with_ecode {
    ($index:literal) => {
        global_asm!(concat!(
            ".global interrupt_entrypoint",
            stringify!($index),
            "\n",
            "interrupt_entrypoint",
            stringify!($index),
            ":\n",
            "push rcx // Save rcx first to reuse\n",
            "mov rcx, ",
            stringify!($index),
            "\n",
            "jmp inthandler_common"
        ));
    };
}

// [sdm_vol3] Table 6-1 tells which exceptions push an error code.
interrupt_entrypoint!(0);
interrupt_entrypoint!(1);
interrupt_entrypoint!(3);
interrupt_entrypoint!(4);
interrupt_entrypoint!(5);
interrupt_entrypoint!(6);
interrupt_entrypoint!(7);
interrupt_entrypoint_with_ecode!(8);
interrupt_entrypoint_with_ecode!(10);
interrupt_entrypoint_with_ecode!(11);
interrupt_entrypoint_with_ecode!(12);
interrupt_entrypoint_with_ecode!(13);
interrupt_entrypoint_with_ecode!(14);
interrupt_entrypoint!(16);
interrupt_entrypoint_with_ecode!(17);
interrupt_entrypoint!(19);
interrupt_entrypoint!(32);

extern "sysv64" {
    fn interrupt_entrypoint0();
    fn interrupt_entrypoint1();
    fn interrupt_entrypoint3();
    fn interrupt_entrypoint4();
    fn interrupt_entrypoint5();
    fn interrupt_entrypoint6();
    fn interrupt_entrypoint7();
    fn interrupt_entrypoint8();
    fn interrupt_entrypoint10();
    fn interrupt_entrypoint11();
    fn interrupt_entrypoint12();
    fn interrupt_entrypoint13();
    fn interrupt_entrypoint14();
    fn interrupt_entrypoint16();
    fn interrupt_entrypoint17();
    fn interrupt_entrypoint19();
    fn interrupt_entrypoint32();
}

global_asm!(
    r#"
.global inthandler_common
inthandler_common:
    // General purpose registers (except rsp and rcx)
    push r15
    push r14
    push r13
    push r12
    push r11
    push r10
    push r9
    push r8
    push rdi
    push rsi
    push rbp
    push rbx
    push rdx
    push rax
    // FPU State
    sub rsp, 512 + 8
    fxsave64[rsp]
    // 1st parameter: pointer to the saved CPU state
    mov rdi, rsp
    // Align the stack to 16-bytes boundary
    mov rbp, rsp
    and rsp, -16
    // 2nd parameter: Int#
    mov rsi, rcx
    // The code that was stopped may be an app, which can leave DF
    // set. The compiler expects that it is clear in a function.
    cld

    call inthandler

    mov rsp, rbp
    //
    fxrstor64[rsp]
    add rsp, 512 + 8
    //
    pop rax
    pop rdx
    pop rbx
    pop rbp
    pop rsi
    pop rdi
    pop r8
    pop r9
    pop r10
    pop r11
    pop r12
    pop r13
    pop r14
    pop r15
    //
    pop rcx
    add rsp, 8 // for Error Code
    iretq
"#
);

pub fn read_cr2() -> u64 {
    let mut cr2: u64;
    unsafe {
        asm!("mov rax, cr2",
            out("rax") cr2)
    }
    cr2
}

#[no_mangle]
extern "sysv64" fn inthandler(info: &InterruptInfo, index: usize) {
    if index == 32 {
        LocalApic::set_bsp_timer_count(10000);
        LocalApic::bsp_notify_end_of_interrupt();
        return;
    }
    error!("Interrupt Info: {:?}", info);
    error!("Exception {index:#04X}: ");
    // The lowest two bits of CS are the privilege level of the code
    // that was running. Ring 3 means that an app caused this.
    let from_app = info.ctx.cs & 3 == 3;
    match index {
        0 => {
            error!("Divide Error");
        }
        3 => {
            error!("Breakpoint");
            return;
        }
        6 => {
            error!("Invalid Opcode");
        }
        8 => {
            error!("Double Fault");
        }
        13 => {
            error!("General Protection Fault");
            let rip = info.ctx.rip;
            // An app can jump to any address, also to one that no
            // memory is at. Reading there would be one more fault,
            // this time in the OS, so read only what the app itself
            // could read.
            if !from_app || is_user_range(rip, 16) {
                error!("Bytes @ RIP({rip:#018X}):");
                let rip = rip as *const u8;
                let bytes = unsafe { core::slice::from_raw_parts(rip, 16) };
                error!("  = {bytes:02X?}");
            }
        }
        14 => {
            error!("Page Fault");
            error!("CR2={:#018X}", read_cr2());
            error!(
                "Caused by: A {} mode {} on a {} page, page structures are {}",
                if info.error_code & 0b0000_0100 != 0 {
                    "user"
                } else {
                    "supervisor"
                },
                if info.error_code & 0b0001_0000 != 0 {
                    "instruction fetch"
                } else if info.error_code & 0b0010 != 0 {
                    "data write"
                } else {
                    "data read"
                },
                if info.error_code & 0b0001 != 0 {
                    "present"
                } else {
                    "non-present"
                },
                if info.error_code & 0b1000 != 0 {
                    "invalid"
                } else {
                    "valid"
                },
            );
        }
        _ => {
            error!("Not handled");
        }
    }
    if from_app {
        // Stop the app and let the OS go on.
        leave_user_mode(AppExit::Exception(index));
    }
    panic!("fatal exception");
}

#[no_mangle]
extern "sysv64" fn int_handler_unimplemented() {
    panic!("unexpected interrupt!");
}

// PDDRTTTT (TTTT: type, R: reserved, D: DPL, P: present)
pub const BIT_FLAGS_INTGATE: u8 = 0b0000_1110u8;
pub const BIT_FLAGS_PRESENT: u8 = 0b1000_0000u8;
pub const BIT_FLAGS_DPL0: u8 = 0 << 5;
pub const BIT_FLAGS_DPL3: u8 = 3 << 5;

#[repr(u8)]
#[derive(Copy, Clone)]
enum IdtAttr {
    // Without _NotPresent value, MaybeUninit::zeroed() on
    // this struct will be undefined behavior.
    _NotPresent = 0,
    IntGateDPL0 = BIT_FLAGS_INTGATE | BIT_FLAGS_PRESENT | BIT_FLAGS_DPL0,
    IntGateDPL3 = BIT_FLAGS_INTGATE | BIT_FLAGS_PRESENT | BIT_FLAGS_DPL3,
}

#[repr(C, packed)]
#[allow(dead_code)]
#[derive(Copy, Clone)]
pub struct IdtDescriptor {
    offset_low: u16,
    segment_selector: u16,
    ist_index: u8,
    attr: IdtAttr,
    offset_mid: u16,
    offset_high: u32,
    _reserved: u32,
}
const _: () = assert!(size_of::<IdtDescriptor>() == 16);
impl IdtDescriptor {
    fn new(
        segment_selector: u16,
        ist_index: u8,
        attr: IdtAttr,
        f: unsafe extern "sysv64" fn(),
    ) -> Self {
        let handler_addr = f as *const unsafe extern "sysv64" fn() as usize;
        Self {
            offset_low: handler_addr as u16,
            offset_mid: (handler_addr >> 16) as u16,
            offset_high: (handler_addr >> 32) as u32,
            segment_selector,
            ist_index,
            attr,
            _reserved: 0,
        }
    }
}

#[allow(dead_code)]
#[repr(C, packed)]
#[derive(Debug)]
struct IdtrParameters {
    limit: u16,
    base: *const IdtDescriptor,
}
const _: () = assert!(size_of::<IdtrParameters>() == 10);
const _: () = assert!(offset_of!(IdtrParameters, base) == 2);

pub struct Idt {
    #[allow(dead_code)]
    entries: Pin<Box<[IdtDescriptor; 0x100]>>,
}
impl Idt {
    pub fn new(segment_selector: u16) -> Self {
        let mut entries = [IdtDescriptor::new(
            segment_selector,
            1,
            IdtAttr::IntGateDPL0,
            int_handler_unimplemented,
        ); 0x100];
        entries[3] = IdtDescriptor::new(
            segment_selector,
            1,
            // Set DPL=3 to allow user land to make this interrupt (e.g. via
            // int3 op)
            IdtAttr::IntGateDPL3,
            interrupt_entrypoint3,
        );
        entries[6] = IdtDescriptor::new(
            segment_selector,
            1,
            IdtAttr::IntGateDPL0,
            interrupt_entrypoint6,
        );
        entries[8] = IdtDescriptor::new(
            segment_selector,
            2,
            IdtAttr::IntGateDPL0,
            interrupt_entrypoint8,
        );
        entries[13] = IdtDescriptor::new(
            segment_selector,
            1,
            IdtAttr::IntGateDPL0,
            interrupt_entrypoint13,
        );
        entries[14] = IdtDescriptor::new(
            segment_selector,
            1,
            IdtAttr::IntGateDPL0,
            interrupt_entrypoint14,
        );
        entries[32] = IdtDescriptor::new(
            segment_selector,
            1,
            IdtAttr::IntGateDPL0,
            interrupt_entrypoint32,
        );
        // The other exceptions that the code that runs can cause. An
        // app can cause them too, for example by a division by zero.
        // Without these entries they would end up in
        // int_handler_unimplemented(), which stops the whole OS.
        let others: [(usize, unsafe extern "sysv64" fn()); 11] = [
            (0, interrupt_entrypoint0),
            (1, interrupt_entrypoint1),
            (4, interrupt_entrypoint4),
            (5, interrupt_entrypoint5),
            (7, interrupt_entrypoint7),
            (10, interrupt_entrypoint10),
            (11, interrupt_entrypoint11),
            (12, interrupt_entrypoint12),
            (16, interrupt_entrypoint16),
            (17, interrupt_entrypoint17),
            (19, interrupt_entrypoint19),
        ];
        for (index, entrypoint) in others {
            entries[index] = IdtDescriptor::new(
                segment_selector,
                1,
                IdtAttr::IntGateDPL0,
                entrypoint,
            );
        }
        let limit = size_of_val(&entries) as u16;
        let entries = Box::pin(entries);
        let params = IdtrParameters {
            limit,
            base: entries.as_ptr(),
        };
        info!("Loading IDT: {params:?}");
        // SAFETY: This is safe since it loads a valid IDT that is constructed
        // in the code just above
        unsafe {
            asm!("lidt [rcx]",
                in("rcx") &params);
        }
        Self { entries }
    }
}

#[repr(C, packed)]
struct TaskStateSegment64Inner {
    _reserved0: u32,
    _rsp: [u64; 3], // for switch into ring0-2
    _ist: [u64; 8], // ist[1]~ist[7] (ist[0] is reserved)
    _reserved1: [u16; 5],
    _io_map_base_addr: u16,
}
const _: () = assert!(size_of::<TaskStateSegment64Inner>() == 104);

pub struct TaskStateSegment64 {
    inner: Pin<Box<TaskStateSegment64Inner>>,
}
impl TaskStateSegment64 {
    pub fn phys_addr(&self) -> u64 {
        self.inner.as_ref().get_ref() as *const TaskStateSegment64Inner as u64
    }
    unsafe fn alloc_interrupt_stack() -> u64 {
        const HANDLER_STACK_SIZE: usize = 64 * 1024;
        let stack = Box::new([0u8; HANDLER_STACK_SIZE]);
        let rsp = unsafe { stack.as_ptr().add(HANDLER_STACK_SIZE) as u64 };
        core::mem::forget(stack);
        // now, no one except us own the region since it is forgotten by the
        // allocator ;)
        rsp
    }
    pub fn new() -> Self {
        let rsp0 = unsafe { Self::alloc_interrupt_stack() };
        let mut ist = [0u64; 8];
        for ist in ist[1..=7].iter_mut() {
            *ist = unsafe { Self::alloc_interrupt_stack() };
        }
        let tss64 = TaskStateSegment64Inner {
            _reserved0: 0,
            _rsp: [rsp0, 0, 0],
            _ist: ist,
            _reserved1: [0; 5],
            // [sdm_vol1] 19.5.2: with this offset at or after the
            // limit of the TSS, there is no I/O permission bit map,
            // and every I/O instruction of an app is refused. With 0
            // the CPU would take the TSS itself as that bit map.
            _io_map_base_addr: size_of::<TaskStateSegment64Inner>() as u16,
        };
        let this = Self {
            inner: Box::pin(tss64),
        };
        info!("TSS64 created @ {:#X}", this.phys_addr(),);
        this
    }
}
impl Drop for TaskStateSegment64 {
    fn drop(&mut self) {
        panic!("TSS64 being dropped!");
    }
}

pub fn init_exceptions() -> (GdtWrapper, Idt) {
    let gdt = GdtWrapper::default();
    gdt.load();
    unsafe {
        write_cs(KERNEL_CS);
        write_ss(KERNEL_DS);
        write_es(KERNEL_DS);
        write_ds(KERNEL_DS);
        write_fs(KERNEL_DS);
        write_gs(KERNEL_DS);
    }
    let idt = Idt::new(KERNEL_CS);
    (gdt, idt)
}

pub const BIT_TYPE_DATA: u64 = 0b10u64 << 43;
pub const BIT_TYPE_CODE: u64 = 0b11u64 << 43;

pub const BIT_PRESENT: u64 = 1u64 << 47;
pub const BIT_CS_LONG_MODE: u64 = 1u64 << 53;
pub const BIT_CS_READABLE: u64 = 1u64 << 53;
pub const BIT_DS_WRITABLE: u64 = 1u64 << 41;
pub const BIT_DPL0: u64 = 0u64 << 45;
pub const BIT_DPL3: u64 = 3u64 << 45;

#[repr(u64)]
enum GdtAttr {
    KernelCode =
        BIT_TYPE_CODE | BIT_PRESENT | BIT_CS_LONG_MODE | BIT_CS_READABLE,
    KernelData = BIT_TYPE_DATA | BIT_PRESENT | BIT_DS_WRITABLE,
    User64Code = BIT_TYPE_CODE
        | BIT_PRESENT
        | BIT_CS_LONG_MODE
        | BIT_CS_READABLE
        | BIT_DPL3,
    UserData = BIT_TYPE_DATA | BIT_PRESENT | BIT_DS_WRITABLE | BIT_DPL3,
}

#[allow(dead_code)]
#[repr(C, packed)]
struct GdtrParameters {
    limit: u16,
    base: *const Gdt,
}

pub const KERNEL_CS: u16 = 1 << 3;
pub const KERNEL_DS: u16 = 2 << 3;
pub const TSS64_SEL: u16 = 3 << 3;
// SYSRET takes the segments of ring 3 from three entries in a row:
// the code segment for 32-bit apps, the stack segment, and the code
// segment for 64-bit apps. The TSS descriptor is as large as two
// entries, so these come at index 5 and later. The lowest two bits of
// a selector are the privilege level that it asks for (RPL).
pub const USER32_CS: u16 = 5 << 3 | 3;
pub const USER_DS: u16 = 6 << 3 | 3;
pub const USER64_CS: u16 = 7 << 3 | 3;

#[allow(dead_code)]
#[repr(C, packed)]
pub struct Gdt {
    null_segment: GdtSegmentDescriptor,
    kernel_code_segment: GdtSegmentDescriptor,
    kernel_data_segment: GdtSegmentDescriptor,
    task_state_segment: TaskStateSegment64Descriptor,
    user_code_segment_32: GdtSegmentDescriptor,
    user_data_segment: GdtSegmentDescriptor,
    user_code_segment_64: GdtSegmentDescriptor,
}
const _: () = assert!(size_of::<Gdt>() == 64);
const _: () =
    assert!(offset_of!(Gdt, task_state_segment) == (TSS64_SEL & !7) as usize);
const _: () =
    assert!(offset_of!(Gdt, user_code_segment_32) == (USER32_CS & !7) as usize);
const _: () =
    assert!(offset_of!(Gdt, user_data_segment) == (USER_DS & !7) as usize);
const _: () =
    assert!(offset_of!(Gdt, user_code_segment_64) == (USER64_CS & !7) as usize);

#[allow(dead_code)]
pub struct GdtWrapper {
    inner: Pin<Box<Gdt>>,
    tss64: TaskStateSegment64,
}

impl GdtWrapper {
    pub fn load(&self) {
        let params = GdtrParameters {
            limit: (size_of::<Gdt>() - 1) as u16,
            base: self.inner.as_ref().get_ref() as *const Gdt,
        };
        info!("Loading GDT @ {:#018X}", params.base as u64);
        // SAFETY: This is safe since it is loading a valid GDT just constructed
        // in the above
        unsafe {
            asm!("lgdt [rcx]",
                in("rcx") &params);
        }
        info!("Loading TSS ( selector = {:#X} )", TSS64_SEL);
        unsafe {
            asm!("ltr cx",
                in("cx") TSS64_SEL);
        }
    }
}
impl Default for GdtWrapper {
    fn default() -> Self {
        let tss64 = TaskStateSegment64::new();
        let gdt = Gdt {
            null_segment: GdtSegmentDescriptor::null(),
            kernel_code_segment: GdtSegmentDescriptor::new(GdtAttr::KernelCode),
            kernel_data_segment: GdtSegmentDescriptor::new(GdtAttr::KernelData),
            task_state_segment: TaskStateSegment64Descriptor::new(
                tss64.phys_addr(),
            ),
            // WasabiOS runs no 32-bit apps, so this entry stays empty.
            user_code_segment_32: GdtSegmentDescriptor::null(),
            user_data_segment: GdtSegmentDescriptor::new(GdtAttr::UserData),
            user_code_segment_64: GdtSegmentDescriptor::new(
                GdtAttr::User64Code,
            ),
        };
        let gdt = Box::pin(gdt);
        GdtWrapper { inner: gdt, tss64 }
    }
}

pub struct GdtSegmentDescriptor {
    value: u64,
}
impl GdtSegmentDescriptor {
    const fn null() -> Self {
        Self { value: 0 }
    }
    const fn new(attr: GdtAttr) -> Self {
        Self { value: attr as u64 }
    }
}
impl fmt::Display for GdtSegmentDescriptor {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{:#18X}", self.value)
    }
}

#[repr(C, packed)]
#[allow(dead_code)]
struct TaskStateSegment64Descriptor {
    limit_low: u16,
    base_low: u16,
    base_mid_low: u8,
    attr: u16,
    base_mid_high: u8,
    base_high: u32,
    reserved: u32,
}
impl TaskStateSegment64Descriptor {
    const fn new(base_addr: u64) -> Self {
        Self {
            // The limit is the offset of the last byte, counted in
            // bytes: the G bit of attr, which would make it count
            // pages of 4 KiB, is clear.
            limit_low: size_of::<TaskStateSegment64Inner>() as u16 - 1,
            base_low: (base_addr & 0xffff) as u16,
            base_mid_low: ((base_addr >> 16) & 0xff) as u8,
            attr: 0b0000_0000_1000_1001,
            base_mid_high: ((base_addr >> 24) & 0xff) as u8,
            base_high: ((base_addr >> 32) & 0xffffffff) as u32,
            reserved: 0,
        }
    }
}
const _: () = assert!(size_of::<TaskStateSegment64Descriptor>() == 16);

global_asm!(
    r#"
// fn asm_switch_context(from: *mut u64, to: u64)
// Stops the code that calls this, and goes on with the code that was
// stopped with RSP = `to`. Writes RSP of the caller to `*from`, so
// that another call can come back here.
.global asm_switch_context
asm_switch_context:
    // The registers that a function must keep for its caller. The
    // caller knows that a call may change the others.
    push rbx
    push rbp
    push r12
    push r13
    push r14
    push r15
    // RFLAGS too: each side keeps its own flags, such as the one that
    // says whether interrupts are enabled.
    pushfq
    mov [rdi], rsp
    mov rsp, rsi
    // The other code has pushed the same registers when it stopped.
    popfq
    pop r15
    pop r14
    pop r13
    pop r12
    pop rbp
    pop rbx
    // The address to return to is on the new stack too, so this
    // returns to the code that was stopped.
    ret
"#
);
extern "sysv64" {
    fn asm_switch_context(from: *mut u64, to: u64);
}

/// Prepares the stack whose top is `stack_top`, so that the first
/// switch_context() to it starts `entry`. Returns RSP to switch to.
///
/// # Safety
/// The 10 words below `stack_top` must be memory that can be written.
pub unsafe fn new_context(
    stack_top: u64,
    entry: extern "sysv64" fn() -> !,
) -> u64 {
    // What asm_switch_context takes from the stack: RFLAGS, 6
    // registers and the address to return to. In RFLAGS, only bit 1
    // is set, which is always 1: interrupts are disabled, as they are
    // while the OS runs its tasks. A function expects that RSP + 8 is
    // a multiple of 16 when it starts, so one more word is left above.
    let frame = [0x2, 0, 0, 0, 0, 0, 0, entry as usize as u64, 0];
    let rsp = (stack_top & !0xf) - 8 - size_of_val(&frame) as u64;
    unsafe { (rsp as *mut [u64; 9]).write(frame) }
    rsp
}

/// Stops the code that runs now, and goes on with the code that was
/// stopped with RSP = `to`: the one that new_context() has prepared,
/// or the one that has called this before. RSP of the caller is
/// written to `*from`. This returns when some code switches to it.
///
/// # Safety
/// `to` must come from new_context() or from an earlier call of this,
/// and nothing must have switched to it since then.
pub unsafe fn switch_context(from: *mut u64, to: u64) {
    unsafe { asm_switch_context(from, to) }
}

/// Why an app stopped running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppExit {
    /// The CPU raised the exception with this number in the app.
    Exception(usize),
    /// The app asked to end with this code.
    Exited(i64),
}
static APP_EXIT: Mutex<Option<AppExit>> = Mutex::new(None);
// RSP of the OS while an app runs. 0 means that no app is running.
static mut OS_RSP: u64 = 0;

global_asm!(
    r#"
// fn asm_enter_user_mode(entry: u64, stack: u64)
// Starts to run the code at `entry` in ring 3 with RSP = `stack`.
// Returns when asm_leave_user_mode is run.
.global asm_enter_user_mode
asm_enter_user_mode:
    // Keep what the caller expects to be kept, since the app is free
    // to change every register.
    push rbx
    push rbp
    push r12
    push r13
    push r14
    push r15
    pushfq
    mov [rip + {os_rsp}], rsp
    mov ax, {user_ds}
    mov ds, ax
    mov es, ax
    mov fs, ax
    mov gs, ax
    // IRETQ takes RIP, CS, RFLAGS, RSP and SS from the stack. Put there
    // the values for the app, as if an interrupt had stopped it.
    push {user_ds}   // SS
    push rsi         // RSP
    push 0x202       // RFLAGS: interrupts are enabled
    push {user_cs}   // CS
    push rdi         // RIP
    // Do not show the app what the OS had in the registers.
    xor eax, eax
    xor ecx, ecx
    xor edx, edx
    xor ebx, ebx
    xor ebp, ebp
    xor esi, esi
    xor edi, edi
    xor r8d, r8d
    xor r9d, r9d
    xor r10d, r10d
    xor r11d, r11d
    xor r12d, r12d
    xor r13d, r13d
    xor r14d, r14d
    xor r15d, r15d
    iretq

// Goes back to the OS: asm_enter_user_mode returns to its caller.
// Jump here in ring 0. The stack at that time is thrown away.
.global asm_leave_user_mode
asm_leave_user_mode:
    mov rsp, [rip + {os_rsp}]
    mov qword ptr [rip + {os_rsp}], 0
    mov ax, {kernel_ds}
    mov ss, ax
    mov ds, ax
    mov es, ax
    mov fs, ax
    mov gs, ax
    popfq
    pop r15
    pop r14
    pop r13
    pop r12
    pop rbp
    pop rbx
    ret
"#,
    os_rsp = sym OS_RSP,
    user_cs = const USER64_CS,
    user_ds = const USER_DS,
    kernel_ds = const KERNEL_DS,
);
extern "sysv64" {
    fn asm_enter_user_mode(entry: u64, stack: u64);
    fn asm_leave_user_mode() -> !;
}

/// Runs the code at `entry` in ring 3 on the stack whose top is
/// `stack_top`, and returns why it stopped. Both must be in pages
/// that allow user access.
///
/// # Safety
/// The code at `entry` runs with the lowest privilege, but it still
/// can do anything that the page table and the system calls allow.
pub unsafe fn run_in_user_mode(entry: u64, stack_top: u64) -> Result<AppExit> {
    if unsafe { addr_of!(OS_RSP).read() } != 0 {
        return Err("Another app is running");
    }
    // A function expects that RSP + 8 is a multiple of 16 when it
    // starts, since a call has pushed the address to return to.
    let stack = (stack_top & !0xf) - 8;
    unsafe { asm_enter_user_mode(entry, stack) }
    APP_EXIT.lock().take().ok_or("App stopped with no reason")
}

/// Stops the app that is running, and makes run_in_user_mode return
/// `reason`. Call this in ring 0 while the app is stopped at an
/// exception or a system call. It does not return, so the caller must
/// not hold a lock or anything else that has to be dropped.
pub fn leave_user_mode(reason: AppExit) -> ! {
    *APP_EXIT.lock() = Some(reason);
    unsafe { asm_leave_user_mode() }
}

/// The registers of the app at a SYSCALL, in the order that
/// asm_syscall_entry pushes them.
#[repr(C)]
pub struct SyscallContext {
    fpu: FPUContenxt,
    pub rax: u64,
    pub rdx: u64,
    pub rsi: u64,
    pub rdi: u64,
    pub r8: u64,
    pub r9: u64,
    pub r10: u64,
    rip: u64,
    rflags: u64,
    rsp: u64,
}
const _: () = assert!(size_of::<SyscallContext>() == 512 + 10 * 8);
// RSP of the app, kept here only while the stack is being switched.
static mut APP_RSP: u64 = 0;

global_asm!(
    r#"
// SYSCALL in ring 3 jumps here, in ring 0. It has put RIP of the app
// into RCX and RFLAGS into R11, and has masked the interrupts.
.global asm_syscall_entry
asm_syscall_entry:
    // RSP is still that of the app. Switch to the stack of the OS,
    // right below what asm_enter_user_mode has pushed.
    mov [rip + {app_rsp}], rsp
    mov rsp, [rip + {os_rsp}]
    push qword ptr [rip + {app_rsp}]
    push r11 // RFLAGS
    push rcx // RIP
    // An app expects that a system call changes RAX, RCX and R11 only.
    // The Rust code below keeps RBX, RBP and R12-R15, so save the rest.
    push r10
    push r9
    push r8
    push rdi
    push rsi
    push rdx
    push rax
    sub rsp, 512
    fxsave64 [rsp]
    // 1st parameter: pointer to the saved registers
    mov rdi, rsp
    call syscall_entry
    fxrstor64 [rsp]
    add rsp, 512
    pop rax
    pop rdx
    pop rsi
    pop rdi
    pop r8
    pop r9
    pop r10
    pop rcx
    pop r11
    pop rsp
    // SYSRETQ goes back to ring 3: RIP from RCX and RFLAGS from R11.
    sysretq
"#,
    os_rsp = sym OS_RSP,
    app_rsp = sym APP_RSP,
);
extern "sysv64" {
    fn asm_syscall_entry();
}

#[no_mangle]
extern "sysv64" fn syscall_entry(ctx: &mut SyscallContext) {
    let args = [ctx.rsi, ctx.rdi, ctx.r8, ctx.r9, ctx.r10];
    ctx.rax = handle_syscall(ctx.rdx, &args);
}

/// Makes the SYSCALL instruction usable, with asm_syscall_entry as
/// the place it jumps to.
pub fn init_syscall() {
    // SYSCALL takes CS from bits 47:32 of STAR, and SS is the entry
    // next to it. SYSRET to 64-bit code takes SS from the entry next
    // to bits 63:48, and CS from the one after that. Its RPL becomes 3
    // whatever is written here.
    let star = (KERNEL_CS as u64) << 32 | ((USER32_CS & !3) as u64) << 48;
    const RFLAGS_TF: u64 = 1 << 8;
    const RFLAGS_IF: u64 = 1 << 9;
    const RFLAGS_DF: u64 = 1 << 10;
    const EFER_SCE: u64 = 1 << 0;
    // SAFETY: These are the values that the GDT and asm_syscall_entry
    // are made for.
    unsafe {
        write_msr(msr::MSR_STAR, star);
        write_msr(msr::MSR_LSTAR, asm_syscall_entry as *const () as u64);
        // The bits set here are cleared in RFLAGS on SYSCALL. Without
        // IF, no interrupt comes while the stack is being switched.
        // Without DF, the string instructions in the code of the OS
        // go forward, as the compiler expects, whatever the app has
        // left there. Without TF, the CPU does not stop the OS after
        // each instruction with a debug exception when the app has
        // asked for that: a privilege change alone does not clear TF
        // ([sdm_vol3] 18.3.1.4).
        write_msr(msr::MSR_FMASK, RFLAGS_TF | RFLAGS_IF | RFLAGS_DF);
        // SYSCALL is an undefined instruction until SCE is set.
        write_msr(msr::MSR_EFER, read_msr(msr::MSR_EFER) | EFER_SCE);
    }
}

pub fn trigger_debug_interrupt() {
    unsafe { asm!("int3") }
}

/// # Safety
/// Writing to CR3 can causes any exceptions so it is
/// programmer's responsibility to setup correct page tables.
#[no_mangle]
pub unsafe fn write_cr3(table: *const PML4) {
    asm!("mov cr3, rax",
            in("rax") table)
}

pub fn flush_tlb() {
    unsafe {
        write_cr3(read_cr3());
    }
}

/// # Safety
/// This will create a mutable reference to the page table structure
/// So is is programmer's responsibility to ensure that at most one
/// instance of the reference exist at every moment.
pub unsafe fn take_current_page_table() -> ManuallyDrop<Box<PML4>> {
    ManuallyDrop::new(Box::from_raw(read_cr3()))
}
/// # Safety
/// This function sets the CR3 value so that anything bad can happen.
pub unsafe fn put_current_page_table(mut table: ManuallyDrop<Box<PML4>>) {
    // Set CR3 to reflect the updates and drop TLB caches.
    write_cr3(Box::into_raw(ManuallyDrop::take(&mut table)))
}
/// # Safety
/// This function modifies the page table as callback does, so
/// anything bad can happen if there are some mistakes.
pub unsafe fn with_current_page_table<F>(callback: F)
where
    F: FnOnce(&mut PML4),
{
    let mut table = take_current_page_table();
    callback(&mut table);
    put_current_page_table(table)
}

/// Changes the attribute of the pages in `start..end`, which are
/// mapped to the same physical addresses.
pub fn set_page_attr(start: u64, end: u64, attr: PageAttr) {
    unsafe {
        with_current_page_table(|pt| {
            pt.create_mapping(start, end, start, attr)
                .expect("Failed to create mapping")
        })
    }
}

/// True when code in ring 3 may use every byte of the `len` bytes
/// from `start`.
pub fn is_user_range(start: u64, len: u64) -> bool {
    let Some(end) = start.checked_add(len) else {
        return false;
    };
    // SAFETY: The table is only read here, and nothing changes it
    // while this function runs.
    let table = unsafe { &*read_cr3() };
    let mut page = start & !(PAGE_SIZE as u64 - 1);
    while page < end {
        if !table.is_user_page(page) {
            return false;
        }
        page += PAGE_SIZE as u64;
    }
    true
}

pub fn disable_cache<T: Sized>(io_box: &IoBox<T>) {
    let region = io_box.as_ref();
    let vstart = region as *const T as u64;
    let vend = vstart + size_of_val(region) as u64;
    unsafe {
        with_current_page_table(|pt| {
            pt.create_mapping(vstart, vend, vstart, PageAttr::ReadWriteIo)
                .expect("Failed to create mapping")
        })
    }
}

pub fn disable_cache_slice<T>(slice: &[T]) {
    let Range { start, end } = slice.as_ptr_range();
    info!("Setting range {start:#p}..{end:#p} as ReadWriteIo");
    let start = start as u64;
    let end = end as u64;
    unsafe {
        with_current_page_table(|pt| {
            pt.create_mapping(start, end, start, PageAttr::ReadWriteIo)
                .expect("Failed to create mapping")
        })
    }
}

pub mod msr {
    pub const MSR_IA32_APIC_BASE: u32 = 0x1b;
    pub const MSR_FSB_FREQ: u32 = 0xcd;
    pub const MSR_PLATFORM_INFO: u32 = 0xce;
    pub const MSR_X2APIC_EOI: u32 = 0x80b;
    pub const MSR_EFER: u32 = 0xC0000080;
    pub const MSR_STAR: u32 = 0xC0000081;
    pub const MSR_LSTAR: u32 = 0xC0000082;
    pub const MSR_FMASK: u32 = 0xC0000084;
    pub const MSR_FS_BASE: u32 = 0xC0000100;
    pub const MSR_KERNEL_GS_BASE: u32 = 0xC0000102;
}

/// # Safety
/// rdmsr will cause #GP(0) if the specified MSR is not implemented.
pub unsafe fn read_msr(msr: u32) -> u64 {
    let mut high: u32;
    let mut low: u32;
    asm!("rdmsr",
            in("ecx") msr,
            out("edx") high,
            out("eax") low);
    ((high as u64) << 32) | low as u64
}

/// # Safety
/// wrmsr will cause #GP(0) if the specified MSR is not implemented,
/// reserved fields have non-zero values and
/// non-canonical address values are being set to address fields.
pub unsafe fn write_msr(port: u32, data: u64) {
    asm!("wrmsr",
            in("ecx") port,
            in("edx") (data >> 32),
            in("eax") data as u32);
}

#[derive(Copy, Clone)]
pub struct CpuidRequest {
    pub eax: u32,
    pub ecx: u32,
}
impl fmt::Display for CpuidRequest {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(
            f,
            "CpuidRequest(EAX: {:#010X}, ECX:{:#010X})",
            self.eax, self.ecx,
        )
    }
}

#[repr(C)]
#[derive(Debug)]
pub struct CpuidResponse {
    // Do not reorder the members!
    // This order matches the internal
    // encodings of the registers.
    pub ebx: u32,
    pub edx: u32,
    pub ecx: u32,
    pub eax: u32,
}
impl fmt::Display for CpuidResponse {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "CpuidResponse(")
            .and_then(|_| write!(f, "EAX: {:#010X}, ", self.eax))
            .and_then(|_| write!(f, "EBX: {:#010X}, ", self.ebx))
            .and_then(|_| write!(f, "ECX: {:#010X}, ", self.ecx))
            .and_then(|_| write!(f, "EDX: {:#010X}, ", self.edx))
    }
}

// Returned values will be all zero if the requested leaf
// does not exist.
pub fn read_cpuid(request: CpuidRequest) -> CpuidResponse {
    let mut eax: u32 = request.eax;
    let mut ebx: u32;
    let mut ecx: u32 = request.ecx;
    let mut edx: u32;
    unsafe {
        asm!(
            "xchg rsi,rbx",
            "cpuid",
            "xchg rsi,rbx",
            inout("eax") eax,
            out("esi") ebx,
            inout("ecx") ecx,
            out("edx") edx,
            clobber_abi("C"),
        );
    }
    CpuidResponse { eax, ebx, ecx, edx }
}

pub mod apic {
    pub const APIC_EOI: usize = 0xb0;
    pub const APIC_SPURIOUS: usize = 0xf0;
    pub const APIC_LVT_TMR: usize = 0x320;
    pub const APIC_TMRINITCNT: usize = 0x380;
    pub const APIC_TMRCURRCNT: usize = 0x390;
    pub const APIC_TMRDIV: usize = 0x3e0;
}

#[derive(Debug)]
#[allow(dead_code)]
pub struct LocalApic {
    apic_global_enable: bool,
    is_bsp: bool,
    x2apic_mode_enable: bool,
    x2apic_id: u32,
    base_addr: *mut u32,
    regs: Mmio<u32>,
}

impl LocalApic {
    /// Creates an instance to manage Local APIC for the current processor
    pub fn new() -> Result<Self> {
        let apic_base = unsafe {
            // This is safe since IA32_APIC_BASE is one of IA-32 Architectural
            // MSRs so it always exists on x86_64 platform.
            read_msr(msr::MSR_IA32_APIC_BASE)
        };
        let apic_global_enable = apic_base & (1u64 << 11) != 0;
        let is_bsp = apic_base & (1u64 << 8) != 0;
        let x2apic_mode_enable = apic_base & (1u64 << 10) != 0;
        let base_addr = (apic_base & !((1u64 << 12) - 1)) as *mut u32;
        if !apic_global_enable || base_addr.is_null() {
            return Err("LocalAPIC not enabled");
        }
        let regs = unsafe { Mmio::from_raw(base_addr) };
        Ok(Self {
            apic_global_enable,
            is_bsp,
            x2apic_mode_enable,
            x2apic_id: if x2apic_mode_enable {
                read_cpuid(CpuidRequest { eax: 0x0b, ecx: 0 }).edx
            } else {
                0
            },
            base_addr,
            regs,
        })
    }
    pub fn current_timer_count(&self) -> u32 {
        unsafe { read_volatile(self.base_addr.byte_add(apic::APIC_TMRCURRCNT)) }
    }
    pub fn set_timer_count(&self, newcnt: u32) {
        unsafe {
            write_volatile(
                self.base_addr.byte_add(apic::APIC_TMRINITCNT),
                newcnt,
            )
        }
    }
    pub fn init_timer_interrupt(&self) {
        let apic = self.base_addr;
        self.set_timer_count(4096);
        unsafe {
            *apic.byte_add(apic::APIC_SPURIOUS) = 39 + 0x100;
            *apic.byte_add(apic::APIC_LVT_TMR) = 32 | (1 << 17);
            // bit[0..8] = interrupt vector number
            // bit[17..19] =  Timer Mode (0b00:One shot, 0b01:Periodic)
            *apic.byte_add(apic::APIC_TMRDIV) = 3;
        }
        info!("cnt: {}", self.current_timer_count());
        info!("cnt: {}", self.current_timer_count());
        info!("cnt: {}", self.current_timer_count());
    }
    pub fn notify_end_of_interrupt(&self) {
        let apic = self.base_addr;
        unsafe {
            write_volatile(apic.byte_add(apic::APIC_EOI), 0);
        }
    }
    pub fn bsp_notify_end_of_interrupt() {
        if let Some(apic) = &*BSP_LOCAL_APIC.lock() {
            apic.notify_end_of_interrupt()
        }
    }
    pub fn set_bsp_timer_count(newcnt: u32) {
        if let Some(apic) = &*BSP_LOCAL_APIC.lock() {
            apic.set_timer_count(newcnt)
        }
    }
    pub fn set_bsp_local_apic(apic: LocalApic) {
        assert!(BSP_LOCAL_APIC.lock().is_none());
        *BSP_LOCAL_APIC.lock() = Some(apic);
    }
}
static BSP_LOCAL_APIC: Mutex<Option<LocalApic>> = Mutex::new(None);

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;
    use core::ptr::addr_of_mut;
    use core::sync::atomic::AtomicU64;
    use core::sync::atomic::Ordering;

    #[test_case]
    fn switch_context_runs_code_on_another_stack_by_turns() {
        // Where each side is stopped
        static mut MAIN_RSP: u64 = 0;
        static mut SUB_RSP: u64 = 0;
        static COUNT: AtomicU64 = AtomicU64::new(0);
        static SUB_STACK_VAR: AtomicU64 = AtomicU64::new(0);
        // A bit of RFLAGS that changes nothing in ring 0 here: AC
        const RFLAGS_AC: u64 = 1 << 18;
        fn read_rflags() -> u64 {
            let rflags: u64;
            unsafe { asm!("pushfq", "pop {}", out(reg) rflags) };
            rflags
        }
        extern "sysv64" fn sub() -> ! {
            // This variable lives on the stack of this function, and
            // keeps its value while the other side runs.
            let mut round = 0;
            SUB_STACK_VAR.store(addr_of_mut!(round) as u64, Ordering::SeqCst);
            // This side runs with a flag that the other side does not
            // set. Each side keeps its own RFLAGS too.
            let rflags = read_rflags() | RFLAGS_AC;
            unsafe { asm!("push {}", "popfq", in(reg) rflags) };
            loop {
                assert_ne!(read_rflags() & RFLAGS_AC, 0);
                round += 1;
                COUNT.store(round, Ordering::SeqCst);
                unsafe {
                    switch_context(addr_of_mut!(SUB_RSP), MAIN_RSP);
                }
            }
        }
        let mut stack = vec![0u64; 4096];
        let stack = stack.as_mut_ptr_range();
        let (bottom, top) = (stack.start as u64, stack.end as u64);
        unsafe { SUB_RSP = new_context(top, sub) };
        for round in 1..=3 {
            unsafe { switch_context(addr_of_mut!(MAIN_RSP), SUB_RSP) };
            assert_eq!(COUNT.load(Ordering::SeqCst), round);
            assert_eq!(read_rflags() & RFLAGS_AC, 0);
        }
        // sub() has run on the stack that was given to it.
        let var = SUB_STACK_VAR.load(Ordering::SeqCst);
        assert!((bottom..top).contains(&var));
    }
}
