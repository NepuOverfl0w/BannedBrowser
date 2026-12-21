//! The value interfaces of progress, meter and output (HTML §4.10.12–14), labels, and the
//! editing-related HTMLElement attributes (translate, draggable, spellcheck, contentEditable).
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
fn progress_and_meter_values() {
    let got = eval(
        "const p = document.createElement('progress'); \
         const out = [p.value, p.max, p.position]; \
         p.setAttribute('value', '3'); p.setAttribute('max', '2'); out.push(p.value, p.position); \
         p.max = -1; out.push(p.getAttribute('max')); \
         p.value = 0.5; out.push(p.getAttribute('value')); \
         try { p.value = NaN; } catch (e) { out.push(e.name); } \
         const m = document.createElement('meter'); \
         m.setAttribute('min', '10'); m.setAttribute('max', '5'); m.setAttribute('value', 'x'); \
         m.setAttribute('high', '1'); \
         out.push(m.min, m.max, m.value, m.low, m.high, m.optimum); \
         m.optimum = 1e21; out.push(m.getAttribute('optimum')); \
         out.join('|')",
    );
    assert_eq!(got, "0|1|-1|2|1|2|0.5|TypeError|10|10|10|10|10|10|1e+21");
}

#[test]
fn output_default_value_and_reset() {
    let got = eval(
        "const f = document.createElement('form'); document.body.append(f); \
         const o = document.createElement('output'); f.append(o); o.textContent = 'a'; \
         const out = [o.type, o.value, o.defaultValue]; \
         o.value = 'b'; out.push(o.value, o.defaultValue); \
         o.defaultValue = 'c'; out.push(o.textContent, o.defaultValue); \
         f.reset(); out.push(o.textContent, o.defaultValue); \
         o.defaultValue = 'd'; out.push(o.textContent); \
         o.htmlFor = 'x y'; out.push(o.htmlFor.length, o.getAttribute('for')); \
         const l = document.createElement('label'); l.htmlFor = 'out'; o.id = 'out'; f.append(l); \
         out.push(o.labels.length, o.labels === o.labels); \
         out.join('|')",
    );
    assert_eq!(got, "output|a|a|b|a|b|c|c|c|d|2|x y|1|true");
}

#[test]
fn editing_attributes() {
    let got = eval(
        "const d = document.createElement('div'); const s = document.createElement('span'); d.append(s); \
         const out = [s.translate, s.draggable, s.spellcheck, s.contentEditable, s.isContentEditable]; \
         d.translate = false; d.spellcheck = false; d.contentEditable = 'TRUE'; \
         out.push(s.translate, s.spellcheck, d.getAttribute('contenteditable'), s.isContentEditable); \
         s.contentEditable = 'false'; out.push(s.isContentEditable); \
         d.contentEditable = 'inherit'; out.push(d.hasAttribute('contenteditable')); \
         try { d.contentEditable = 'maybe'; } catch (e) { out.push(e.name); } \
         const a = document.createElement('a'); a.href = '#'; out.push(a.draggable, document.createElement('img').draggable); \
         a.draggable = false; out.push(a.getAttribute('draggable'), d.getAttribute('translate')); \
         out.join('|')",
    );
    assert_eq!(
        got,
        "true|false|true|inherit|false|false|false|true|true|false|false|SyntaxError|true|true|false|no"
    );
}

#[test]
fn labels_forward_clicks_without_looping() {
    // A label around a meter (labelable, not interactive) or an input gets each click once;
    // a disabled control gets none; an empty for labels nothing; detached trees label alone.
    let got = eval(
        "const out = []; \
         const l1 = document.createElement('label'); const m = document.createElement('meter'); \
         l1.append(m); document.body.append(l1); let n = 0; m.onclick = () => n++; l1.click(); out.push(n); \
         const l2 = document.createElement('label'); const i = document.createElement('input'); \
         l2.append(i); document.body.append(l2); n = 0; i.onclick = () => n++; i.click(); l2.click(); out.push(n); \
         i.disabled = true; n = 0; l2.click(); out.push(n); \
         const l3 = document.createElement('label'); l3.htmlFor = ''; const e = document.createElement('input'); \
         e.id = ''; document.body.append(l3, e); out.push(l3.control === null); \
         const box = document.createElement('div'); const l4 = document.createElement('label'); l4.htmlFor = 'x'; \
         const x = document.createElement('input'); x.id = 'x'; box.append(l4, x); \
         out.push(l4.control === x, x.labels.length); \
         const l5 = document.createElement('label'); const t = document.createElement('input'); \
         l5.append(t); document.body.append(l5); l5.focus(); out.push(document.activeElement === t); \
         out.join('|')",
    );
    assert_eq!(got, "1|2|0|true|true|1|true");
}

