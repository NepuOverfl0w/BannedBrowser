//! Form data (HTML §4.10.21): constructing a form's entry list (§4.10.21.4) and the three
//! encodings (`application/x-www-form-urlencoded`, `multipart/form-data`, `text/plain`).
//! Form submission (bb-engine) and FormData (bb-webapi) share them.

use encoding_rs::Encoding;

use crate::{Document, InputType, NodeId};

/// One entry's value in an entry list (HTML §4.10.21.4): a string or a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntryValue {
    Text(String),
    /// A file: its name, type (MIME type, may be empty) and contents.
    File {
        name: String,
        content_type: String,
        bytes: Vec<u8>,
    },
}

impl EntryValue {
    /// An empty file named `name` (what a file input with no file submits).
    pub fn empty_file(name: &str) -> Self {
        EntryValue::File {
            name: name.to_string(),
            content_type: "application/octet-stream".into(),
            bytes: Vec::new(),
        }
    }
}

/// Whether `el` is a button (§4.10.2): submit, reset, button and image inputs, `<button>`.
pub fn is_button(doc: &Document, el: NodeId) -> bool {
    doc.is_html(el, "button")
        || (doc.is_html(el, "input")
            && matches!(
                doc.input_type(el),
                InputType::Submit | InputType::Reset | InputType::Button | InputType::Image
            ))
}

/// §4.10.10 an option's value: its `value` attribute, else its text with whitespace stripped
/// and collapsed.
pub fn option_value(doc: &Document, option: NodeId) -> String {
    match doc.attr(option, "value") {
        Some(v) => v.to_string(),
        None => option_label(doc, option),
    }
}

/// An option's label as shown: its `label` attribute if non-empty, else its collapsed text.
pub fn option_label(doc: &Document, option: NodeId) -> String {
    if let Some(l) = doc.attr(option, "label").filter(|l| !l.is_empty()) {
        return l.to_string();
    }
    doc.text_content(option).split_ascii_whitespace().collect::<Vec<_>>().join(" ")
}

/// §4.10.21.4 "constructing the entry list". `image_point` is where an image button
/// submitter was clicked (CSS px relative to the image).
pub fn entry_list(
    doc: &Document,
    form: NodeId,
    submitter: Option<NodeId>,
    image_point: Option<(i32, i32)>,
    encoding: &'static Encoding,
) -> Vec<(String, EntryValue)> {
    entry_list_with_file_sources(doc, form, submitter, image_point, encoding).0
}

/// HTML §4.10.22.4: construct the same list while retaining selected-file provenance for hosts
/// that must keep the original File object identities. Each source is
/// (entry index, input element, selected-file index); non-input files have none.
pub fn entry_list_with_file_sources(
    doc: &Document,
    form: NodeId,
    submitter: Option<NodeId>,
    image_point: Option<(i32, i32)>,
    encoding: &'static Encoding,
) -> (Vec<(String, EntryValue)>, Vec<(usize, NodeId, usize)>) {
    let mut out = Vec::new();
    let mut sources = Vec::new();
    for el in doc.form_controls(form) {
        // §4.13.7.4 a form-associated custom element's entry construction.
        if let Some(sub) = doc.face_submission(el) {
            if doc.is_disabled(el) || doc.ancestors(el).any(|a| doc.is_html(a, "datalist")) {
                continue;
            }
            match sub {
                crate::forms::FaceSubmission::None => {}
                crate::forms::FaceSubmission::Value(v) => {
                    if let Some(name) = doc.attr(el, "name").filter(|n| !n.is_empty()) {
                        out.push((name.to_string(), v.clone()));
                    }
                }
                crate::forms::FaceSubmission::Entries(list) => out.extend(list.iter().cloned()),
            }
            continue;
        }
        let submittable = doc.is_html(el, "button")
            || doc.is_html(el, "input")
            || doc.is_html(el, "select")
            || doc.is_html(el, "textarea");
        if !submittable
            || doc.ancestors(el).any(|a| doc.is_html(a, "datalist"))
            || doc.is_disabled(el)
            || (is_button(doc, el) && Some(el) != submitter)
        {
            continue;
        }
        let ty = doc.is_html(el, "input").then(|| doc.input_type(el));
        if matches!(ty, Some(InputType::Checkbox) | Some(InputType::Radio)) && !doc.checkedness(el) {
            continue;
        }
        if ty == Some(InputType::Image) {
            let name = doc.attr(el, "name").unwrap_or("");
            let prefix = if name.is_empty() { String::new() } else { format!("{name}.") };
            let (x, y) = image_point.unwrap_or((0, 0));
            out.push((format!("{prefix}x"), EntryValue::Text(x.to_string())));
            out.push((format!("{prefix}y"), EntryValue::Text(y.to_string())));
            continue;
        }
        let Some(name) = doc.attr(el, "name").filter(|n| !n.is_empty()) else { continue };
        let name = name.to_string();
        if doc.is_html(el, "select") {
            for o in doc.list_of_options(el) {
                if doc.option_selectedness(o) && !doc.option_disabled(o) {
                    out.push((name.clone(), EntryValue::Text(option_value(doc, o))));
                }
            }
        } else if ty == Some(InputType::File) {
            let files = doc.selected_files(el);
            if files.is_empty() {
                out.push((name, EntryValue::empty_file("")));
            } else {
                for (index, file) in files.iter().enumerate() {
                    sources.push((out.len(), el, index));
                    out.push((
                        name.clone(),
                        EntryValue::File {
                            name: file.name.clone(),
                            content_type: file.content_type.clone(),
                            bytes: file.bytes.clone(),
                        },
                    ));
                }
            }
        } else if ty == Some(InputType::Hidden) && name == "_charset_" {
            out.push((name, EntryValue::Text(encoding.name().to_string())));
        } else {
            out.push((name, EntryValue::Text(doc.control_value(el))));
        }
        // dirname: the element's directionality.
        let dir_capable = doc.is_html(el, "textarea")
            || matches!(ty, Some(InputType::Text) | Some(InputType::Search) | Some(InputType::Hidden));
        if dir_capable {
            if let Some(dirname) = doc.attr(el, "dirname").filter(|d| !d.is_empty()) {
                let rtl = std::iter::once(el)
                    .chain(doc.ancestors(el))
                    .find_map(|a| doc.attr(a, "dir"))
                    .is_some_and(|d| d.eq_ignore_ascii_case("rtl"));
                out.push((dirname.to_string(), EntryValue::Text(if rtl { "rtl" } else { "ltr" }.into())));
            }
        }
    }
    (out, sources)
}

