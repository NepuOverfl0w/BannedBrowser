//! A live fragment parser with open input (HTML §8.5.3 streaming): markup written in
//! chunks, split anywhere, builds the same tree as the whole markup parsed at once.
use bb_dom::{serialize_html, Document, Namespace};
use bb_html::tree_builder::{Pause, TreeBuilder};

const MARKUP: &[&str] = &[
    "<p class=a>one <b>two</b> &amp; three &notin x &#x41;&#65;</p>",
    "<!-- c --><!doctype html><![CDATA[x]]><svg><![CDATA[y]]></svg>",
    "<table><tr><td>a<td>b</table>after",
    "<b>1<p>2</b>3</p>",
    "<textarea>\r\nx&lt;</textarea><select><option>o</select>",
    "<a href='x' title=\"y\" data-z=w>link</a>&amp &ampx",
    "<template><i>t</i></template><math><mi>m</mi></math>",
];

/// Parse `chunks` into a fresh div with a streaming parser; the div's markup.
fn streamed(chunks: &[&str]) -> String {
    let mut tb = TreeBuilder::new("");
    let div = tb.doc.create_html_element("div");
    tb.doc.append_child(Document::ROOT, div);
    tb.init_live_fragment(div, div, None);
    for chunk in chunks {
        tb.tokenizer_mut().append_input(chunk);
        while let Some(p) = tb.pump() {
            if p == Pause::NeedInput {
                break;
            }
        }
    }
    tb.tokenizer_mut().close_input();
    while tb.pump().is_some() {}
    serialize_html(&tb.doc, div)
}

/// The same markup parsed at once (the fragment parsing algorithm).
fn whole(markup: &str) -> String {
    let (doc, root) = TreeBuilder::parse_fragment(markup, Namespace::Html, "div");
    let mut out = String::new();
    for c in doc.children(root) {
        out.push_str(&serialize_html(&doc, c));
    }
    out
}

#[test]
fn markup_split_anywhere_builds_the_same_tree() {
    for markup in MARKUP {
        let expected = format!("<div>{}</div>", whole(markup));
        let chars: Vec<(usize, char)> = markup.char_indices().collect();
        for &(i, _) in &chars {
            let (a, b) = markup.split_at(i);
            assert_eq!(streamed(&[a, b]), expected, "split at {i} of {markup:?}");
        }
        // One character per chunk.
        let singles: Vec<String> = markup.chars().map(String::from).collect();
        let refs: Vec<&str> = singles.iter().map(String::as_str).collect();
        assert_eq!(streamed(&refs), expected, "one character at a time: {markup:?}");
    }
}

#[test]
fn text_is_inserted_before_the_input_closes() {
    let mut tb = TreeBuilder::new("");
    let div = tb.doc.create_html_element("div");
    tb.doc.append_child(Document::ROOT, div);
    tb.init_live_fragment(div, div, None);
    tb.tokenizer_mut().append_input("<p>hel");
    assert_eq!(tb.pump(), Some(Pause::NeedInput));
    assert_eq!(serialize_html(&tb.doc, div), "<div><p>hel</p></div>");
    tb.tokenizer_mut().append_input("lo &am");
    assert_eq!(tb.pump(), Some(Pause::NeedInput));
    // A character reference that more input could still extend waits.
    assert_eq!(serialize_html(&tb.doc, div), "<div><p>hello </p></div>");
    tb.tokenizer_mut().close_input();
    assert_eq!(tb.pump(), None);
    assert_eq!(serialize_html(&tb.doc, div), "<div><p>hello &amp;am</p></div>");
}
