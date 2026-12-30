//! `bb-layout` — box tree construction and layout: block flow with margin
//! collapsing, inline formatting with UAX #14 line breaking, floats, HTML
//! tables, basic flexbox, grids, positioned boxes, list markers and replaced
//! elements; plus display-list generation and hit testing.

pub mod block;
pub mod find;
pub mod flex;
pub mod fonts;
pub mod grid;
pub mod inline;
mod insets;
pub mod intrinsic;
pub mod map;
pub mod paint;
pub mod place;
pub mod ratio;
mod restyle;
pub mod scroll;
mod sticky;
pub mod table;
pub mod tree;

pub use place::Place;
pub use tree::{build_tree, BoxId, BoxKind, ImageState, LayoutTree, Line, LineItem, Resources};

use block::{Bfc, Layout};

/// Move `id` and all of its descendants (and their line contents) by (dx, dy).
pub fn translate(tree: &mut LayoutTree, id: BoxId, dx: f32, dy: f32) {
    if dx == 0.0 && dy == 0.0 {
        return;
    }
    let mut stack = vec![id];
    while let Some(b) = stack.pop() {
        let bx = &mut tree.boxes[b];
        bx.x += dx;
        bx.y += dy;
        bx.content_bottom += dy;
        bx.static_pos.0 += dx;
        bx.static_pos.1 += dy;
        for bl in [&mut bx.baseline, &mut bx.last_baseline].into_iter().flatten() {
            *bl += dy;
        }
        for line in bx.lines.iter_mut() {
            translate_line(line, dx, dy);
        }
        stack.extend(bx.children.iter().copied());
    }
}

pub fn translate_line(line: &mut Line, dx: f32, dy: f32) {
    line.x += dx;
    line.y += dy;
    line.baseline += dy;
    for it in line.items.iter_mut() {
        match it {
            LineItem::Text { x, baseline, .. } => {
                *x += dx;
                *baseline += dy;
            }
            LineItem::Span { x0, x1, top, bottom, .. } => {
                *x0 += dx;
                *x1 += dx;
                *top += dy;
                *bottom += dy;
            }
            LineItem::Atomic { .. } => {} // the atomic box itself is translated via the tree
        }
    }
}

/// Lay out the whole tree for its viewport.
pub fn layout(tree: &mut LayoutTree) {
    let root = tree.root;
    let (vw, vh) = tree.viewport;
    {
        let r = &mut tree.boxes[root];
        r.x = 0.0;
        r.y = 0.0;
        r.w = vw;
    }
    let mut l = Layout::new(tree);
    let mut bfc = Bfc::default();
    let kids = l.tree.boxes[root].children.clone();
    let mut y = 0.0;
    for k in kids {
        if l.tree.boxes[k].is_out_of_flow()
            && matches!(
                l.tree.boxes[k].style.position,
                bb_style::Position::Absolute | bb_style::Position::Fixed
            )
        {
            l.abs_queue.push(k);
            continue;
        }
        l.resolve_box_model(k, vw);
        let top = y + l.tree.boxes[k].margin[0];
        let out = l.layout_block(k, 0.0, vw, Some(vh), top, &mut bfc, false);
        y = l.tree.boxes[k].y + l.tree.boxes[k].h + out.value();
        let cb = l.tree.boxes[k].content_bottom;
        l.tree.boxes[root].content_bottom = l.tree.boxes[root].content_bottom.max(cb).max(y);
    }
    l.tree.boxes[root].h = y.max(vh);
    l.drain_abs();
    l.compute_relative_offsets();
    l.tree.find_transforms();
    // Document extent includes positioned descendants and floats, but not what doesn't scroll.
    let mut bottom = l.tree.boxes[root].content_bottom.max(bfc.bottom());
    let mut stack = vec![root];
    while let Some(i) = stack.pop() {
        let b = &l.tree.boxes[i];
        if b.fixed {
            continue;
        }
        if b.laid_out {
            bottom = bottom.max(b.y + b.h + b.margin[2]);
        }
        stack.extend(&b.children);
    }
    if l.tree.has_transforms {
        bottom = bottom.max(l.tree.overflow(root).bottom);
    }
    l.tree.boxes[root].content_bottom = bottom;
    tree.find_scrollers();
    tree.find_sticky();
}

/// The topmost box/DOM node at page point (x, y).
#[derive(Debug, Clone, Default)]
pub struct Hit {
    /// Deepest DOM node under the point (text node or element).
    pub node: Option<bb_dom::NodeId>,
    pub cursor: Option<bb_style::Cursor>,
}

/// The topmost element at page coordinates (CSS px). A modal dialog's backdrop covers all that
/// the dialog makes inert, so what hits nothing else hits the dialog. On an image with an image map
/// it is the area there, if any (HTML §4.8.14.2).
pub fn element_at(tree: &LayoutTree, doc: &bb_dom::Document, x: f32, y: f32) -> Option<bb_dom::NodeId> {
    let mut n = hit_test(tree, doc, x, y).node.or_else(|| doc.blocking_modal())?;
    while !doc.node(n).is_element() {
        n = doc.parent(n)?;
    }
    Some(map::area_at(tree, doc, n, x, y).unwrap_or(n))
}

/// Where something is in the painting order: for each stacking context around it (as paint.rs has
/// them), and in the innermost one, how near it is if that is a 3D rendering context, its z-index,
/// its phase there (CSS 2 Appendix E) and its place in the tree. What compares greater is painted
/// later.
type Depth = Vec<(i64, i32, u8, usize)>;
const BLOCKS: u8 = 0;
const FLOATS: u8 = 1;
const INLINES: u8 = 2;
const POSITIONED: u8 = 3;

