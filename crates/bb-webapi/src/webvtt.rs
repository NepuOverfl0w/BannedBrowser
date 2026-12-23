//! The WebVTT parser (WebVTT §6.1): a file's cues with their identifiers, timings,
//! settings and text. Region and style blocks are read past (regions aren't rendered here).

/// A parsed cue (WebVTT §3.1), before it becomes a VTTCue.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedCue {
    pub id: String,
    pub start: f64,
    pub end: f64,
    pub text: String,
    pub vertical: &'static str,
    pub snap_to_lines: bool,
    /// None is "auto".
    pub line: Option<f64>,
    pub line_align: &'static str,
    pub position: Option<f64>,
    pub position_align: &'static str,
    pub size: f64,
    pub align: &'static str,
}

impl ParsedCue {
    fn new(id: String) -> ParsedCue {
        ParsedCue {
            id,
            start: 0.0,
            end: 0.0,
            text: String::new(),
            vertical: "",
            snap_to_lines: true,
            line: None,
            line_align: "start",
            position: None,
            position_align: "auto",
            size: 100.0,
            align: "center",
        }
    }
}

/// WebVTT §6.1 "WebVTT parser algorithm": the cues of a file, or None when it isn't a
/// WebVTT file (no "WEBVTT" signature).
pub fn parse(bytes: &[u8]) -> Option<Vec<ParsedCue>> {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let text = String::from_utf8_lossy(bytes);
    // §6.1 step 1 (the decoder and preprocessing): NULs are U+FFFD, and CRLF and CR are LF.
    let text = text.replace('\0', "\u{FFFD}").replace("\r\n", "\n").replace('\r', "\n");
    let input: Vec<char> = text.chars().collect();
    let mut pos = 0;
    // Steps 5–6: the signature.
    if input.len() < 6 || input[..6].iter().collect::<String>() != "WEBVTT" {
        return None;
    }
    if input.len() > 6 && !matches!(input[6], ' ' | '\t' | '\n') {
        return None;
    }
    // Steps 7–9: the rest of the signature line.
    while pos < input.len() && input[pos] != '\n' {
        pos += 1;
    }
    let mut cues = Vec::new();
    if pos >= input.len() {
        return Some(cues);
    }
    pos += 1;
    // Step 10: the header's block.
    if pos < input.len() && input[pos] != '\n' {
        collect_block(&input, &mut pos, true);
    }
    // Steps 11–12: the blocks.
    while pos < input.len() {
        while pos < input.len() && input[pos] == '\n' {
            pos += 1;
        }
        if let Some(cue) = collect_block(&input, &mut pos, false) {
            cues.push(cue);
        }
    }
    Some(cues)
}

/// WebVTT §6.1 "collect a WebVTT block": a cue, or None for any other block.
fn collect_block(input: &[char], pos: &mut usize, in_header: bool) -> Option<ParsedCue> {
    let mut line_count = 0;
    let mut previous = *pos;
    let mut buffer = String::new();
    let mut seen_cue = false;
    let mut seen_arrow = false;
    let mut cue: Option<ParsedCue> = None;
    loop {
        let start = *pos;
        while *pos < input.len() && input[*pos] != '\n' {
            *pos += 1;
        }
        let line: String = input[start..*pos].iter().collect();
        line_count += 1;
        if *pos < input.len() {
            *pos += 1;
        }
        if line.contains("-->") {
            if !in_header && (line_count == 1 || (line_count == 2 && !seen_arrow)) {
                seen_arrow = true;
                previous = *pos;
                let mut c = ParsedCue::new(std::mem::take(&mut buffer));
                if timings_and_settings(&line, &mut c) {
                    cue = Some(c);
                    seen_cue = true;
                } else {
                    cue = None;
                }
            } else {
                *pos = previous;
                break;
            }
        } else if line.is_empty() {
            break;
        } else {
            // Region and style blocks (line 2 of a block that has no cue) are read past.
            let _ = seen_cue;
            if !buffer.is_empty() {
                buffer.push('\n');
            }
            buffer.push_str(&line);
            previous = *pos;
        }
        if *pos >= input.len() {
            break;
        }
    }
    let mut cue = cue?;
    cue.text = buffer;
    Some(cue)
}

