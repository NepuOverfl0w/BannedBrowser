//! CSSOM §6: style sheets and rules as script sees them, and edits that stay consistent.
use bb_js::Value;
use bb_url::Url;
use bb_webapi::{Embedder, Window};
use std::rc::Rc;

struct Offline;
impl Embedder for Offline {
    fn fetch_script(&self, _: &Url) -> Result<String, String> {
        Err("offline".into())
    }
    fn now_ms(&self) -> f64 {
        0.0
    }
}

fn window() -> Window {
    let mut window = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Offline));
    window.load_html(
        "<!doctype html><style id=s media='SCREEN' title=t>p { color: red } \
         @media (min-width:10px) { a { margin: 0 } }</style><p>x</p>",
    );
    window
}

fn check(window: &mut Window, source: &str) {
    let result = window.vm.run_script(source);
    if let Err(error) = &result {
        panic!("{}", window.vm.describe(error))
    }
    assert!(matches!(result, Ok(Value::Bool(true))), "{source}: {result:?}");
}

#[test]
fn sheets_and_rules_are_listed_with_stable_identity() {
    let mut window = window();
    check(
        &mut window,
        r#"
        var s = document.getElementById('s'), sheet = s.sheet;
        sheet === document.styleSheets[0] && document.styleSheets.length === 1 &&
          sheet.ownerNode === s && sheet.title === 't' && sheet.media.mediaText === 'screen' &&
          sheet.cssRules === sheet.cssRules && sheet.cssRules.length === 2 &&
          sheet.cssRules[0] === sheet.cssRules.item(0) &&
          sheet.cssRules[0].selectorText === 'p' && sheet.cssRules[0].type === CSSRule.STYLE_RULE &&
          sheet.cssRules[0].style.color === 'red' &&
          sheet.cssRules[1] instanceof CSSMediaRule &&
          sheet.cssRules[1].conditionText === '(min-width: 10px)' &&
          sheet.cssRules[1].cssRules[0].parentRule === sheet.cssRules[1] &&
          sheet.cssRules[1].cssRules[0].parentStyleSheet === sheet
    "#,
    );
}

#[test]
fn insert_and_delete_rule_follow_the_ordering_rules() {
    let mut window = window();
    check(
        &mut window,
        r#"
        var sheet = document.styleSheets[0], first = sheet.cssRules[0];
        var i = sheet.insertRule('div { margin: 1px }', 1);
        var names = [];
        for (var [code, f] of [
          ['IndexSizeError', () => sheet.insertRule('b {}', 9)],
          ['SyntaxError', () => sheet.insertRule('b {} c {}')],
          ['SyntaxError', () => sheet.insertRule('p { color: red; } garbage')],
          ['HierarchyRequestError', () => sheet.insertRule('@import url(x.css);', 1)],
          ['HierarchyRequestError', () => sheet.cssRules[2].insertRule('@import url(x.css);')],
          ['IndexSizeError', () => sheet.deleteRule(7)],
        ]) {
          try { f(); names.push('none'); } catch (e) { names.push(e.name === code); }
        }
        sheet.deleteRule(0);
        i === 1 && names.every(x => x === true) && sheet.cssRules.length === 2 &&
          sheet.cssRules[0].selectorText === 'div' && first.parentStyleSheet === null &&
          first.cssText === 'p { color: red; }'
    "#,
    );
}

#[test]
fn edits_show_in_css_text_and_a_new_source_makes_a_new_sheet() {
    let mut window = window();
    check(
        &mut window,
        r#"
        var s = document.getElementById('s'), sheet = s.sheet, rule = sheet.cssRules[0];
        rule.selectorText = 'p > span';
        rule.selectorText = '!!';
        rule.style.setProperty('margin-left', '2px', 'important');
        var text = rule.cssText;
        s.textContent = 'q {}';
        text === 'p > span { color: red; margin-left: 2px !important; }' &&
          s.sheet !== sheet && sheet.ownerNode === null && s.sheet.cssRules[0].selectorText === 'q'
    "#,
    );
}

