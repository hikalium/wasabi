extern crate alloc;

use crate::result::Result;
use crate::slice::Sliceable;
use alloc::vec::Vec;
use core::mem::size_of;

// [elf64_1_5_2] Table 6. Object File Types, e_type
pub const ET_EXEC: u16 = 2;
pub const ET_DYN: u16 = 3;

// [elf64_1_5_2] Figure 2. ELF-64 Header
//
// The fields have no padding between them ([elf64_1_5_2] 2. Data
// representation), so the packed layout is the layout in the file, and the
// header can be copied out of a file that sits at any address.
#[repr(packed)]
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct Elf64Header {
    ident: [u8; 16],                // e_ident
    elf_type: u16,                  // e_type
    machine: u16,                   // e_machine
    version: u32,                   // e_version
    entry: u64,                     // e_entry
    program_header_offset: u64,     // e_phoff
    section_header_offset: u64,     // e_shoff
    flags: u32,                     // e_flags
    header_size: u16,               // e_ehsize
    program_header_entry_size: u16, // e_phentsize
    num_of_program_headers: u16,    // e_phnum
    section_header_entry_size: u16, // e_shentsize
    num_of_section_headers: u16,    // e_shnum
    section_name_table_index: u16,  // e_shstrndx
}
const _: () = assert!(size_of::<Elf64Header>() == 64);
unsafe impl Sliceable for Elf64Header {}
impl Elf64Header {
    // Copies the header out of the first bytes of a file, and makes sure
    // that this OS can run the file: an executable file or a shared object
    // in ELF-64, little-endian, for x86-64. The fields are copied as they
    // are, so this works only on a little-endian CPU.
    pub fn parse(file: &[u8]) -> Result<Self> {
        // [elf64_1_5_2] Table 2. ELF Identification, e_ident
        const EI_CLASS: usize = 4;
        const EI_DATA: usize = 5;
        const EI_VERSION: usize = 6;
        // [elf64_1_5_2] Table 3. Object File Classes
        const ELFCLASS64: u8 = 2;
        // [elf64_1_5_2] Table 4. Data Encodings
        const ELFDATA2LSB: u8 = 1;
        // [elf64_1_5_2] 3. File header: "Currently, this field has the value
        // EV_CURRENT, which is defined with the value 1."
        const EV_CURRENT: u8 = 1;
        // [sysv_abi_0_99] 4.1.1 Machine Information: e_machine "must have
        // the value EM_X86_64", which is 62.
        const EM_X86_64: u16 = 62;
        let header = Self::copy_from_slice(file)
            .or(Err("ELF: file is too short for the header"))?;
        if &header.ident[0..4] != b"\x7fELF" {
            return Err("ELF: bad magic number");
        }
        if header.ident[EI_CLASS] != ELFCLASS64 {
            return Err("ELF: not a 64-bit object");
        }
        if header.ident[EI_DATA] != ELFDATA2LSB {
            return Err("ELF: not little-endian");
        }
        if header.ident[EI_VERSION] != EV_CURRENT {
            return Err("ELF: unknown version");
        }
        if header.elf_type != ET_EXEC && header.elf_type != ET_DYN {
            return Err("ELF: not an executable file or a shared object");
        }
        if header.machine != EM_X86_64 {
            return Err("ELF: not for x86-64");
        }
        Ok(header)
    }
    pub fn elf_type(&self) -> u16 {
        self.elf_type
    }
    pub fn entry(&self) -> u64 {
        self.entry
    }
}

// [elf64_1_5_2] Table 16. Segment Types, p_type
pub const PT_LOAD: u32 = 1;
pub const PT_DYNAMIC: u32 = 2;

// [elf64_1_5_2] Table 17. Segment Attributes, p_flags
pub const PF_X: u32 = 0x1;
pub const PF_W: u32 = 0x2;
pub const PF_R: u32 = 0x4;

// [elf64_1_5_2] Figure 6. ELF-64 Program Header Table Entry
#[repr(packed)]
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct Elf64ProgramHeader {
    pub segment_type: u32, // p_type
    pub flags: u32,        // p_flags
    pub offset: u64,       // p_offset
    pub vaddr: u64,        // p_vaddr
    pub paddr: u64,        // p_paddr
    pub file_size: u64,    // p_filesz
    pub mem_size: u64,     // p_memsz
    pub align: u64,        // p_align
}
const _: () = assert!(size_of::<Elf64ProgramHeader>() == 56);
unsafe impl Sliceable for Elf64ProgramHeader {}