#[test]
fn options_collection_members() {
    let got = eval(
        "const s = document.createElement('select'); const o = s.options; \
         const out = [Object.getPrototypeOf(o) === HTMLOptionsCollection.prototype, o instanceof HTMLCollection]; \
         o.length = 3; out.push(s.length, s.children.length); \
         o.add(new Option('a', 'a'), 0); out.push(s.firstChild.value); \
         o.selectedIndex = 1; out.push(s.selectedIndex); \
         o.remove(0); out.push(o.length); \
         o[3] = new Option('z', 'z'); out.push(o.length, o[3].value); \
         s.length = 1; out.push(o.length); \
         const div = document.createElement('div'); div.setAttribute('a', '1'); \
         const rec = new MutationObserver(() => {}); rec.observe(div, { attributes: true }); \
         div.attributes.removeNamedItem('a'); out.push(rec.takeRecords().length); \
         out.join('|')",
    );
    assert_eq!(got, "true|true|3|3|a|1|3|4|z|1|1");
}

#[test]
fn legacy_webkit_aliases_set_their_property() {
    // CSS Cascade 4 §2.1: `-webkit-filter` (and the other legacy aliases) is `filter`.
    let got = eval(
        "const d = document.createElement('div'); const out = []; \
         d.style.webkitFilter = 'grayscale(20%)'; out.push(d.getAttribute('style'), d.style.filter); \
         d.style['-webkit-transform'] = 'none'; out.push(d.style.transform, d.style.getPropertyValue('-webkit-transform')); \
         d.style.cssText = '-webkit-box-shadow: none'; out.push(d.style.cssText); \
         out.join('|')",
    );
    assert_eq!(got, "filter: grayscale(20%);|grayscale(20%)|none|none|box-shadow: none;");
}

#[test]
fn input_numbers_dates_and_steps() {
    // HTML §4.10.5.4: valueAsNumber, valueAsDate, stepUp/stepDown; range sanitization;
    // cloning steps.
    let got = eval(
        "const i = document.createElement('input'); i.type = 'number'; const out = []; \
         i.value = '1.5'; out.push(i.valueAsNumber); i.valueAsNumber = 2.25; out.push(i.value); \
         i.step = '0.1'; i.value = '0.2'; i.stepUp(); out.push(i.value); i.stepDown(3); out.push(i.value); \
         i.step = 'any'; try { i.stepUp(); } catch (e) { out.push(e.name); } \
         const d = document.createElement('input'); d.type = 'date'; d.value = '2024-02-29'; \
         out.push(d.valueAsNumber, d.valueAsDate.toISOString()); d.stepUp(1); out.push(d.value); \
         d.valueAsDate = new Date(Date.UTC(2000, 0, 31)); out.push(d.value); \
         const wk = document.createElement('input'); wk.type = 'week'; wk.valueAsNumber = Date.UTC(2021, 0, 4); out.push(wk.value); \
         const t = document.createElement('input'); t.type = 'time'; t.valueAsNumber = 45296500; out.push(t.value); \
         const l = document.createElement('input'); l.type = 'datetime-local'; l.value = '2014-01-01 11:11'; out.push(l.value); \
         const r = document.createElement('input'); r.type = 'range'; r.min = '2'; r.max = '7'; out.push(r.value); \
         r.value = '100'; out.push(r.value); \
         const tx = document.createElement('input'); try { tx.valueAsNumber = 1; } catch (e) { out.push(e.name); } \
         const c = document.createElement('input'); c.type = 'checkbox'; c.checked = true; c.indeterminate = true; \
         const cc = c.cloneNode(); out.push(cc.checked, cc.indeterminate); \
         out.join('|')",
    );
    assert_eq!(
        got,
        "1.5|2.25|0.3|0|InvalidStateError|1709164800000|2024-02-29T00:00:00.000Z|2024-03-01|2000-01-31|\
         2021-W01|12:34:56.5|2014-01-01T11:11|5|7|InvalidStateError|true|true"
    );
}