/// Line breaks become CR LF (§4.10.21.4 "convert to a list of name-value pairs").
fn crlf(s: &str) -> String {
    crate::normalize_newlines(s).replace('\n', "\r\n")
}

/// Encode text in `enc`; characters it can't represent become HTML numeric character
/// references (what encoding_rs does for HTML forms).
fn encode(s: &str, enc: &'static Encoding) -> Vec<u8> {
    enc.encode(s).0.into_owned()
}

/// URL §5.2 application/x-www-form-urlencoded byte serializer.
fn urlencode_bytes(bytes: &[u8], out: &mut String) {
    for &b in bytes {
        match b {
            b' ' => out.push('+'),
            b'*' | b'-' | b'.' | b'_' | b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
}

/// URL §5.2 application/x-www-form-urlencoded serializer, with the form's encoding.
pub fn urlencode(entries: &[(String, EntryValue)], enc: &'static Encoding) -> String {
    let mut out = String::new();
    for (i, (name, value)) in entries.iter().enumerate() {
        if i > 0 {
            out.push('&');
        }
        let v = match value {
            EntryValue::Text(t) => crlf(t),
            // A File value becomes its name, whose line breaks are normalized too.
            EntryValue::File { name, .. } => crlf(name),
        };
        urlencode_bytes(&encode(&crlf(name), enc), &mut out);
        out.push('=');
        urlencode_bytes(&encode(&v, enc), &mut out);
    }
    out
}

/// §4.10.21.9 text/plain encoding.
pub fn text_plain(entries: &[(String, EntryValue)], enc: &'static Encoding) -> Vec<u8> {
    let mut s = String::new();
    for (name, value) in entries {
        let v = match value {
            EntryValue::Text(t) => crlf(t),
            // A File value becomes its name, whose line breaks are normalized too.
            EntryValue::File { name, .. } => crlf(name),
        };
        s.push_str(&crlf(name));
        s.push('=');
        s.push_str(&v);
        s.push_str("\r\n");
    }
    encode(&s, enc)
}

/// §4.10.21.8 multipart/form-data encoding (RFC 7578). Names and filenames escape `"`, CR and
/// LF as `%22`, `%0D` and `%0A`.
pub fn multipart(entries: &[(String, EntryValue)], enc: &'static Encoding, boundary: &str) -> Vec<u8> {
    // HTML §4.10.22.7: names and string values normalize line breaks, but a
    // File's filename only escapes its existing CR/LF bytes, without expanding.
    let esc = |s: &str| s.replace('"', "%22").replace('\r', "%0D").replace('\n', "%0A");
    let mut body = Vec::new();
    for (name, value) in entries {
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        match value {
            EntryValue::Text(t) => {
                body.extend_from_slice(b"Content-Disposition: form-data; name=\"");
                body.extend_from_slice(&encode(&esc(&crlf(name)), enc));
                body.extend_from_slice(b"\"\r\n\r\n");
                body.extend_from_slice(&encode(&crlf(t), enc));
            }
            EntryValue::File { name: file, content_type, bytes } => {
                body.extend_from_slice(b"Content-Disposition: form-data; name=\"");
                body.extend_from_slice(&encode(&esc(&crlf(name)), enc));
                body.extend_from_slice(b"\"; filename=\"");
                body.extend_from_slice(&encode(&esc(file), enc));
                let ty = if content_type.is_empty() { "application/octet-stream" } else { content_type };
                body.extend_from_slice(format!("\"\r\nContent-Type: {ty}\r\n\r\n").as_bytes());
                body.extend_from_slice(bytes);
            }
        }
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    body
}

#[cfg(test)]
mod tests {
    use super::{multipart, EntryValue};

    #[test]
    fn multipart_normalizes_field_names_but_not_file_names() {
        let entries = vec![
            ("a\rb\nc".into(), EntryValue::Text("x\ry\nz".into())),
            (
                "f\ng".into(),
                EntryValue::File {
                    name: "a\rb\nc\n\rd\".txt".into(),
                    content_type: "application/octet-stream".into(),
                    bytes: vec![0, 255, b'\r', b'\n'],
                },
            ),
        ];
        let body = multipart(&entries, encoding_rs::UTF_8, "boundary");
        let text = String::from_utf8_lossy(&body);
        assert!(text.contains("name=\"a%0D%0Ab%0D%0Ac\"\r\n\r\nx\r\ny\r\nz\r\n"));
        assert!(text.contains("name=\"f%0D%0Ag\"; filename=\"a%0Db%0Ac%0A%0Dd%22.txt\""));
        assert!(body.windows(4).any(|window| window == [0, 255, b'\r', b'\n']));
    }
}
