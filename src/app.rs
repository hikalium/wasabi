extern crate alloc;

use crate::elf::Elf64Header;
use crate::elf::ET_DYN;
use crate::elf::R_X86_64_RELATIVE;
use crate::input::GLOBAL_INPUT_MANAGER;
use crate::result::Result;
use crate::syscall::close_tcp_connection;
use crate::x86::round_up_to_multiple_of_page_size;
use crate::x86::run_in_user_mode;
use crate::x86::set_page_attr;
use crate::x86::AppExit;
use crate::x86::PageAttr;
use crate::x86::PAGE_SIZE;
use alloc::alloc::alloc_zeroed;
use alloc::alloc::dealloc;
use alloc::vec::Vec;
use core::alloc::Layout;
use core::mem::size_of;
use core::slice;
use core::sync::atomic::AtomicU64;
use core::sync::atomic::Ordering;

/// Memory for an app: whole pages that are filled with zeros first,
/// and go back to the OS on drop. Code in ring 3 can read and write
/// them. They are whole pages because the page table decides that
/// page by page, and nothing of the OS may share a page with an app.
pub struct AppPages {
    ptr: *mut u8,
    layout: Layout,
}
impl AppPages {
    pub fn alloc(size: usize) -> Result<Self> {
        let size = round_up_to_multiple_of_page_size(size.max(1))
            .ok_or("AppPages: too large")?;
        let layout = Layout::from_size_align(size, PAGE_SIZE)
            .or(Err("AppPages: invalid layout"))?;
        let ptr = unsafe { alloc_zeroed(layout) };
        if ptr.is_null() {
            return Err("AppPages: out of memory");
        }
        let pages = Self { ptr, layout };
        set_page_attr(pages.start(), pages.end(), PageAttr::ReadWriteUser);
        Ok(pages)
    }
    pub fn start(&self) -> u64 {
        self.ptr as u64
    }
    pub fn end(&self) -> u64 {
        self.start() + self.layout.size() as u64
    }
    pub fn as_slice(&self) -> &[u8] {
        unsafe { slice::from_raw_parts(self.ptr, self.layout.size()) }
    }
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        unsafe { slice::from_raw_parts_mut(self.ptr, self.layout.size()) }
    }
}
impl Drop for AppPages {
    fn drop(&mut self) {
        set_page_attr(self.start(), self.end(), PageAttr::ReadWriteKernel);
        unsafe { dealloc(self.ptr, self.layout) }
    }
}

/// Lays out the arguments of an app as the bytes that the app reads.
///
/// The bytes start with their own number as a u64, since the app
/// gets nothing but their address. Each argument follows as its
/// length as a u64 and its bytes. All the numbers are little-endian.
/// For example, the arguments ["zero", "one"] become 31 bytes:
/// 31, 4, "zero", 3, "one".
pub fn serialize_args(args: &[&str]) -> Vec<u8> {
    let size = args
        .iter()
        .map(|arg| size_of::<u64>() + arg.len())
        .sum::<usize>()
        + size_of::<u64>();
    let mut bytes = Vec::with_capacity(size);
    bytes.extend((size as u64).to_le_bytes());
    for arg in args {
        bytes.extend((arg.len() as u64).to_le_bytes());
        bytes.extend(arg.as_bytes());
    }
    bytes
}

// The address of the arguments of the app that is running, or 0 when
// no app is running. The get_args_region system call returns this.
static ARGS_REGION: AtomicU64 = AtomicU64::new(0);
pub fn args_region() -> u64 {
    ARGS_REGION.load(Ordering::Relaxed)
}

const STACK_SIZE: usize = 1024 * 1024;
// An app larger than this in memory is taken as a broken file.
const MAX_IMAGE_SIZE: u64 = 256 * 1024 * 1024;