#[test]
fn layer_rules_and_all() {
    let mut window = window();
    check(
        &mut window,
        r#"
        var s = document.getElementById('s');
        s.textContent = '@layer a, b.c ; @import "x" layer(p.q); @layer  d . e {} @layer d.e { @layer { } } @layer x, y {}';
        var sheet = s.sheet, [names, imported, d] = sheet.cssRules;
        var thrown = (f) => { try { f(); return null } catch (e) { return e.name } };
        var before = sheet.cssRules.length;
        // A statement may be before imports, but not between them, and nothing else before those.
        var errors = [
          thrown(() => sheet.insertRule('@layer z;', 1)), thrown(() => sheet.insertRule('@layer z {}', 0)),
          thrown(() => sheet.insertRule('@import "y";', 2)), thrown(() => sheet.insertRule('@layer {}', 2)),
          thrown(() => sheet.insertRule('@layer inherit;', 3)),
        ].join();
        before === 3 && errors === ',HierarchyRequestError,,HierarchyRequestError,SyntaxError' &&
          names.nameList.join('|') === 'a|b.c' && names.nameList === names.nameList &&
          Object.isFrozen(names.nameList) && names.cssText === '@layer a, b.c;' &&
          imported.layerName === 'p.q' && d.name === 'd.e' && d.cssRules[0].name === '' &&
          d instanceof CSSLayerBlockRule && names instanceof CSSLayerStatementRule
        "#,
    );
    check(
        &mut window,
        r#"
        var style = document.createElement('p').style;
        style.cssText = 'color: red; direction: rtl; --x: 1; all: unset; top: 1px; all: none';
        var first = [style.color, style.direction, style.top, style.all, style.length].join();
        style.all = 'none';
        style.all = 'initial';
        var sides = document.createElement('p').style;
        sides.cssText = 'border: unset; border-top: 1px solid; border-left-color: red';
        var wide = ['border-right', 'border-bottom-style', 'border-color', 'border-left-color', 'top'];
        wide.map((n) => sides.getPropertyValue(n)).join('|') === 'unset|unset||red|' &&
          first === 'unset,rtl,1px,unset,4' && [style.top, style.left, style.all].join() === 'initial,initial,initial' &&
          style.cssText === 'direction: rtl; --x: 1; all: initial;' && CSS.supports('all', 'revert-layer') &&
          !CSS.supports('all', '1px') && CSS.supports('at-rule(@layer)') && !CSS.supports('at-rule(@nothing)')
        "#,
    );
}

#[test]
fn style_rules_have_rules_in_them() {
    let mut window = window();
    check(
        &mut window,
        r#"
        var s = document.getElementById('s'), text = 'a { color: red; & b { top: 0 } @media all { left: 0 } }';
        s.textContent = text;
        var sheet = s.sheet, a = sheet.cssRules[0], [b, media] = a.cssRules;
        var thrown = (f) => { try { f(); return null } catch (e) { return e.name } };
        var errors = [
          thrown(() => a.insertRule('@font-face {}')), thrown(() => media.insertRule('@layer x;')),
          thrown(() => a.insertRule('nothing: 1')), thrown(() => a.insertRule('')), thrown(() => a.insertRule('%{}')),
          thrown(() => sheet.insertRule('left: 0')),
        ].join();
        b.selectorText = '> i';
        a.insertRule('--x: 1; nothing: 1', 1);
        media.cssRules[0].style.color = 'blue';
        a.cssRules[1].style.top = '1px';
        var out = a.cssText;
        // A sheet is made again when the element gets new children, if of the same text.
        s.textContent = text;
        errors === 'HierarchyRequestError,HierarchyRequestError,SyntaxError,SyntaxError,SyntaxError,SyntaxError' &&
          a instanceof CSSGroupingRule && b.parentRule === a && a.cssRules[1] instanceof CSSNestedDeclarations &&
          a.cssRules[1].type === 0 && a.cssRules[1].cssRules === undefined &&
          out === 'a {\n  color: red;\n  & > i { top: 0; }\n  --x: 1; top: 1px;\n' +
            '  @media all {\n  left: 0; color: blue;\n}\n}' &&
          s.sheet !== sheet && s.sheet.cssRules[0].cssRules.length === 2
    "#,
    );
}

