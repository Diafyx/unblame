//! CRC-32C, a checksum that finds damaged data. It always finds a change
//! within 32 bits in a row, and nearly always a larger one. It does not
//! protect against someone who changes the file on purpose, since they can
//! compute a new checksum.

/// The CRC of every possible byte, so each input byte needs one lookup.
const TABLE: [u32; 256] = table();

const fn table() -> [u32; 256] {
    // The CRC-32C polynomial, with its bits in reverse order.
    const POLYNOMIAL: u32 = 0x82F6_3B78;
    let mut table = [0; 256];
    let mut index = 0;
    let mut byte = 0;
    while index < table.len() {
        let mut crc: u32 = byte;
        let mut bit = 0;
        while bit < 8 {
            let carry = crc & 1 == 1;
            crc >>= 1;
            if carry {
                crc ^= POLYNOMIAL;
            }
            bit += 1;
        }
        table[index] = crc;
        index += 1;
        byte += 1;
    }
    table
}

pub fn crc32c(data: &[u8]) -> u32 {
    !data.iter().fold(!0, |crc: u32, &byte| {
        let low = crc.to_le_bytes()[0];
        (crc >> 8) ^ TABLE[usize::from(low ^ byte)]
    })
}

#[cfg(test)]
mod tests {
    use super::crc32c;

    /// The usual check value for CRC-32C, and the examples in RFC 3720,
    /// section B.4.
    #[test]
    fn matches_the_published_values() {
        let up: Vec<u8> = (0..32).collect();
        let down: Vec<u8> = (0..32).rev().collect();
        assert_eq!(crc32c(b""), 0);
        assert_eq!(crc32c(b"123456789"), 0xE306_9283);
        assert_eq!(crc32c(&[0; 32]), 0x8A91_36AA);
        assert_eq!(crc32c(&[0xFF; 32]), 0x62A8_AB43);
        assert_eq!(crc32c(&up), 0x46DD_794E);
        assert_eq!(crc32c(&down), 0x113F_DB5C);
    }
}