/// An app that is in memory and ready to run.
pub struct LoadedApp {
    image: AppPages,
    entry: u64,
}
impl LoadedApp {
    /// Puts the segments of an ELF file into newly allocated memory.
    ///
    /// The file says at which address each segment expects to be, but
    /// that address may be in use on this OS, which gives every app
    /// the memory at the same addresses as the physical ones. So this
    /// takes only a file that runs wherever it is put (ET_DYN), and
    /// fixes the addresses written in it by its relocation table.
    pub fn load(file: &[u8]) -> Result<Self> {
        let header = Elf64Header::parse(file)?;
        if header.elf_type() != ET_DYN {
            return Err("app: not a position-independent executable");
        }
        let segments = header.load_segments(file)?;
        // The segments keep their distances from each other, so
        // allocate one range that holds them all. load_segments() has
        // checked that vaddr + mem_size does not overflow.
        let start = segments
            .iter()
            .map(|s| s.vaddr & !(PAGE_SIZE as u64 - 1))
            .min()
            .ok_or("app: no segment to load")?;
        let end = segments
            .iter()
            .map(|s| s.vaddr + s.mem_size)
            .max()
            .unwrap_or(start);
        if end - start > MAX_IMAGE_SIZE {
            return Err("app: too large");
        }
        let mut image = AppPages::alloc((end - start) as usize)?;
        // What to add to an address in the file to get the address in
        // memory.
        let base = image.start().wrapping_sub(start);
        let memory = image.as_mut_slice();
        for s in &segments {
            let offset = (s.vaddr - start) as usize;
            memory[offset..offset + s.data.len()].copy_from_slice(s.data);
        }
        for r in header.relocations(file)? {
            if r.relocation_type() != R_X86_64_RELATIVE {
                return Err("app: unsupported type of relocation");
            }
            // [sysv_abi_0_99] Table 4.10: R_X86_64_RELATIVE stores
            // B + A, the base address plus the addend, as 64 bits.
            let offset = r.offset;
            let addend = r.addend;
            let value = base.wrapping_add(addend as u64);
            let field = offset
                .checked_sub(start)
                .and_then(|o| {
                    memory.get_mut(o as usize..)?.get_mut(..size_of::<u64>())
                })
                .ok_or("app: relocation is out of the segments")?;
            field.copy_from_slice(&value.to_le_bytes());
        }
        let entry = base.wrapping_add(header.entry());
        if !(image.start()..image.end()).contains(&entry) {
            return Err("app: entry point is out of the segments");
        }
        Ok(Self { image, entry })
    }
    pub fn entry(&self) -> u64 {
        self.entry
    }
    pub fn image_range(&self) -> (u64, u64) {
        (self.image.start(), self.image.end())
    }
    /// Runs the app in ring 3 from its entry point, and returns why
    /// it stopped.
    pub fn run(&self) -> Result<AppExit> {
        self.run_with_args(&[])
    }
    /// Runs the app like run(), with the words of the command line
    /// that started it. The first of them is the name of the app.
    pub fn run_with_args(&self, args: &[&str]) -> Result<AppExit> {
        let stack = AppPages::alloc(STACK_SIZE)?;
        GLOBAL_INPUT_MANAGER.clear_app_mouse_events();
        // The app reads the arguments in ring 3, so they go into
        // pages of their own.
        let args = serialize_args(args);
        let mut region = AppPages::alloc(args.len())?;
        region.as_mut_slice()[..args.len()].copy_from_slice(&args);
        let last = ARGS_REGION.swap(region.start(), Ordering::Relaxed);
        // SAFETY: The entry point and the stack are in the pages
        // that are given to ring 3, and nothing else is.
        let exit = unsafe { run_in_user_mode(self.entry, stack.end()) };
        // When another app was running, this one did not start, and
        // that one still needs its arguments.
        ARGS_REGION.store(last, Ordering::Relaxed);
        // The app may have ended with its TCP connection open. When
        // it did not start, the connection is not its own.
        if exit.is_ok() {
            close_tcp_connection();
        }
        exit
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::elf::DT_RELA;
    use crate::elf::DT_RELAENT;
    use crate::elf::DT_RELASZ;
    use crate::elf::PT_DYNAMIC;
    use crate::elf::PT_LOAD;
    use crate::fs::find_root_file;
    use crate::input::KeyInput;
    use crate::keyboard::KeyEvent;
    use crate::x86::is_user_range;

    // Where the only segment of the file below asks to be put.
    const VADDR: u64 = 0x1000;

    /// Builds a position-independent executable whose only segment is
    /// the whole file: the headers, the dynamic table, the relocation
    /// table of `relocations` (offset in `code`, addend) and `code`.
    /// Returns the file and the address of `code` that the file names.
    fn build_elf(code: &[u8], relocations: &[(u64, i64)]) -> (Vec<u8>, u64) {
        const HEADERS_SIZE: u64 = 64 + 56 * 2;
        const DYNAMIC_SIZE: u64 = 16 * 4;
        let rela_size = 24 * relocations.len() as u64;
        let dynamic_offset = HEADERS_SIZE;
        let rela_offset = dynamic_offset + DYNAMIC_SIZE;
        let code_offset = rela_offset + rela_size;
        let file_size = code_offset + code.len() as u64;
        let mut f = Vec::new();
        // The file header
        f.extend(b"\x7fELF\x02\x01\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00");
        f.extend(ET_DYN.to_le_bytes()); // e_type
        f.extend(62u16.to_le_bytes()); // e_machine = EM_X86_64
        f.extend(1u32.to_le_bytes()); // e_version
        f.extend((VADDR + code_offset).to_le_bytes()); // e_entry
        f.extend(64u64.to_le_bytes()); // e_phoff
        f.extend(0u64.to_le_bytes()); // e_shoff
        f.extend(0u32.to_le_bytes()); // e_flags
        f.extend(64u16.to_le_bytes()); // e_ehsize
        f.extend(56u16.to_le_bytes()); // e_phentsize
        f.extend(2u16.to_le_bytes()); // e_phnum
        f.extend([0u8; 6]); // e_shentsize, e_shnum, e_shstrndx
                            // The program headers
        for (segment_type, offset, size) in [
            (PT_LOAD, 0, file_size),
            (PT_DYNAMIC, dynamic_offset, DYNAMIC_SIZE),
        ] {
            f.extend(segment_type.to_le_bytes()); // p_type
            f.extend(7u32.to_le_bytes()); // p_flags = R, W and X
            f.extend(offset.to_le_bytes()); // p_offset
            f.extend((VADDR + offset).to_le_bytes()); // p_vaddr
            f.extend((VADDR + offset).to_le_bytes()); // p_paddr
            f.extend(size.to_le_bytes()); // p_filesz
            f.extend(size.to_le_bytes()); // p_memsz
            f.extend(0x1000u64.to_le_bytes()); // p_align
        }
        // The dynamic table
        for (tag, value) in [
            (DT_RELA, VADDR + rela_offset),
            (DT_RELASZ, rela_size),
            (DT_RELAENT, 24),
            (0, 0),
        ] {
            f.extend(tag.to_le_bytes());
            f.extend(value.to_le_bytes());
        }
        // The relocation table
        for (offset, addend) in relocations {
            f.extend((VADDR + code_offset + offset).to_le_bytes());
            f.extend((R_X86_64_RELATIVE as u64).to_le_bytes());
            f.extend(addend.to_le_bytes());
        }
        f.extend(code);
        assert_eq!(f.len() as u64, file_size);
        (f, VADDR + code_offset)
    }

    #[test_case]
    fn only_app_pages_are_for_ring3() {
        static OS_DATA: u8 = 0;
        let os_data = core::ptr::addr_of!(OS_DATA) as u64;
        assert!(!is_user_range(os_data, 1));
        let pages = AppPages::alloc(PAGE_SIZE + 1).expect("alloc failed");
        let (start, end) = (pages.start(), pages.end());
        // Rounded up to whole pages
        assert_eq!(end - start, 2 * PAGE_SIZE as u64);
        assert!(is_user_range(start, end - start));
        // The pages around them stay with the OS.
        assert!(!is_user_range(start - 1, 1));
        assert!(!is_user_range(end, 1));
        assert!(!is_user_range(start, end - start + 1));
        assert!(!is_user_range(u64::MAX, 2));
        drop(pages);
        assert!(!is_user_range(start, 1));
    }
    fn run(code: &[u8]) -> AppExit {
        let (file, _) = build_elf(code, &[]);
        let app = LoadedApp::load(&file).expect("load failed");
        let (start, end) = app.image_range();
        assert_eq!(start % PAGE_SIZE as u64, 0);
        assert!((start..end).contains(&app.entry()));
        app.run().expect("run failed")
    }
    #[test_case]
    fn app_is_stopped_when_it_does_what_only_the_os_may_do() {
        // hlt: only ring 0 may stop the CPU.
        assert_eq!(run(&[0xf4]), AppExit::Exception(13));

        // mov rax, &OS_DATA; mov byte ptr [rax], 0
        static mut OS_DATA: u8 = 42;
        let os_data = unsafe { core::ptr::addr_of!(OS_DATA) };
        let mut code = [0x48, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0xc6, 0x00, 0x00];
        code[2..10].copy_from_slice(&(os_data as u64).to_le_bytes());
        assert_eq!(run(&code), AppExit::Exception(14));
        assert_eq!(unsafe { os_data.read_volatile() }, 42);

        // ud2: not an instruction. The OS is still fine after the
        // two above.
        assert_eq!(run(&[0x0f, 0x0b]), AppExit::Exception(6));
    }
    // scripts/launch_qemu.sh puts the apps under app/ in the root
    // directory of the boot volume.
    #[test_case]
    fn hacked_app_is_stopped_at_its_first_write() {
        let file = find_root_file("hacked").expect("hacked is there");
        let app = LoadedApp::load(file.data()).expect("load failed");
        // A page fault: the frame buffer is not a page for ring 3.
        assert_eq!(app.run(), Ok(AppExit::Exception(14)));
    }
    #[test_case]
    fn app_ends_itself_with_the_exit_system_call() {
        // mov edx, 0 (exit); mov rsi, -42; syscall
        #[rustfmt::skip]
        let code = [
            0xba, 0x00, 0x00, 0x00, 0x00,
            0x48, 0xc7, 0xc6, 0xd6, 0xff, 0xff, 0xff,
            0x0f, 0x05,
        ];
        assert_eq!(run(&code), AppExit::Exited(-42));
    }
    #[test_case]
    fn system_call_returns_to_the_app_and_keeps_its_registers() {
        // mov edx, 0xffff (no such system call); syscall
        // cmp rax, -1; jne fail; cmp rdx, 0xffff; jne fail
        // mov edx, 0 (exit); mov esi, 7; syscall
        // fail: ud2
        #[rustfmt::skip]
        let code = [
            0xba, 0xff, 0xff, 0x00, 0x00,
            0x0f, 0x05,
            0x48, 0x83, 0xf8, 0xff,
            0x75, 0x16,
            0x48, 0x81, 0xfa, 0xff, 0xff, 0x00, 0x00,
            0x75, 0x0d,
            0xba, 0x00, 0x00, 0x00, 0x00,
            0xbe, 0x07, 0x00, 0x00, 0x00,
            0x0f, 0x05,
            0x0f, 0x0b,
        ];
        assert_eq!(run(&code), AppExit::Exited(7));
    }
    /// Runs the print system call on `len` bytes at `ptr`, or on
    /// "OK\n" in the app itself when `ptr` is None, and returns what
    /// the system call returned.
    fn run_print(ptr: Option<u64>, len: u32) -> i64 {
        // mov edx, 1 (print)
        // mov rsi, ptr / lea rsi, [rip + ok]; nop; nop; nop
        // mov edi, len; syscall
        // mov rsi, rax; xor edx, edx (exit); syscall
        // ok: "OK\n"
        #[rustfmt::skip]
        let mut code = [
            0xba, 0x01, 0x00, 0x00, 0x00,
            0x48, 0x8d, 0x35, 0x11, 0x00, 0x00, 0x00, 0x90, 0x90, 0x90,
            0xbf, 0, 0, 0, 0,
            0x0f, 0x05,
            0x48, 0x89, 0xc6,
            0x31, 0xd2,
            0x0f, 0x05,
            b'O', b'K', b'\n',
        ];
        if let Some(ptr) = ptr {
            code[5..7].copy_from_slice(&[0x48, 0xbe]);
            code[7..15].copy_from_slice(&ptr.to_le_bytes());
        }
        code[16..20].copy_from_slice(&len.to_le_bytes());
        match run(&code) {
            AppExit::Exited(code) => code,
            e => panic!("unexpected exit: {e:?}"),
        }
    }
    #[test_case]
    fn print_takes_only_a_string_in_the_memory_of_the_app() {
        assert_eq!(run_print(None, 3), 0);
        // Memory of the OS
        static OS_DATA: [u8; 4] = *b"OS!\n";
        assert_eq!(run_print(Some(OS_DATA.as_ptr() as u64), 4), -1);
        assert_eq!(run_print(Some(0), 1), -1);
        assert_eq!(run_print(Some(u64::MAX), 2), -1);
    }
    #[test_case]
    fn args_are_laid_out_with_their_lengths() {
        let mut expected = Vec::new();
        expected.extend(31u64.to_le_bytes());
        expected.extend(4u64.to_le_bytes());
        expected.extend(b"zero");
        expected.extend(3u64.to_le_bytes());
        expected.extend(b"one");
        assert_eq!(serialize_args(&["zero", "one"]), expected);
        assert_eq!(serialize_args(&[]), 8u64.to_le_bytes());
        assert_eq!(serialize_args(&[""]).len(), 16);
    }
    #[test_case]
    fn app_gets_its_args_with_the_get_args_region_system_call() {
        // mov edx, 6 (get_args_region); syscall
        // mov rsi, [rax]; add rsi, [rax + 8]; movzx eax, byte [rax + 16]
        // add rsi, rax; xor edx, edx (exit); syscall
        #[rustfmt::skip]
        let code = [
            0xba, 0x06, 0x00, 0x00, 0x00,
            0x0f, 0x05,
            0x48, 0x8b, 0x30,
            0x48, 0x03, 0x70, 0x08,
            0x0f, 0xb6, 0x40, 0x10,
            0x48, 0x01, 0xc6,
            0x31, 0xd2,
            0x0f, 0x05,
        ];
        let (file, _) = build_elf(&code, &[]);
        let app = LoadedApp::load(&file).expect("load failed");
        // The size of the bytes, the length of the first argument and
        // its first byte
        assert_eq!(
            app.run_with_args(&["zero", "one"]),
            Ok(AppExit::Exited(31 + 4 + b'z' as i64))
        );
        // With no argument, there are still the bytes of the size.
        assert_eq!(args_region(), 0);
        let code = &code[..10];
        let exit = [0x31, 0xd2, 0x0f, 0x05];
        let (file, _) = build_elf(&[code, &exit].concat(), &[]);
        let app = LoadedApp::load(&file).expect("load failed");
        assert_eq!(app.run(), Ok(AppExit::Exited(8)));
    }
    #[test_case]
    fn args_app_counts_the_words_of_the_command_line() {
        let file = find_root_file("args").expect("args is there");
        let app = LoadedApp::load(file.data()).expect("load failed");
        let exit = app.run_with_args(&["args", "one", "two"]);
        assert_eq!(exit, Ok(AppExit::Exited(3)));
        assert_eq!(app.run(), Ok(AppExit::Exited(0)));
    }
    #[test_case]
    fn hello0_app_prints_and_exits() {
        let file = find_root_file("hello0").expect("hello0 is there");
        let app = LoadedApp::load(file.data()).expect("load failed");
        assert_eq!(app.run(), Ok(AppExit::Exited(0)));
    }
    #[test_case]
    fn readkey_app_reads_the_keys_until_q() {
        // No task runs in the unit tests, so type the keys in advance.
        for k in [
            KeyInput::Down(KeyEvent::Char('a')),
            KeyInput::Up(KeyEvent::Char('a')),
            KeyInput::Down(KeyEvent::ShiftLeft),
            KeyInput::Down(KeyEvent::Enter),
            KeyInput::Down(KeyEvent::Char('q')),
            KeyInput::Down(KeyEvent::Char('z')),
        ] {
            GLOBAL_INPUT_MANAGER.push_key_input(k);
        }
        let file = find_root_file("readkey").expect("readkey is there");
        let app = LoadedApp::load(file.data()).expect("load failed");
        assert_eq!(app.run(), Ok(AppExit::Exited(0)));
        // The app has taken the keys up to q and nothing more.
        assert_eq!(
            GLOBAL_INPUT_MANAGER.pop_key_input(),
            Some(KeyInput::Down(KeyEvent::Char('z')))
        );
        assert_eq!(GLOBAL_INPUT_MANAGER.pop_key_input(), None);
    }
    #[test_case]
    fn paint_app_ends_when_q_is_typed() {
        GLOBAL_INPUT_MANAGER
            .push_key_input(KeyInput::Down(KeyEvent::Char('q')));
        let file = find_root_file("paint").expect("paint is there");
        let app = LoadedApp::load(file.data()).expect("load failed");
        assert_eq!(app.run(), Ok(AppExit::Exited(0)));
    }
    #[test_case]
    fn window_app_ends_when_q_is_typed() {
        GLOBAL_INPUT_MANAGER
            .push_key_input(KeyInput::Down(KeyEvent::Char('q')));
        let file = find_root_file("window").expect("window is there");
        let app = LoadedApp::load(file.data()).expect("load failed");
        assert_eq!(app.run(), Ok(AppExit::Exited(0)));
    }
    #[test_case]
    fn squares_app_allocates_memory() {
        let file = find_root_file("squares").expect("squares is there");
        let app = LoadedApp::load(file.data()).expect("load failed");
        // 1 + 4 + 9 + ... + 100
        assert_eq!(app.run(), Ok(AppExit::Exited(385)));
    }
    #[test_case]
    fn retcode_app_exits_with_its_number() {
        let file = find_root_file("retcode").expect("retcode is there");
        let app = LoadedApp::load(file.data()).expect("load failed");
        assert_eq!(app.run(), Ok(AppExit::Exited(-42)));
    }
    #[test_case]
    fn addresses_in_the_file_are_relocated() {
        // Two fields of 8 bytes. With no addend, the value to store
        // is the base address: the address in memory of what the file
        // puts at address 0. The addend of the second one is the
        // address of the fields in the file.
        let fields = [0u8; 16];
        let (_, vaddr) = build_elf(&fields, &[(0, 0), (8, 0)]);
        let (file, _) = build_elf(&fields, &[(0, 0), (8, vaddr as i64)]);
        let app = LoadedApp::load(&file).expect("load failed");
        let base = app.entry() - vaddr;
        let offset = (vaddr - VADDR) as usize;
        let fields = &app.image.as_slice()[offset..offset + 16];
        assert_eq!(fields[..8], base.to_le_bytes());
        assert_eq!(fields[8..], app.entry().to_le_bytes());
    }
    #[test_case]
    fn broken_files_are_refused() {
        let code = [0xc3];
        let (file, _) = build_elf(&code, &[]);
        // Not an ELF file
        assert!(LoadedApp::load(&file[1..]).is_err());
        // The entry point is not in the segment.
        let mut broken = file.clone();
        broken[24..32].copy_from_slice(&0x10_0000u64.to_le_bytes());
        assert!(LoadedApp::load(&broken).is_err());
        // A relocation that points out of the segment
        let (broken, _) = build_elf(&code, &[(0x10_0000, 0)]);
        assert!(LoadedApp::load(&broken).is_err());
        // A type of relocation that needs a symbol
        let (mut broken, code_vaddr) =
            build_elf(&[0xc3, 0, 0, 0, 0, 0, 0, 0, 0], &[(1, 0)]);
        let info_offset = (code_vaddr - VADDR) as usize - 16;
        broken[info_offset] = 1; // R_X86_64_64
        assert!(LoadedApp::load(&broken).is_err());
        // An executable that must be put at a fixed address (ET_EXEC)
        let mut fixed = file.clone();
        fixed[16] = 2;
        assert!(LoadedApp::load(&fixed).is_err());
        assert!(LoadedApp::load(&file).is_ok());
    }
}
