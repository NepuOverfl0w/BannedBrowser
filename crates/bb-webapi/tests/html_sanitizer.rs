//! The HTML Sanitizer and the HTML insertion methods (HTML §8.5.2, §8.6).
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

fn eval(src: &str) -> String {
    let mut w = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Page));
    w.load_html("<!doctype html><body><div id=t></div>");
    match w.vm.run_script(src) {
        Ok(Value::String(s)) => bb_js::vm::to_rust(&s),
        Ok(v) => format!("{v:?}"),
        Err(e) => panic!("{}", w.vm.describe(&e)),
    }
}

#[test]
fn set_html_keeps_only_safe_markup() {
    let out = eval(
        "t.setHTML('<p onclick=x title=y>a<script>alert(1)</script><b>b</b><!--c--></p><a href=\"javascript:z\">l</a>');\
         t.innerHTML",
    );
    assert_eq!(out, "<p title=\"y\">a<b>b</b></p><a>l</a>");
}

#[test]
fn a_sanitizer_configuration_is_canonicalized_validated_and_sorted() {
    let out = eval(
        "var s = new Sanitizer({elements: ['p', {name: 'b', namespace: ''}], comments: true});\
         var c = s.get();\
         var bad; try { new Sanitizer({elements: ['p'], removeElements: ['b']}); } catch (e) { bad = e.name; }\
         [c.elements.map(e => e.name + ':' + e.namespace).join(), c.comments, c.removeAttributes.length,\
          s.removeElement('p'), s.allowElement('i'), s.get().elements.map(e => e.name).join(), bad].join(' ')",
    );
    assert_eq!(out, "b:null,p:http://www.w3.org/1999/xhtml true 0 true true b,i TypeError");
}

#[test]
fn positional_methods_insert_where_they_say_and_check_the_parent() {
    let out = eval(
        "var r = document.createElement('span'); r.textContent = 'r'; t.append(r);\
         r.beforeHTML('<i>1</i>'); r.afterHTMLUnsafe('<u>2</u>'); t.prependHTML('0'); t.appendHTML('<em>3</em>');\
         var e = []; try { document.documentElement.appendHTML('x'); } catch (x) { e.push(x.name); }\
         try { document.documentElement.appendHTML('x', {sanitizer: {elements: ['p'], removeElements: ['p']}}); } catch (x) { e.push(x.name); }\
         try { t.setHTML('x', {sanitizer: {elements: ['p'], removeElements: ['p']}}); } catch (x) { e.push(x.name); }\
         var s = document.createElement('script'); s.setHTML('<b>no</b>');\
         [t.innerHTML, e.join(), s.childNodes.length].join(' | ')",
    );
    assert_eq!(out, "0<i>1</i><span>r</span><u>2</u><em>3</em> | HierarchyRequestError,HierarchyRequestError,TypeError | 0");
}

#[test]
fn unsafe_methods_sanitize_only_when_asked_and_parse_html_sanitizes() {
    let out = eval(
        "var d = document.createElement('div');\
         d.setHTMLUnsafe('<b onclick=x>a</b><!--c-->');\
         var kept = d.innerHTML;\
         d.setHTMLUnsafe('<b onclick=x>a</b><i>i</i>', {sanitizer: {replaceWithChildrenElements: ['b']}});\
         var doc = Document.parseHTML('<p>x<script>y</script></p>');\
         var unsafe = Document.parseHTMLUnsafe('<p>x<script>y</script></p>', {sanitizer: {removeElements: ['p']}});\
         [kept, d.innerHTML, doc.body.innerHTML, unsafe.body.innerHTML].join(' | ')",
    );
    assert_eq!(out, "<b onclick=\"x\">a</b><!--c--> | a<i>i</i> | <p>x</p> | ");
}

#[test]
fn force_async_is_set_on_script_made_scripts_and_cleared_by_the_parser_and_the_setter() {
    let out = eval(
        "var made = document.createElement('script');\
         var d = document.createElement('div'); d.innerHTML = '<script></script>';\
         var parsed = d.firstChild;\
         var run = document.createElement('div'); run.setHTMLUnsafe('<script></script>', {runScripts: true});\
         var set = document.createElement('script'); set.async = false;\
         var attr = document.createElement('script'); attr.setAttribute('async', ''); attr.removeAttribute('async');\
         [made.async, parsed.async, run.firstChild.async, set.async, attr.async].join()",
    );
    // HTML §4.12.1: "force async" starts true; parsers, the async setter and an added async
    // attribute clear it.
    assert_eq!(out, "true,false,true,false,false");
}
