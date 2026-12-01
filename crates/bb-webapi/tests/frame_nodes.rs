//! Nodes moving between the documents of a page's frames (DOM §4.2.1 "adopt"): the
//! windows share one node store, so a node keeps its identity and its wrapper's realm, and
//! a frame that went away releases its documents.
use std::rc::Rc;

use bb_js::Value;
use bb_url::Url;
use bb_webapi::{Embedder, Window};

struct Page;

impl Embedder for Page {
    fn now_ms(&self) -> f64 {
        0.0
    }
    fn nested_browsing(&self) -> bool {
        true
    }
    fn fetch_script(&self, _: &Url) -> Result<String, String> {
        Err("no external scripts".into())
    }
}

fn window(html: &str) -> Window {
    let mut w = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Page));
    w.load_html(html);
    w.settle_frames();
    w
}

fn eval(w: &mut Window, src: &str) -> String {
    match w.vm.run_script(src) {
        Ok(Value::String(s)) => bb_js::vm::to_rust(&s),
        Ok(v) => format!("{v:?}"),
        Err(e) => panic!("{}", w.vm.describe(&e)),
    }
}

#[test]
fn a_node_moves_into_a_frames_document_and_back() {
    let mut w =
        window("<!doctype html><body><p id=p>hi</p><iframe id=f srcdoc='<!doctype html><body>'></iframe>");
    let out = eval(
        &mut w,
        "var p = document.getElementById('p'); var fd = f.contentDocument;\
         fd.body.appendChild(p);\
         var r = [p.ownerDocument === fd, p.parentNode === fd.body, p instanceof HTMLParagraphElement,\
                  p instanceof f.contentWindow.HTMLParagraphElement, fd.body.firstChild === p,\
                  fd.defaultView === f.contentWindow, document.getElementById('p')];\
         document.body.append(fd.body.firstChild);\
         r.push(p.ownerDocument === document, document.getElementById('p') === p, fd.body.childNodes.length);\
         r.join()",
    );
    // The wrapper keeps its realm (the page's) wherever the node goes.
    assert_eq!(out, "true,true,true,false,true,true,,true,true,0");
}

#[test]
fn a_frames_tree_clones_into_the_page_and_ranges_follow_nodes() {
    let mut w =
        window("<!doctype html><body><iframe id=f srcdoc='<!doctype html><body><b>x</b><i>y</i>'></iframe>");
    let out = eval(
        &mut w,
        "var fd = f.contentDocument; var copy = fd.body.cloneNode(true);\
         document.body.append(copy);\
         var r = f.contentWindow.document.createRange(); r.selectNodeContents(fd.body);\
         var moved = fd.body.firstChild; document.body.append(moved);\
         [copy.ownerDocument === document, copy.innerHTML, moved.ownerDocument === document,\
          r.startContainer === fd.body, r.endOffset, fd.body.innerHTML].join()",
    );
    assert_eq!(out, "true,<b>x</b><i>y</i>,true,true,1,<i>y</i>");
}

#[test]
fn a_removed_frames_documents_are_released_once_unreachable() {
    let mut w = window("<!doctype html><body><iframe id=f srcdoc='<!doctype html><body><p>x</p>'></iframe>");
    let frame_doc = bb_webapi::frames::children(&w.host)[0].1.main() as usize;
    eval(&mut w, "f.contentDocument.body.firstChild.textContent; f.remove(); 'ok'");
    w.vm.collect_garbage();
    w.vm.collect_garbage();
    assert_eq!(w.host.doc_realm.borrow()[frame_doc], bb_webapi::host::DEAD_REALM);
    assert_eq!(w.host.docs.borrow()[frame_doc].len(), bb_dom::Document::new().len());
    // The page still works.
    assert_eq!(eval(&mut w, "document.body.childNodes.length + ''"), "0");
}

#[test]
fn a_kept_frame_document_stays_usable_after_its_frame_is_removed() {
    let mut w = window("<!doctype html><body><iframe id=f srcdoc='<!doctype html><body><p>x</p>'></iframe>");
    let out = eval(&mut w, "var fd = f.contentDocument; var p = fd.body.firstChild; f.remove(); 'ok'");
    assert_eq!(out, "ok");
    w.vm.collect_garbage();
    let out = eval(&mut w, "[fd.body.firstChild === p, p.textContent, fd.defaultView].join()");
    assert_eq!(out, "true,x,");
}

#[test]
fn a_domparser_makes_documents_in_its_own_window() {
    let mut w = window("<!doctype html><body><iframe id=f srcdoc='<!doctype html><body>'></iframe>");
    let out = eval(
        &mut w,
        "var fw = f.contentWindow;\
         var a = new fw.DOMParser().parseFromString('<p>', 'text/html');\
         var b = DOMParser.prototype.parseFromString.call(new fw.DOMParser(), '<x/>', 'application/xml');\
         var c = fw.DOMParser.prototype.parseFromString.call(new DOMParser(), '<x/>', 'application/xml');\
         [a instanceof fw.Document, a.URL, b instanceof fw.Document, b.URL, c instanceof Document, c.URL].join()",
    );
    // HTML §8.5.1: the parser's relevant global's document gives the URL and the realm.
    assert_eq!(out, "true,about:srcdoc,true,about:srcdoc,true,https://example.test/");
}
