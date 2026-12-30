//! Interpolating and combining the values of animations (Web Animations §5.3.4, §5.4).

use std::rc::Rc;

use bb_css::easing::Easing;
use bb_dom::{ActiveEffect, Composite, Document, Keyframe, NodeId};
use bb_style::computed::css_values;
use bb_style::{style_document, StyleEnv};

fn page() -> (Document, NodeId) {
    let doc = bb_html::parse_document("<!DOCTYPE html><div id=a style='margin-top: 7px'><p id=b>b</p></div>");
    let a = doc.get_element_by_id("a").expect("the element");
    (doc, a)
}

fn frame(offset: f64, css: &str, composite: Composite) -> Keyframe {
    let mut values = Vec::new();
    for d in bb_css::parse_declaration_list(css) {
        let d = Rc::new(d);
        match bb_css::shorthands::longhands(&d.name) {
            [] => values.push((d.name.clone(), d.clone())),
            l => values.extend(l.iter().map(|n| (n.to_string(), d.clone()))),
        }
    }
    Keyframe { offset, easing: Easing::Linear, composite, values, neutral: Vec::new() }
}

fn effect(progress: f64, frames: Vec<Keyframe>) -> ActiveEffect {
    ActiveEffect {
        keyframes: Rc::new(frames),
        progress,
        before: false,
        accumulations: 0.0,
        transition: false,
    }
}

/// An effect between two keyframes.
fn between(progress: f64, from: &str, to: &str) -> ActiveEffect {
    let r = Composite::Replace;
    effect(progress, vec![frame(0.0, from, r), frame(1.0, to, r)])
}

fn get(css: &str, stack: Vec<ActiveEffect>, property: &str) -> String {
    let (mut doc, a) = page();
    doc.set_effect_stack(&(a, None), stack);
    computed(&doc, a, css, property)
}

fn computed(doc: &Document, n: NodeId, css: &str, property: &str) -> String {
    let styles = style_document(doc, &[css], &StyleEnv::default());
    let values = css_values(styles.get(n).expect("a style"), &Default::default());
    values.into_iter().find(|(k, _)| k == property).map(|(_, v)| v).unwrap_or_default()
}

#[test]
fn values_are_interpolated() {
    for (from, to, property, at, value) in [
        ("opacity: 0", "opacity: 1", "opacity", 0.25, "0.25"),
        ("width: 100px", "width: 200px", "width", 0.5, "150px"),
        ("width: 100px", "width: 50%", "width", 0.5, "calc(25% + 50px)"),
        ("width: 10%", "width: 20%", "width", 0.5, "15%"),
        ("width: calc(10% + 10px)", "width: 0", "width", 0.5, "calc(5% + 5px)"),
        ("width: auto", "width: 100px", "width", 0.4, "auto"),
        ("width: auto", "width: 100px", "width", 0.5, "100px"),
        ("width: 100px", "width: 0", "width", 1.5, "0px"),
        ("margin: 0", "margin: 10px 20px", "margin-left", 0.5, "10px"),
        ("color: rgb(0, 0, 0)", "color: rgb(100, 200, 50)", "color", 0.5, "rgb(50, 100, 25)"),
        (
            "background-color: transparent",
            "background-color: rgb(0, 200, 0)",
            "background-color",
            0.5,
            "rgba(0, 200, 0, 0.5)",
        ),
        ("z-index: 0", "z-index: 5", "z-index", 0.5, "3"),
        ("font-size: 10px", "font-size: 30px", "font-size", 0.5, "20px"),
        ("text-align: left", "text-align: right", "text-align", 0.49, "left"),
        ("text-align: left", "text-align: right", "text-align", 0.5, "right"),
        ("visibility: hidden", "visibility: visible", "visibility", 0.1, "visible"),
        ("visibility: hidden", "visibility: visible", "visibility", 0.0, "hidden"),
        ("line-height: 10px", "line-height: 30px", "line-height", 0.5, "20px"),
        ("--x: a", "--x: b", "--x", 0.6, "b"),
    ] {
        assert_eq!(get("", vec![between(at, from, to)], property), value, "{from} to {to} at {at}");
    }
}

#[test]
fn values_depend_on_other_animated_ones() {
    let sizes = || between(0.5, "font-size: 10px", "font-size: 30px");
    assert_eq!(get("div { padding: 1em 0 }", vec![sizes()], "padding-top"), "20px");
    let lengths = between(0.5, "width: 0", "width: 2em");
    assert_eq!(get("", vec![sizes(), lengths], "width"), "20px");
    let custom = between(1.0, "--w: 1px", "--w: 9px");
    assert_eq!(get("div { width: var(--w) }", vec![custom], "width"), "9px");
}

#[test]
fn only_important_declarations_win_over_animations() {
    let stack = || vec![between(0.5, "margin: 0", "margin: 100px")];
    assert_eq!(get("div { margin: 1px }", stack(), "margin-top"), "50px");
    assert_eq!(get("div { margin-top: 1px !important }", stack(), "margin-top"), "1px");
    assert_eq!(get("div { margin-top: 1px !important }", stack(), "margin-left"), "50px");
}

