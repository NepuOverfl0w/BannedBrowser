//! Cascade layers, and the keywords that roll back the cascade (CSS Cascade 5 §6.4, §7.3).

use std::rc::Rc;

use bb_css::{MediaContext, Rgba, Rule, Stylesheet};
use bb_style::{computed::css_values, ComputedStyle, Imported, Origin, Sheet, StyleEnv, Stylist};

/// The author's sheet `css`, each `@import` of which is of what is in its URL.
fn sheet(css: &str, scope: Option<bb_dom::NodeId>) -> Sheet {
    fn imports(sheet: &Stylesheet) -> Vec<Option<Imported>> {
        let of = |r: &Rule| match r {
            Rule::Import { url, .. } => {
                let stylesheet = Stylesheet::parse(url);
                let imports = imports(&stylesheet);
                Some((url != "none").then(|| Imported { stylesheet: Rc::new(stylesheet), imports }))
            }
            _ => None,
        };
        sheet.rules.iter().filter_map(of).collect()
    }
    let stylesheet = Stylesheet::parse(css);
    let imports = imports(&stylesheet);
    Sheet {
        origin: Origin::Author,
        stylesheet: Rc::new(stylesheet),
        media: Default::default(),
        scope,
        imports,
    }
}

fn stylist(css: &[&str], media: MediaContext) -> Stylist {
    let mut sheets = bb_style::ua_sheets(false);
    sheets.extend(css.iter().map(|css| sheet(css, None)));
    Stylist::new(&sheets, media)
}

/// The style of the element with id `t` in `html`.
fn style(html: &str, css: &[&str]) -> Rc<ComputedStyle> {
    let doc = bb_html::parse_document(html);
    let map = stylist(css, Default::default()).compute(&doc, &StyleEnv::default());
    map.get(doc.get_element_by_id("t").unwrap()).unwrap().clone()
}

fn value(s: &ComputedStyle, name: &str) -> String {
    let all = css_values(s, &Default::default());
    all.into_iter().find(|v| v.0 == name).map(|v| v.1).unwrap_or_default()
}

fn of(css: &str, name: &str) -> String {
    value(&style("<!DOCTYPE html><body><div><p id=t class=c style='--x: 1'>a</p></div>", &[css]), name)
}

const LIME: Rgba = Rgba { r: 0, g: 255, b: 0, a: 255 };

#[test]
fn order_of_layers() {
    for css in [
        // Whatever the specificity, later layers win, and what is in none wins over those.
        "@layer a { #t#t { color: red } } p { color: lime }",
        "p { color: lime } @layer a { #t { color: red } }",
        "@layer a, b; @layer b { p { color: lime } } @layer a { #t { color: red } }",
        "@layer a { p { color: red } } @layer { p { color: red } } @layer { p { color: lime } }",
        // A layer in another one is in the place of that, before what is only in that.
        "@layer a.b, c; @layer c { p { color: lime } } @layer a { p { color: red } }",
        "@layer a { p { color: lime } @layer b { #t { color: red } } }",
        "@layer a { @layer b, c; } @layer a.c { p { color: lime } } @layer a.b { p { color: red } }",
        "@layer a { @layer b { p { color: red } } } @layer b { p { color: lime } }",
        // For important ones it is the other way around.
        "@layer a { p { color: lime !important } } @layer b { p { color: red !important } }",
        "@layer a { p { color: lime !important } } #t { color: red !important }",
        "@layer a { p { color: lime !important } @layer b { p { color: lime !important } } }",
        // What doesn't apply doesn't declare layers.
        "@media print { @layer b; } @layer a, b; @layer b { p { color: lime } } @layer a { p { color: red } }",
        "@supports (x: y) { @layer b; } @layer a, b; @layer b { p { color: lime } } @layer a { p { color: red } }",
        // In a style rule.
        "p { @layer a { color: red } color: lime } @layer a { p { color: red } }",
        "@layer a, b; p { @layer b { &.c { color: lime } } @layer a { &#t { color: red } } }",
        // Not valid.
        "@layer a b { p { color: red } } @layer initial { p { color: red } } p { color: lime }",
        "@layer a, b { p { color: red } } @layer a . b { p { color: red } } p { color: lime }",
        "@layer b, revert-layer; @layer a { p { color: red } } @layer b { p { color: lime } }",
    ] {
        assert_eq!(style("<p id=t class=c>", &[css]).color, LIME, "{css}");
    }
    // The style attribute is over all of them, for each importance.
    let of = |html: &str, css: &str| style(html, &[css]).z_index;
    let html = "<p id=t style='z-index: 1; '>";
    assert_eq!(of(html, "@layer a { p { z-index: 2 } } #t { z-index: 3 }"), Some(1));
    assert_eq!(of(html, "@layer a { p { z-index: 2 !important } } #t { z-index: 3 !important }"), Some(2));
    let html = "<p id=t style='z-index: 1 !important'>";
    assert_eq!(of(html, "@layer a { p { z-index: 2 !important } }"), Some(1));
}

