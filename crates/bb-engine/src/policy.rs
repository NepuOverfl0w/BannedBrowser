//! Content Security Policy for what the page pipeline loads itself: images, imported style sheets,
//! icons, and the frames of a page whose scripts are off. (What scripts and most elements ask for
//! goes through bb-webapi, which looks after it; so do the reports of all of it.)
use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use bb_dom::{Document, NodeId};
use bb_url::Url;
use bb_webapi::csp::Request;
use bb_webapi::frames::FrameOrigin;
use bb_webapi::integrity_policy::Policies;
use bb_webapi::violation::{self, Refusal};
use bb_webapi::Host;

/// The violations that a document's window heard of, by URL and directive: the pipeline goes over
/// its requests again and again.
pub(crate) type Told = Rc<RefCell<HashSet<(String, &'static str)>>>;

/// The policies of a document, and the window that gets their violations (none if its scripts are
/// off).
pub(crate) struct Guard {
    pub policies: Rc<Policies>,
    pub host: Option<Rc<Host>>,
    pub told: Told,
    /// The violations of redirects, which other threads follow.
    heard: Arc<Mutex<Vec<Refusal>>>,
}

/// What a request is for, as policies see it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Purpose {
    pub destination: &'static str,
    pub nonce: String,
    /// bb-webapi makes the same request, and so the reports.
    pub quiet: bool,
}

impl Purpose {
    pub fn new(destination: &'static str) -> Purpose {
        Purpose { destination, ..Default::default() }
    }

    fn request<'a>(&'a self, url: &'a Url, redirected: bool) -> Request<'a> {
        Request { nonce: &self.nonce, ..Request::plain(url, self.destination, redirected) }
    }
}

impl Guard {
    pub fn new(policies: Rc<Policies>, host: Option<Rc<Host>>, told: Told) -> Guard {
        Guard { policies, host, told, heard: Arc::default() }
    }

    /// Whether the document may load `url`.
    pub fn allows(&self, url: &Url, purpose: &Purpose) -> bool {
        let heard = RefCell::new(Vec::new());
        let request = purpose.request(url, false);
        let refused = violation::refuses(&self.policies.csp, url, &request, &|r| heard.borrow_mut().push(r));
        if !purpose.quiet {
            self.tell(heard.into_inner());
        }
        !refused
    }

    /// The same for what a request for `url` is redirected to, on any thread: `follow_up` then
    /// makes the reports.
    pub fn redirects(&self, url: &Url, purpose: &Purpose) -> Option<bb_net::RedirectFilter> {
        if self.policies.csp.is_empty() {
            return None;
        }
        let (list, first, purpose) = (self.policies.csp.clone(), url.clone(), purpose.clone());
        let heard = self.heard.clone();
        Some(Arc::new(move |to: &Url| {
            let tell = |r| {
                if let Some(mut heard) = heard.lock().ok().filter(|_| !purpose.quiet) {
                    heard.push(r);
                }
            };
            !violation::refuses(&list, &first, &purpose.request(to, true), &tell)
        }))
    }

    /// Report what redirects violated.
    pub fn follow_up(&self) {
        let heard = self.heard.lock().map(|mut h| std::mem::take(&mut *h)).unwrap_or_default();
        self.tell(heard);
    }

    fn tell(&self, refusals: Vec<Refusal>) {
        let Some(host) = &self.host else { return };
        for r in refusals {
            if self.told.borrow_mut().insert((r.url.clone(), r.directive)) {
                violation::queue(host, r);
            }
        }
    }

    /// The nonce of element `n` of `doc`, whose window may have hidden it.
    pub fn nonce(&self, doc: &Document, n: NodeId) -> String {
        match &self.host {
            Some(host) => bb_webapi::nonce::of_element(host, doc, n),
            None => doc.attr(n, "nonce").unwrap_or_default().to_string(),
        }
    }
}

/// What a request for a frame's document must satisfy.
pub(crate) struct Framed {
    /// Its parent's policies refuse its URL.
    refused: bool,
    redirects: Option<bb_net::RedirectFilter>,
    /// The origins of the documents it is in. None: bb-webapi asks the response about them.
    ancestors: Option<Vec<FrameOrigin>>,
}

impl Framed {
    /// A frame for `url` in the document that `guard` is for. (That one's `follow_up` makes the
    /// reports.)
    pub fn new(guard: &Guard, url: &Url, ancestors: Option<Vec<FrameOrigin>>) -> Framed {
        let purpose = Purpose::new("iframe");
        Framed { refused: !guard.allows(url, &purpose), redirects: guard.redirects(url, &purpose), ancestors }
    }

    /// Prepare the request. False: it isn't made.
    pub fn prepare(&self, req: &mut bb_net::Request) -> bool {
        req.redirects_to = self.redirects.clone();
        !self.refused
    }

    /// Whether the response of `url` with `headers` may be shown there.
    pub fn allows(&self, headers: &[(String, String)], url: &Url) -> bool {
        self.ancestors.as_ref().is_none_or(|a| !bb_webapi::frames::framing(headers, url, a).0)
    }
}
