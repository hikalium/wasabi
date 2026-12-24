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

    // FILE_HEADER and the program header table that it points to, as
    // `readelf -l` shows it: a segment of code, a segment of data, and the
    // dynamic table, which is a part of the segment of data.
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
        [&FILE_HEADER[..], &PROGRAM_HEADERS].concat()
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
}