#[test]
fn constructed_sheets_replace_their_rules_without_imports() {
    let mut window = window();
    check(
        &mut window,
        r#"
        var sheet = new CSSStyleSheet({ media: 'print', disabled: true });
        sheet.replaceSync('@import url(a.css); b { color: blue } @unknown {}');
        var threw = false;
        try { document.styleSheets[0].replaceSync('x {}'); } catch (e) { threw = e.name === 'NotAllowedError'; }
        sheet.cssRules.length === 1 && sheet.media.mediaText === 'print' && sheet.disabled &&
          sheet.ownerNode === null && threw
    "#,
    );
}

#[test]
fn media_lists_and_the_css_namespace() {
    let mut window = window();
    check(
        &mut window,
        r#"
        var m = document.styleSheets[0].media;
        m.appendMedium('PRINT');
        m.appendMedium('print');
        m.appendMedium('a, b');
        m.deleteMedium('screen');
        var threw = false;
        try { m.deleteMedium('tv'); } catch (e) { threw = e.name === 'NotFoundError'; }
        m.mediaText = 'all and (color), bad$';
        m.length === 2 && m[0] === '(color)' && m.item(1) === 'not all' && threw &&
          CSS.escape('1a') === '\\31 a' && CSS.supports('(display: block)') &&
          String(CSS) === '[object CSS]'
    "#,
    );
}

#[test]
fn keyframes_rules_list_find_append_and_delete_keyframes() {
    let mut window = window();
    check(
        &mut window,
        r#"
        var sheet = document.styleSheets[0];
        sheet.insertRule('@keyframes spin { from { color: red } 50% { color: blue } }', 0);
        var k = sheet.cssRules[0], first = k[0];
        k.appendRule('to { color: green }');
        k.appendRule('nonsense {');
        var found = k.findRule('100%');
        k.deleteRule('from');
        var threw = false;
        try { k[0].keyText = 'sideways'; } catch (e) { threw = e.name === 'SyntaxError'; }
        k.name = 'turn';
        k instanceof CSSKeyframesRule && k.type === 7 && found.keyText === '100%' &&
          found.type === 8 && found.style.color === 'green' && k.length === 2 &&
          k.cssRules.length === 2 && k[0].keyText === '50%' && first.parentRule === null &&
          threw && k.cssText === '@keyframes turn {\n  50% { color: blue; }\n  100% { color: green; }\n}'
    "#,
    );
}

#[test]
fn adopted_style_sheets_are_an_observable_array_of_constructed_sheets() {
    let mut window = window();
    check(
        &mut window,
        r#"
        var a = new CSSStyleSheet(), b = new CSSStyleSheet(), list = document.adoptedStyleSheets;
        list.push(a);
        document.adoptedStyleSheets = [a, b];
        var names = [];
        for (var [code, f] of [
          ['NotAllowedError', () => list.push(document.styleSheets[0])],
          ['TypeError', () => { document.adoptedStyleSheets = [{}]; }],
          ['TypeError', () => { document.adoptedStyleSheets = 5; }],
        ]) {
          try { f(); names.push('none'); } catch (e) { names.push(e.name === code); }
        }
        var gap = Reflect.set(list, '5', a);
        list.splice(0, 1);
        list === document.adoptedStyleSheets && Array.isArray(list) && names.every(x => x === true) &&
          !gap && list.length === 1 && list[0] === b
    "#,
    );
}