#[test]
fn effects_are_combined() {
    let to = |css: &str, c| effect(0.5, vec![frame(1.0, css, c)]);
    // Without a keyframe at 0 the value under the effect is the start.
    assert_eq!(get("div { width: 100px }", vec![to("width: 200px", Composite::Replace)], "width"), "150px");
    assert_eq!(get("div { width: 100px }", vec![to("width: 200px", Composite::Add)], "width"), "200px");
    // Effects build upon those below them.
    let stack = vec![between(0.5, "width: 0", "width: 100px"), to("width: 10px", Composite::Add)];
    assert_eq!(get("", stack, "width"), "55px");
    let mut repeated = between(0.5, "width: 0", "width: 100px");
    repeated.accumulations = 2.0;
    assert_eq!(get("", vec![repeated], "width"), "250px");
}

#[test]
fn keyframes_can_share_an_offset() {
    let frames = |p| {
        let frames = [(0.0, "1px"), (0.0, "0"), (0.5, "10px"), (0.5, "20px"), (1.0, "40px")]
            .map(|(at, width)| frame(at, &format!("width: {width}"), Composite::Replace));
        vec![effect(p, frames.into())]
    };
    assert_eq!(get("", frames(-1.0), "width"), "1px");
    assert_eq!(get("", frames(0.25), "width"), "5px");
    assert_eq!(get("", frames(0.75), "width"), "30px");
    assert_eq!(get("", frames(1.0), "width"), "40px");
}

#[test]
fn children_inherit_animated_values() {
    let (mut doc, a) = page();
    doc.set_effect_stack(&(a, None), vec![between(0.5, "color: #000", "color: #640000")]);
    let b = doc.get_element_by_id("b").expect("the child");
    assert_eq!(computed(&doc, b, "", "color"), "rgb(50, 0, 0)");
}

fn stylist(css: &str) -> bb_style::Stylist {
    let mut sheets = bb_style::ua_sheets(false);
    sheets.push(bb_style::Sheet {
        origin: bb_style::Origin::Author,
        stylesheet: Rc::new(bb_css::Stylesheet::parse(css)),
        media: Default::default(),
        scope: None,
        imports: Vec::new(),
    });
    bb_style::Stylist::new(&sheets, Default::default())
}

/// A frame only computes the styles of what is animated, and that gives the same ones.
#[test]
fn frames_compute_the_same_styles() {
    let css = "#a { border: 2px solid; color: rgb(1, 2, 3); display: inline; overflow-x: clip }
               p { width: 2em; color: green !important; opacity: .1 } #a > p { height: inherit }";
    let env = StyleEnv::default();
    let stylist = stylist(css);
    for (from, to) in [
        ("opacity: 0", "opacity: 1"),
        ("height: 0", "height: 5em"),
        ("color: red", "color: blue"),
        ("font-size: 10px", "font-size: 20px"),
        ("border-style: none; border-width: 0", "border-style: none; border-width: 8px"),
        ("position: absolute", "position: absolute"),
        ("float: left; overflow-y: auto", "float: left; overflow-y: auto"),
        ("display: none", "display: none"),
        ("--x: 1px; left: var(--x)", "--x: 1px; left: 5px"),
    ] {
        for on in ["a", "b"] {
            let (mut doc, _) = page();
            let n = doc.get_element_by_id(on).unwrap();
            doc.set_effect_stack(&(n, None), vec![between(0.25, from, to)]);
            let all = stylist.compute(&doc, &env);
            let over = stylist.compute_over(&doc, &env, &stylist.compute_base(&doc, &env));
            for e in ["a", "b"].map(|e| doc.get_element_by_id(e).unwrap()) {
                assert_eq!(all.get(e), over.get(e), "{from} on {on}");
            }
        }
    }
}

#[test]
fn borders_and_backgrounds_follow_an_animated_color() {
    let stack = || vec![between(0.5, "color: rgb(0, 0, 0)", "color: rgb(100, 200, 50)")];
    for (css, property, value) in [
        ("#a { border: 1px solid }", "border-left-color", "rgb(50, 100, 25)"),
        ("#a { border-style: solid }", "border-left-color", "rgb(50, 100, 25)"),
        ("#a { background: currentcolor }", "background-color", "rgb(50, 100, 25)"),
        ("#a { border-color: red currentcolor }", "border-top-color", "rgb(255, 0, 0)"),
        ("#a { border-color: red currentcolor }", "border-right-color", "rgb(50, 100, 25)"),
    ] {
        assert_eq!(get(css, stack(), property), value, "{css}");
    }
}

#[test]
fn custom_properties_take_css_wide_keywords() {
    let doc = bb_html::parse_document(
        "<!DOCTYPE html><div style='--w: 5px; --v: 6px'><p id=b style='--w: initial; --v: unset; \
         width: var(--w, 7px); height: var(--v, 8px)'></p></div>",
    );
    let b = doc.get_element_by_id("b").unwrap();
    assert_eq!(computed(&doc, b, "", "width"), "7px");
    assert_eq!(computed(&doc, b, "", "height"), "6px");
}

