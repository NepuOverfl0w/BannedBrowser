//! The table API (HTML §4.9): caption, tHead, tFoot, tBodies and rows with their methods,
//! section rows, row cells and indices, cellIndex, and the clamped span attributes.
use std::rc::Rc;

use bb_js::Value;
use bb_url::Url;
use bb_webapi::{Embedder, Window};

struct Offline;
impl Embedder for Offline {
    fn fetch_script(&self, _: &Url) -> Result<String, String> {
        Err("offline".into())
    }
    fn now_ms(&self) -> f64 {
        0.0
    }
}

fn eval(src: &str) -> String {
    let mut w = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Offline));
    w.load_html("<!doctype html><body>");
    match w.vm.run_script(src) {
        Ok(Value::String(s)) => bb_js::vm::to_rust(&s),
        other => panic!("{other:?}"),
    }
}

#[test]
fn tables_build_and_index_their_parts() {
    // insertRow(0) puts r1 before the thead's row, in the thead; r0 is the tbody's only row.
    let got = eval(
        "const t = document.createElement('table'); \
         const r0 = t.insertRow(); \
         const foot = t.createTFoot(); foot.insertRow(); \
         const head = t.createTHead(); head.insertRow(); \
         t.createCaption(); \
         const r1 = t.insertRow(0); \
         r1.insertCell(); r1.insertCell(0).id = 'first'; \
         const out = [ \
           [...t.children].map(e => e.localName).join(' '), \
           t.rows.length, t.tBodies.length, \
           r0.rowIndex, r0.sectionRowIndex, r1.rowIndex, \
           r1.cells.length, r1.cells[1].cellIndex, document.createElement('td').cellIndex, \
         ]; \
         try { t.tHead = document.createElement('tbody'); } catch (e) { out.push(e.name); } \
         try { t.tHead = document.createElement('div'); } catch (e) { out.push(e.name); } \
         try { t.insertRow(9); } catch (e) { out.push(e.name); } \
         t.deleteRow(-1); t.deleteTHead(); t.deleteCaption(); \
         const td = document.createElement('td'); td.setAttribute('colspan', '0'); td.setAttribute('rowspan', '70000'); \
         out.push(t.rows.length, [...t.children].map(e => e.localName).join(' '), td.colSpan, td.rowSpan); \
         out.join('|')",
    );
    assert_eq!(
        got,
        "caption thead tbody tfoot|4|1|2|0|0|2|1|-1|HierarchyRequestError|TypeError|IndexSizeError|\
         1|tbody tfoot|1|65534"
    );
}
