//! The HTML streaming methods (HTML §8.5.3): a WritableStream whose strings are parsed and
//! inserted as they arrive.
use std::rc::Rc;

use bb_js::Value;
use bb_url::Url;
use bb_webapi::{Embedder, Window};

struct Page;

impl Embedder for Page {
    fn now_ms(&self) -> f64 {
        0.0
    }
    fn fetch_script(&self, _: &Url) -> Result<String, String> {
        Err("no external scripts".into())
    }
}

/// Run `src` (which sets `out`, maybe after awaiting), let its promises settle, and read
/// `out`.
fn run(src: &str) -> String {
    let mut w = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Page));
    w.load_html("<!doctype html><body><div id=t></div>");
    if let Err(e) = w.vm.run_script(src) {
        panic!("{}", w.vm.describe(&e));
    }
    w.vm.run_jobs();
    match w.vm.run_script("String(out)") {
        Ok(Value::String(s)) => bb_js::vm::to_rust(&s),
        Ok(v) => format!("{v:?}"),
        Err(e) => panic!("{}", w.vm.describe(&e)),
    }
}

#[test]
fn chunks_are_parsed_and_inserted_as_they_are_written() {
    let out = run("var out = 'pending'; t.innerHTML = 'old';\
         (async () => {\
           var w = t.streamHTMLUnsafe().getWriter(); var r = [t.innerHTML];\
           await w.write('<p class=a>one <b'); r.push(t.innerHTML);\
           await w.write('>two</b> &am'); r.push(t.innerHTML);\
           await w.write('p; three'); r.push(t.innerHTML);\
           await w.close(); r.push(t.innerHTML);\
           out = r.join('|');\
         })().catch(e => { out = 'error ' + e; });");
    assert_eq!(
        out,
        "|<p class=\"a\">one </p>|<p class=\"a\">one <b>two</b> </p>|<p class=\"a\">one <b>two</b> &amp; three</p>\
         |<p class=\"a\">one <b>two</b> &amp; three</p>"
    );
}

#[test]
fn safe_streams_sanitize_as_they_insert() {
    let out = run("var out = 'pending';\
         (async () => {\
           var w = t.streamHTML({sanitizer: {removeElements: ['i'], replaceWithChildrenElements: ['b']}}).getWriter();\
           await w.write('<p onclick=x title=y>a<i>gone</i><b>kept</b>'); await w.write('<script>bad()</script>!');\
           await w.close(); out = t.innerHTML;\
         })().catch(e => { out = 'error ' + e; });");
    assert_eq!(out, "<p title=\"y\">akept!</p>");
}

#[test]
fn positional_streams_insert_at_the_reference_child_and_error_once_it_moves() {
    let out = run("var out = 'pending'; t.innerHTML = '<i>1</i><u>2</u>';\
         var i = t.firstChild, u = t.lastChild;\
         (async () => {\
           var w = i.streamAfterHTMLUnsafe().getWriter(); await w.write('<s>x</s>');\
           var r = [t.innerHTML];\
           u.remove();\
           try { await w.write('<s>y</s>'); r.push('wrote'); } catch (e) { r.push(e.name); }\
           r.push(t.innerHTML);\
           var p = t.streamPrependHTMLUnsafe().getWriter(); await p.write('<em>0</em>'); await p.close();\
           r.push(t.innerHTML);\
           out = r.join('|');\
         })().catch(e => { out = 'error ' + e; });");
    assert_eq!(
        out,
        "<i>1</i><s>x</s><u>2</u>|HierarchyRequestError|<i>1</i><s>x</s>|<em>0</em><i>1</i><s>x</s>"
    );
}

#[test]
fn the_methods_check_their_target() {
    let out = run("var r = [];\
         try { document.createElement('script').streamHTMLUnsafe(); } catch (e) { r.push(e.name); }\
         try { document.documentElement.streamAppendHTML(); } catch (e) { r.push(e.name); }\
         try { document.createElement('p').streamBeforeHTML(); } catch (e) { r.push(e.name); }\
         r.push(t.streamHTML() instanceof WritableStream);\
         var out = r.join();");
    assert_eq!(out, "NotSupportedError,HierarchyRequestError,HierarchyRequestError,true");
}