#[test]
fn text_control_selection_api() {
    // HTML §4.10.18.4: selectionStart/End/Direction, setSelectionRange, setRangeText, select().
    let got = eval(
        "const i = document.createElement('input'); const out = []; \
         out.push(i.selectionStart, i.selectionEnd, i.selectionDirection); \
         i.value = 'hello world'; out.push(i.selectionStart); \
         i.setSelectionRange(2, 5, 'backward'); out.push(i.selectionStart, i.selectionEnd, i.selectionDirection); \
         i.setSelectionRange(9, 4); out.push(i.selectionStart, i.selectionEnd, i.selectionDirection); \
         i.setSelectionRange(0, 5); i.setRangeText('HELLO'); out.push(i.value, i.selectionStart, i.selectionEnd); \
         i.setRangeText('X', 6, 11, 'select'); out.push(i.value, i.selectionStart, i.selectionEnd); \
         try { i.setRangeText('y', 5, 2); } catch (e) { out.push(e.name); } \
         try { i.setRangeText(); } catch (e) { out.push(e.name); } \
         const n = document.createElement('input'); n.type = 'number'; out.push(String(n.selectionStart)); \
         try { n.setSelectionRange(0, 0); } catch (e) { out.push(e.name); } \
         n.type = 'text'; out.push(n.selectionStart, n.selectionEnd); \
         const t = document.createElement('textarea'); t.value = 'ab\\ncd'; t.select(); out.push(t.selectionStart, t.selectionEnd); \
         out.join('|')",
    );
    assert_eq!(
        got,
        "0|0|none|11|2|5|backward|4|4|none|HELLO world|0|5|HELLO X|6|7|IndexSizeError|TypeError|null|\
         InvalidStateError|0|0|0|5"
    );
}

#[test]
fn type_changes_resanitize_values() {
    // HTML §4.10.5 type change steps and value sanitization.
    let got = eval(
        "const i = document.createElement('input'); const out = []; \
         i.value = '  foobar  '; i.type = 'email'; out.push(i.value); \
         i.type = 'month'; out.push(JSON.stringify(i.value)); i.type = 'text'; out.push(JSON.stringify(i.value)); \
         const c = document.createElement('input'); c.type = 'color'; c.value = '#ABCDEF'; c.type = 'checkbox'; \
         out.push(c.value, c.getAttribute('value')); c.type = 'range'; out.push(c.value); \
         const e = document.createElement('input'); e.type = 'email'; e.value = 'a@b.c , d@e.f'; out.push(e.value); \
         e.multiple = true; out.push(e.value); \
         out.join('|')",
    );
    assert_eq!(got, "foobar|\"\"|\"\"|#abcdef|#abcdef|50|a@b.c , d@e.f|a@b.c,d@e.f");
}

#[test]
fn form_named_and_indexed_properties() {
    let got = eval(
        "const f = document.createElement('form'); document.body.append(f); \
         f.innerHTML = '<input name=submit><input id=a name=r type=radio value=x>' + \
           '<input name=r type=radio checked><input type=image name=img><img name=pic>'; \
         const out = [typeof f.submit, f.submit === f.elements[0], f.length, f.elements.length]; \
         const r = f.r; out.push(r.constructor.name, r.length, r.value); \
         r.value = 'x'; out.push(f.a.checked, f.elements.namedItem('r') instanceof RadioNodeList); \
         out.push(f.pic.localName, f[1] === f.a, 'img' in f, f.elements.constructor.name); \
         const a = f.a; a.id = 'b'; out.push(f.a === a); \
         a.remove(); out.push(f.a); \
         out.push(document.getElementsByName('r').length); \
         out.join('|')",
    );
    // The control named "submit" overrides the method ([LegacyOverrideBuiltIns]); image buttons
    // aren't in elements; a renamed control stays reachable through the past names map until it
    // leaves the form.
    assert_eq!(
        got,
        "object|true|3|3|RadioNodeList|2|on|true|true|img|true|false|HTMLFormControlsCollection|true||1"
    );
}

#[test]
fn autocomplete_and_reflection_details() {
    let got = eval(
        "const t = document.createElement('textarea'); \
         t.setAttribute('autocomplete', ' section-A  Shipping HOME tel '); const out = [t.autocomplete]; \
         t.setAttribute('autocomplete', 'nope'); out.push(JSON.stringify(t.autocomplete)); \
         const f = document.createElement('form'); out.push(f.autocomplete, f.action === document.URL); \
         f.setAttribute('autocomplete', 'OFF'); out.push(f.autocomplete); \
         try { t.maxLength = -1; } catch (e) { out.push(e.name); } \
         t.setAttribute('minlength', '-3'); out.push(t.minLength); \
         const o = new Option('a b', 'v', true, false); out.push(o.selected, o.defaultSelected, o.label); \
         const s = document.createElement('select'); s.multiple = true; \
         s.append(new Option('1', '1', false, true), new Option('2', '2', false, true)); \
         s.options[0].selected = true; s.options[1].selected = false; \
         out.push(s.options[0].selected, s.options[1].selected); \
         out.join('|')",
    );
    assert_eq!(
        got,
        "section-a shipping home tel|\"\"|on|true|off|IndexSizeError|-1|false|true|a b|true|false"
    );
}

