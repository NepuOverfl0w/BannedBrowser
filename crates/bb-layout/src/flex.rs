//! Flexbox (CSS Flexible Box Layout 1, §9 algorithm, simplified):
//! direction, wrap, order, grow/shrink/basis, justify-content, align-items/self,
//! gaps. TODO(css-flexbox-1 §9.4): baseline alignment, align-content for multi-line.

use crate::block::{lpa, percent_high, Bfc, Layout};
use crate::tree::{BoxId, BoxKind};
use bb_style::{Align, FlexDirection, FlexWrap, Position};

/// What the layout of an item depends on: its width, padding and border, the height of the container if
/// that matters, and the height that it was given; and whether it is as if it had none of its own.
pub type Key = ([Option<u32>; 5], bool);

#[cfg(test)]
thread_local! {
    /// Nothing is remembered, to see that it would come to the same.
    pub static FORGETS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether what layout remembers of flex items and the like counts: always, but for tests.
pub fn remembers() -> bool {
    #[cfg(test)]
    return !FORGETS.get();
    #[cfg(not(test))]
    true
}

/// How an item has been laid out, and what came of it.
#[derive(Debug, Clone, Copy)]
pub struct Laid {
    key: Key,
    h: f32,
    inner_h: Option<f32>,
}

fn key(l: &Layout, k: BoxId, w: f32, ch: Option<f32>) -> Key {
    let b = &l.tree.boxes[k];
    let (x, y) = l.extra(k);
    let sizes = [Some(w), Some(x), Some(y), ch.filter(|_| b.anonymous || percent_high(&b.style)), b.given_h];
    (sizes.map(|v| v.map(f32::to_bits)), l.unsized_box == Some(k))
}

/// Lay out item `k`, `w` wide, in a container that is `ch` high, somewhere, if that isn't how it is
/// already. (Items are laid out more than once here and there, which would be very often in nested
/// containers.)
fn lay(l: &mut Layout, k: BoxId, w: f32, ch: Option<f32>) {
    let key = key(l, k, w, ch);
    // (What a replaced one comes to depends on more, but takes no time.)
    let replaced = matches!(l.tree.boxes[k].kind, BoxKind::Replaced(_));
    if let Some(was) = l.flexed.get(&k).copied().filter(|was| was.key == key && !replaced && remembers()) {
        l.stretch_height(k, was.h, false);
        l.tree.boxes[k].inner_h = was.inner_h;
        return;
    }
    let b = &mut l.tree.boxes[k];
    (b.x, b.y, b.w) = (0.0, 0.0, w);
    l.layout_contents(k, ch, &mut Bfc::default(), false);
    let b = &l.tree.boxes[k];
    let (laid, contents) = (Laid { key, h: b.h, inner_h: b.inner_h }, b.natural_h);
    l.flexed.insert(k, laid);
    if !replaced {
        l.contents.insert((k, key), contents);
    }
}

/// How high the contents of item `k` are if it is laid out like that; `alone` if its own height doesn't
/// count.
fn content_height(l: &mut Layout, k: BoxId, w: f32, ch: Option<f32>, alone: bool) -> f32 {
    let was = l.unsized_box;
    if alone {
        l.unsized_box = Some(k);
    }
    let key = (k, key(l, k, w, ch));
    let h = match l.contents.get(&key).filter(|_| remembers()) {
        Some(h) => *h,
        None => {
            lay(l, k, w, ch);
            l.tree.boxes[k].natural_h
        }
    };
    l.unsized_box = was;
    h
}

struct ItemInfo {
    id: BoxId,
    /// How wide it has been laid out already, and how high it would be then.
    measured: Option<(f32, f32)>,
    base: f32,
    hypo: f32,
    /// Its automatic minimum size (§4.5).
    min_main: f32,
    /// Its cross size is that of its line.
    stretches: bool,
    margin_main: f32,
    margin_cross: (f32, f32),
    grow: f32,
    shrink: f32,
    main: f32,
}

/// Lay out flex container `id` content box (cx, cy, cw). Returns content height.
pub fn layout_flex(l: &mut Layout, id: BoxId, cx: f32, cy: f32, cw: f32, ch: Option<f32>) -> f32 {
    let style = l.tree.boxes[id].style.clone();
    let row = matches!(style.flex_direction, FlexDirection::Row | FlexDirection::RowReverse);
    let reverse = matches!(style.flex_direction, FlexDirection::RowReverse | FlexDirection::ColumnReverse);
    let wrap = style.flex_wrap != FlexWrap::NoWrap;
    let column_gap = style.column_gap.resolve(cw).unwrap_or(0.0);
    let row_gap = style.row_gap.resolve(ch.unwrap_or(0.0)).unwrap_or(0.0);
    let (main_gap, cross_gap) = if row { (column_gap, row_gap) } else { (row_gap, column_gap) };
    let mut kids: Vec<BoxId> = l.tree.boxes[id].children.clone();
    kids.retain(|&k| {
        let b = &l.tree.boxes[k];
        if matches!(b.style.position, Position::Absolute | Position::Fixed) {
            l.tree.boxes[k].static_pos = (cx, cy);
            l.abs_queue.push(k);
            false
        } else {
            !matches!(&b.kind, BoxKind::Text(t) if t.trim().is_empty())
        }
    });
    kids.sort_by_key(|&k| l.tree.boxes[k].style.order);
    let main_size = if row { cw } else { ch.unwrap_or(f32::INFINITY) };

    // Determine hypothetical main sizes.
    let mut items: Vec<ItemInfo> = Vec::new();
    for &k in &kids {
        l.resolve_box_model(k, cw);
        let s = l.tree.boxes[k].style.clone();
        let [mt, mr, mb, ml] = l.tree.boxes[k].margin;
        let stretches = effective_align(l, id, k) == Cross::Stretch
            && if row {
                s.height.is_auto()
                    && s.fit_height.is_none()
                    && !s.margin[0].is_auto()
                    && !s.margin[2].is_auto()
            } else {
                s.width.is_auto() && s.fit_width.is_none() && !s.margin[1].is_auto() && !s.margin[3].is_auto()
            };
        // (§9.8: in the only line of a container whose size is definite, that is definite too.)
        let across = ch.filter(|_| row && !wrap && stretches);
        l.tree.boxes[k].given_h = across.map(|h| l.clamp_height(k, (h - mt - mb).max(0.0), ch));
        let mut measured = None;
        let (base, hypo, min_main);
        if row {
            let least = automatic_width(l, k, (cw, ch));
            base = match lpa(&s.flex_basis, cw) {
                Some(b) if s.box_sizing == bb_style::BoxSizing::ContentBox => b + l.horiz_extra(k),
                Some(b) => b.max(l.horiz_extra(k)),
                None => match l.specified_border_width(k, cw).filter(|_| !s.basis_is_content) {
                    Some(w) => w,
                    None if matches!(l.tree.boxes[k].kind, BoxKind::Replaced(_)) && s.width.is_auto() => {
                        crate::intrinsic::replaced_size(l, k, None, (cw, ch)).0
                    }
                    None => match l.ratio_width(k, ch) {
                        Some(w) => w,
                        None if s.basis_is_content => {
                            l.preferred_widths(k);
                            let b = &l.tree.boxes[k];
                            b.fitting.1 + l.horiz_extra(k) - b.fitting_extra
                        }
                        None => l.preferred_widths(k).1,
                    },
                },
            };
            min_main = least.map_or(0.0, |w| l.clamp_width(k, w, cw));
            hypo = l.clamp_width(k, base, cw).max(min_main);
        } else {
            // How high it is takes layout.
            let w = item_width(l, k, stretches, cw, ch);
            let specified = l.specified_border_height(k, ch);
            let basis =
                lpa(&s.flex_basis, ch.unwrap_or(0.0)).filter(|_| ch.is_some() || !s.flex_basis.has_percent());
            // (Only where that matters: with percentages at each level, nested ones would be laid out
            // for ever more heights.)
            let automatic = l.has_automatic_minimum(k, 1);
            let by_content = basis.is_none() && (specified.is_none() || s.basis_is_content);
            let mut own = 0.0;
            let mut content = 0.0;
            if automatic || by_content {
                // (What is in it can be a percentage of its height: that doesn't make it higher.)
                let alone = specified.is_some() && l.minds_height(k);
                content = content_height(l, k, w, ch, alone);
                own = l.ratio(k).map_or(content, |r| r.height(w, l.extra(k)));
                let least = if automatic { own.max(content) } else { own };
                measured = Some((w, l.clamp_height(k, specified.unwrap_or(least), ch)));
            }
            base = match basis {
                Some(b) if s.box_sizing == bb_style::BoxSizing::ContentBox => b + l.vert_extra(k),
                Some(b) => b.max(l.vert_extra(k)),
                None => specified.filter(|_| !s.basis_is_content).unwrap_or(own),
            };
            min_main = if automatic {
                let content = match l.ratio(k) {
                    Some(r) => {
                        let (least, most) = l.width_limits(k, cw);
                        let of = |w: f32| r.height(w, l.extra(k));
                        let h = own.max(content);
                        h.min(most.map_or(f32::INFINITY, of)).max(least.map_or(0.0, of))
                    }
                    None => own,
                };
                l.clamp_height(k, specified.map_or(content, |h| h.min(content)), ch)
            } else {
                0.0
            };
            hypo = l.clamp_height(k, base, ch).max(min_main);
        }
        items.push(ItemInfo {
            id: k,
            measured,
            base,
            hypo,
            min_main,
            stretches,
            margin_main: if row { ml + mr } else { mt + mb },
            margin_cross: if row { (mt, mb) } else { (ml, mr) },
            grow: s.flex_grow,
            shrink: s.flex_shrink,
            main: hypo,
        });
    }
    // Break into lines.
    let mut lines: Vec<Vec<usize>> = Vec::new();
    let mut cur: Vec<usize> = Vec::new();
    let mut used = 0.0;
    for (i, it) in items.iter().enumerate() {
        let need = it.hypo + it.margin_main + if cur.is_empty() { 0.0 } else { main_gap };
        if wrap && !cur.is_empty() && used + need > main_size + 0.01 {
            lines.push(std::mem::take(&mut cur));
            used = 0.0;
        }
        used += it.hypo + it.margin_main + if cur.is_empty() { 0.0 } else { main_gap };
        cur.push(i);
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    if main_size.is_finite() {
        for line in &lines {
            let room = main_size - main_gap * (line.len().saturating_sub(1)) as f32;
            flex_line(l, &mut items, line, room, |l, k, v| match row {
                true => l.clamp_width(k, v, cw),
                false => l.clamp_height(k, v, ch),
            });
        }
    }
    // Lay out each item with its main size and position.
    let mut cross_pos = if row { cy } else { cx };
    let mut total_cross = 0.0;
    // The same for what is in the items, whatever they are stretched to.
    let mut content_cross = 0.0;
    for (li, line) in lines.iter().enumerate() {
        // Measure cross sizes.
        let mut line_cross: f32 = 0.0;
        for &i in line {
            let k = items[i].id;
            let margins = items[i].margin_cross.0 + items[i].margin_cross.1;
            if row {
                lay(l, k, items[i].main, ch);
                let b = &l.tree.boxes[k];
                let own = match b.given_h {
                    Some(_) => l.clamp_height(k, l.ratio_height(k).unwrap_or(0.0).max(b.natural_h), ch),
                    None => b.h,
                };
                line_cross = line_cross.max(own + margins);
            } else {
                // (§9.4 step 7: how high it is now counts as definite.)
                let main = items[i].main;
                l.tree.boxes[k].given_h = Some(main);
                let mut ww = item_width(l, k, items[i].stretches, cw, ch);
                if wrap && items[i].stretches {
                    // (§9.4 step 8: its line is as wide as it is at least.)
                    ww = l.ratio_width(k, ch).map_or(ww, |w| l.clamp_width(k, w, cw).max(ww));
                }
                // (Where that isn't another size than it has anyway, or nothing in it minds, it is as it
                // was measured. Sizes that went through a ratio and back aren't exactly the same.)
                let near = |a: f32, b: f32| (a - b).abs() < 0.02;
                if let Some((w, h)) = items[i].measured.filter(|m| near(m.0, ww)) {
                    ww = w;
                    if near(h, main) || ch.is_none() || !l.minds_height(k) {
                        l.tree.boxes[k].given_h = None;
                    }
                }
                lay(l, k, ww, ch);
                // (§9.8: a flexed size is definite if the container's is.)
                l.stretch_height(k, main, ch.is_some());
                line_cross = line_cross.max(ww + margins);
            }
        }
        content_cross += line_cross + if li + 1 < lines.len() { cross_gap } else { 0.0 };
        // (§9.4 step 8: the only line is as high or wide as the container.)
        if !wrap {
            line_cross = if row { ch.unwrap_or(line_cross) } else { cw };
        }
        // Main-axis positioning (justify-content).
        let gaps = main_gap * (line.len().saturating_sub(1)) as f32;
        let used: f32 = line.iter().map(|&i| items[i].main + items[i].margin_main).sum::<f32>() + gaps;
        let avail_main = if main_size.is_finite() { main_size } else { used };
        let free = avail_main - used;
        let n = line.len() as f32;
        let how = style.justify_content;
        let fits = free >= 0.0 || how.safe != Some(true);
        let to_end = match how.at {
            Align::FlexEnd => true,
            Align::End => !reverse,
            Align::Start => reverse,
            Align::Left if row => reverse != style.direction_rtl,
            Align::Right if row => reverse == style.direction_rtl,
            Align::Left | Align::Right => reverse,
            _ => false,
        };
        let (mut pos, between) = match how.at {
            _ if to_end && fits => (free, 0.0),
            Align::Center if fits => (free / 2.0, 0.0),
            Align::SpaceBetween if n > 1.0 && free > 0.0 => (0.0, free / (n - 1.0)),
            Align::SpaceAround if free > 0.0 => (free / n / 2.0, free / n),
            Align::SpaceEvenly if free > 0.0 => (free / (n + 1.0), free / (n + 1.0)),
            _ => (0.0, 0.0),
        };
        for &i in line {
            let k = items[i].id;
            let (m0, m1) = items[i].margin_cross;
            let item_cross = if row { l.tree.boxes[k].h } else { l.tree.boxes[k].w };
            let cross_off = match effective_align(l, id, k) {
                Cross::End => line_cross - item_cross - m1,
                Cross::Center => (line_cross - item_cross - m0 - m1) / 2.0 + m0,
                Cross::Stretch if row && items[i].stretches && l.tree.boxes[k].given_h.is_none() => {
                    let h = l.clamp_height(k, (line_cross - m0 - m1).max(0.0), ch);
                    let table = matches!(l.tree.boxes[k].kind, BoxKind::Table);
                    l.stretch_height(k, if table { h.max(item_cross) } else { h }, false);
                    m0
                }
                _ => m0,
            };
            let (lead, trail) = {
                let b = &l.tree.boxes[k];
                if row {
                    (b.margin[3], b.margin[1])
                } else {
                    (b.margin[0], b.margin[2])
                }
            };
            let main_start = if row { cx } else { cy };
            let (nx, ny) = if row {
                (main_start + pos + lead, cross_pos + cross_off)
            } else {
                (cross_pos + cross_off, main_start + pos + lead)
            };
            let (dx, dy) = (nx - l.tree.boxes[k].x, ny - l.tree.boxes[k].y);
            crate::translate(l.tree, k, dx, dy);
            pos += lead + items[i].main + trail + main_gap + between;
        }
        cross_pos += line_cross + if li + 1 < lines.len() { cross_gap } else { 0.0 };
        total_cross += line_cross + if li + 1 < lines.len() { cross_gap } else { 0.0 };
    }
    // All that was from the left and the top. Where an axis goes the other way (§5.1, §5.2, and
    // the direction of the text), it is from the other end of the container.
    let rtl = style.direction_rtl;
    let back = style.flex_wrap == FlexWrap::WrapReverse;
    let (flip_x, flip_y) = if row { (reverse != rtl, back) } else { (rtl != back, reverse) };
    if flip_x || flip_y {
        let high = match (row, ch) {
            (true, h) => h.unwrap_or(total_cross),
            (false, _) if main_size.is_finite() => main_size,
            (false, _) => items.iter().fold(0.0, |max: f32, it| {
                let b = &l.tree.boxes[it.id];
                max.max(b.y + b.h + b.margin[2] - cy)
            }),
        };
        for it in &items {
            let b = &l.tree.boxes[it.id];
            // The other side of the item's margin box is as far from the other end.
            let dx = 2.0 * cx + cw - 2.0 * b.x - b.w + b.margin[3] - b.margin[1];
            let dy = 2.0 * cy + high - 2.0 * b.y - b.h + b.margin[0] - b.margin[2];
            let to = (if flip_x { dx } else { 0.0 }, if flip_y { dy } else { 0.0 });
            crate::translate(l.tree, it.id, to.0, to.1);
        }
    }
    // CSS Flexbox 1 §8.5 "Flex Container Baselines": those of the item where the first line starts,
    // and of the one where the last ends. (Lines and items are in their order, whichever way that
    // goes; what counts is what is nearest to the start.)
    if let (Some(first), Some(last)) = (lines.first(), lines.last()) {
        let (first, last) = if back { (last, first) } else { (first, last) };
        let start = if row { reverse } else { flip_y };
        let end_of = |line: &Vec<usize>, end: bool| if end { line.last() } else { line.first() }.copied();
        let baseline = |i: Option<usize>, last: bool| {
            let k = items[i?].id;
            let b = &l.tree.boxes[k];
            Some(crate::inline::own_baseline(l.tree, k, last).unwrap_or(b.y + b.h))
        };
        let of = (baseline(end_of(first, start), false), baseline(end_of(last, !start), true));
        let b = &mut l.tree.boxes[id];
        (b.baseline, b.last_baseline) = of;
    }
    if row {
        content_cross
    } else {
        let mut max_bottom: f32 = cy;
        for it in &items {
            let b = &l.tree.boxes[it.id];
            max_bottom = max_bottom.max(b.y + b.h + b.margin[2]);
        }
        max_bottom - cy
    }
}

/// The width of item `k` of a column (§9.4 step 7): all there is if it `stretches`, else what fits.
fn item_width(l: &mut Layout, k: BoxId, stretches: bool, cw: f32, ch: Option<f32>) -> f32 {
    let m = &l.tree.boxes[k].margin;
    let room = (cw - m[1] - m[3]).max(0.0);
    match l.specified_border_width(k, cw) {
        Some(w) => l.clamp_width(k, w, cw),
        None if stretches => l.clamp_width(k, room, cw),
        None if matches!(l.tree.boxes[k].kind, BoxKind::Replaced(_)) => {
            crate::intrinsic::replaced_size(l, k, None, (cw, ch)).0
        }
        None => l.auto_width(k, (cw, ch), |l| l.shrink_to_fit(k, room)),
    }
}

/// The "content-based minimum size" of item `k` of a row (§4.5), if that is what `min-width` says.
fn automatic_width(l: &mut Layout, k: BoxId, (cw, ch): (f32, Option<f32>)) -> Option<f32> {
    if !l.has_automatic_minimum(k, 0) {
        return None;
    }
    let content = if matches!(l.tree.boxes[k].kind, BoxKind::Replaced(_)) {
        let (w, h) = crate::intrinsic::natural_size(l, k);
        let (ratio, extra) = (l.ratio(k), l.extra(k));
        let by_ratio = |h: f32| ratio.map(|r| r.width(h, extra));
        let w = w.map(|w| w + extra.0).or(h.and_then(|h| by_ratio(h + extra.1))).unwrap_or(300.0);
        let h = l.specified_border_height(k, ch).map(|h| l.clamp_height(k, h, ch));
        h.and_then(by_ratio).unwrap_or_else(|| l.transferred(k, w, ch))
    } else {
        // (What it would be for its height is its min-content size: CSS Sizing 4 §5.2.)
        l.ratio_width(k, ch).unwrap_or_else(|| {
            let w = l.content_width(k);
            l.transferred(k, w, ch)
        })
    };
    Some(l.specified_border_width(k, cw).map_or(content, |w| w.min(content)))
}

/// §9.7 "Resolving Flexible Lengths": the main sizes of the items in `line`, which have `room`
/// without the gaps. `clamp` brings one between its minimum and its maximum.
fn flex_line(
    l: &mut Layout,
    items: &mut [ItemInfo],
    line: &[usize],
    room: f32,
    clamp: impl Fn(&mut Layout, BoxId, f32) -> f32,
) {
    let sum = |items: &[ItemInfo], of: fn(&ItemInfo) -> f32| line.iter().map(|&i| of(&items[i])).sum::<f32>();
    let grows = sum(items, |it| it.hypo + it.margin_main) < room;
    let factor = |it: &ItemInfo| if grows { it.grow } else { it.shrink };
    // Those that don't flex have the size that they have.
    let mut left: Vec<usize> = Vec::new();
    for &i in line {
        let it = &items[i];
        let stays = factor(it) == 0.0 || if grows { it.base > it.hypo } else { it.base < it.hypo };
        if !stays {
            left.push(i);
        }
    }
    let margins = sum(items, |it| it.margin_main);
    let free = |items: &[ItemInfo], left: &[usize]| {
        let one = |&i: &usize| if left.contains(&i) { items[i].base } else { items[i].main };
        room - margins - line.iter().map(one).sum::<f32>()
    };
    let initial = free(items, &left);
    while !left.is_empty() {
        let mut rest = free(items, &left);
        let factors: f32 = left.iter().map(|&i| factor(&items[i])).sum();
        // (Factors that come to less than 1 only take that part of it.)
        if factors < 1.0 && (initial * factors).abs() < rest.abs() {
            rest = initial * factors;
        }
        let scaled: f32 = left.iter().map(|&i| items[i].shrink * items[i].base).sum();
        let mut off = 0.0;
        let mut violations = Vec::with_capacity(left.len());
        for &i in &left {
            let it = &items[i];
            let part = match grows {
                true if rest > 0.0 => rest * it.grow / factors,
                false if rest < 0.0 && scaled > 0.0 => rest * it.shrink * it.base / scaled,
                _ => 0.0,
            };
            let want = it.base + part;
            let main = clamp(l, it.id, want).max(it.min_main);
            off += main - want;
            violations.push(main - want);
            items[i].main = main;
        }
        // Those that are too small or too big for that keep what they have, the others go on.
        let before = left.len();
        let mut v = violations.iter();
        left.retain(|_| {
            let v = v.next().copied().unwrap_or(0.0);
            if off > 0.01 {
                v <= 0.0
            } else if off < -0.01 {
                v >= 0.0
            } else {
                false
            }
        });
        if left.len() == before {
            break;
        }
    }
}

/// Where an item is in its line, from where the lines begin.
#[derive(Clone, Copy, PartialEq)]
enum Cross {
    Start,
    Center,
    End,
    Stretch,
}

fn effective_align(l: &Layout, container: BoxId, item: BoxId) -> Cross {
    let (s, around) = (&l.tree.boxes[item].style, &l.tree.boxes[container].style);
    let row = matches!(around.flex_direction, FlexDirection::Row | FlexDirection::RowReverse);
    // The lines go the other way than text does (`flex-start` is where they begin, `start` where that
    // does).
    let back = around.flex_wrap == FlexWrap::WrapReverse;
    let other = !row && s.direction_rtl != around.direction_rtl;
    let end = match crate::grid::self_alignment(s, around, 1).at {
        Align::Normal | Align::Stretch | Align::Auto => return Cross::Stretch,
        Align::Center => return Cross::Center,
        Align::FlexEnd => true,
        Align::End | Align::LastBaseline => !back,
        Align::Start => back,
        Align::SelfStart => back != other,
        Align::SelfEnd => back == other,
        _ => false,
    };
    if end {
        Cross::End
    } else {
        Cross::Start
    }
}