#[test]
fn layers_of_sheets() {
    let color = |css: &[&str]| style("<p id=t>", css).color;
    // They are of all sheets together.
    let last = "@layer a { #t { color: red } }";
    assert_eq!(color(&["@layer a, b;", "@layer b { p { color: lime } }", last]), LIME);
    // Imported rules are in the place of what imports them.
    assert_eq!(color(&["@import '@layer b { #t { color: red } }'; @layer c { p { color: lime } }"]), LIME);
    assert_eq!(
        color(&["@layer b; @import 'p { color: lime }' layer(a); @layer b { p { color: red } }"]),
        LIME
    );
    assert_eq!(color(&["@import 'p { color: red }' layer; @import 'p { color: lime }' layer;"]), LIME);
    assert_eq!(color(&["@import '#t { color: red }' layer(a); p { color: lime }"]), LIME);
    let nested = "@import '@import \"@layer c { p { color: red } }\" layer(b); p { color: lime }' layer(a);";
    assert_eq!(color(&[nested, "@layer a.b.c { p { color: red } }"]), LIME);
    // There is a layer even if there is no sheet, but not if there are conditions that don't hold.
    let rest = "@layer b { p { color: lime } } @layer a { p { color: red } }";
    assert_eq!(color(&["@import 'none' layer(a);", rest]), LIME);
    let rest = "@layer a, b; @layer b { p { color: lime } } @layer a { p { color: red } }";
    assert_eq!(color(&["@import 'p { color: red }' layer(b) print;", rest]), LIME);
    assert_eq!(color(&["@import 'p { color: red }' layer(b) supports(x: y);", rest]), LIME);
    assert_eq!(color(&["@import 'p { color: lime }' supports(display: block) all;"]), LIME);
    // (An invalid name makes the media query invalid.)
    assert_eq!(color(&["p { color: lime }", "@import 'p { color: red }' layer(a b) all;"]), LIME);
    // They are first in their sheet, but for `@layer` statements.
    assert_eq!(color(&["p { color: lime }", "p {} @import 'p { color: red }';"]), LIME);
    assert_eq!(color(&["p { color: lime }", "@import 'i {}'; @layer x; @import 'p { color: red }';"]), LIME);
    assert_eq!(color(&["p { color: red }", "@layer x; @y; %{} @import 'p { color: lime }';"]), LIME);
}

#[test]
fn layers_hang_on_the_viewport() {
    let css = "@media (max-width: 400px) { @layer b; } @layer a { p { color: red } } @layer b { p { color: lime } }";
    let doc = bb_html::parse_document("<p id=t>");
    let color = |width| {
        let media = MediaContext { width, height: 300.0, ..Default::default() };
        let env = StyleEnv { viewport: (width, 300.0), ..Default::default() };
        let map = stylist(&[css], media).compute(&doc, &env);
        map.get(doc.get_element_by_id("t").unwrap()).unwrap().color
    };
    assert_eq!((color(500.0), color(300.0)), (LIME, Rgba::rgb(255, 0, 0)));
}