/// Hit test at page coordinates (CSS px); inert nodes aren't there for it (HTML §6.3.1).
pub fn hit_test(tree: &LayoutTree, doc: &bb_dom::Document, x: f32, y: f32) -> Hit {
    use bb_style::{Float, Visibility};
    struct Visit {
        id: BoxId,
        /// Where the contents of its parent are.
        around: Place,
        /// The stacking context it is in, or the float or inline-level box that is painted like one.
        context: std::rc::Rc<Depth>,
        /// The stacking context, which positioned boxes are painted in (CSS 2 Appendix E).
        stacking: std::rc::Rc<Depth>,
        /// The point is outside of what an ancestor clips to.
        clipped: bool,
        /// The 3D rendering context that its parent is in, and how near that itself is.
        context_3d: Option<(std::rc::Rc<Depth>, f64)>,
        /// It is on the back of something that doesn't show that.
        hidden: bool,
    }
    let mut best: Option<(bb_dom::NodeId, bb_style::Cursor, Depth)> = None;
    let mut hit = |n: bb_dom::NodeId, cursor, context: &Depth, at| {
        let above = match &best {
            Some((_, _, b)) => context.iter().chain([&at]).cmp(b.iter()).is_ge(),
            None => true,
        };
        if above && !doc.is_inert(n) {
            let mut depth = context.clone();
            depth.push(at);
            best = Some((n, cursor, depth));
        }
    };
    let mut stack = vec![Visit {
        id: tree.root,
        around: Place::default(),
        context: Default::default(),
        stacking: Default::default(),
        clipped: false,
        context_3d: None,
        hidden: false,
    }];
    let mut order = 0usize;
    while let Some(Visit { id, around, mut context, mut stacking, mut clipped, context_3d, hidden }) =
        stack.pop()
    {
        let b = &tree.boxes[id];
        let s = &b.style;
        let own = tree.place_in(id, &around);
        let is_stacking = tree.is_stacking(id);
        order += 1;
        let joined = context_3d.as_ref().filter(|_| is_stacking && tree.joins_3d(id));
        let near = joined.map_or(0.0, |(_, root)| own.depth(x, y) - root);
        let place = if is_stacking {
            // (In thousandths of a px: what is as near is in the usual order.)
            Some(((near * 1e3).round() as i64, s.z_index.unwrap_or(0), POSITIONED, order))
        } else if tree.is_item(id) {
            Some((0, 0, INLINES, order))
        } else if s.float != Float::None {
            Some((0, 0, FLOATS, order))
        } else if b.is_atomic_inline() {
            Some((0, 0, INLINES, order))
        } else {
            None
        };
        let inside = |r: bb_paint::Rect, at: &Place| {
            at.local(x, y).is_some_and(|(x, y)| x >= r.x && x < r.right() && y >= r.y && y < r.bottom())
        };
        if is_stacking {
            context = joined.map_or(&stacking, |(root, _)| root).clone();
            // Not all that is around it clips it.
            clipped = tree.clipped_by(id).iter().any(|&c| !inside(tree.clip_rect(c), &tree.place(c)));
        }
        let hidden = hidden && joined.is_none() || tree.hides_back(id, &own);
        let visible = s.visibility == Visibility::Visible && !hidden;
        if !clipped && visible && inside(b.border_rect(), &own) {
            if let Some(n) = b.node {
                let at = place.unwrap_or((0, 0, BLOCKS, order));
                if joined.is_none() && tree.preserves_3d(id) {
                    // It is as near as the middle of the context that it makes.
                    let mut within = (*context).clone();
                    within.push(at);
                    hit(n, s.cursor, &within, (0, i32::MIN, 0, 0));
                } else {
                    hit(n, s.cursor, &context, at);
                }
            }
        }
        if let Some(p) = place {
            let mut depth = (*context).clone();
            depth.push(p);
            context = std::rc::Rc::new(depth);
            if is_stacking {
                stacking = context.clone();
            }
        }
        if tree.clips(id) {
            clipped |= !inside(tree.clip_rect(id), &own);
        }
        // What is directly in it is in its 3D rendering context, or that of the element around it.
        let context_3d = if b.anonymous {
            context_3d
        } else if tree.preserves_3d(id) {
            joined.cloned().or_else(|| Some((stacking.clone(), own.depth(x, y))))
        } else {
            None
        };
        let contents = tree.contents(id, &own);
        let point = contents.local(x, y).filter(|_| !clipped && !hidden);
        for line in &b.lines {
            let Some((x, y)) = point else { break };
            for it in &line.items {
                if let LineItem::Text { x: tx, width, node: Some(n), style, owner, .. } = it {
                    let by = tree.inline_offset(*owner);
                    let (x, y) = (x - by.0 - tx, y - by.1 - line.y);
                    if x >= 0.0 && x < *width && y >= 0.0 && y < line.h {
                        hit(*n, style.cursor, &context, (0, 0, INLINES, order));
                    }
                }
            }
        }
        for &c in b.children.iter().rev() {
            stack.push(Visit {
                id: c,
                around: contents.clone(),
                context: context.clone(),
                stacking: stacking.clone(),
                clipped,
                context_3d: context_3d.clone(),
                hidden,
            });
        }
    }
    match best {
        Some((n, c, _)) => Hit { node: Some(n), cursor: Some(c) },
        None => Hit::default(),
    }
}

/// Text dump of the fragment tree (for `--dump-layout`).
pub fn dump(tree: &LayoutTree) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    let mut stack = vec![(tree.root, 0usize)];
    while let Some((id, d)) = stack.pop() {
        let b = &tree.boxes[id];
        let kind = match &b.kind {
            BoxKind::Text(t) => format!("text {:?}", t.chars().take(30).collect::<String>()),
            k => format!("{k:?}").split(['{', '(']).next().unwrap_or("").trim().to_string(),
        };
        let _ = writeln!(
            out,
            "{}{}{} [{:.1},{:.1} {:.1}x{:.1}]{}",
            "  ".repeat(d),
            kind,
            if b.anonymous { " (anon)" } else { "" },
            b.x,
            b.y,
            b.w,
            b.h,
            if b.lines.is_empty() { String::new() } else { format!(" lines={}", b.lines.len()) }
        );
        for (i, line) in b.lines.iter().enumerate() {
            let text: String = line
                .items
                .iter()
                .filter_map(|it| match it {
                    LineItem::Text { glyphs, .. } => Some(glyphs.glyphs.len()),
                    _ => None,
                })
                .map(|n| format!("{n}g "))
                .collect();
            let _ = writeln!(
                out,
                "{}  line {i} [{:.1},{:.1} {:.1}x{:.1}] baseline {:.1} {}",
                "  ".repeat(d),
                line.x,
                line.y,
                line.w,
                line.h,
                line.baseline,
                text.trim()
            );
        }
        for &c in b.children.iter().rev() {
            stack.push((c, d + 1));
        }
    }
    out
}

/// The geometry of an element's box (CSS px).
#[derive(Debug, Clone, Copy, Default)]
pub struct ElementBox {
    /// The border box, in page coordinates: the rectangle around it if it is turned.
    pub border: bb_paint::Rect,
    /// The same as if nothing were transformed.
    pub plain: bb_paint::Rect,
    /// The mapping from the page to its padding box, unless it is seen from its edge.
    pub to_padding: Option<bb_paint::Plane>,
    /// The padding box within it: (left border, top border, width, height); none for an inline
    /// box.
    pub client: [f32; 4],
    /// The size of the scrolling area: the padding box, and what overflows it to where its
    /// contents go on, which is mostly the right and the bottom (CSSOM View §2).
    pub scroll: (f32, f32),
    /// How far it is scrolled, and how far that can go, if it is a scroll container.
    pub scrolled: (f32, f32),
    pub range: Option<scroll::ScrollRange>,
    /// Whether the user can scroll it sideways, and up and down.
    pub user_scrolls: (bool, bool),
    /// It doesn't scroll with the document (see [`LayoutTree::scroll`]).
    pub fixed: bool,
    /// How far `position: sticky` has moved it, or what it is in, in the page.
    pub stuck: (f32, f32),
    /// It is the containing block of all positioned boxes in it, fixed ones too.
    pub contains_fixed: bool,
}

