//! RFC 2046 §5.1.1 / RFC 7578: byte-oriented multipart/form-data parsing.
//! Delimiters are recognized as complete lines, never just boundary prefixes.

pub(crate) struct Part {
    pub name: String,
    pub filename: Option<String>,
    pub content_type: Option<String>,
    pub body: Vec<u8>,
}

/// RFC 2045 §5.1 / RFC 2183 §2: semicolon-separated parameters, with quoted
/// strings and quoted-pair escapes. Parameter names are ASCII case-insensitive.
pub(crate) fn parameters(input: &str) -> Option<(String, Vec<(String, String)>)> {
    let bytes = input.as_bytes();
    let first = bytes.iter().position(|&byte| byte == b';').unwrap_or(bytes.len());
    let kind = input[..first].trim_matches([' ', '\t']).to_ascii_lowercase();
    let mut position = first;
    let mut output = Vec::new();
    while position < bytes.len() {
        position += 1; // semicolon
        while matches!(bytes.get(position), Some(b' ' | b'\t')) {
            position += 1;
        }
        if position == bytes.len() {
            break;
        }
        let start = position;
        while bytes.get(position).is_some_and(|&byte| token(byte)) {
            position += 1;
        }
        if position == start {
            return None;
        }
        let name = input[start..position].to_ascii_lowercase();
        while matches!(bytes.get(position), Some(b' ' | b'\t')) {
            position += 1;
        }
        if bytes.get(position) != Some(&b'=') {
            return None;
        }
        position += 1;
        while matches!(bytes.get(position), Some(b' ' | b'\t')) {
            position += 1;
        }
        let value = if bytes.get(position) == Some(&b'"') {
            position += 1;
            let mut value = Vec::new();
            loop {
                let byte = *bytes.get(position)?;
                position += 1;
                match byte {
                    b'"' => break,
                    b'\\' => {
                        let byte = *bytes.get(position)?;
                        if matches!(byte, b'\r' | b'\n' | 0) {
                            return None;
                        }
                        value.push(byte);
                        position += 1;
                    }
                    b'\r' | b'\n' | 0 => return None,
                    byte => value.push(byte),
                }
            }
            while matches!(bytes.get(position), Some(b' ' | b'\t')) {
                position += 1;
            }
            if position != bytes.len() && bytes[position] != b';' {
                return None;
            }
            String::from_utf8(value).ok()?
        } else {
            let start = position;
            while bytes.get(position).is_some_and(|&byte| byte != b';') {
                position += 1;
            }
            input[start..position].trim_matches([' ', '\t']).to_string()
        };
        if !output.iter().any(|(key, _)| *key == name) {
            output.push((name, value));
        }
    }
    Some((kind, output))
}

fn token(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte)
}

fn find(bytes: &[u8], pattern: &[u8], start: usize) -> Option<usize> {
    if pattern.is_empty() {
        return None;
    }
    bytes
        .get(start..)?
        .windows(pattern.len())
        .position(|window| window == pattern)
        .map(|position| start + position)
}

/// RFC 2046 §5.1.1 delimiter/close-delimiter, transport-padding and CRLF.
/// Only a closing delimiter may terminate at EOF; epilogues are ignored.
fn delimiter_end(bytes: &[u8], mut position: usize) -> Option<(usize, bool)> {
    let closed = bytes.get(position..position + 2) == Some(b"--");
    if closed {
        position += 2;
    }
    while matches!(bytes.get(position), Some(b' ' | b'\t')) {
        position += 1;
    }
    if closed && position == bytes.len() {
        return Some((position, true));
    }
    (bytes.get(position..position + 2) == Some(b"\r\n")).then_some((position + 2, closed))
}

fn next_delimiter(bytes: &[u8], pattern: &[u8], mut start: usize) -> Option<(usize, usize, bool)> {
    while let Some(position) = find(bytes, pattern, start) {
        if position == 0 || (position >= 2 && bytes.get(position - 2..position) == Some(b"\r\n")) {
            if let Some((end, closed)) = delimiter_end(bytes, position + pattern.len()) {
                return Some((position, end, closed));
            }
        }
        start = position + 1;
    }
    None
}

