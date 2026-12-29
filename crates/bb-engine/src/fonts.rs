//! The web fonts of a page. If it has a window, bb-webapi loads them (`document.fonts`): the page
//! tells it which its text needs. The page loads them itself if it has none (scripting is off).

use std::sync::Arc;
use std::time::Instant;

use bb_css::font_face::{FontFace, Source};
use bb_text::{FaceState, FontScope, ScopeFace, WebFont};
use bb_url::Url;

use crate::policy::Purpose;
use crate::{Page, SubRequest};

/// The faces of a page without a window.
#[derive(Default)]
pub(crate) struct Faces {
    stylist: Option<std::rc::Rc<bb_style::Stylist>>,
    list: Vec<Face>,
}

struct Face {
    rule: FontFace,
    state: FaceState,
    /// The first of its sources that wasn't tried.
    next: usize,
}

impl Faces {
    fn scope(&self) -> Option<Arc<FontScope>> {
        let faces = self.list.iter().enumerate().map(|(i, f)| ScopeFace {
            key: i as u64,
            family: f.rule.family.clone(),
            descriptors: Arc::new(bb_style::font_face::descriptors(&f.rule.values)),
            state: f.state.clone(),
        });
        (!self.list.is_empty()).then(|| Arc::new(FontScope::new(faces.collect())))
    }
}

impl Page {
    /// The document's `@font-face` rules can be others than they were, for a page without a window.
    pub(crate) fn sync_fonts(&mut self) {
        if self.page_host().is_some() {
            return;
        }
        let stylist = self.layout_ctx.borrow_mut().stylist(&self.doc);
        if self.fonts.stylist.as_ref().is_some_and(|s| std::rc::Rc::ptr_eq(s, &stylist)) {
            return;
        }
        let mut old = std::mem::take(&mut self.fonts.list);
        let rules = stylist.font_faces.iter().filter_map(|r| FontFace::of(&r.declarations));
        self.fonts.list = rules
            .map(|rule| match old.iter().position(|f| f.rule == rule) {
                Some(i) => old.swap_remove(i),
                None => Face { rule, state: FaceState::Unloaded, next: 0 },
            })
            .collect();
        self.fonts.stylist = Some(stylist);
        self.layout_ctx.borrow_mut().own_fonts = self.fonts.scope();
    }

    /// The page was laid out: see to the fonts that its text still needs. Returns whether there are
    /// others now, so that it has to be laid out again.
    pub(crate) fn load_wanted_fonts(&mut self) -> bool {
        let wanted = bb_layout::fonts::wanted(&self.layout);
        if wanted.is_empty() {
            return false;
        }
        if let Some(host) = self.page_host() {
            bb_webapi::fonts::want(&host, wanted);
            return false;
        }
        let deadline = Instant::now() + self.config.subresource_timeout;
        let guard = self.layout_ctx.borrow().guard();
        let mut waiting: Vec<usize> = wanted.iter().map(|&k| k as usize).collect();
        while !waiting.is_empty() {
            // The next source of each; what is installed needs no request.
            let mut requests: Vec<(usize, SubRequest)> = Vec::new();
            for &i in &waiting {
                let Some(face) = self.fonts.list.get_mut(i) else { continue };
                face.state = FaceState::Failed;
                while let Some(source) = face.rule.sources.get(face.next) {
                    face.next += 1;
                    match source {
                        Source::Local(name) => {
                            if let Some(font) = bb_text::FontSystem::lock().local_font(name) {
                                face.state = FaceState::Loaded(font);
                                break;
                            }
                        }
                        Source::Url(url) => {
                            let purpose = Purpose::new("font");
                            let Ok(url) = self.base_url.join(url.trim()) else { continue };
                            if !guard.allows(&url, &purpose) {
                                continue;
                            }
                            // §4.8.2: a CORS request, with credentials for the same origin.
                            requests.push((
                                i,
                                SubRequest { cors: Some(false), ..SubRequest::plain(url, purpose) },
                            ));
                            break;
                        }
                    }
                }
            }
            let page = Url::parse(&self.doc.url).unwrap_or_else(|_| self.url.clone());
            let all = requests.iter().map(|(_, r)| r.clone()).collect();
            let fetched = crate::fetch_all(&self.client, all, deadline, &page, &guard);
            waiting.clear();
            for (i, request) in requests {
                let font = fetched.get(&request.key()).and_then(|r| WebFont::parse(&r.as_ref().ok()?.0));
                match font {
                    Some(font) => self.fonts.list[i].state = FaceState::Loaded(font),
                    None => waiting.push(i),
                }
            }
        }
        self.layout_ctx.borrow_mut().own_fonts = self.fonts.scope();
        true
    }
}