#[test]
fn layers_of_keyframes_and_fonts() {
    let css = "@layer a, b; @layer b { @keyframes k { from { top: 1px } } @font-face { font-family: b } } \
               @layer a { @keyframes k { from { top: 2px } } @font-face { font-family: a } }";
    let s = stylist(&[css], Default::default());
    let doc = bb_html::parse_document("");
    let frame = &s.keyframes(&doc, None, "k").unwrap().frames[0].declarations[0];
    assert_eq!(bb_css::parser::serialize_cvs(&frame.value), "1px");
    let family = |i: usize| bb_css::parser::serialize_cvs(&s.font_faces[i].declarations[0].value);
    assert_eq!((family(0), family(1)), ("a".to_string(), "b".to_string()));
}

#[test]
fn layers_of_trees() {
    let mut doc = bb_html::parse_document("<div id=t></div>");
    let host = doc.get_element_by_id("t").unwrap();
    let root = doc.attach_shadow(host, bb_dom::ShadowRootInfo { open: true, ..Default::default() });
    let p = doc.create_element(bb_dom::Namespace::Html, "p", Vec::new());
    doc.append_child(root, p);
    let mut sheets = bb_style::ua_sheets(false);
    // The order is that of the tree's own sheets.
    sheets.push(sheet("@layer a, b;", None));
    let css = "@layer b { p, :host { color: red; top: 1px !important } } \
               @layer a { p { color: lime; top: 2px !important } :host { color: lime } }";
    sheets.push(sheet(css, Some(root)));
    let map = Stylist::new(&sheets, Default::default()).compute(&doc, &StyleEnv::default());
    let p = map.get(p).unwrap();
    assert_eq!((map.get(host).unwrap().color, p.color, value(p, "top")), (LIME, LIME, "1px".to_string()));
}