/// WebVTT §6.3 "collect WebVTT cue timings and settings".
fn timings_and_settings(line: &str, cue: &mut ParsedCue) -> bool {
    let chars: Vec<char> = line.chars().collect();
    let mut pos = 0;
    let skip_ws = |pos: &mut usize| {
        while *pos < chars.len() && matches!(chars[*pos], ' ' | '\t' | '\n' | '\u{C}' | '\r') {
            *pos += 1;
        }
    };
    skip_ws(&mut pos);
    let Some(start) = timestamp(&chars, &mut pos) else { return false };
    skip_ws(&mut pos);
    if chars.get(pos..pos + 3) != Some(&['-', '-', '>']) {
        return false;
    }
    pos += 3;
    skip_ws(&mut pos);
    let Some(end) = timestamp(&chars, &mut pos) else { return false };
    cue.start = start;
    cue.end = end;
    let rest: String = chars[pos..].iter().collect();
    settings(&rest, cue);
    true
}

/// WebVTT §6.3 "collect a WebVTT timestamp": [hh:]mm:ss.ttt.
fn timestamp(chars: &[char], pos: &mut usize) -> Option<f64> {
    let digits = |pos: &mut usize| -> (u64, usize) {
        let start = *pos;
        let mut v: u64 = 0;
        while *pos < chars.len() && chars[*pos].is_ascii_digit() {
            v = v.saturating_mul(10).saturating_add(chars[*pos] as u64 - '0' as u64);
            *pos += 1;
        }
        (v, *pos - start)
    };
    let mut hours_unit = false;
    if !chars.get(*pos).is_some_and(|c| c.is_ascii_digit()) {
        return None;
    }
    let (mut v1, n1) = digits(pos);
    if n1 != 2 || v1 > 59 {
        hours_unit = true;
    }
    if chars.get(*pos) != Some(&':') {
        return None;
    }
    *pos += 1;
    let (mut v2, n2) = digits(pos);
    if n2 != 2 {
        return None;
    }
    let v3;
    if hours_unit || chars.get(*pos) == Some(&':') {
        if chars.get(*pos) != Some(&':') {
            return None;
        }
        *pos += 1;
        let (x, n3) = digits(pos);
        if n3 != 2 {
            return None;
        }
        v3 = x;
    } else {
        v3 = v2;
        v2 = v1;
        v1 = 0;
    }
    if chars.get(*pos) != Some(&'.') {
        return None;
    }
    *pos += 1;
    let (v4, n4) = digits(pos);
    if n4 != 3 || v2 > 59 || v3 > 59 {
        return None;
    }
    Some(v1 as f64 * 3600.0 + v2 as f64 * 60.0 + v3 as f64 + v4 as f64 / 1000.0)
}

/// WebVTT §6.3 "parse a percentage string": digits, optionally a "." and digits, then "%",
/// from 0 to 100.
fn percentage(s: &str) -> Option<f64> {
    let num = s.strip_suffix('%')?;
    let mut parts = num.splitn(2, '.');
    let int = parts.next()?;
    if int.is_empty() || !int.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if let Some(frac) = parts.next() {
        if frac.is_empty() || !frac.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
    }
    let v: f64 = num.parse().ok()?;
    (0.0..=100.0).contains(&v).then_some(v)
}