// Returns `size` bytes of `data` from `offset`, or None when `data` does not
// hold all of them.
fn sub_slice(data: &[u8], offset: u64, size: u64) -> Option<&[u8]> {
    let start = offset as usize;
    let end = start.checked_add(size as usize)?;
    data.get(start..end)
}

impl Elf64Header {
    // Copies the entries of the program header table out of the file. The
    // header says where the table is, how large an entry is, and how many
    // entries there are.
    pub fn program_headers(
        &self,
        file: &[u8],
    ) -> Result<Vec<Elf64ProgramHeader>> {
        const ENTRY_SIZE: usize = size_of::<Elf64ProgramHeader>();
        if self.program_header_entry_size as usize != ENTRY_SIZE {
            return Err("ELF: unexpected size of a program header");
        }
        let size = self.num_of_program_headers as usize * ENTRY_SIZE;
        sub_slice(file, self.program_header_offset, size as u64)
            .ok_or("ELF: program header table is out of the file")?
            .chunks_exact(ENTRY_SIZE)
            .map(Elf64ProgramHeader::copy_from_slice)
            .collect()
    }
}

// A segment to put in memory before the program runs: `data` goes to
// `vaddr`, and the rest of the `mem_size` bytes is filled with zeros.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadSegment<'a> {
    pub vaddr: u64,
    pub mem_size: u64,
    pub data: &'a [u8],
    pub readable: bool,
    pub writable: bool,
    pub executable: bool,
}

impl Elf64Header {
    // Picks the PT_LOAD entries out of the program header table, and checks
    // that each of them fits in the file and in the address space.
    pub fn load_segments<'a>(
        &self,
        file: &'a [u8],
    ) -> Result<Vec<LoadSegment<'a>>> {
        let mut segments = Vec::new();
        for ph in self.program_headers(file)? {
            if ph.segment_type != PT_LOAD {
                continue;
            }
            // [elf_1_2] Book I, 2. Program Loading and Dynamic Linking,
            // Program Header, PT_LOAD: "The file size may not be larger
            // than the memory size."
            if ph.file_size > ph.mem_size {
                return Err(
                    "ELF: segment is larger in the file than in memory",
                );
            }
            if ph.vaddr.checked_add(ph.mem_size).is_none() {
                return Err(
                    "ELF: segment goes over the end of the address space",
                );
            }
            let data = sub_slice(file, ph.offset, ph.file_size)
                .ok_or("ELF: segment is out of the file")?;
            segments.push(LoadSegment {
                vaddr: ph.vaddr,
                mem_size: ph.mem_size,
                data,
                readable: ph.flags & PF_R != 0,
                writable: ph.flags & PF_W != 0,
                executable: ph.flags & PF_X != 0,
            });
        }
        Ok(segments)
    }
}

// [elf64_1_5_2] Table 18. Dynamic Table Entries
pub const DT_RELA: i64 = 7;
pub const DT_RELASZ: i64 = 8;
pub const DT_RELAENT: i64 = 9;

// [elf64_1_5_2] Figure 8. Dynamic Table Structure
#[repr(packed)]
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct Elf64Dyn {
    pub tag: i64,   // d_tag
    pub value: u64, // d_un: d_val or d_ptr, as the tag says
}
const _: () = assert!(size_of::<Elf64Dyn>() == 16);
unsafe impl Sliceable for Elf64Dyn {}

impl Elf64Header {
    // Copies the entries of the dynamic table out of the PT_DYNAMIC segment,
    // up to the DT_NULL entry that ends the table. A file without the
    // segment has no entries.
    pub fn dynamic_entries(&self, file: &[u8]) -> Result<Vec<Elf64Dyn>> {
        const DT_NULL: i64 = 0;
        let program_headers = self.program_headers(file)?;
        let Some(ph) = program_headers
            .iter()
            .find(|ph| ph.segment_type == PT_DYNAMIC)
        else {
            return Ok(Vec::new());
        };
        let table = sub_slice(file, ph.offset, ph.file_size)
            .ok_or("ELF: dynamic table is out of the file")?;
        let mut entries = Vec::new();
        for data in table.chunks_exact(size_of::<Elf64Dyn>()) {
            let entry = Elf64Dyn::copy_from_slice(data)?;
            if entry.tag == DT_NULL {
                break;
            }
            entries.push(entry);
        }
        Ok(entries)
    }
}