#[test]
fn rolling_back() {
    for (css, name, expected) in [
        // The origin: to the browser's own sheet.
        ("p { margin-top: 1px; margin-top: revert }", "margin-top", "16px"),
        ("p { margin: 1px } #t { margin: revert }", "margin-top", "16px"),
        ("p { margin: 1px } #t { margin: revert }", "margin-left", "0px"),
        ("p { display: inline } @layer a { p { display: revert !important } }", "display", "block"),
        // (An inherited one goes on as if there was no declaration.)
        ("div { color: lime } p { color: red } #t { color: revert }", "color", "rgb(0, 255, 0)"),
        // The layer.
        ("@layer a { p { top: 1px } } @layer b { p { top: 2px } #t { top: revert-layer } }", "top", "1px"),
        ("@layer a { p { top: 1px } } p { top: 2px } #t { top: revert-layer }", "top", "1px"),
        ("p { margin: 3px } #t { margin: revert-layer }", "margin-top", "16px"),
        // (Of the important ones too, and what is between.)
        (
            "@layer a { p { top: 1px } } @layer b { p { top: revert-layer !important } } @layer c { p { top: 3px } }",
            "top",
            "1px",
        ),
        // The rule.
        ("p { top: 1px } #t { top: 2px; top: revert-rule }", "top", "1px"),
        ("p { top: 1px } #t { top: 2px; top: revert-rule !important }", "top", "1px"),
        ("#t { top: revert-rule !important } p { top: 1px }", "top", "1px"),
        // One after the other.
        ("p { top: 1px } .c { top: 2px; top: revert-rule } #t { top: 3px; top: revert-rule }", "top", "1px"),
        (
            "@layer a { p { top: 1px } } @layer b { p { top: 2px } .c { top: revert-layer } } #t { top: revert-rule }",
            "top",
            "1px",
        ),
        // Some longhands of what a shorthand sets.
        ("@layer a { p { margin: 1px } } p { margin: 2px; margin-left: revert-layer }", "margin-left", "1px"),
        ("@layer a { p { margin: 1px } } p { margin: 2px; margin-left: revert-layer }", "margin-top", "2px"),
        ("@layer a { p { left: 1px } } p { left: 2px; inset-inline: revert-layer }", "left", "1px"),
        ("@layer a { p { font: 10px/2 x } } p { font: 20px/3 y; font: revert-layer }", "line-height", "20px"),
        ("@layer a { p { font: 10px/2 x } } p { font: 20px/3 y; font-size: revert-layer }", "line-height", "30px"),
        // Lengths are relative to the font size that there is in the end.
        ("@layer a { p { width: 2em } } p { font-size: 10px; width: 1px; width: revert-layer }", "width", "20px"),
        // What a variable falls back on.
        ("p { top: 1px } #t { top: 2px; top: var(--none, revert-rule) }", "top", "1px"),
        ("p { top: 1px } #t { top: 2px; top: var(--x, revert-rule) }", "top", "auto"),
        // Declarations that aren't valid don't count.
        ("p { top: 1px } .c { top: 1px 2px } #t { top: revert-rule }", "top", "1px"),
        // Custom properties.
        ("p { --a: 1 } #t { --a: 2; --a: revert-rule }", "--a", "1"),
        ("div { --a: 0 } p { --a: 1 } #t { --a: revert }", "--a", "0"),
        ("@layer a { p { --x: 5 } } #t { --x: revert !important }", "--x", ""),
        // All.
        ("p { top: 1px; margin: 0; all: revert }", "margin-top", "16px"),
        ("p { top: 1px; margin: 0; all: unset }", "margin-top", "0px"),
        ("p { all: unset; top: 1px }", "top", "1px"),
        ("p { top: 1px } #t { all: initial }", "display", "inline"),
        ("div { top: 7px } #t { all: inherit }", "top", "7px"),
        ("div { color: lime } p { color: red; font-size: 1px } #t { all: unset }", "color", "rgb(0, 255, 0)"),
        ("p { direction: rtl; --a: 1; all: initial }", "direction", "rtl"),
        ("p { direction: rtl; --a: 1; all: initial }", "--a", "1"),
        ("p { top: 1px !important; all: unset }", "top", "1px"),
        ("p { top: 1px; all: none }", "top", "1px"),
        ("@layer a { p { top: 1px; color: lime } } p { top: 2px; all: revert-layer }", "top", "1px"),
        ("@layer a { p { all: initial } } p { margin: 2px; margin: revert-layer }", "margin-top", "0px"),
    ] {
        assert_eq!(of(css, name), expected, "{name} of {css}");
    }
    // In the style attribute.
    let of = |style_attribute: &str, css: &str| {
        value(&style(&format!("<p id=t style='{style_attribute}'>"), &[css]), "margin-top")
    };
    let css = "p { margin: 1px }";
    assert_eq!(of("margin: 2px; margin: revert-layer", css), "1px");
    assert_eq!(of("margin: 2px; margin: revert", css), "16px");
    assert_eq!(of("margin: 2px; margin: revert-rule !important", css), "1px");
    assert_eq!(of("margin: 2px; margin: revert-layer !important", "p { margin: 1px !important }"), "1px");
    // Presentational hints are of the author's origin, but under all layers.
    let width = |css: &str| value(&style("<img id=t width=44>", &[css]), "width");
    assert_eq!(width("@layer a { img { width: revert-layer } }"), "44px");
    assert_eq!(width("img { width: revert }"), "auto");
}

/// `all: revert-layer` in a layer of its own changes nothing, whatever there is.
#[test]
fn all_properties_roll_back() {
    let css = "p { font: italic bold 10px/2 x; color: red; border: 1px solid; outline: 2px dotted lime; margin: 1px; \
               background: linear-gradient(red, lime) 1px 2px / 3px no-repeat, red; transform: scale(2); \
               grid-template: 1px 2px / 3px 'a'; animation: k 1s; transition: top 2s; flex: 1 2 3px; \
               text-decoration: underline lime; box-shadow: 1px 1px; border-radius: 1px 2px; gap: 3px; \
               list-style: square inside; width: fit-content; counter-reset: a 1; counter-increment: b; \
               aspect-ratio: 2; overflow: hidden; place-items: center; inset: 1px 2px; cursor: pointer; \
               position: relative; color-scheme: dark; border-spacing: 2px; letter-spacing: 1px }";
    let html = "<p id=t>";
    let plain = style(html, &[&format!("@layer a {{ {css} }}")]);
    let back = style(html, &[&format!("@layer a {{ {css} }} #t {{ all: revert-layer }}")]);
    assert_eq!(css_values(&back, &Default::default()), css_values(&plain, &Default::default()));
    assert!(*back == ComputedStyle { has_important: back.has_important, ..(*plain).clone() });
    // And as if there was no rule.
    let none = style(html, &[]);
    for by in ["revert", "revert-layer", "revert-rule"] {
        let back = style(html, &[&css.replace(" }", &format!("; all: {by} }}"))]);
        assert_eq!(css_values(&back, &Default::default()), css_values(&none, &Default::default()), "{by}");
    }
}