/// WebVTT §6.3 "parse the WebVTT cue settings": an invalid setting is skipped.
fn settings(input: &str, cue: &mut ParsedCue) {
    for setting in input.split([' ', '\t', '\n', '\u{C}', '\r']).filter(|s| !s.is_empty()) {
        let Some(colon) = setting.find(':') else { continue };
        if colon == 0 || colon == setting.len() - 1 {
            continue;
        }
        let (name, value) = (&setting[..colon], &setting[colon + 1..]);
        match name {
            "vertical" => match value {
                "rl" => cue.vertical = "rl",
                "lr" => cue.vertical = "lr",
                _ => {}
            },
            "line" => {
                let (linepos, linealign) = match value.split_once(',') {
                    Some((p, a)) => (p, Some(a)),
                    None => (value, None),
                };
                if !linepos.bytes().all(|b| matches!(b, b'-' | b'%' | b'.' | b'0'..=b'9'))
                    || !linepos.bytes().any(|b| b.is_ascii_digit())
                    || linepos.bytes().skip(1).any(|b| b == b'-')
                    || linepos.bytes().rev().skip(1).any(|b| b == b'%')
                {
                    continue;
                }
                let (number, snap) = if linepos.ends_with('%') {
                    match percentage(linepos) {
                        Some(v) => (v, false),
                        None => continue,
                    }
                } else {
                    if linepos.contains('.') {
                        continue;
                    }
                    match linepos.parse::<f64>() {
                        Ok(v) => (v, true),
                        Err(_) => continue,
                    }
                };
                let align = match linealign {
                    None | Some("start") => "start",
                    Some("center") => "center",
                    Some("end") => "end",
                    Some(_) => continue,
                };
                cue.line = Some(number);
                cue.snap_to_lines = snap;
                cue.line_align = align;
            }
            "position" => {
                let (colpos, colalign) = match value.split_once(',') {
                    Some((p, a)) => (p, Some(a)),
                    None => (value, None),
                };
                let Some(p) = percentage(colpos) else { continue };
                let align = match colalign {
                    None => "auto",
                    Some("line-left") => "line-left",
                    Some("center") => "center",
                    Some("line-right") => "line-right",
                    Some(_) => continue,
                };
                cue.position = Some(p);
                cue.position_align = align;
            }
            "size" => {
                if let Some(v) = percentage(value) {
                    cue.size = v;
                }
            }
            "align" => match value {
                "start" => cue.align = "start",
                "center" => cue.align = "center",
                "end" => cue.align = "end",
                "left" => cue.align = "left",
                "right" => cue.align = "right",
                _ => {}
            },
            _ => {}
        }
    }
}

// ---- cue text (WebVTT §6.4) ----

/// A WebVTT node object (WebVTT §3.5): cue text parsed into a tree.
#[derive(Debug, Clone, PartialEq)]
pub enum CueNode {
    Text(String),
    /// A timestamp tag, in seconds.
    Timestamp(f64),
    /// A class, italic, bold, underline, ruby, ruby text, voice or language object, by its
    /// tag name ("c", "i", "b", "u", "ruby", "rt", "v", "lang"), with its classes and its
    /// annotation (a voice's name, a language's tag).
    Element {
        tag: &'static str,
        classes: Vec<String>,
        annotation: String,
        children: Vec<CueNode>,
    },
}

enum Token {
    Text(String),
    Start(String, Vec<String>, String),
    End(String),
    Timestamp(String),
}