// Returns the value of the first entry with `tag` in a dynamic table.
pub fn dynamic_value(entries: &[Elf64Dyn], tag: i64) -> Option<u64> {
    entries.iter().find(|e| e.tag == tag).map(|e| e.value)
}

// [sysv_abi_0_99] Table 4.10: Relocation Types. The value to store is
// B + A: the address where the file is loaded, plus the addend.
pub const R_X86_64_RELATIVE: u32 = 8;

// [elf64_1_5_2] Figure 5. ELF-64 Relocation Entries
#[repr(packed)]
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct Elf64Rela {
    pub offset: u64, // r_offset
    pub info: u64,   // r_info
    pub addend: i64, // r_addend
}
const _: () = assert!(size_of::<Elf64Rela>() == 24);
unsafe impl Sliceable for Elf64Rela {}
impl Elf64Rela {
    // ELF64_R_SYM of [elf64_1_5_2] 7. Relocations
    pub fn symbol_index(&self) -> u32 {
        (self.info >> 32) as u32
    }
    // ELF64_R_TYPE of [elf64_1_5_2] 7. Relocations
    pub fn relocation_type(&self) -> u32 {
        (self.info & 0xffff_ffff) as u32
    }
}

impl Elf64Header {
    // Returns the bytes of the file that a loader puts at `vaddr`.
    fn data_at_vaddr<'a>(
        &self,
        file: &'a [u8],
        vaddr: u64,
        size: u64,
    ) -> Result<&'a [u8]> {
        self.load_segments(file)?
            .iter()
            .find_map(|segment| {
                let offset = vaddr.checked_sub(segment.vaddr)?;
                sub_slice(segment.data, offset, size)
            })
            .ok_or("ELF: address is not in the file")
    }
    // Copies the entries of the relocation table out of the file. The
    // dynamic table says where the table is: DT_RELA is its address in
    // memory, so the entries are in the segment that goes to that address.
    // A file without DT_RELA has no entries.
    pub fn relocations(&self, file: &[u8]) -> Result<Vec<Elf64Rela>> {
        const ENTRY_SIZE: u64 = size_of::<Elf64Rela>() as u64;
        let dynamic = self.dynamic_entries(file)?;
        let Some(table_vaddr) = dynamic_value(&dynamic, DT_RELA) else {
            return Ok(Vec::new());
        };
        let table_size = dynamic_value(&dynamic, DT_RELASZ);
        let entry_size = dynamic_value(&dynamic, DT_RELAENT);
        let (Some(table_size), Some(entry_size)) = (table_size, entry_size)
        else {
            return Err("ELF: relocation table has no size");
        };
        if entry_size != ENTRY_SIZE || table_size % ENTRY_SIZE != 0 {
            return Err("ELF: unexpected size of relocation entries");
        }
        self.data_at_vaddr(file, table_vaddr, table_size)?
            .chunks_exact(ENTRY_SIZE as usize)
            .map(Elf64Rela::copy_from_slice)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The file header of a small program for Linux, as `readelf -h` shows it:
    // a position-independent executable for x86-64 that starts at 0x100,
    // with three program headers right after this header.
    #[rustfmt::skip]
    const FILE_HEADER: [u8; 64] = [
        0x7f, b'E', b'L', b'F', // e_ident[EI_MAG0..=EI_MAG3]
        0x02, // e_ident[EI_CLASS] = ELFCLASS64
        0x01, // e_ident[EI_DATA] = ELFDATA2LSB
        0x01, // e_ident[EI_VERSION] = EV_CURRENT
        0x00, // e_ident[EI_OSABI] = ELFOSABI_SYSV
        0x00, // e_ident[EI_ABIVERSION]
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // e_ident[EI_PAD..]
        0x03, 0x00, // e_type = ET_DYN
        0x3e, 0x00, // e_machine = EM_X86_64
        0x01, 0x00, 0x00, 0x00, // e_version = EV_CURRENT
        0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // e_entry
        0x40, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // e_phoff = 64
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // e_shoff
        0x00, 0x00, 0x00, 0x00, // e_flags
        0x40, 0x00, // e_ehsize = 64
        0x38, 0x00, // e_phentsize = 56
        0x03, 0x00, // e_phnum = 3
        0x00, 0x00, // e_shentsize
        0x00, 0x00, // e_shnum
        0x00, 0x00, // e_shstrndx
    ];

    #[test_case]
    fn parse_reads_the_fields_of_the_header() {
        assert_eq!(
            Elf64Header::parse(&FILE_HEADER),
            Ok(Elf64Header {
                ident: [
                    0x7f, b'E', b'L', b'F', 2, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0
                ],
                elf_type: ET_DYN,
                machine: 62,
                version: 1,
                entry: 0x100,
                program_header_offset: 64,
                section_header_offset: 0,
                flags: 0,
                header_size: 64,
                program_header_entry_size: 56,
                num_of_program_headers: 3,
                section_header_entry_size: 0,
                num_of_section_headers: 0,
                section_name_table_index: 0,
            })
        );
    }

    #[test_case]
    fn parse_rejects_a_file_shorter_than_the_header() {
        assert_eq!(
            Elf64Header::parse(&FILE_HEADER[..63]),
            Err("ELF: file is too short for the header")
        );
    }

    fn parse_with_byte(index: usize, value: u8) -> Result<Elf64Header> {
        let mut file = FILE_HEADER;
        file[index] = value;
        Elf64Header::parse(&file)
    }

    #[test_case]
    fn parse_takes_executable_files_and_shared_objects() {
        let header = Elf64Header::parse(&FILE_HEADER).unwrap();
        assert_eq!(header.elf_type(), ET_DYN);
        assert_eq!(header.entry(), 0x100);
        let header = parse_with_byte(16, 2).unwrap();
        assert_eq!(header.elf_type(), ET_EXEC);
        // ET_REL
        assert_eq!(
            parse_with_byte(16, 1),
            Err("ELF: not an executable file or a shared object")
        );
    }

    #[test_case]
    fn parse_rejects_what_is_not_an_elf64_file_for_x86_64() {
        assert_eq!(parse_with_byte(0, b'M'), Err("ELF: bad magic number"));
        // ELFCLASS32
        assert_eq!(parse_with_byte(4, 1), Err("ELF: not a 64-bit object"));
        // ELFDATA2MSB
        assert_eq!(parse_with_byte(5, 2), Err("ELF: not little-endian"));
        assert_eq!(parse_with_byte(6, 2), Err("ELF: unknown version"));
        // EM_386
        assert_eq!(parse_with_byte(18, 3), Err("ELF: not for x86-64"));
    }

    // A whole program for Linux: FILE_HEADER, the program header table that
    // it points to, as `readelf -l` shows it, and the two segments that the
    // table describes. The segment of code starts at the top of the file.
    // The segment of data ends with the dynamic table.
    fn tiny_elf() -> Vec<u8> {
        #[rustfmt::skip]
        const PROGRAM_HEADERS: [u8; 168] = [
            0x01, 0x00, 0x00, 0x00, // p_type = PT_LOAD
            0x05, 0x00, 0x00, 0x00, // p_flags = PF_R | PF_X
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // p_offset
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // p_vaddr
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // p_paddr
            0x10, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // p_filesz
            0x10, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // p_memsz
            0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // p_align
            0x01, 0x00, 0x00, 0x00, // p_type = PT_LOAD
            0x06, 0x00, 0x00, 0x00, // p_flags = PF_R | PF_W
            0x10, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // p_offset
            0x10, 0x11, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // p_vaddr
            0x10, 0x11, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // p_paddr
            0x50, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // p_filesz
            0x60, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // p_memsz
            0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // p_align
            0x02, 0x00, 0x00, 0x00, // p_type = PT_DYNAMIC
            0x06, 0x00, 0x00, 0x00, // p_flags = PF_R | PF_W
            0x20, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // p_offset
            0x20, 0x11, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // p_vaddr
            0x20, 0x11, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // p_paddr
            0x40, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // p_filesz
            0x40, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // p_memsz
            0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // p_align
        ];
        // One relocation entry: the address of the exit code, which is
        // 0x1110 plus the address where the file is loaded, goes to 0x1118.
        #[rustfmt::skip]
        const RELOCATIONS: [u8; 24] = [
            0x18, 0x11, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // r_offset
            0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // r_info
            0x10, 0x11, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // r_addend
        ];
        // exit() with the exit code that is in the segment of data. The
        // code finds it relative to itself, so it works at any address when
        // both segments are where the table says.
        #[rustfmt::skip]
        const CODE: [u8; 16] = [
            0x8b, 0x3d, 0x0a, 0x10, 0x00, 0x00, // mov edi, [rip + 0x100a]
            0xb8, 0x3c, 0x00, 0x00, 0x00, // mov eax, 60
            0x0f, 0x05, // syscall
            0x00, 0x00, 0x00, // padding
        ];
        #[rustfmt::skip]
        const DATA: [u8; 16] = [
            0x2a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // the exit code
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // for its address
        ];
        #[rustfmt::skip]
        const DYNAMIC: [u8; 64] = [
            0x07, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // DT_RELA
            0xe8, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // = 0xe8
            0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // DT_RELASZ
            0x18, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // = 24
            0x09, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // DT_RELAENT
            0x18, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // = 24
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // DT_NULL
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // = 0
        ];
        [
            &FILE_HEADER[..],
            &PROGRAM_HEADERS,
            &RELOCATIONS,
            &CODE,
            &DATA,
            &DYNAMIC,
        ]
        .concat()
    }

    #[test_case]
    fn program_headers_reads_every_entry_of_the_table() {
        let file = tiny_elf();
        let header = Elf64Header::parse(&file).unwrap();
        assert_eq!(
            header.program_headers(&file),
            Ok(alloc::vec![
                Elf64ProgramHeader {
                    segment_type: PT_LOAD,
                    flags: PF_R | PF_X,
                    offset: 0,
                    vaddr: 0,
                    paddr: 0,
                    file_size: 0x110,
                    mem_size: 0x110,
                    align: 0x1000,
                },
                Elf64ProgramHeader {
                    segment_type: PT_LOAD,
                    flags: PF_R | PF_W,
                    offset: 0x110,
                    vaddr: 0x1110,
                    paddr: 0x1110,
                    file_size: 0x50,
                    mem_size: 0x60,
                    align: 0x1000,
                },
                Elf64ProgramHeader {
                    segment_type: PT_DYNAMIC,
                    flags: PF_R | PF_W,
                    offset: 0x120,
                    vaddr: 0x1120,
                    paddr: 0x1120,
                    file_size: 0x40,
                    mem_size: 0x40,
                    align: 8,
                },
            ])
        );
    }

    #[test_case]
    fn program_headers_rejects_a_table_that_the_file_does_not_hold() {
        let file = tiny_elf();
        let mut header = Elf64Header::parse(&file).unwrap();
        // The table of three entries ends one byte after this.
        assert_eq!(
            header.program_headers(&file[..64 + 56 * 3 - 1]),
            Err("ELF: program header table is out of the file")
        );
        header.program_header_offset = u64::MAX;
        assert_eq!(
            header.program_headers(&file),
            Err("ELF: program header table is out of the file")
        );
    }

    #[test_case]
    fn program_headers_rejects_an_entry_size_other_than_56() {
        let file = tiny_elf();
        let mut header = Elf64Header::parse(&file).unwrap();
        header.program_header_entry_size = 64;
        assert_eq!(
            header.program_headers(&file),
            Err("ELF: unexpected size of a program header")
        );
    }

    #[test_case]
    fn load_segments_picks_the_segments_to_load() {
        let file = tiny_elf();
        let header = Elf64Header::parse(&file).unwrap();
        assert_eq!(
            header.load_segments(&file),
            Ok(alloc::vec![
                LoadSegment {
                    vaddr: 0,
                    mem_size: 0x110,
                    data: &file[..0x110],
                    readable: true,
                    writable: false,
                    executable: true,
                },
                LoadSegment {
                    vaddr: 0x1110,
                    mem_size: 0x60,
                    data: &file[0x110..],
                    readable: true,
                    writable: true,
                    executable: false,
                },
            ])
        );
    }

    // tiny_elf() with the 8 bytes at `offset` replaced.
    fn tiny_elf_with(offset: usize, value: u64) -> Vec<u8> {
        let mut file = tiny_elf();
        file[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
        file
    }

    fn load_segments_error_with(
        offset: usize,
        value: u64,
    ) -> Option<&'static str> {
        let file = tiny_elf_with(offset, value);
        let header = Elf64Header::parse(&file).unwrap();
        header.load_segments(&file).err()
    }

    #[test_case]
    fn load_segments_rejects_segments_that_do_not_fit() {
        // The fields of the second program header, which starts at 0x78.
        const P_OFFSET: usize = 0x80;
        const P_VADDR: usize = 0x88;
        const P_FILESZ: usize = 0x98;
        const P_MEMSZ: usize = 0xa0;
        assert_eq!(
            load_segments_error_with(P_MEMSZ, 0x4f),
            Some("ELF: segment is larger in the file than in memory")
        );
        assert_eq!(
            load_segments_error_with(P_VADDR, u64::MAX - 0x5f),
            Some("ELF: segment goes over the end of the address space")
        );
        assert_eq!(
            load_segments_error_with(P_FILESZ, 0x51),
            Some("ELF: segment is out of the file")
        );
        assert_eq!(
            load_segments_error_with(P_OFFSET, u64::MAX),
            Some("ELF: segment is out of the file")
        );
    }

    #[test_case]
    fn dynamic_entries_reads_the_table_up_to_dt_null() {
        let file = tiny_elf();
        let header = Elf64Header::parse(&file).unwrap();
        let dynamic = header.dynamic_entries(&file).unwrap();
        assert_eq!(
            dynamic,
            alloc::vec![
                Elf64Dyn {
                    tag: DT_RELA,
                    value: 0xe8,
                },
                Elf64Dyn {
                    tag: DT_RELASZ,
                    value: 24,
                },
                Elf64Dyn {
                    tag: DT_RELAENT,
                    value: 24,
                },
            ]
        );
        assert_eq!(dynamic_value(&dynamic, DT_RELASZ), Some(24));
        // DT_STRTAB
        assert_eq!(dynamic_value(&dynamic, 5), None);
    }

    #[test_case]
    fn dynamic_entries_is_empty_without_pt_dynamic() {
        // The third program header starts at 0xb0. This turns its p_type
        // and p_flags into zeros, and the type 0 is PT_NULL.
        let file = tiny_elf_with(0xb0, 0);
        let header = Elf64Header::parse(&file).unwrap();
        assert_eq!(header.dynamic_entries(&file), Ok(Vec::new()));
    }

    #[test_case]
    fn dynamic_entries_rejects_a_table_that_the_file_does_not_hold() {
        // p_offset of the third program header
        let file = tiny_elf_with(0xb8, 0x121);
        let header = Elf64Header::parse(&file).unwrap();
        assert_eq!(
            header.dynamic_entries(&file),
            Err("ELF: dynamic table is out of the file")
        );
    }

    #[test_case]
    fn relocations_reads_the_table_that_dt_rela_points_to() {
        let file = tiny_elf();
        let header = Elf64Header::parse(&file).unwrap();
        let relocations = header.relocations(&file).unwrap();
        assert_eq!(
            relocations,
            alloc::vec![Elf64Rela {
                offset: 0x1118,
                info: 8,
                addend: 0x1110,
            }]
        );
        assert_eq!(relocations[0].relocation_type(), R_X86_64_RELATIVE);
        assert_eq!(relocations[0].symbol_index(), 0);
    }

    fn relocations_with(offset: usize, value: u64) -> Result<Vec<Elf64Rela>> {
        let file = tiny_elf_with(offset, value);
        let header = Elf64Header::parse(&file).unwrap();
        header.relocations(&file)
    }

    #[test_case]
    fn relocations_is_empty_without_dt_rela() {
        // The dynamic table starts at 0x120 with the tag DT_RELA. This
        // turns the tag into DT_NULL, which ends the table.
        assert_eq!(relocations_with(0x120, 0), Ok(Vec::new()));
    }

    #[test_case]
    fn relocations_rejects_a_table_that_is_not_as_the_file_says() {
        // The fields of the dynamic table, which starts at 0x120.
        const DT_RELA_VALUE: usize = 0x128;
        const DT_RELASZ_TAG: usize = 0x130;
        const DT_RELASZ_VALUE: usize = 0x138;
        const DT_RELAENT_VALUE: usize = 0x148;
        // The address is between the two segments.
        assert_eq!(
            relocations_with(DT_RELA_VALUE, 0x1000),
            Err("ELF: address is not in the file")
        );
        // The table reaches over the end of the first segment.
        assert_eq!(
            relocations_with(DT_RELASZ_VALUE, 48),
            Err("ELF: address is not in the file")
        );
        // DT_DEBUG takes the place of DT_RELASZ.
        assert_eq!(
            relocations_with(DT_RELASZ_TAG, 21),
            Err("ELF: relocation table has no size")
        );
        assert_eq!(
            relocations_with(DT_RELASZ_VALUE, 25),
            Err("ELF: unexpected size of relocation entries")
        );
        assert_eq!(
            relocations_with(DT_RELAENT_VALUE, 16),
            Err("ELF: unexpected size of relocation entries")
        );
    }
}