/// RFC 2046 §5.1.1 boundary grammar (1–70 bchars, no trailing space).
/// The grammar's fixed upper bound also bounds delimiter search work per byte.
fn valid_boundary(boundary: &str) -> bool {
    !boundary.is_empty()
        && boundary.len() <= 70
        && !boundary.ends_with(' ')
        && boundary.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"'()+_,-./:=? ".contains(&byte))
}

pub(crate) fn parse(bytes: &[u8], boundary: &str) -> Option<Vec<Part>> {
    if !valid_boundary(boundary) {
        return None;
    }
    let delimiter = format!("--{boundary}").into_bytes();
    let (_, mut position, closed) = next_delimiter(bytes, &delimiter, 0)?;
    let mut output = Vec::new();
    if closed {
        return Some(output);
    }
    loop {
        let header_end = find(bytes, b"\r\n\r\n", position)?;
        let header = String::from_utf8_lossy(&bytes[position..header_end]);
        let mut name = None;
        let mut filename = None;
        let mut content_type = None;
        for line in header.split("\r\n") {
            let (key, value) = line.split_once(':')?;
            if key.is_empty() || !key.bytes().all(token) {
                return None;
            }
            if key.eq_ignore_ascii_case("content-disposition") {
                let (kind, parameters) = parameters(value)?;
                if kind != "form-data" {
                    return None;
                }
                for (key, value) in parameters {
                    let value = value.replace("%22", "\"").replace("%0D", "\r").replace("%0A", "\n");
                    match key.as_str() {
                        "name" => name = Some(value),
                        "filename" => filename = Some(value),
                        _ => {}
                    }
                }
            } else if key.eq_ignore_ascii_case("content-type") {
                content_type = Some(value.trim_matches([' ', '\t']).to_string());
            }
        }
        let body_start = header_end + 4;
        let (next, end, closed) = next_delimiter(bytes, &delimiter, body_start)?;
        let body_end = next.checked_sub(2)?;
        if body_end < body_start {
            return None;
        }
        output.push(Part { name: name?, filename, content_type, body: bytes[body_start..body_end].to_vec() });
        if closed {
            return Some(output);
        }
        position = end;
    }
}

#[cfg(test)]
mod tests {
    use super::{parameters, parse};

    #[test]
    fn delimiter_lines_padding_preambles_and_epilogues() {
        let body = b"preamble\r\n--boundary \t\r\nContent-Disposition: form-data; name=\"x\"\r\n\r\none\r\n--boundary-not-a-delimiter\r\ntwo\r\n--boundary--\t \r\nepilogue";
        let parts = parse(body, "boundary").unwrap();
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].body, b"one\r\n--boundary-not-a-delimiter\r\ntwo");
        assert!(parse(b"--boundary--garbage\r\n", "boundary").is_none());
        assert!(parse(b"x--boundary--", "boundary").is_none());
        assert!(parse(b"--boundary--", "boundary").unwrap().is_empty());
    }

    #[test]
    fn quoted_parameters_do_not_split_at_embedded_semicolons() {
        let (_, values) = parameters("form-data; NAME=\"a;b\\\"c\"; filename=\"x\\\\y\"").unwrap();
        assert_eq!(values, vec![("name".into(), "a;b\"c".into()), ("filename".into(), "x\\y".into())]);
        assert!(parameters("form-data; name=\"unterminated").is_none());
    }

    #[test]
    fn randomized_bytes_and_parameters_never_panic() {
        let mut seed = 0x57ab_3e10u64;
        for _ in 0..5000 {
            let mut bytes = Vec::new();
            for _ in 0..(seed as usize % 256) {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                bytes.push((seed >> 32) as u8);
            }
            let _ = parse(&bytes, "boundary");
            let text = String::from_utf8_lossy(&bytes);
            let _ = parameters(&text);
            let _ = parse(b"--boundary--", &text);
            let mut framed = b"--boundary\r\nContent-Disposition: form-data; name=\"x\"\r\n\r\n".to_vec();
            framed.extend_from_slice(&bytes);
            framed.extend_from_slice(b"\r\n--boundary--\r\n");
            let _ = parse(&framed, "boundary");
            if !framed.is_empty() {
                let index = seed as usize % framed.len();
                framed[index] = (seed >> 32) as u8;
                let _ = parse(&framed, "boundary");
                let _ = parse(&framed[..index], "boundary");
            }
            seed = seed.wrapping_add(1);
        }
    }
}
