//! HTML §4.10.21: shared native/script form request construction.
use bb_dom::{Document, InputType, NodeId};
use bb_url::Url;
use encoding_rs::Encoding;

use bb_dom::form_data::{entry_list, multipart, text_plain, urlencode, EntryValue};

/// Encoded form POST data, independent of a transport implementation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostBody {
    pub content_type: String,
    pub body: Vec<u8>,
}

/// What a navigation comes from, for the page's `navigate` event (HTML §7.2.6.10).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NavSource {
    /// The link, submit button or form, in its document.
    pub element: Option<NodeId>,
    /// The entry list of a form that is submitted with POST.
    pub entries: Option<Vec<(String, EntryValue)>>,
}

/// A snapshot of the form's entry list, action, method and target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormSubmission {
    pub url: Url,
    pub post: Option<PostBody>,
    pub target: String,
    pub source: NavSource,
    /// The navigation replaces the session history entry.
    pub replace: bool,
}

pub fn is_submit_button(doc: &Document, el: NodeId) -> bool {
    if doc.is_html(el, "button") {
        return doc.button_type(el) == "submit";
    }
    doc.is_html(el, "input") && matches!(doc.input_type(el), InputType::Submit | InputType::Image)
}

/// HTML §4.10.21.6 "pick an encoding for the form".
pub fn form_encoding(doc: &Document, form: NodeId, doc_encoding: &'static Encoding) -> &'static Encoding {
    doc.attr(form, "accept-charset")
        .and_then(|a| a.split_ascii_whitespace().find_map(|label| Encoding::for_label(label.as_bytes())))
        .unwrap_or(doc_encoding)
        .output_encoding()
}

/// RFC 7578 §4.1: a boundary with 128 unpredictable bits.
pub fn new_boundary() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut boundary = String::from("----BannedBrowserFormBoundary");
    for i in 0..2u8 {
        let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
        hasher.write_u8(i);
        boundary.push_str(&format!("{:016x}", hasher.finish()));
    }
    boundary
}

/// HTML §4.10.21.3: construct a navigation using the actual selected file data.
/// Dialog submissions and unsupported URL schemes do not produce a request.
pub fn submission(
    doc: &Document,
    form: NodeId,
    submitter: Option<NodeId>,
    image_point: Option<(i32, i32)>,
    document_url: &Url,
    base_url: &Url,
    doc_encoding: &'static Encoding,
) -> Option<FormSubmission> {
    let entries = entry_list(doc, form, submitter, image_point, form_encoding(doc, form, doc_encoding));
    submission_of(doc, form, submitter, entries, document_url, base_url, doc_encoding)
}

/// [`submission`] with an entry list already constructed (a script's, after its `formdata`
/// event).
pub fn submission_of(
    doc: &Document,
    form: NodeId,
    submitter: Option<NodeId>,
    entries: Vec<(String, EntryValue)>,
    document_url: &Url,
    base_url: &Url,
    doc_encoding: &'static Encoding,
) -> Option<FormSubmission> {
    let from = |attr: &str, form_attr: &str| -> Option<String> {
        submitter
            .filter(|&s| is_submit_button(doc, s))
            .and_then(|s| doc.attr(s, attr))
            .or_else(|| doc.attr(form, form_attr))
            .map(str::to_string)
    };
    let enc = form_encoding(doc, form, doc_encoding);
    let action = from("formaction", "action").unwrap_or_default();
    // HTML §4.10.21.3 step 18: encoding-parse the action (the document's encoding).
    let mut url = if action.trim().is_empty() {
        document_url.clone()
    } else {
        bb_url::Url::parse_with_base_and_encoding(action.trim(), Some(base_url), doc_encoding).ok()?
    };
    let method = from("formmethod", "method").map(|m| m.trim().to_ascii_lowercase()).unwrap_or_default();
    let method = match method.as_str() {
        "post" => "post",
        "dialog" => return None,
        _ => "get",
    };
    let enctype = from("formenctype", "enctype").map(|m| m.trim().to_ascii_lowercase()).unwrap_or_default();
    let target = from("formtarget", "target")
        .or_else(|| {
            doc.elements_by_tag("base").into_iter().find_map(|b| doc.attr(b, "target").map(str::to_string))
        })
        .unwrap_or_default()
        .trim()
        .to_string();
    let post = match (url.scheme(), method) {
        ("http" | "https" | "data" | "file", "get") => {
            url.set_query_encoded(Some(&urlencode(&entries, enc)));
            None
        }
        ("http" | "https", "post") => Some(match enctype.as_str() {
            "multipart/form-data" => {
                let boundary = new_boundary();
                PostBody {
                    content_type: format!("multipart/form-data; boundary={boundary}"),
                    body: multipart(&entries, enc, &boundary),
                }
            }
            "text/plain" => PostBody { content_type: "text/plain".into(), body: text_plain(&entries, enc) },
            _ => PostBody {
                content_type: "application/x-www-form-urlencoded".into(),
                body: urlencode(&entries, enc).into_bytes(),
            },
        }),
        ("data", "post") | ("javascript", _) => None,
        _ => return None,
    };
    let entries = post.is_some().then_some(entries);
    let source = NavSource { element: Some(submitter.unwrap_or(form)), entries };
    Some(FormSubmission { url, post, target, source, replace: false })
}

/// HTML §4.10.21.2 "implicit submission" from `control` (Enter in a text control): its form, and the
/// default button to click if there is one. None if nothing is submitted.
pub fn implicit(doc: &Document, control: NodeId) -> Option<(NodeId, Option<NodeId>)> {
    let form = doc.form_owner(control)?;
    let controls = doc.form_controls(form);
    if let Some(&default) = controls.iter().find(|&&c| is_submit_button(doc, c)) {
        return (!doc.is_disabled(default)).then_some((form, Some(default)));
    }
    let blocks = |&&c: &&NodeId| {
        use InputType::*;
        doc.is_html(c, "input")
            && matches!(
                doc.input_type(c),
                Text | Search
                    | Url
                    | Tel
                    | Email
                    | Password
                    | Date
                    | Month
                    | Week
                    | Time
                    | DateTimeLocal
                    | Number
            )
    };
    (controls.iter().filter(blocks).count() <= 1).then_some((form, None))
}