/// WebVTT §6.4 "WebVTT cue text tokenizer": the next token, or None at the end.
fn next_token(input: &[char], pos: &mut usize) -> Option<Token> {
    #[derive(PartialEq)]
    enum S {
        Data,
        Tag,
        StartTag,
        Class,
        Annotation,
        EndTag,
        Timestamp,
    }
    let mut state = S::Data;
    let mut result = String::new();
    let mut buffer = String::new();
    let mut classes: Vec<String> = Vec::new();
    if *pos >= input.len() {
        return None;
    }
    loop {
        let c = input.get(*pos).copied();
        match state {
            S::Data => match c {
                Some('&') => match bb_html::tokenizer::consume_char_ref(&input[*pos + 1..]) {
                    Some((s, n)) => {
                        result.push_str(&s);
                        *pos += n;
                    }
                    None => result.push('&'),
                },
                Some('<') => {
                    if result.is_empty() {
                        state = S::Tag;
                    } else {
                        return Some(Token::Text(result));
                    }
                }
                None => return Some(Token::Text(result)),
                Some(c) => result.push(c),
            },
            S::Tag => match c {
                Some('\t' | '\n' | '\u{C}' | ' ') => state = S::Annotation,
                Some('.') => state = S::Class,
                Some('/') => state = S::EndTag,
                Some(d) if d.is_ascii_digit() => {
                    result.push(d);
                    state = S::Timestamp;
                }
                Some('>') => {
                    *pos += 1;
                    return Some(Token::Start(String::new(), classes, String::new()));
                }
                None => return Some(Token::Start(String::new(), classes, String::new())),
                Some(c) => {
                    result.push(c);
                    state = S::StartTag;
                }
            },
            S::StartTag => match c {
                Some('\t' | '\u{C}' | ' ') => state = S::Annotation,
                Some('\n') => {
                    buffer.push('\n');
                    state = S::Annotation;
                }
                Some('.') => state = S::Class,
                Some('>') => {
                    *pos += 1;
                    return Some(Token::Start(result, classes, String::new()));
                }
                None => return Some(Token::Start(result, classes, String::new())),
                Some(c) => result.push(c),
            },
            S::Class => match c {
                Some('\t' | '\u{C}' | ' ') => {
                    classes.push(std::mem::take(&mut buffer));
                    state = S::Annotation;
                }
                Some('\n') => {
                    classes.push(std::mem::take(&mut buffer));
                    buffer.push('\n');
                    state = S::Annotation;
                }
                Some('.') => classes.push(std::mem::take(&mut buffer)),
                Some('>') => {
                    *pos += 1;
                    classes.push(buffer);
                    return Some(Token::Start(result, classes, String::new()));
                }
                None => {
                    classes.push(buffer);
                    return Some(Token::Start(result, classes, String::new()));
                }
                Some(c) => buffer.push(c),
            },
            S::Annotation => match c {
                Some('&') => match bb_html::tokenizer::consume_char_ref(&input[*pos + 1..]) {
                    Some((s, n)) => {
                        buffer.push_str(&s);
                        *pos += n;
                    }
                    None => buffer.push('&'),
                },
                Some('>') | None => {
                    if c.is_some() {
                        *pos += 1;
                    }
                    // Whitespace is collapsed and trimmed.
                    let annotation = buffer.split_ascii_whitespace().collect::<Vec<_>>().join(" ");
                    return Some(Token::Start(result, classes, annotation));
                }
                Some(c) => buffer.push(c),
            },
            S::EndTag => match c {
                Some('>') => {
                    *pos += 1;
                    return Some(Token::End(result));
                }
                None => return Some(Token::End(result)),
                Some(c) => result.push(c),
            },
            S::Timestamp => match c {
                Some('>') => {
                    *pos += 1;
                    return Some(Token::Timestamp(result));
                }
                None => return Some(Token::Timestamp(result)),
                Some(c) => result.push(c),
            },
        }
        *pos += 1;
    }
}

