//! Form submission (HTML §4.10.21): constructing the entry list, the three encodings
//! (`application/x-www-form-urlencoded`, `multipart/form-data`, `text/plain`), and turning the
//! form's method, action and target into a navigation request.
//!
//! Constraint validation is bb-dom's (`validity.rs`); the page checks it before submitting.
//! Script and native submissions share request construction in bb-webapi.
//! `method="dialog"` is bb-webapi's too, so it does nothing in a page without scripts.

use bb_dom::{Document, InputType, NodeId};

pub use bb_dom::form_data::{
    entry_list, is_button, multipart, option_label, option_value, text_plain, urlencode, EntryValue,
};
use bb_url::Url;
use encoding_rs::Encoding;

pub use bb_webapi::form_submission::{form_encoding, is_submit_button, new_boundary, NavSource, PostBody};

/// A navigation: a URL, and for form POSTs a body.
#[derive(Debug, Clone, PartialEq)]
pub struct NavRequest {
    pub url: Url,
    pub post: Option<PostBody>,
    /// How the load uses the HTTP cache (its document, subresources and frames): reload
    /// revalidates, a hard reload bypasses, Back/Forward prefers the cache.
    pub cache_mode: bb_net::cache::CacheMode,
    /// The sandboxing flags of the tab it is for, which a sandboxed page opened (HTML
    /// §7.1.5, a popup sandboxing flag set).
    pub sandbox: bb_webapi::sandbox::Flags,
    /// Where the page is scrolled to once it has loaded.
    pub landing: Landing,
}

/// Where a page is scrolled to once it has loaded.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub enum Landing {
    /// To what its URL's fragment names (or its beginning).
    #[default]
    Fragment,
    /// Back to where it was (Back, Forward, Reload): so many CSS px down.
    Restore(f32),
    /// Nowhere: the page restores its position itself (`history.scrollRestoration`).
    Stay,
}

impl NavRequest {
    pub fn get(url: Url) -> Self {
        NavRequest { url, post: None, cache_mode: Default::default(), sandbox: 0, landing: Landing::Fragment }
    }
}

impl From<Url> for NavRequest {
    fn from(url: Url) -> Self {
        NavRequest::get(url)
    }
}

/// A form submission ready to navigate: the request and the target browsing context name
/// (as for links: empty, `_self`, `_blank`, `_top`, `_parent` or a frame name).
#[derive(Debug, Clone, PartialEq)]
pub struct FormSubmission {
    pub request: NavRequest,
    pub target: String,
    pub source: NavSource,
    /// The navigation replaces the session history entry.
    pub replace: bool,
}

impl From<bb_webapi::form_submission::FormSubmission> for FormSubmission {
    fn from(submission: bb_webapi::form_submission::FormSubmission) -> Self {
        Self {
            request: NavRequest { post: submission.post, ..NavRequest::get(submission.url) },
            target: submission.target,
            source: submission.source,
            replace: submission.replace,
        }
    }
}

/// Whether `el` is a reset button: `<button type=reset>` or `<input type=reset>`.
pub fn is_reset_button(doc: &Document, el: NodeId) -> bool {
    if doc.is_html(el, "button") {
        return doc.attr(el, "type").is_some_and(|t| t.trim().eq_ignore_ascii_case("reset"));
    }
    doc.is_html(el, "input") && doc.input_type(el) == InputType::Reset
}

/// §4.10.21.3 "submit": the request for submitting `form` with `submitter` (the form itself
/// for implicit submission). `None` when nothing should be navigated (an unparseable action,
/// an unsupported scheme or `method=dialog`).
pub fn submission(
    doc: &Document,
    form: NodeId,
    submitter: Option<NodeId>,
    image_point: Option<(i32, i32)>,
    document_url: &Url,
    base_url: &Url,
    doc_encoding: &'static Encoding,
) -> Option<FormSubmission> {
    bb_webapi::form_submission::submission(
        doc,
        form,
        submitter,
        image_point,
        document_url,
        base_url,
        doc_encoding,
    )
    .map(Into::into)
}