#[test]
fn select_setters_and_lists() {
    let got = eval(
        "const f = document.createElement('form'); document.body.append(f); \
         const s = document.createElement('select'); f.append(s); \
         for (const v of ['a', 'b', 'c']) s.append(new Option(v)); \
         const out = [s.selectedIndex, s.selectedOptions.length, s.selectedOptions === s.selectedOptions]; \
         s.selectedIndex = -1; out.push(s.selectedIndex, s.value === ''); \
         s.value = 'c'; out.push(s.selectedIndex, s.selectedOptions[0].text); \
         s.value = 'zzz'; out.push(s.selectedIndex); \
         s.options.length = 100001; out.push(s.options.length); \
         out.push(s.options[0].form === f, new Option().form === null, s.namedItem('') === null, s.a); \
         const g = document.createElement('optgroup'); \
         const o1 = new Option('x', 'x', true, true), o2 = new Option('y', 'y', true, true); g.append(o1, o2); \
         s.append(g); out.push(s.value); \
         const i = document.createElement('input'); i.setAttribute('list', 'dl'); \
         const dl = document.createElement('datalist'); dl.id = 'dl'; dl.append(new Option('p')); \
         const box = document.createElement('div'); box.append(i, dl); \
         out.push(i.list === dl, dl.options.length); \
         out.join('|')",
    );
    // Setting selectedIndex or value runs no selectedness setting algorithm, so a drop-down
    // can have nothing selected; of options inserted together the last selected one wins.
    assert_eq!(got, "0|1|true|-1|true|2|c|-1|3|true|true|true||y|true|1");
}

#[test]
fn reflection_and_document_named_properties() {
    let got = eval(
        "const out = []; const img = document.createElement('img'); \
         out.push(img.crossOrigin, img.decoding, img.referrerPolicy === ''); \
         img.crossOrigin = ''; out.push(img.crossOrigin); img.crossOrigin = undefined; \
         out.push(img.hasAttribute('crossorigin')); img.setAttribute('decoding', 'SYNC'); \
         out.push(img.decoding); img.border = null; out.push(JSON.stringify(img.getAttribute('border'))); \
         const t = document.createElement('textarea'); t.cols = 0; out.push(t.getAttribute('cols')); \
         const i = document.createElement('input'); try { i.size = 0; } catch (e) { out.push(e.name); } \
         const td = document.createElement('td'); td.ch = 'x'; out.push(td.getAttribute('char'), td.scope); \
         document.body.innerHTML = '<img name=body><form name=f></form><form name=f></form>'; \
         out.push(document.body.localName, document.f.length, 'f' in document); \
         document.body.remove(); out.push(document.body.localName); \
         out.push(document.dir, document.fgColor); \
         out.join('|')",
    );
    // A named element overrides Document's own `body` ([LegacyOverrideBuiltIns]) until it's
    // removed.
    assert_eq!(got, "|auto|true|anonymous|false|sync|\"\"|20|IndexSizeError|x||img|2|true|body||");
}

#[test]
fn document_all_and_selector_details() {
    let got = eval(
        "const out = [typeof document.all, !document.all, document.all == null, document.all === undefined]; \
         out.push(document.all.length, document.all[0] === document.documentElement, document.all(0) === document.documentElement); \
         document.body.innerHTML = '<img name=x><a name=x></a><p id=y></p><p name=z></p>'; \
         out.push(document.all.x.length, document.all.y.localName, document.all.z, document.all.namedItem('y').id); \
         out.push(Function.prototype.call.call(document.all, null, 'y').localName, document.all.item(), Object.prototype.toString.call(document.all)); \
         const a = document.createElement('a'); a.setAttribute('type', 'HeY'); \
         out.push(a.matches('[type^=hey]'), a.matches('[type^=hey s]')); \
         const x = new Document().createElementNS('http://www.w3.org/1999/xhtml', 'a'); x.setAttribute('type', 'HeY'); \
         out.push(x.matches('[type^=hey]')); \
         const i = document.createElement('input'); out.push(i.matches(':read-write')); i.type = 'checkbox'; out.push(i.matches(':read-only')); \
         const p = document.createElement('p'); p.contentEditable = 'true'; out.push(p.matches(':read-write')); \
         const d = document.createElement('div'); d.setAttribute('headingoffset', '2'); d.innerHTML = '<h2></h2>'; \
         out.push(d.firstChild.matches(':heading(4)'), d.firstChild.matches(':heading'), d.matches(':heading')); \
         out.join('|')",
    );
    assert_eq!(
        got,
        "undefined|true|true|false|3|true|true|2|p||y|p||[object HTMLAllCollection]|true|false|false|true|true|true|true|true|false"
    );
}