/// Random rules, against the sorting of the specification done declaration by declaration.
#[test]
fn as_specified() {
    #[derive(Debug, Clone)]
    struct Declared {
        important: bool,
        /// Its layer in their order.
        layer: usize,
        rule: usize,
        sets: &'static str,
        value: String,
    }
    /// The names of the layers in the order declared up front, and what is in none.
    const LAYERS: [&str; 5] = ["a.b", "a", "c.d.e", "c", ""];
    let mut seed = 5u32;
    let mut random = |n: usize| {
        seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        (seed >> 16) as usize % n
    };
    for _ in 0..1500 {
        let mut css = String::from("@layer a.b, c.d.e;");
        let mut all = Vec::new();
        for rule in 0..1 + random(9) {
            let layer = random(LAYERS.len());
            let mut block = String::new();
            for _ in 0..1 + random(3) {
                let sets = ["margin-left", "margin", "margin-top", "all"][random(4)];
                let value = match random(6) {
                    0 | 1 => ["initial", "unset", "initial"][random(3)].to_string(),
                    _ if sets != "all" && random(2) == 0 => format!("{}px", 1 + random(90)),
                    k => ["revert", "revert-layer", "revert-rule", "revert-layer"][k - 2].to_string(),
                };
                let important = random(4) == 0;
                block.push_str(&format!("{sets}: {value}{};", if important { " !important" } else { "" }));
                all.push(Declared { important, layer, rule, sets, value });
            }
            match LAYERS[layer] {
                "" => css.push_str(&format!("p {{ {block} }}")),
                name => css.push_str(&format!("@layer {name} {{ p {{ {block} }} }}")),
            }
        }
        for (name, browser) in [("margin-left", "0px"), ("margin-top", "16px")] {
            let mut left: Vec<(usize, Declared)> = all
                .iter()
                .cloned()
                .enumerate()
                .filter(|(_, d)| [name, "margin", "all"].contains(&d.sets))
                .collect();
            let expected = loop {
                let best = left.iter().max_by_key(|(at, d)| {
                    let layer = if d.important { LAYERS.len() - d.layer } else { d.layer };
                    (d.important, layer, d.rule, *at)
                });
                let Some((_, d)) = best.cloned() else { break browser.to_string() };
                match d.value.as_str() {
                    "initial" | "unset" => break "0px".to_string(),
                    "revert" => break browser.to_string(),
                    // Without the layer, and what is between its two places.
                    "revert-layer" => left.retain(|(_, o)| {
                        if d.important {
                            !o.important && o.layer < d.layer
                        } else {
                            o.layer < d.layer
                        }
                    }),
                    "revert-rule" => left.retain(|(_, o)| o.rule != d.rule),
                    value => break value.to_string(),
                }
            };
            assert_eq!(value(&style("<p id=t>", &[&css]), name), expected, "{name} of {css}");
        }
    }
}

/// Many declarations that roll back take time that grows with their number, not with its square.
#[test]
fn many_declarations_roll_back() {
    let rule = "p { top: revert-rule; all: revert-rule; --a: 1; --a: revert-rule !important; margin: var(--b, revert-rule) }";
    let layer = |i: usize| format!("@layer l{i}.a.b.c {{ p {{ all: revert-layer; left: {i}px }} }}");
    let layers: String = (0..1000).map(layer).collect();
    let started = std::time::Instant::now();
    for css in [rule.repeat(2000), layers] {
        style("<p id=t>", &[&css]);
    }
    assert!(started.elapsed().as_secs() < 20, "{:?}", started.elapsed());
}
