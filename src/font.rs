extern crate alloc;

use core::cmp::Ordering;
use core::ops::Range;
use core::ptr::addr_of_mut;

const JP_FONT_SOURCE: &str = include_str!("../third_party/unifont/glyphs.txt");

// glyphs.txt has 16 lines per glyph, and every line is
// "glyph_XXXX.txt:" + 16 pixels + '\n' = 32 bytes, so each glyph is a
// 512-byte record. The records are sorted by code point, so a glyph is
// found by binary search over the file itself: nothing is built up
// front, however many glyphs there are.
const JP_GLYPH_LINE_LEN: usize = 32;
const JP_GLYPH_RECORD_LEN: usize = 16 * JP_GLYPH_LINE_LEN;
// The hex code point in the header, and the 16 pixels of a line.
const JP_GLYPH_CODE: Range<usize> = 6..10;
const JP_GLYPH_PIXELS: Range<usize> = 15..31;

fn jp_glyph_record(i: usize) -> Option<&'static [u8]> {
    JP_FONT_SOURCE
        .as_bytes()
        .get(i * JP_GLYPH_RECORD_LEN..(i + 1) * JP_GLYPH_RECORD_LEN)
}

fn jp_glyph_code(record: &[u8]) -> Option<u32> {
    let hex = core::str::from_utf8(record.get(JP_GLYPH_CODE)?).ok()?;
    u32::from_str_radix(hex, 16).ok()
}

// The record of c's 16x16 glyph, if the font has one.
fn find_glyph_16x16(c: char) -> Option<&'static [u8]> {
    let (mut lo, mut hi) = (0, JP_FONT_SOURCE.len() / JP_GLYPH_RECORD_LEN);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let record = jp_glyph_record(mid)?;
        match jp_glyph_code(record)?.cmp(&(c as u32)) {
            Ordering::Less => lo = mid + 1,
            Ordering::Greater => hi = mid,
            Ordering::Equal => return Some(record),
        }
    }
    None
}

pub fn get_glyph_width(c: char) -> i64 {
    if lookup_font_8x16(c).is_some() {
        8
    } else if find_glyph_16x16(c).is_some() {
        16
    } else {
        0
    }
}

#[test_case]
fn glyphs_txt_is_sorted_fixed_size_records() {
    assert_eq!(JP_FONT_SOURCE.len() % JP_GLYPH_RECORD_LEN, 0);
    let mut prev = None;
    for i in 0..JP_FONT_SOURCE.len() / JP_GLYPH_RECORD_LEN {
        let record = jp_glyph_record(i).unwrap();
        let code = jp_glyph_code(record).unwrap();
        assert!(prev < Some(code), "glyph {code:04X} is out of order");
        prev = Some(code);
        for line in record.chunks(JP_GLYPH_LINE_LEN) {
            assert_eq!(&line[..6], b"glyph_", "glyph {code:04X}");
            assert_eq!(&line[10..15], b".txt:", "glyph {code:04X}");
            assert_eq!(line[31], b'\n', "glyph {code:04X}");
        }
    }
}

#[test_case]
fn return_8_for_alphabet() {
    assert_eq!(get_glyph_width('A'), 8);
}

#[test_case]
fn return_16_for_日() {
    assert_eq!(get_glyph_width('日'), 16);
}

pub fn lookup_font_16x16(c: char) -> Option<[[char; 16]; 16]> {
    let record = find_glyph_16x16(c)?;
    let mut font = [[' '; 16]; 16];
    for (y, line) in record.chunks(JP_GLYPH_LINE_LEN).enumerate() {
        for (x, &pixel) in line.get(JP_GLYPH_PIXELS)?.iter().enumerate() {
            font[y][x] = pixel as char;
        }
    }
    Some(font)
}

pub fn lookup_font_8x16(c: char) -> Option<[[char; 8]; 16]> {
    const FONT_SOURCE: &str = include_str!("./font.txt");
    // The glyphs of all the 256 characters take 128 KiB. The first
    // call fills this table in place from the text of the font. A
    // table that is built in a local variable and moved here would
    // take more than twice that much of the stack at every call,
    // whether the table is built in that call or not.
    static mut FONT_CACHE: [[[char; 8]; 16]; 256] = [[['*'; 8]; 16]; 256];
    static mut FONT_CACHE_IS_FILLED: bool = false;
    let c = u8::try_from(c).ok()?;
    // SAFETY: The OS runs on one CPU, and no interrupt handler prints
    // while the table is being filled.
    let font = unsafe { &mut *addr_of_mut!(FONT_CACHE) };
    if unsafe { !FONT_CACHE_IS_FILLED } {
        let mut fi = FONT_SOURCE.split('\n');
        while let Some(line) = fi.next() {
            if let Some(line) = line.strip_prefix("0x") {
                if let Ok(idx) = u8::from_str_radix(line, 16) {
                    let glyph = &mut font[idx as usize];
                    for (y, line) in fi.clone().take(16).enumerate() {
                        for (x, c) in line.chars().enumerate() {
                            if let Some(e) = glyph[y].get_mut(x) {
                                *e = c;
                            }
                        }
                    }
                }
            }
        }
        unsafe { FONT_CACHE_IS_FILLED = true };
    }
    Some(font[c as usize])
}

#[test_case]
fn lookup_font_8x16_uses_little_of_the_stack() {
    use crate::x86::new_context;
    use crate::x86::switch_context;
    use alloc::vec;
    use core::mem::size_of;
    // Where each side is stopped
    static mut MAIN_RSP: u64 = 0;
    static mut SUB_RSP: u64 = 0;
    extern "sysv64" fn sub() -> ! {
        assert!(lookup_font_8x16('A').is_some());
        unsafe { switch_context(addr_of_mut!(SUB_RSP), MAIN_RSP) };
        unreachable!("Nothing switches to this stack again")
    }
    // Look up a glyph on a stack that is filled with zeros, and see
    // how much of it has been written.
    const STACK_SIZE: usize = 1024 * 1024;
    let mut stack = vec![0u64; STACK_SIZE / size_of::<u64>()];
    let top = stack.as_mut_ptr_range().end as u64;
    unsafe {
        SUB_RSP = new_context(top, sub);
        switch_context(addr_of_mut!(MAIN_RSP), SUB_RSP);
    }
    let unused = stack.iter().take_while(|word| **word == 0).count();
    let used = STACK_SIZE - unused * size_of::<u64>();
    assert!(used < 16 * 1024, "used {used} bytes of the stack");
}

#[test_case]
fn conversion_glyphs_are_available() {
    for c in "今日天気雨飴私名前中野貴社記者汽車帰".chars() {
        assert_eq!(get_glyph_width(c), 16, "{c}");
    }
}