/// Rules that need something above an element are found by what is above it.
#[test]
fn rules_match_by_what_is_above() {
    for (html, css, matches) in [
        ("<div class=x><div><p id=b></div></div>", ".x p", true),
        ("<div class=x><div><p id=b></div></div>", ".x > p", false),
        ("<div id=x><p id=b></div>", "#x p", true),
        ("<div class=y><p id=b></div>", ".x p", false),
        ("<div class=x></div><p id=b>", ".x p", false),
        ("<div class=x></div><p id=b>", ".x + p", true),
        ("<div class=y><div class=x></div><p id=b></div>", ".y .x ~ p", true),
        ("<div class=z><div class=x></div><p id=b></div>", ".y .x ~ p", false),
        ("<div class=x><p id=b></div>", ":is(.x, .q) p", true),
        ("<div class=x><p id=b></div>", ":not(.q) > p", true),
    ] {
        let doc = bb_html::parse_document(&format!("<!DOCTYPE html>{html}"));
        let b = doc.get_element_by_id("b").unwrap();
        let color = computed(&doc, b, &format!("{css} {{ color: rgb(1, 2, 3) }}"), "color");
        assert_eq!(color == "rgb(1, 2, 3)", matches, "{css}");
    }
    // Quirks mode: names match in any case.
    let doc = bb_html::parse_document("<div class=X><p id=b></div>");
    let b = doc.get_element_by_id("b").unwrap();
    assert_eq!(computed(&doc, b, ".x p { color: rgb(1, 2, 3) }", "color"), "rgb(1, 2, 3)");
}

#[test]
fn starting_styles_and_keyframes_are_found() {
    let (doc, a) = page();
    let env = StyleEnv::default();
    let stylist = stylist(
        "@keyframes k { to { left: 1px } } @keyframes k { to { left: 2px } }
         #a { opacity: 1 } @starting-style { #a { opacity: 0 } }",
    );
    let frames = stylist.keyframes(&doc, None, "k").expect("the last rule wins");
    assert_eq!(frames.frames[0].declarations, bb_css::parse_declaration_list("left: 2px"));
    assert!(stylist.keyframes(&doc, None, "K").is_none());
    let styles = stylist.compute(&doc, &env);
    let opacity = |s: &bb_style::ComputedStyle| {
        css_values(s, &Default::default()).into_iter().find(|(k, _)| k == "opacity")
    };
    assert_eq!(opacity(styles.get(a).unwrap()).unwrap().1, "1");
    let parent = styles.get(doc.body().unwrap()).unwrap();
    let start = stylist.starting_style(&doc, a, None, parent, 16.0, &env).expect("a rule for it");
    assert_eq!(opacity(&start).unwrap().1, "0");
    let b = doc.get_element_by_id("b").unwrap();
    assert!(stylist.starting_style(&doc, b, None, &start, 16.0, &env).is_none());
}

#[test]
fn transforms_are_interpolated() {
    let value = |from: &str, to: &str, at, property: &str| {
        let css = |v: &str| format!("{property}: {v}");
        get("", vec![between(at, &css(from), &css(to))], property)
    };
    for (property, from, to, at, expected) in [
        // Function by function where the lists are alike, which can be more than one turn.
        ("transform", "rotate(0deg)", "rotate(720deg)", 0.25, "matrix(-1, 0, 0, -1, 0, 0)"),
        ("transform", "none", "translate(20px) scale(3)", 0.5, "matrix(2, 0, 0, 2, 10, 0)"),
        ("transform", "translateX(10px)", "translateY(10px)", 0.5, "matrix(1, 0, 0, 1, 5, 5)"),
        // As matrices otherwise.
        ("transform", "scale(3) translate(10px)", "translate(10px)", 0.5, "matrix(2, 0, 0, 2, 20, 0)"),
        // One that can't be taken apart changes at once.
        (
            "transform",
            "matrix(0, 0, 0, 0, 0, 0)",
            "matrix(1, 0, 0, 1, 0, 0)",
            0.4,
            "matrix(0, 0, 0, 0, 0, 0)",
        ),
        ("rotate", "none", "x 90deg", 0.5, "x 45deg"),
        ("rotate", "10deg", "50deg", 0.25, "20deg"),
        ("scale", "none", "3 5", 0.5, "2 3"),
        ("translate", "10px", "50% 20px", 0.5, "calc(25% + 5px) 10px"),
        ("transform-origin", "0 0", "10px 100% 4px", 0.5, "5px 50% 2px"),
        ("perspective", "100px", "300px", 0.5, "200px"),
        ("perspective", "none", "300px", 0.4, "none"),
        ("transform-style", "flat", "preserve-3d", 0.6, "preserve-3d"),
    ] {
        assert_eq!(value(from, to, at, property), expected, "{property}: {from} to {to} at {at}");
    }
}