/// The box of element `node`, if it has one. An inline box's is around all of its fragments; one
/// without any (an empty `<a name>`) has no size, but its place.
pub fn element_box(tree: &LayoutTree, doc: &bb_dom::Document, node: bb_dom::NodeId) -> Option<ElementBox> {
    use bb_paint::Rect;
    let &id = tree.node_box.get(&node)?;
    let b = &tree.boxes[id];
    if !matches!(b.kind, BoxKind::Inline) {
        let (place, (dx, dy)) = (tree.place(id), tree.plain_offset(id, tree.scroll));
        let client = b.padding_rect();
        let (left, top) = (client.0 - b.x, client.1 - b.y);
        let e = tree.overflow(id);
        let (to_left, to_top) = tree.scrolls_back(id);
        let wide = if to_left { client.0 + client.2 - e.left } else { e.right - client.0 };
        let high = if to_top { client.1 + client.3 - e.top } else { e.bottom - client.1 };
        return Some(ElementBox {
            border: place.rect(&b.border_rect()),
            plain: b.border_rect().translate(dx, dy),
            to_padding: place.back(client.0, client.1),
            client: [left, top, client.2, client.3],
            fixed: tree.is_fixed(id),
            stuck: tree.stuck(id),
            contains_fixed: tree.boxes[id].is_transformed(),
            scroll: (wide.max(client.2), high.max(client.3)),
            scrolled: b.scroll,
            range: b.scroll_range,
            user_scrolls: tree.user_scrolls(id),
        });
    }
    // The nearest box around it that has been laid out holds its lines.
    let mut parent = b.parent;
    while let Some(p) = parent.filter(|&p| matches!(tree.boxes[p].kind, BoxKind::Inline)) {
        parent = tree.boxes[p].parent;
    }
    let p = parent?;
    let (place, (dx, dy)) = (tree.contents(p, &tree.place(p)), tree.plain_offset(p, tree.scroll));
    let (dx, dy) = tree.scrolled(p, (dx, dy));
    let mut areas = node_areas(tree, doc, node);
    if areas.is_empty() {
        let line = tree.boxes[p].lines.iter().find_map(|line| {
            line.items.iter().find_map(|it| match it {
                LineItem::Span { id: s, x0, top, bottom, .. } if *s == id => {
                    Some(Rect::new(*x0, *top, 0.0, bottom - top))
                }
                _ => None,
            })
        });
        let (x, y, ..) = tree.boxes[p].content_rect();
        areas.push((place.clone(), line.unwrap_or(Rect::new(x, y, 0.0, 0.0))));
    }
    let around = |f: &dyn Fn(&(Place, Rect)) -> Rect| areas.iter().map(f).reduce(|a, b| a.union(&b));
    let laid_out = around(&|a| a.1)?;
    Some(ElementBox {
        border: around(&|(place, r)| place.rect(r))?,
        // (All of it is in the lines of the same box.)
        plain: laid_out.translate(dx, dy),
        to_padding: place.back(laid_out.x, laid_out.y),
        fixed: tree.is_fixed(id),
        stuck: tree.stuck(id),
        ..ElementBox::default()
    })
}

/// The elements whose scrolling moves element `node`, the innermost first.
pub fn scroll_containers(tree: &LayoutTree, node: bb_dom::NodeId) -> Vec<bb_dom::NodeId> {
    let Some(&id) = tree.node_box.get(&node) else { return Vec::new() };
    tree.scrollers_around(id).filter_map(|i| tree.boxes[i].node).collect()
}

/// The used boxes of `node`, if it has a box that `width` and `height` apply to: a non-replaced
/// inline box doesn't (CSSOM §9 "resolved value").
pub fn used_boxes(tree: &LayoutTree, node: bb_dom::NodeId) -> Option<bb_style::transform::UsedBoxes> {
    let b = &tree.boxes[*tree.node_box.get(&node)?];
    (!matches!(b.kind, BoxKind::Inline)).then(|| b.used())
}

/// What layout made of the properties of `node` whose resolved values are used ones.
pub fn used_values(tree: &LayoutTree, node: bb_dom::NodeId) -> bb_style::transform::Used {
    let insets = tree.node_box.get(&node).and_then(|&id| tree.used_insets(id));
    let automatic = tree.node_box.get(&node).is_some_and(|&id| {
        let b = &tree.boxes[id];
        let around = b.parent.map(|p| &tree.boxes[p].kind);
        matches!(around, Some(BoxKind::Flex | BoxKind::Grid)) || b.style.aspect_ratio.ratio.is_some()
    });
    bb_style::transform::Used { boxes: used_boxes(tree, node), insets, automatic }
}

/// The size of the document's scrolling area (CSSOM View §2): its boxes' reach from its origin,
/// and at least the viewport.
pub fn document_size(tree: &LayoutTree) -> (f32, f32) {
    let root = &tree.boxes[tree.root];
    (
        tree.overflow(tree.root).right.max(tree.viewport.0),
        root.content_bottom.max(root.h).max(tree.viewport.1),
    )
}

/// Page rects (CSS px) covering a DOM element: its boxes' border boxes, or for an inline
/// element (e.g. a link) its fragments on each line.
pub fn node_rects(tree: &LayoutTree, doc: &bb_dom::Document, node: bb_dom::NodeId) -> Vec<bb_paint::Rect> {
    node_areas(tree, doc, node).iter().map(|(place, r)| place.rect(r)).collect()
}