/// WebVTT §6.4 "WebVTT cue text parsing rules".
pub fn parse_cue_text(text: &str) -> Vec<CueNode> {
    let input: Vec<char> = text.chars().collect();
    let mut pos = 0;
    // The open objects: (tag, classes, annotation, children); the root has tag "".
    let mut stack: Vec<(&'static str, Vec<String>, String, Vec<CueNode>)> =
        vec![("", Vec::new(), String::new(), Vec::new())];
    fn close(stack: &mut Vec<(&'static str, Vec<String>, String, Vec<CueNode>)>) {
        if stack.len() > 1 {
            if let Some((tag, classes, annotation, children)) = stack.pop() {
                if let Some(parent) = stack.last_mut() {
                    parent.3.push(CueNode::Element { tag, classes, annotation, children });
                }
            }
        }
    }
    while let Some(token) = next_token(&input, &mut pos) {
        let current = stack.last().map_or("", |s| s.0);
        match token {
            Token::Text(s) => {
                if let Some(top) = stack.last_mut() {
                    top.3.push(CueNode::Text(s));
                }
            }
            Token::Start(name, classes, annotation) => {
                let tag = match name.as_str() {
                    "c" => "c",
                    "i" => "i",
                    "b" => "b",
                    "u" => "u",
                    "ruby" => "ruby",
                    "rt" if current == "ruby" => "rt",
                    "v" => "v",
                    "lang" => "lang",
                    _ => continue,
                };
                stack.push((tag, classes, annotation, Vec::new()));
            }
            Token::End(name) => {
                if name == current && stack.len() > 1 {
                    close(&mut stack);
                } else if name == "ruby" && current == "rt" {
                    close(&mut stack);
                    close(&mut stack);
                }
            }
            Token::Timestamp(s) => {
                let chars: Vec<char> = s.chars().collect();
                let mut p = 0;
                if let Some(t) = timestamp(&chars, &mut p).filter(|_| p == chars.len()) {
                    if let Some(top) = stack.last_mut() {
                        top.3.push(CueNode::Timestamp(t));
                    }
                }
            }
        }
    }
    while stack.len() > 1 {
        close(&mut stack);
    }
    stack.pop().map(|s| s.3).unwrap_or_default()
}

/// WebVTT §6.5: a timestamp's text for a "timestamp" processing instruction.
pub fn serialize_timestamp(t: f64) -> String {
    let ms = (t * 1000.0).round() as u64;
    format!("{:02}:{:02}:{:02}.{:03}", ms / 3_600_000, (ms / 60_000) % 60, (ms / 1000) % 60, ms % 1000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cues_timings_settings_and_text() {
        let cues = parse(
            b"\xEF\xBB\xBFWEBVTT header\r\nKind: x\r\n\r\nNOTE skipped\n\nid1\n00:01.000 --> 00:02.500 line:10% align:left size:50% position:20%,line-left\nHello\nworld\n\n01:00:00.000 --> 01:00:01.000 line:-1,end vertical:rl bogus line:1.5\nTwo\n\n00:61.000 --> 00:62.000\nbad minutes\n",
        )
        .unwrap();
        assert_eq!(cues.len(), 2);
        assert_eq!((cues[0].id.as_str(), cues[0].start, cues[0].end), ("id1", 1.0, 2.5));
        assert_eq!(cues[0].text, "Hello\nworld");
        assert_eq!(
            (cues[0].line, cues[0].snap_to_lines, cues[0].align, cues[0].size),
            (Some(10.0), false, "left", 50.0)
        );
        assert_eq!((cues[0].position, cues[0].position_align), (Some(20.0), "line-left"));
        assert_eq!(
            (cues[1].start, cues[1].line, cues[1].line_align, cues[1].vertical),
            (3600.0, Some(-1.0), "end", "rl")
        );
        assert!(parse(b"WEBVTTX\n").is_none());
        assert!(parse(b"not vtt").is_none());
        assert_eq!(parse(b"WEBVTT").unwrap().len(), 0);
    }

    #[test]
    fn cue_text_markup() {
        let nodes = parse_cue_text(
            "<v.loud Joe  Bob>Hi <b>there</b></v> &amp; <ruby>a<rt>b</ruby><00:00:01.500>x<x>y</i>",
        );
        assert_eq!(
            nodes[0],
            CueNode::Element {
                tag: "v",
                classes: vec!["loud".into()],
                annotation: "Joe Bob".into(),
                children: vec![
                    CueNode::Text("Hi ".into()),
                    CueNode::Element {
                        tag: "b",
                        classes: vec![],
                        annotation: String::new(),
                        children: vec![CueNode::Text("there".into())]
                    },
                ],
            }
        );
        assert_eq!(nodes[1], CueNode::Text(" & ".into()));
        assert!(matches!(&nodes[2], CueNode::Element { tag: "ruby", children, .. } if children.len() == 2));
        assert_eq!(nodes[3], CueNode::Timestamp(1.5));
        assert_eq!(&nodes[4..], &[CueNode::Text("x".into()), CueNode::Text("y".into())]);
        assert_eq!(serialize_timestamp(3661.5), "01:01:01.500");
    }

    #[test]
    fn an_arrow_in_the_payload_starts_a_new_block() {
        let cues = parse(b"WEBVTT\n\n00:00.000 --> 00:01.000\na\n00:02.000 --> 00:03.000\nb\n").unwrap();
        assert_eq!(cues.len(), 2);
        assert_eq!((cues[0].text.as_str(), cues[1].text.as_str()), ("a", "b"));
    }
}
