//! The font of the OS, for the apps.

pub const FONT_WIDTH: i64 = 8;
pub const FONT_HEIGHT: i64 = 16;

/// The pixels of a character: 16 rows from the top, each 8 pixels
/// wide. Bit x of a row is 1 when the pixel at x from the left is
/// drawn.
pub type Glyph = [u8; FONT_HEIGHT as usize];

const fn hex_digit(c: u8) -> usize {
    (match c {
        b'0'..=b'9' => c - b'0',
        b'a'..=b'f' => c - b'a' + 10,
        _ => panic!("not a hex digit"),
    }) as usize
}

/// Reads the font file of the OS. A glyph in it is a line of its
/// code like `0x41`, followed by 16 lines of `.` and `*`, where `*`
/// is a pixel that is drawn.
const fn parse_font(src: &[u8]) -> [Glyph; 256] {
    let mut font = [[0; FONT_HEIGHT as usize]; 256];
    let mut code = 0;
    let mut row = 0;
    let mut i = 0;
    while i < src.len() {
        // src[i] is the first byte of a line here.
        if src[i] == b'0' {
            code = hex_digit(src[i + 2]) * 16 + hex_digit(src[i + 3]);
            row = 0;
        } else if src[i] == b'.' || src[i] == b'*' {
            let mut x = 0;
            while x < FONT_WIDTH as usize {
                if src[i + x] == b'*' {
                    font[code][row] |= 1 << x;
                }
                x += 1;
            }
            row += 1;
        }
        while i < src.len() && src[i] != b'\n' {
            i += 1;
        }
        i += 1;
    }
    font
}

/// The glyphs of the characters from 0x00 to 0xff. The compiler
/// runs parse_font, so an app has this table but not the text of
/// the font file.
static FONT: [Glyph; 256] = parse_font(include_bytes!("../../src/font.txt"));

/// Returns the glyph of `c`. A character that the font does not
/// have gets a filled box.
pub fn glyph_of(c: char) -> &'static Glyph {
    const FILLED_BOX: Glyph = [0xff; FONT_HEIGHT as usize];
    FONT.get(c as usize).unwrap_or(&FILLED_BOX)
}

#[cfg(test)]
mod tests {
    use super::glyph_of;

    #[test]
    fn glyph_has_the_pixels_of_the_font_file() {
        // 0x41 in font.txt.
        const A: [&str; 16] = [
            "........", "...**...", "...**...", "...**...", "...**...",
            "..*..*..", "..*..*..", "..*..*..", "..*..*..", ".******.",
            ".*....*.", ".*....*.", ".*....*.", "***..***", "........",
            "........",
        ];
        for (y, row) in A.iter().enumerate() {
            for (x, pixel) in row.bytes().enumerate() {
                let drawn = glyph_of('A')[y] >> x & 1 == 1;
                assert_eq!(drawn, pixel == b'*', "({x}, {y})");
            }
        }
    }
    #[test]
    fn space_has_no_pixel() {
        assert_eq!(glyph_of(' '), &[0; 16]);
    }
    #[test]
    fn character_out_of_the_font_is_a_filled_box() {
        assert_eq!(glyph_of('\u{ff}'), &[0; 16]);
        assert_eq!(glyph_of('\u{100}'), &[0xff; 16]);
        assert_eq!(glyph_of('あ'), &[0xff; 16]);
    }
}
