/// Z-base-32 encoding alphabet
/// This alphabet is designed to be human-friendly and avoid ambiguous characters
const ZBASE32_ALPHABET: &[u8; 32] = b"ybndrfg8ejkmcpqxot1uwisza345h769";

/// Encode bytes as z-base-32 string
///
/// Z-base-32 is a base32 encoding variant optimized for human readability.
/// It encodes 5 bits per character and pads to full byte boundaries.
#[allow(clippy::arithmetic_side_effects)]
#[expect(
    clippy::indexing_slicing,
    reason = "every index is masked to 5 bits, inside the 32-entry alphabet"
)]
pub fn encode_zbase32(data: &[u8]) -> String {
    if data.is_empty() {
        return String::new();
    }

    let mut result = String::with_capacity((data.len() * 8).div_ceil(5));
    let mut buffer: u16 = 0;
    let mut bits_in_buffer: u8 = 0;

    for &byte in data {
        buffer = (buffer << 8) | u16::from(byte);
        bits_in_buffer += 8;

        while bits_in_buffer >= 5 {
            bits_in_buffer -= 5;
            let index = ((buffer >> bits_in_buffer) & 0x1F) as usize;
            result.push(char::from(ZBASE32_ALPHABET[index]));
        }
    }

    // Handle remaining bits
    if bits_in_buffer > 0 {
        let index = ((buffer << (5 - bits_in_buffer)) & 0x1F) as usize;
        result.push(char::from(ZBASE32_ALPHABET[index]));
    }

    result
}

#[cfg(test)]
mod tests;
