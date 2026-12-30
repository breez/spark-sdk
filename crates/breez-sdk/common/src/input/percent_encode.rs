// Simplified percent encoding/decoding based on RFC 3986
// Adapted from percent-encoding-rfc3986 crate

/// Percent-encode a string according to RFC 3986.
/// Encodes all non-alphanumeric characters except: - _ . ~
pub fn encode(input: &str) -> String {
    let mut result = String::new();

    for byte in input.bytes() {
        match byte {
            // Unreserved characters (ALPHA / DIGIT / "-" / "." / "_" / "~")
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                result.push(byte as char);
            }
            // All other characters must be percent-encoded
            _ => {
                use std::fmt::Write;
                // Writing to a `String` cannot fail.
                let _ = write!(result, "%{byte:02X}");
            }
        }
    }

    result
}

/// Percent-decode a string according to RFC 3986.
/// Returns an error if the encoding is invalid (e.g., '%' not followed by two hex digits).
pub fn decode(input: &str) -> Result<String, String> {
    let mut bytes = Vec::new();
    let mut chars = input.chars();

    while let Some(c) = chars.next() {
        if c == '%' {
            // Must be followed by exactly two hex digits
            let hex1 = chars.next().ok_or_else(|| {
                "Invalid percent encoding: incomplete escape sequence".to_string()
            })?;
            let hex2 = chars.next().ok_or_else(|| {
                "Invalid percent encoding: incomplete escape sequence".to_string()
            })?;

            let hex_str: String = [hex1, hex2].iter().collect();
            let byte = u8::from_str_radix(&hex_str, 16).map_err(|_| {
                format!("Invalid percent encoding: invalid hex characters '{hex_str}'")
            })?;

            bytes.push(byte);
        } else {
            // Any non-'%' character is passed through as-is
            let mut buf = [0u8; 4];
            let encoded = c.encode_utf8(&mut buf);
            bytes.extend_from_slice(encoded.as_bytes());
        }
    }

    String::from_utf8(bytes)
        .map_err(|e| format!("Invalid percent encoding: invalid UTF-8 sequence: {e}"))
}

#[cfg(test)]
mod tests;
