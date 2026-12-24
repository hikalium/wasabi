use crate::result::Result;
use crate::slice::Sliceable;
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
}
