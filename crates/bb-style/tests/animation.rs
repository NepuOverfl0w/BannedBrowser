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
    Keyframe { offset, easing: Easing::Linear, composite, values }
}

fn effect(progress: f64, frames: Vec<Keyframe>) -> ActiveEffect {
    ActiveEffect { keyframes: Rc::new(frames), progress, before: false, accumulations: 0.0 }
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
    let values = css_values(styles.get(n).expect("a style"), None);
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