/// The same rects as they were laid out, each with where that is. Used for focus rings.
pub fn node_areas(
    tree: &LayoutTree,
    doc: &bb_dom::Document,
    node: bb_dom::NodeId,
) -> Vec<(Place, bb_paint::Rect)> {
    use bb_paint::Rect;
    let mut out = Vec::new();
    let mut text = Vec::new();
    let within = |n: bb_dom::NodeId| n == node || doc.ancestors(n).any(|a| a == node);
    let mut stack: Vec<(BoxId, Place)> = vec![(tree.root, Place::default())];
    while let Some((id, around)) = stack.pop() {
        let b = &tree.boxes[id];
        let own = tree.place_in(id, &around);
        if b.node == Some(node)
            && !matches!(b.kind, BoxKind::Inline | BoxKind::Text(_))
            && b.w > 0.0
            && b.h > 0.0
        {
            out.push((own.clone(), b.border_rect()));
        }
        let inner = tree.contents(id, &own);
        for line in &b.lines {
            for it in &line.items {
                match it {
                    LineItem::Span { id: sid, x0, x1, top, bottom, .. }
                        if tree.boxes[*sid].node == Some(node) =>
                    {
                        let (dx, dy) = tree.inline_offset(*sid);
                        out.push((inner.clone(), Rect::new(x0 + dx, top + dy, x1 - x0, bottom - top)));
                    }
                    LineItem::Text { x, width, baseline, ascent, descent, node: Some(n), owner, .. }
                        if within(*n) =>
                    {
                        let (dx, dy) = tree.inline_offset(*owner);
                        text.push((
                            inner.clone(),
                            Rect::new(x + dx, baseline - ascent + dy, *width, ascent + descent),
                        ));
                    }
                    LineItem::Atomic { id: aid } => {
                        let a = &tree.boxes[*aid];
                        if a.node.is_some_and(|n| n != node && within(n)) {
                            text.push((tree.step(*aid, &inner), a.border_rect()));
                        }
                    }
                    _ => {}
                }
            }
        }
        for &c in b.children.iter().rev() {
            stack.push((c, inner.clone()));
        }
    }
    if out.is_empty() {
        out = text;
    }
    out.retain(|(_, r)| r.w > 0.0 && r.h > 0.0);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NoImages;
    impl Resources for NoImages {
        fn image(&self, _: &str) -> ImageState {
            ImageState::Loading
        }
        fn resolve(&self, url: &str) -> String {
            url.to_string()
        }
    }

    /// The document of `html`, laid out in a viewport of 800×600.
    pub(crate) fn laid_out(html: &str) -> (bb_dom::Document, LayoutTree) {
        let doc = bb_html::parse_document(html);
        let mut sheets = bb_style::ua_sheets(false);
        sheets.extend(doc.elements_by_tag("style").into_iter().map(|n| bb_style::Sheet {
            origin: bb_style::Origin::Author,
            stylesheet: std::rc::Rc::new(bb_css::Stylesheet::parse(&doc.text_content(n))),
            media: Default::default(),
            scope: None,
            imports: Vec::new(),
        }));
        let env = bb_style::StyleEnv { viewport: (800.0, 600.0), ..Default::default() };
        let media =
            bb_css::MediaContext { width: 800.0, height: 600.0, dark: false, print: false, dppx: 1.0 };
        let styles = bb_style::Stylist::new(&sheets, media).compute(&doc, &env);
        let mut tree = build_tree(&doc, &styles, &NoImages, (800.0, 600.0));
        layout(&mut tree);
        (doc, tree)
    }

    /// Lay out `html` in an 800x600 viewport and run `f` with the boxes of its elements.
    fn boxes(html: &str, f: impl Fn(&dyn Fn(&str) -> Option<ElementBox>, &LayoutTree)) {
        let (doc, tree) = laid_out(html);
        f(&|id| element_box(&tree, &doc, doc.get_element_by_id(id)?), &tree);
    }

    fn rect(b: Option<ElementBox>) -> [f32; 4] {
        let r = b.expect("a box").border;
        [r.x, r.y, r.w, r.h]
    }

    #[test]
    fn floats_are_not_above_earlier_ones() {
        let html = "<!doctype html><style>body{margin:0} div{float:left;width:100px;height:50px}</style>\
             <div></div><div id=a style='clear:left'></div><div id=b></div><div id=c style='float:right'></div>";
        boxes(html, |b, _| {
            assert_eq!(rect(b("a")), [0.0, 50.0, 100.0, 50.0]);
            assert_eq!(rect(b("b")), [100.0, 50.0, 100.0, 50.0]);
            assert_eq!(rect(b("c")), [700.0, 50.0, 100.0, 50.0]);
        });
    }

    #[test]
    fn blocks_in_inline_boxes_have_no_empty_lines_around_them() {
        let html = "<!doctype html><style>body{margin:0;font:16px/20px serif} b{display:block;height:30px}\
             </style><div id=a><a>\n<b id=b></b>\n</a></div><div id=c><a>x<b></b></a></div>";
        boxes(html, |b, _| {
            assert_eq!((rect(b("a"))[3], rect(b("b"))[1]), (30.0, 0.0));
            assert_eq!(rect(b("c"))[3], 50.0);
        });
    }

    #[test]
    fn inline_blocks_know_how_high_what_they_are_in_is() {
        let html =
            "<!doctype html><style>i{display:inline-block;width:10px}</style><div style='height:100px'>\
             <i id=a style='height:50%'></i></div><div><i id=b style='height:50%'>x</i></div>\
             <div style='height:80px'><i id=c style='height:25%'></i><p></p></div>";
        boxes(html, |b, _| {
            assert_eq!((rect(b("a"))[3], rect(b("c"))[3]), (50.0, 20.0));
            assert!(rect(b("b"))[3] > 10.0);
        });
    }

    #[test]
    fn spaces_at_the_end_of_a_line_do_not_overflow() {
        let html = "<!doctype html><style>body{margin:0}</style><div id=a style='width:100px;overflow:auto'>\
             <i style='display:inline-block;width:100px;height:10px'></i> <i></i></div>";
        boxes(html, |b, _| assert_eq!(b("a").unwrap().scroll.0, 100.0));
    }

    #[test]
    fn items_of_a_column_have_their_least_width() {
        let html = "<!doctype html><style>#f{display:flex;flex-direction:column;width:200px} #f div{height:10px}\
             </style><div id=f><div id=a style='min-width:300px'></div><div id=b style='max-width:50px'></div>\
             <div id=c style='min-width:20px;align-self:start'></div></div>";
        boxes(html, |b, _| assert_eq!(["a", "b", "c"].map(|i| rect(b(i))[2]), [300.0, 50.0, 20.0]));
    }

    #[test]
    fn auto_margins_centre_a_fit_content_box() {
        let html = "<!doctype html><style>div{position:fixed;inset:0;margin:auto;width:fit-content;height:fit-content}\
             b{display:block;width:200px;height:100px}</style><div id=d><b></b></div>";
        boxes(html, |b, _| assert_eq!(rect(b("d")), [300.0, 250.0, 200.0, 100.0]));
        // Without the keywords it fills its containing block.
        boxes(&html.replace("fit-content", "auto"), |b, _| {
            assert_eq!(rect(b("d")), [0.0, 0.0, 800.0, 600.0]);
        });
        // One that is taller than the viewport starts at its top.
        boxes(&html.replace("100px", "900px"), |b, _| {
            assert_eq!(rect(b("d")), [300.0, 0.0, 200.0, 900.0]);
        });
    }

    #[test]
    fn hits_follow_the_painting_order() {
        let html = "<!doctype html><style>body{margin:0} #p{position:relative;z-index:0;width:300px;height:300px} \
             #b{width:100px;height:50px} #over{position:absolute;top:100px;left:0;width:300px;height:100px;z-index:2} \
             #next{position:absolute;top:150px;left:0;width:300px;height:100px} \
             #clip{overflow:hidden;height:20px} #tall{height:200px}</style>\
             <div id=p><div id=b></div><div id=over><div id=in style='height:80px'></div></div></div>\
             <div id=next></div><div id=clip><div id=tall></div></div>";
        let doc = bb_html::parse_document(html);
        boxes(html, |_, tree| {
            let at = |x, y| {
                let n = element_at(tree, &doc, x, y)?;
                doc.attr(n, "id").map(str::to_string)
            };
            // What is in a positioned box is above the box itself.
            assert_eq!(at(10.0, 10.0).as_deref(), Some("b"));
            assert_eq!(at(200.0, 10.0).as_deref(), Some("p"));
            // z-index orders stacking contexts with all that is in them.
            assert_eq!(at(10.0, 110.0).as_deref(), Some("in"));
            assert_eq!(at(10.0, 160.0).as_deref(), Some("next"));
            // What is clipped isn't there.
            assert_eq!(at(10.0, 310.0).as_deref(), Some("tall"));
            assert_ne!(at(10.0, 340.0).as_deref(), Some("tall"));
        });
    }

    fn hits(html: &str, expected: &[(f32, f32, &str)]) {
        let (doc, tree) = laid_out(html);
        for &(x, y, id) in expected {
            let n = element_at(&tree, &doc, x, y).and_then(|n| doc.attr(n, "id").map(str::to_string));
            assert_eq!(n.as_deref().unwrap_or(""), id, "at ({x}, {y})");
        }
    }

    #[test]
    fn transformed_boxes_are_where_they_are_seen() {
        let html = "<!doctype html><style>body{margin:0} div{position:absolute}</style>\
             <div id=a style='left:100px;top:100px;width:100px;height:40px;transform:rotate(90deg);\
             border:solid;border-width:0 0 0 10px'><div id=b style='left:20px;top:0;width:30px;height:10px'>\
             </div></div><div id=c style='left:300px;top:0;width:50px;height:50px;\
             transform-origin:0 0;scale:2;transform:translate(10px,50%)'></div>\
             <div id=flat style='left:500px;top:0;width:50px;height:50px;transform:rotateX(90deg)'></div>";
        // #a is 110 wide around (155, 120).
        hits(html, &[(155.0, 70.0, "a"), (105.0, 120.0, ""), (170.0, 105.0, "b"), (140.0, 105.0, "a")]);
        hits(html, &[(310.0, 60.0, ""), (325.0, 60.0, "c"), (419.0, 149.0, "c"), (525.0, 25.0, "")]);
        boxes(html, |b, _| {
            let near = |id: &str, r: [f32; 4]| {
                let is = rect(b(id));
                assert!(is.iter().zip(r).all(|(a, b)| (a - b).abs() < 0.01), "{id}: {is:?}");
            };
            near("a", [135.0, 65.0, 40.0, 110.0]);
            near("b", [165.0, 95.0, 10.0, 30.0]);
            near("c", [320.0, 50.0, 100.0, 100.0]);
            near("flat", [500.0, 25.0, 50.0, 0.0]);
            let a = b("a").unwrap();
            assert_eq!([a.plain.x, a.plain.y, a.plain.w, a.plain.h], [100.0, 100.0, 110.0, 40.0]);
            // The padding box begins under the border, which is at the top now.
            let p = a.to_padding.unwrap().map(175.0, 75.0).unwrap();
            assert!(p.x.abs() < 0.01 && p.y.abs() < 0.01, "{p:?}");
            assert!(b("flat").unwrap().to_padding.is_none());
        });
    }

    #[test]
    fn what_is_transformed_scrolls_and_clips_in_its_own_space() {
        let (doc, mut tree) = laid_out(
            "<!doctype html><style>body{margin:0}</style>\
             <div id=s style='width:100px;height:50px;overflow:hidden;transform:scale(2);transform-origin:0 0'>\
             <div id=x style='height:40px'></div><div id=y style='height:100px'></div></div>",
        );
        let get = |id: &str| doc.get_element_by_id(id).unwrap();
        let at = |t: &LayoutTree, x, y| element_at(t, &doc, x, y);
        assert_eq!(at(&tree, 150.0, 79.0), Some(get("x")));
        assert_eq!(at(&tree, 150.0, 99.0), Some(get("y")));
        assert_ne!(at(&tree, 150.0, 101.0), Some(get("y")));
        let s = tree.node_box[&get("s")];
        tree.boxes[s].scroll.1 = 30.0;
        assert_eq!(at(&tree, 150.0, 19.0), Some(get("x")));
        assert_eq!(at(&tree, 150.0, 21.0), Some(get("y")));
        assert_eq!(element_box(&tree, &doc, get("y")).unwrap().border.y, 20.0);
    }

    #[test]
    fn hits_go_to_what_is_nearest_in_a_3d_rendering_context() {
        let html = "<!doctype html><style>body{margin:0} div div{position:absolute;width:60px;height:60px} \
             #p,#q{position:absolute;top:0;width:100px;height:100px;transform-style:preserve-3d} #q{left:200px} \
             .n{left:0;top:0;transform:translateZ(10px)} .f{left:30px;top:30px;transform:translateZ(-10px)}\
             </style><div id=p><div id=a class=n></div><div id=b class=f></div></div>\
             <div id=q style='transform:rotateY(180deg)'><div id=c class=n></div>\
             <div id=d class=f></div><div id=e class=n style='backface-visibility:hidden;left:40px;top:0'></div></div>";
        // The parent itself is between the two.
        hits(html, &[(50.0, 50.0, "a"), (80.0, 80.0, "p")]);
        // From behind it is the other way around: #c is seen from 240 to 300, and #e isn't.
        hits(html, &[(250.0, 50.0, "d"), (215.0, 80.0, "d"), (290.0, 10.0, "q"), (210.0, 10.0, "q")]);
    }

    #[test]
    fn empty_anchors_and_inline_elements_have_a_place() {
        let html = "<!doctype html><style>body{margin:0} div{height:700px}</style><div></div>\
             <a id=empty name=here></a><p style='margin:0'>one <i id=i>two</i></p>";
        boxes(html, |b, tree| {
            let e = rect(b("empty"));
            assert!(e[1] >= 700.0 && e[1] < 720.0 && e[2] == 0.0, "{e:?}");
            let i = rect(b("i"));
            assert!(i[0] > 0.0 && i[1] >= 700.0 && i[2] > 0.0 && i[3] > 0.0, "{i:?}");
            assert!(document_size(tree).1 > 700.0);
        });
    }

    #[test]
    fn positioned_boxes_are_where_their_containing_blocks_say() {
        let html = "<!doctype html><style>body{margin:0} div{width:10px;height:10px}\
             #r{position:relative;left:50px;top:20px;width:200px;height:100px}\
             #a{position:absolute;left:5px;top:5px} #s{position:absolute}\
             #b{position:absolute;left:50%;top:50%;width:100px;height:60px;transform:translate(-50%,-50%)}\
             </style><div id=r><div id=a></div><div id=s></div></div><div id=b></div>";
        boxes(html, |b, _| {
            assert_eq!(rect(b("a")), [55.0, 25.0, 10.0, 10.0]);
            assert_eq!(rect(b("s")), [50.0, 20.0, 10.0, 10.0]);
            assert_eq!(rect(b("b")), [350.0, 270.0, 100.0, 60.0]);
        });
    }

    /// CSS Positioned Layout §2.1: the viewport contains fixed boxes, so they stay where they are
    /// in it when the document scrolls, and don't make that longer; a transformed ancestor is
    /// their containing block instead (CSS Transforms §3).
    #[test]
    fn fixed_boxes_do_not_scroll() {
        let html = "<!doctype html><style>body{margin:0} div{width:10px;height:10px} .f{position:fixed}\
             #long{height:2000px} #low{top:5000px} #r{position:relative;left:30px;top:20px}\
             #t{position:absolute;top:100px;transform:translateX(7px)}</style>\
             <div id=top class=f style='top:0;left:0;width:300px'><div id=in></div></div>\
             <div id=r><div id=s class=f></div></div><div id=t><div id=c class=f style='top:3px;left:0'></div></div>\
             <div id=long></div><div id=low class=f></div>";
        boxes(html, |b, tree| {
            assert_eq!(rect(b("in")), [0.0, 0.0, 10.0, 10.0]);
            assert_eq!(rect(b("s")), [30.0, 20.0, 10.0, 10.0]);
            assert_eq!(rect(b("c")), [7.0, 103.0, 10.0, 10.0]);
            assert_eq!(document_size(tree).1, 2010.0);
        });
        let (doc, mut tree) = laid_out(html);
        tree.scroll = (0.0, 500.0);
        let at = |id| rect(element_box(&tree, &doc, doc.get_element_by_id(id).unwrap()));
        assert_eq!(at("in"), [0.0, 500.0, 10.0, 10.0]);
        assert_eq!(at("s"), [30.0, 520.0, 10.0, 10.0]);
        assert_eq!(at("c"), [7.0, 103.0, 10.0, 10.0]);
        assert_eq!(at("long"), [0.0, 10.0, 10.0, 2000.0]);
        let hit = |x, y| element_at(&tree, &doc, x, y).and_then(|n| doc.attr(n, "id"));
        assert_eq!(hit(5.0, 505.0), Some("in"));
        assert_eq!(hit(5.0, 515.0), Some("long"));
        assert_ne!(hit(200.0, 5.0), Some("top"));
    }

    /// CSS Overflow 3 §3: a box clips what it is the containing block of, however far in, and not
    /// all that is in it. CSS 2 Appendix E: floats aren't stacking contexts. The body's `overflow`
    /// is the viewport's.
    #[test]
    fn containing_blocks_clip() {
        let html = "<!doctype html><style>body{margin:0;overflow:hidden;height:300px} div{width:50px;height:50px}\
             .c{overflow:hidden} .r{position:relative} .f{float:left} .a{position:absolute;left:0;height:80px}\
             #a{background:rgb(1,0,0)} #b{background:rgb(2,0,0)} #c{background:rgb(3,0,0)}\
             #fixed{position:fixed;left:200px;top:0;background:rgb(4,0,0)} #end{margin-top:400px}</style>\
             <div class='c r'><div id=a class=a></div></div>\
             <div class=r><div class=c><div class=f><div id=b class=a></div></div></div></div>\
             <div class=r><div id=c class=a></div></div>\
             <div class=c><div class=f><div id=fixed></div></div></div><div id=end></div>";
        let (doc, tree) = laid_out(html);
        let hit = |x, y| element_at(&tree, &doc, x, y).and_then(|n| doc.attr(n, "id"));
        // It is cut off at its positioned parent's edge,
        assert_eq!(hit(10.0, 45.0), Some("a"));
        // but not at that of a box between it and its containing block.
        assert_eq!(hit(10.0, 55.0), Some("b"));
        // The next one is above it, float or not.
        assert_eq!(hit(10.0, 110.0), Some("c"));
        assert_eq!(hit(210.0, 10.0), Some("fixed"));
        assert_eq!(hit(10.0, 620.0), Some("end"));
        // Painting agrees: what clips each box.
        use bb_paint::Item;
        let (mut clips, mut seen) = (Vec::new(), Vec::new());
        for item in &paint::build_display_list(&tree).items {
            match item {
                Item::PushClip { rect, .. } => clips.push(rect.y),
                Item::PopClip => drop(clips.pop()),
                Item::RoundedRect { paint: bb_paint::Paint::Solid(c), .. } if (1..5).contains(&c.r) => {
                    seen.push((c.r, clips.clone()));
                }
                _ => {}
            }
        }
        assert_eq!(seen, [(1, vec![0.0]), (2, vec![]), (3, vec![]), (4, vec![])]);
        assert!(clips.is_empty());
    }

    /// CSS Overflow 3 §2, §3: a scroll container moves what is in it, but neither what is
    /// positioned outside of it nor what is fixed, and its padding is after its contents.
    #[test]
    fn scroll_containers_move_their_contents() {
        let html = "<!doctype html><style>body{margin:0} div{width:50px;height:50px}\
             #s{overflow:auto;width:100px;height:100px;padding:10px} #long{height:300px;width:200px}\
             #r{position:relative} .a{position:absolute;top:0;left:150px} .f{position:fixed;left:300px;top:0}\
             #m{overflow:hidden;height:30px;width:40px}</style>\
             <div id=s><div id=r><div id=in class=a></div></div><div id=out class=a></div><div id=f class=f></div>\
             <div id=long>text</div></div>\
             <div id=m><div id=deep></div></div>";
        let (mut doc, mut tree) = laid_out(html);
        let id = |doc: &bb_dom::Document, id: &str| doc.get_element_by_id(id).unwrap();
        let s = id(&doc, "s");
        let b = element_box(&tree, &doc, s).unwrap();
        // 10 of padding, 50 and 300 of contents, 10 of padding; the positioned box in #r is the
        // furthest to the right, and #out isn't in it.
        assert_eq!((b.client[2], b.client[3], b.scroll), (120.0, 120.0, (220.0, 370.0)));
        let range = b.range.unwrap();
        assert_eq!((range.min, range.max), ((0.0, 0.0), (100.0, 250.0)));
        assert_eq!(tree.user_scrolls(tree.node_box[&s]), (true, true));
        assert_eq!(tree.user_scrolls(tree.node_box[&id(&doc, "m")]), (false, false));
        assert!(!tree.sync_scroll(&doc));
        doc.set_element_scroll(s, (30.0, 100.0));
        assert!(tree.sync_scroll(&doc) && !tree.sync_scroll(&doc));
        let at = |n: &str| rect(element_box(&tree, &doc, id(&doc, n)));
        assert_eq!(at("s"), [0.0, 0.0, 120.0, 120.0]);
        assert_eq!(at("long"), [-20.0, -40.0, 200.0, 300.0]);
        assert_eq!(at("in"), [130.0, -90.0, 50.0, 50.0]);
        assert_eq!(at("out"), [150.0, 0.0, 50.0, 50.0]);
        assert_eq!(at("f"), [300.0, 0.0, 50.0, 50.0]);
        let hit = |x, y| element_at(&tree, &doc, x, y).and_then(|n| doc.attr(n, "id"));
        assert_eq!(hit(5.0, 5.0), Some("long"));
        assert_eq!(hit(5.0, 115.0), Some("long"));
        assert_ne!(hit(125.0, 5.0), Some("long"));
        assert_eq!(hit(160.0, 5.0), Some("out"));
        assert_eq!(scroll_containers(&tree, id(&doc, "r")), [s]);
        assert_eq!(scroll_containers(&tree, id(&doc, "in")), [s]);
        assert!(scroll_containers(&tree, id(&doc, "out")).is_empty());
        // It goes no further than its end, also when that comes closer.
        doc.set_element_scroll(s, (0.0, 9999.0));
        tree.sync_scroll(&doc);
        assert_eq!(rect(element_box(&tree, &doc, id(&doc, "long")))[1], -190.0);
        // The body's own is the window's to scroll; so nothing else here makes the page longer.
        assert_eq!(document_size(&tree), (800.0, 600.0));
    }

    #[test]
    fn right_to_left_boxes_scroll_to_the_left() {
        let html =
            "<!doctype html><div id=s style='direction:rtl;overflow-x:scroll;width:100px;height:50px'>\
             <div style='width:250px;height:10px'></div></div>";
        let (doc, tree) = laid_out(html);
        let s = doc.get_element_by_id("s").unwrap();
        let b = element_box(&tree, &doc, s).unwrap();
        assert_eq!(b.scroll, (250.0, 50.0));
        assert_eq!(b.range.map(|r| (r.min.0, r.max.0)), Some((-150.0, 0.0)));
    }

    /// A chat pane as many sites have it: the last message is at the bottom, and what is above
    /// it is before the beginning.
    #[test]
    fn reversed_columns_scroll_to_the_top() {
        let html = "<!doctype html><style>#s{display:flex;flex-direction:column-reverse;overflow:auto;\
             width:100px;height:100px} p{margin:0;height:80px;flex:none}</style>\
             <div id=s><p id=last></p><p></p><p id=first></p></div>";
        let (mut doc, mut tree) = laid_out(html);
        let id = |doc: &bb_dom::Document, id: &str| doc.get_element_by_id(id).unwrap();
        let s = id(&doc, "s");
        let b = element_box(&tree, &doc, s).unwrap();
        assert_eq!(b.scroll, (100.0, 240.0));
        assert_eq!(b.range.map(|r| (r.min.1, r.max.1)), Some((-140.0, 0.0)));
        let top = |tree: &LayoutTree, doc: &bb_dom::Document, n: &str| {
            rect(element_box(tree, doc, id(doc, n)))[1] - rect(element_box(tree, doc, s))[1]
        };
        assert_eq!((top(&tree, &doc, "first"), top(&tree, &doc, "last")), (-140.0, 20.0));
        doc.set_element_scroll(s, (0.0, -500.0));
        tree.sync_scroll(&doc);
        assert_eq!((top(&tree, &doc, "first"), top(&tree, &doc, "last")), (0.0, 160.0));
    }

    /// CSS Flexbox 1 §5.1, §5.2: reversed axes, and those of right-to-left containers, begin at
    /// the other end.
    #[test]
    fn flex_axes_begin_where_their_directions_say() {
        let at = |css: &str| {
            let html = format!(
                "<!doctype html><style>body{{margin:0}} #f{{display:flex;width:100px;height:60px;{css}}} \
                 #a{{width:30px;height:20px;margin-left:5px}} #b{{width:40px;height:10px}}</style>\
                 <div id=f><div id=a></div><div id=b></div></div>"
            );
            let (doc, tree) = laid_out(&html);
            ["a", "b"].map(|n| {
                let [x, y, ..] = rect(element_box(&tree, &doc, doc.get_element_by_id(n).unwrap()));
                (x, y)
            })
        };
        assert_eq!(at(""), [(5.0, 0.0), (35.0, 0.0)]);
        assert_eq!(at("flex-direction:row-reverse"), [(70.0, 0.0), (25.0, 0.0)]);
        assert_eq!(at("direction:rtl"), [(70.0, 0.0), (25.0, 0.0)]);
        assert_eq!(at("direction:rtl;flex-direction:row-reverse"), [(5.0, 0.0), (35.0, 0.0)]);
        assert_eq!(at("flex-direction:row-reverse;justify-content:flex-end"), [(45.0, 0.0), (0.0, 0.0)]);
        assert_eq!(at("flex-direction:column-reverse"), [(5.0, 40.0), (0.0, 30.0)]);
        assert_eq!(at("flex-direction:column-reverse;height:auto"), [(5.0, 10.0), (0.0, 0.0)]);
        assert_eq!(at("flex-wrap:wrap-reverse"), [(5.0, 40.0), (35.0, 50.0)]);
    }

    /// Where the elements `a`, `b`, … in a grid 300px wide with that style are.
    fn in_grid(css: &str, inside: &str, names: &[&str]) -> Vec<[f32; 4]> {
        let (doc, tree) = laid_out(&format!(
            "<!doctype html><style>body{{margin:0}} #g{{display:grid;width:300px;{css}}} \
             i{{display:block;width:20px;height:10px}}</style><div id=g>{inside}</div>"
        ));
        names.iter().map(|n| rect(element_box(&tree, &doc, doc.get_element_by_id(n).unwrap()))).collect()
    }

    /// CSS Grid Layout 2 §12: how big tracks are.
    #[test]
    fn grid_tracks_are_sized() {
        let three = |css: &str| {
            let inside = "<div id=a><i></i></div><div id=b><i style='width:60px'></i></div><div id=c></div>";
            in_grid(css, inside, &["a", "b", "c"]).iter().map(|r| (r[0], r[2])).collect::<Vec<_>>()
        };
        let columns = |v: &str| three(&format!("grid-template-columns:{v}"));
        assert_eq!(columns("60px 1fr 2fr"), [(0.0, 60.0), (60.0, 80.0), (140.0, 160.0)]);
        // A flexible track isn't narrower than what is in it.
        assert_eq!(columns("250px 1fr 1fr"), [(0.0, 250.0), (250.0, 60.0), (310.0, 0.0)]);
        // `auto` tracks share what is left.
        assert_eq!(columns("auto auto 100px"), [(0.0, 80.0), (80.0, 120.0), (200.0, 100.0)]);
        assert_eq!(
            columns("max-content fit-content(30px) minmax(10px, 40px)")[1..],
            [(20.0, 60.0), (80.0, 40.0)]
        );
        assert_eq!(
            three("grid-template-columns:repeat(auto-fill,minmax(90px,1fr))"),
            [(0.0, 100.0), (100.0, 100.0), (200.0, 100.0)]
        );
        assert_eq!(
            three("grid-template-columns:repeat(3,40px);column-gap:10px;justify-content:center"),
            [(80.0, 40.0), (130.0, 40.0), (180.0, 40.0)]
        );
        assert_eq!(
            three("grid-template-columns:repeat(3,40px);justify-content:space-between;direction:rtl"),
            [(260.0, 40.0), (130.0, 40.0), (0.0, 40.0)]
        );
    }

    /// §8, §9, §10: where items are, those in named areas and out of flow too.
    #[test]
    fn grid_items_are_placed_and_aligned() {
        let css = "grid-template:'h h' 30px 'n m' 50px / 100px 200px;position:relative;";
        let inside = "<div id=a style='grid-area:m'></div><div id=b style='grid-area:h'></div>\
             <i id=c style='grid-area:n;place-self:end center'></i>\
             <i id=d style='grid-area:m;position:absolute;right:5px;bottom:0'></i>\
             <i id=e style='grid-area:m;position:absolute;align-self:center'></i>";
        assert_eq!(
            in_grid(css, inside, &["a", "b", "c", "d", "e"]),
            [
                [100.0, 30.0, 200.0, 50.0],
                [0.0, 0.0, 300.0, 30.0],
                [40.0, 70.0, 20.0, 10.0],
                [275.0, 70.0, 20.0, 10.0],
                [100.0, 50.0, 20.0, 10.0],
            ]
        );
        let css = "grid-template-columns:100px 100px;align-items:baseline;line-height:0;";
        let tall = |n: &str, h: u32| format!("<div id={n}><img width=5 height={h}></div>");
        let at = in_grid(css, &(tall("a", 10) + &tall("b", 40)), &["a", "b"]);
        assert_eq!((at[0][1], at[1][1]), (30.0, 0.0));
    }

    /// Whatever the style, a grid is laid out in the end, with sizes that are numbers.
    #[test]
    fn any_grid_can_be_laid_out() {
        const TRACKS: [&str; 14] = [
            "none",
            "auto",
            "1fr 0.2fr",
            "repeat(auto-fill,1px)",
            "repeat(auto-fit,minmax(7%,1fr))",
            "0 0",
            "minmax(max-content,3px) auto 5fr",
            "repeat(9999,1px)",
            "[a] 1e30px [b]",
            "fit-content(10%) 40%",
            "repeat(auto-fill,[x] 0px)",
            "min-content 1e38fr 1e-30fr",
            "calc(50% - 100px) 1fr",
            "[a a] 9px [a]",
        ];
        const LINES: [&str; 12] = [
            "auto",
            "1",
            "-1",
            "span 3",
            "99999999",
            "-99999999",
            "span 99999999",
            "a",
            "a 3",
            "span b",
            "2 / 2",
            "span a / -3",
        ];
        const REST: [&str; 14] = [
            "",
            "gap:7px 200%",
            "place-content:space-evenly",
            "place-items:last baseline center",
            "grid-auto-flow:column dense",
            "direction:rtl",
            "height:50px;min-height:90%",
            "width:min-content",
            "display:inline-grid;max-width:10%",
            "grid-template-areas:'a b' 'a .'",
            "grid-auto-rows:1fr 2%",
            "position:absolute;inset:0",
            "align-items:baseline;width:0",
            "place-items:safe end",
        ];
        let mut seed = 0x2545_f491u64;
        let mut pick = |of: &[&'static str]| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            of[(seed >> 33) as usize % of.len()]
        };
        for _ in 0..400 {
            let mut html = String::from("<!doctype html>");
            for _ in 0..2 {
                html +=
                    &format!(
                    "<div id=a style=\"display:grid;grid-template-columns:{};grid-template-rows:{};{};{}\">",
                    pick(&TRACKS), pick(&TRACKS), pick(&REST), pick(&REST)
                );
                for _ in 0..3 {
                    let (row, column) = (pick(&LINES), pick(&LINES));
                    html +=
                        &format!("<p style=\"grid-row:{row};grid-column:{column};{}\">a b</p>", pick(&REST));
                }
            }
            let (_, tree) = laid_out(&html);
            assert!(tree.boxes.iter().all(|b| (b.x + b.y + b.w + b.h).is_finite()), "{html}");
        }
    }

    /// Containers in containers don't take twice as long for each.
    #[test]
    fn deep_containers_are_laid_out_once() {
        for css in ["display:grid", "display:flex;flex-direction:column", "display:grid;align-items:center"] {
            let html = format!(
                "<!doctype html>{}x{}",
                format!("<div style='{css}'>").repeat(40),
                "</div>".repeat(40)
            );
            let start = std::time::Instant::now();
            laid_out(&html);
            assert!(start.elapsed().as_secs() < 20, "{css}");
        }
    }
}
