//! Flexbox (CSS Flexible Box Layout 1, §9 algorithm, simplified):
//! direction, wrap, order, grow/shrink/basis, gaps, auto margins, and alignment in lines and of them.

use crate::block::{lpa, percent_high, Bfc, Layout};
use crate::tree::{BoxId, BoxKind};
use bb_style::{Align, Alignment, ComputedStyle, FlexDirection, FlexWrap, Position, WritingMode};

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
    measured: Measured,
    inner_h: Option<f32>,
}

/// What an item comes to if it is laid out like that.
#[derive(Debug, Clone, Copy)]
pub struct Measured {
    h: f32,
    /// How high its contents are,
    natural: f32,
    /// and how far down its first or last baseline is, if it is aligned by that and has one.
    baseline: Option<f32>,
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
fn lay(l: &mut Layout, k: BoxId, w: f32, ch: Option<f32>) -> Measured {
    let key = key(l, k, w, ch);
    // (What a replaced one comes to depends on more, but takes no time.)
    let replaced = matches!(l.tree.boxes[k].kind, BoxKind::Replaced(_));
    if let Some(was) = l.flexed.get(&k).copied().filter(|was| was.key == key && !replaced && remembers()) {
        l.stretch_height(k, was.measured.h, false);
        l.tree.boxes[k].inner_h = was.inner_h;
        return was.measured;
    }
    let b = &mut l.tree.boxes[k];
    (b.x, b.y, b.w) = (0.0, 0.0, w);
    l.layout_contents(k, ch, &mut Bfc::default(), false);
    let b = &l.tree.boxes[k];
    let baseline = match b.parent.map(|p| crate::grid::self_alignment(&b.style, &l.tree.boxes[p].style, 1).at)
    {
        Some(at @ (Align::Baseline | Align::LastBaseline)) => {
            crate::inline::own_baseline(l.tree, k, at == Align::LastBaseline).map(|y| y - b.y)
        }
        _ => None,
    };
    let measured = Measured { h: b.h, natural: b.natural_h, baseline };
    let laid = Laid { key, measured, inner_h: b.inner_h };
    l.flexed.insert(k, laid);
    if !replaced {
        l.contents.insert((k, key), measured);
    }
    measured
}

/// What item `k` comes to if it is laid out like that; `alone` if its own height doesn't count.
fn measure(l: &mut Layout, k: BoxId, w: f32, ch: Option<f32>, alone: bool) -> Measured {
    let was = l.unsized_box;
    if alone {
        l.unsized_box = Some(k);
    }
    let key = (k, key(l, k, w, ch));
    let m = match l.contents.get(&key).filter(|_| remembers()) {
        Some(m) => *m,
        None => lay(l, k, w, ch),
    };
    l.unsized_box = was;
    m
}

/// The most that an item can grow or shrink compared to others.
const MOST: f32 = 1e10;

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
    /// Which margins are `auto`: those at the start and the end of the main and of the cross axis.
    auto: [(bool, bool); 2],
    /// Where it is in its line.
    align: Cross,
    safe: bool,
    /// How big it is across its line, without margins.
    cross: f32,
    /// How far its baseline is from where its line begins (or ends, for a last baseline).
    baseline: f32,
    grow: f32,
    shrink: f32,
    main: f32,
}

/// Lay out flex container `id`, whose content box is at (`cx`, `cy`), `cw` wide and `ch` high, if that is
/// known, in a containing block that is `cb_h` high. Returns the height of its contents.
pub fn layout_flex(
    l: &mut Layout,
    id: BoxId,
    at: (f32, f32, f32),
    ch: Option<f32>,
    cb_h: Option<f32>,
) -> f32 {
    let (main, cross, ..) = lay_out(l, id, at, ch, cb_h);
    if Axes::of(&l.tree.boxes[id].style).row {
        cross
    } else {
        main
    }
}

/// The same, but returns how long the lines are and what they come to across, and what is in them.
fn lay_out(
    l: &mut Layout,
    id: BoxId,
    (cx, cy, cw): (f32, f32, f32),
    ch: Option<f32>,
    cb_h: Option<f32>,
) -> (f32, f32, Vec<ItemInfo>, Vec<Vec<usize>>) {
    let style = l.tree.boxes[id].style.clone();
    let axes = Axes::of(&style);
    let Axes { row, reverse, back, .. } = axes;
    let wrap = style.flex_wrap != FlexWrap::NoWrap;
    // (Or assumed to be.)
    let one_line = !wrap || !row && wrapped_columns(l, id) >= 6;
    let column_gap = style.column_gap.resolve(cw).unwrap_or(0.0);
    let row_gap = style.row_gap.resolve(ch.unwrap_or(0.0)).unwrap_or(0.0);
    let (main_gap, cross_gap) = if axes.inline { (column_gap, row_gap) } else { (row_gap, column_gap) };
    let mut kids: Vec<BoxId> = l.tree.boxes[id].children.clone();
    kids.retain(|&k| {
        let b = &l.tree.boxes[k];
        if matches!(b.style.position, Position::Absolute | Position::Fixed) {
            // (Where it is without insets is known once the container is done: `static_offset`.)
            l.tree.boxes[k].static_pos = (cx, cy);
            l.abs_queue.push(k);
            false
        } else {
            !matches!(&b.kind, BoxKind::Text(t) if t.trim().is_empty())
        }
    });
    kids.sort_by_key(|&k| l.tree.boxes[k].style.order);
    // How high it can be if that isn't known. (The box in a `fieldset` that is the container in fact
    // doesn't have its limits.)
    let (least, most) = match l.tree.boxes[id].fieldset {
        true => (None, None),
        false => crate::grid::limits(l, id, 1, cb_h),
    };
    let within = |h: f32| h.min(most.unwrap_or(f32::INFINITY)).max(least.unwrap_or(0.0));
    // (Its lines are as long as it can be at most.)
    let longest = if row { cw } else { ch.or(most).unwrap_or(f32::INFINITY) };

    // Determine hypothetical main sizes.
    let mut items: Vec<ItemInfo> = Vec::new();
    for &k in &kids {
        l.resolve_box_model(k, cw);
        let s = l.tree.boxes[k].style.clone();
        let [mt, mr, mb, ml] = l.tree.boxes[k].margin;
        let (mut align, safe) = effective_align(&s, &style);
        if vertical(&s) && !l.tree.boxes[k].children.is_empty() {
            // TODO(css-writing-modes): where the baselines of its lines would be isn't known.
            align = match align {
                Cross::Baseline => {
                    if back {
                        Cross::End
                    } else {
                        Cross::Start
                    }
                }
                Cross::LastBaseline => {
                    if back {
                        Cross::Start
                    } else {
                        Cross::End
                    }
                }
                other => other,
            };
        }
        let stretches = stretches(&s, align, row);
        // (§9.8: in the only line of a container whose size is definite, that is definite too.)
        let across = ch.filter(|_| row && !wrap && stretches);
        l.tree.boxes[k].given_h = across.map(|h| l.clamp_height(k, (h - mt - mb).max(0.0), ch));
        if row {
            mind_height(l, k);
        }
        let mut measured = None;
        let (base, hypo, min_main);
        if row {
            let least = automatic_width(l, k, (cw, ch));
            base = match lpa(&s.flex_basis, cw) {
                Some(b) if s.box_sizing == bb_style::BoxSizing::ContentBox => b + l.horiz_extra(k),
                Some(b) => b.max(l.horiz_extra(k)),
                None => match l.specified_border_width(k, cw).filter(|_| !s.basis_is_content) {
                    Some(w) => w,
                    // (§9.2 step 3E: without the limits of its width.)
                    None if matches!(l.tree.boxes[k].kind, BoxKind::Replaced(_)) && s.max_width.is_some() => {
                        natural_width(l, k, ch)
                    }
                    None if matches!(l.tree.boxes[k].kind, BoxKind::Replaced(_)) && s.width.is_auto() => {
                        crate::intrinsic::replaced_size(l, k, None, (cw, ch)).0
                    }
                    None => match l.ratio_width(k, ch) {
                        Some(w) => w,
                        None if s.fit_width.is_some() && !s.basis_is_content => l.preferred_widths(k).1,
                        None => {
                            l.preferred_widths(k);
                            let b = &l.tree.boxes[k];
                            b.fitting.1 + l.horiz_extra(k) - b.fitting_extra
                        }
                    },
                },
            };
            min_main = least.map_or(0.0, |w| l.clamp_width(k, w, cw));
            hypo = l.clamp_width(k, base, cw).max(min_main);
        } else {
            // How high it is takes layout.
            let w = item_width(l, k, stretches && one_line, cw, ch);
            let specified = l.specified_border_height(k, ch);
            let basis =
                lpa(&s.flex_basis, ch.unwrap_or(0.0)).filter(|_| ch.is_some() || !s.flex_basis.has_percent());
            // (Only where that matters: with percentages at each level, nested ones would be laid out
            // for ever more heights.)
            let automatic = l.has_automatic_minimum(k, 1);
            // (§7.2.1: percentages of a height that isn't known are as good as `content`.)
            let as_content = s.basis_is_content || s.flex_basis.has_percent();
            let by_content = basis.is_none() && (specified.is_none() || as_content);
            let mut own = 0.0;
            let mut content = 0.0;
            if automatic || by_content {
                // (What is in it can be a percentage of its height: that doesn't make it higher.)
                let alone = specified.is_some() && l.minds_height(k);
                content = measure(l, k, w, ch, alone).natural;
                own = l.ratio(k).map_or(content, |r| r.height(w, l.extra(k)));
                let least = if automatic { own.max(content) } else { own };
                measured = Some((w, l.clamp_height(k, specified.unwrap_or(least), ch)));
            }
            base = match basis {
                Some(b) if s.box_sizing == bb_style::BoxSizing::ContentBox => b + l.vert_extra(k),
                Some(b) => b.max(l.vert_extra(k)),
                None => specified.filter(|_| !as_content).unwrap_or(own),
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
            auto: {
                let [t, r, b, l] = s.margin.each_ref().map(|m| m.is_auto());
                if row {
                    [(l, r), (t, b)]
                } else {
                    [(t, b), (l, r)]
                }
            },
            align,
            safe,
            cross: 0.0,
            baseline: 0.0,
            // (`calc(infinity)` is as much as anything can be.)
            grow: s.flex_grow.min(MOST),
            shrink: s.flex_shrink.min(MOST),
            main: hypo,
        });
    }
    // Break into lines.
    let mut lines: Vec<Vec<usize>> = Vec::new();
    let mut cur: Vec<usize> = Vec::new();
    let mut used = 0.0;
    for (i, it) in items.iter().enumerate() {
        let need = it.hypo + it.margin_main + if cur.is_empty() { 0.0 } else { main_gap };
        if wrap && !cur.is_empty() && used + need > longest + 0.01 {
            lines.push(std::mem::take(&mut cur));
            used = 0.0;
        }
        used += it.hypo + it.margin_main + if cur.is_empty() { 0.0 } else { main_gap };
        cur.push(i);
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    let gaps = |line: &[usize]| main_gap * line.len().saturating_sub(1) as f32;
    let used = |items: &[ItemInfo], line: &[usize]| {
        line.iter().map(|&i| items[i].main + items[i].margin_main).sum::<f32>() + gaps(line)
    };
    // §9.2 step 4: a column whose height isn't known is as high as its longest line, within limits.
    let longest_line = lines.iter().map(|line| used(&items, line)).fold(0.0, f32::max);
    let known = if row { Some(cw) } else { ch };
    let main_size = known.unwrap_or_else(|| within(longest_line));
    for line in &lines {
        if known.is_none() && (used(&items, line) - main_size).abs() < 0.01 {
            continue;
        }
        flex_line(l, &mut items, line, main_size - gaps(line), |l, k, v| match row {
            true => l.clamp_width(k, v, cw),
            false => l.clamp_height(k, v, ch),
        });
    }

    // §9.4: how big the items and the lines are across. (`turned` if lines begin at the right or the
    // bottom.)
    let turned = axes.flips.1;
    let near = |a: f32, b: f32| (a - b).abs() < 0.02;
    let mut across: Vec<f32> = Vec::with_capacity(lines.len());
    for line in &lines {
        let mut size = LineSize::EMPTY;
        for &i in line {
            let it = &mut items[i];
            let k = it.id;
            // CSS Box Alignment 3 §9.1, CSS Writing Modes 4 §4.4: without a baseline it is made up from the
            // edges, for vertical text halfway between them. (Text in it is never vertical so far.)
            let central = vertical(&style);
            let outer = if row {
                let m = measure(l, k, it.main, ch, false);
                it.cross = match l.tree.boxes[k].given_h {
                    Some(_) => {
                        l.tree.boxes[k].w = it.main;
                        l.clamp_height(k, l.ratio_height(k).unwrap_or(0.0).max(m.natural), ch)
                    }
                    None => m.h,
                };
                let outer = it.cross + it.margin_cross.0 + it.margin_cross.1;
                let own = m.baseline.unwrap_or(if central { it.cross / 2.0 } else { it.cross });
                let down = it.margin_cross.0 + own;
                it.baseline = if turned == (it.align == Cross::LastBaseline) { down } else { outer - down };
                outer
            } else {
                // (Step 7: how high it is now counts as definite.)
                l.tree.boxes[k].given_h = Some(it.main);
                it.cross = item_width(l, k, it.stretches && one_line, cw, ch);
                let outer = it.cross + it.margin_cross.0 + it.margin_cross.1;
                let down = it.margin_cross.0 + if central { it.cross / 2.0 } else { 0.0 };
                it.baseline = if turned == (it.align == Cross::LastBaseline) { down } else { outer - down };
                outer
            };
            size.add(it.shares_baseline(), outer, it.baseline);
        }
        across.push(size.all());
        for &i in line {
            if let Some(last) = items[i].shares_baseline() {
                items[i].baseline = size.around[last as usize].0 - items[i].baseline;
            }
        }
    }
    let cross_gaps = cross_gap * lines.len().saturating_sub(1) as f32;
    let content_cross = across.iter().sum::<f32>() + cross_gaps;
    let cross_size = if row { ch.unwrap_or_else(|| within(content_cross)) } else { cw };
    // (Step 8: the only line is as high or wide as the container. §9.4 step 9, §9.6 step 16: more can
    // stretch, or be anywhere in it.)
    let (mut cross_pos, mut between) = (0.0, 0.0);
    if !wrap {
        across.iter_mut().for_each(|a| *a = cross_size);
    } else {
        let free = cross_size - content_cross;
        let n = lines.len() as f32;
        match style.align_content.at {
            Align::Normal | Align::Stretch => across.iter_mut().for_each(|a| *a += (free / n).max(0.0)),
            _ => (cross_pos, between) = spread(style.align_content, free, n, back, None),
        }
    }

    // Lay out each item with its size, and place it: from the left and the top.
    for (line, &line_cross) in lines.iter().zip(&across) {
        // §9.5: auto margins take the room before anything else gets it.
        let free = main_size - used(&items, line);
        let autos = line.iter().map(|&i| items[i].auto[0].0 as u8 + items[i].auto[0].1 as u8);
        let autos = autos.map(f32::from).sum::<f32>();
        let share = if autos > 0.0 { (free / autos).max(0.0) } else { 0.0 };
        let (mut pos, apart) = if share > 0.0 {
            (0.0, 0.0)
        } else {
            spread(style.justify_content, free, line.len() as f32, reverse, axes.left())
        };
        for &i in line {
            let it = &items[i];
            let k = it.id;
            let (m0, m1) = it.margin_cross;
            let room = (line_cross - m0 - m1).max(0.0);
            if row {
                let table = matches!(l.tree.boxes[k].kind, BoxKind::Table);
                let stretched = it.stretches && l.tree.boxes[k].given_h.is_none();
                let h = if stretched { l.clamp_height(k, room, ch) } else { it.cross };
                if stretched && !table && l.minds_height(k) {
                    // (§9.4 step 11: that is definite for what is in it.)
                    l.tree.boxes[k].given_h = Some(h);
                }
                lay(l, k, it.main, ch);
                if stretched {
                    l.stretch_height(k, if table { h.max(it.cross) } else { h }, true);
                }
            } else {
                // (What isn't as wide as its line fits in that, which can be wider than the container.)
                let mut w = match it.stretches {
                    true if wrap => l.clamp_width(k, room, cw),
                    false if wrap && l.style(k).width.is_auto() => {
                        item_width(l, k, false, line_cross.max(cw), ch)
                    }
                    _ => it.cross,
                };
                // (Where that isn't another size than it has anyway, or nothing in it minds, it is as it
                // was measured. Sizes that went through a ratio and back aren't exactly the same.)
                let measured = it.measured.filter(|m| near(m.0, w));
                w = measured.map_or(w, |m| m.0);
                // (§9.8: what it is flexed to counts as its height if that would be definite.)
                let s = &l.tree.boxes[k].style;
                let definite = ch.is_some() || !s.height.is_auto() && !s.height.has_percent();
                let block = matches!(l.tree.boxes[k].kind, BoxKind::Block | BoxKind::InlineBlock);
                let same = measured.is_some_and(|m| near(m.1, it.main));
                if !definite && (block || same) || measured.is_some() && !l.minds_height(k) {
                    l.tree.boxes[k].given_h = None;
                }
                lay(l, k, w, ch);
                l.stretch_height(k, it.main, definite);
            }
            let b = &l.tree.boxes[k];
            let free = line_cross - m0 - m1 - if row { b.h } else { b.w };
            // §9.6 step 13: auto margins across, or else its alignment.
            let mut more = (0.0, 0.0);
            let off = match it.auto[1] {
                (false, false) => match it.align {
                    _ if it.safe && free < 0.0 => {
                        if back {
                            free
                        } else {
                            0.0
                        }
                    }
                    Cross::End => free,
                    Cross::Center => free / 2.0,
                    Cross::Baseline => it.baseline,
                    Cross::LastBaseline => free - it.baseline,
                    Cross::Start | Cross::Stretch => 0.0,
                },
                _ if free < 0.0 => {
                    if back {
                        free
                    } else {
                        0.0
                    }
                }
                auto => {
                    more = match auto {
                        (true, true) => (free / 2.0, free / 2.0),
                        (true, false) => (free, 0.0),
                        _ => (0.0, free),
                    };
                    0.0
                }
            };
            let (start, end) = it.auto[0];
            let along = (if start { share } else { 0.0 }, if end { share } else { 0.0 });
            let b = &mut l.tree.boxes[k];
            let (x, y) = if row { (along, more) } else { (more, along) };
            b.margin = [b.margin[0] + y.0, b.margin[1] + x.1, b.margin[2] + y.1, b.margin[3] + x.0];
            let at = cross_pos + off;
            let (x, y) = if row { (pos, at) } else { (at, pos) };
            let (dx, dy) = (cx + x + b.margin[3] - b.x, cy + y + b.margin[0] - b.y);
            crate::translate(l.tree, k, dx, dy);
            pos += it.main + it.margin_main + along.0 + along.1 + main_gap + apart;
        }
        cross_pos += line_cross + cross_gap + between;
    }
    // All that was from the left and the top. Where an axis goes the other way (§5.1, §5.2, and
    // the direction of the text), it is from the other end of the container.
    let (flip_x, flip_y) = flips(&style);
    if flip_x || flip_y {
        let high = if row { cross_size } else { main_size };
        for it in &items {
            let b = &l.tree.boxes[it.id];
            // The other side of the item's margin box is as far from the other end.
            let dx = 2.0 * cx + cw - 2.0 * b.x - b.w + b.margin[3] - b.margin[1];
            let dy = 2.0 * cy + high - 2.0 * b.y - b.h + b.margin[0] - b.margin[2];
            let to = (if flip_x { dx } else { 0.0 }, if flip_y { dy } else { 0.0 });
            crate::translate(l.tree, it.id, to.0, to.1);
        }
    }
    // CSS Flexbox 1 §8.5 "Flex Container Baselines": those that items on the first and the last line
    // share, or else of the item where the first line starts, and of the one where the last ends. (Lines and items are in their order, whichever way that
    // goes; what counts is what is nearest to the start.)
    if let (Some(first), Some(last)) = (lines.first(), lines.last()) {
        let (first, last) = if back { (last, first) } else { (first, last) };
        let start = if row { reverse } else { flip_y };
        let end_of = |line: &Vec<usize>, end: bool| {
            let shares = line.iter().find(|&&i| items[i].shares_baseline().is_some());
            shares.or(if end { line.last() } else { line.first() }).copied()
        };
        let baseline = |i: Option<usize>, last: bool| {
            let k = items[i?].id;
            let b = &l.tree.boxes[k];
            Some(crate::inline::own_baseline(l.tree, k, last).unwrap_or(b.y + b.h))
        };
        let of = (baseline(end_of(first, start), false), baseline(end_of(last, !start), true));
        let b = &mut l.tree.boxes[id];
        (b.baseline, b.last_baseline) = of;
    }
    let longest = match known {
        Some(_) => lines.iter().map(|line| used(&items, line)).fold(0.0, f32::max),
        None => longest_line,
    };
    (longest, content_cross, items, lines)
}

/// (min-content, max-content) widths of the contents of flex container `id` (§9.9).
pub fn flex_intrinsic(l: &mut Layout, id: BoxId) -> (f32, f32) {
    let style = l.tree.boxes[id].style.clone();
    let Axes { row, inline, flips, .. } = Axes::of(&style);
    let gap = if row == inline { &style.column_gap } else { &style.row_gap };
    let gap = gap.resolve(0.0).unwrap_or(0.0);
    let mut items = l.tree.boxes[id].children.clone();
    items.retain(|&k| {
        let b = &l.tree.boxes[k];
        !b.is_out_of_flow() && !matches!(&b.kind, BoxKind::Text(t) if t.trim().is_empty())
    });
    // (Items in the only line of a row are as high as that.)
    let high = l.definite_height(id, 0).filter(|_| !row || style.flex_wrap == FlexWrap::NoWrap);
    let mut largest = (0.0f32, 0.0f32);
    // What each comes to, for either size: its base size, how much more it wants, and its limits.
    let mut wants = Vec::with_capacity(items.len());
    // For a column: how wide each is with its margins, and how far in its baseline is.
    let mut columns = Vec::new();
    for k in items {
        l.tree.boxes[k].given_h = None;
        if row {
            // (How high it will be can say how wide something in it is.)
            l.resolve_box_model(k, 0.0);
            let b = &l.tree.boxes[k];
            let around = b.margin[0] + b.margin[2];
            let given = high.filter(|_| stretches(&b.style, effective_align(&b.style, &style).0, row));
            l.tree.boxes[k].given_h = given.map(|h| l.clamp_height(k, (h - around).max(0.0), high));
            mind_height(l, k);
        }
        let whole = crate::intrinsic::intrinsic_widths(l, k);
        let b = &l.tree.boxes[k];
        let margins = b.margin[1] + b.margin[3];
        if !row {
            let (align, _) = effective_align(&b.style, &style);
            let shares = match align {
                Cross::Baseline => Some(false),
                Cross::LastBaseline => Some(true),
                _ => None,
            };
            let outer = whole.1 + margins;
            let down = b.margin[3] + if vertical(&style) { whole.1 / 2.0 } else { 0.0 };
            let baseline = if flips.1 == (shares == Some(true)) { down } else { outer - down };
            columns.push((k, shares, outer, baseline));
            largest = (largest.0.max(whole.0 + margins), largest.1.max(outer));
            continue;
        }
        let (s, content) = (b.style.clone(), b.fitting);
        let extra = l.horiz_extra(k);
        let outer =
            |v: f32| if s.box_sizing == bb_style::BoxSizing::BorderBox { v.max(extra) } else { v + extra };
        let of = |fit| match fit {
            bb_style::Fit::MaxContent => (content.1, content.1),
            bb_style::Fit::MinContent => (content.0, content.0),
            _ => content,
        };
        // (Percentages of a width that depends on the contents are as good as `auto` or `none`.)
        let known = |v: &bb_style::LPA| lpa(v, 0.0).filter(|_| !v.has_percent()).map(outer);
        let width = known(&s.width).map(|w| (w, w)).or(s.fit_width.map(of));
        let basis = known(&s.flex_basis).map(|w| (w, w));
        let least_base = if s.flex_basis.has_percent() { content.0 } else { content.1 };
        let base = basis.or(width.filter(|_| !s.basis_is_content)).unwrap_or((least_base, content.1));
        let most = s.max_width.as_ref().filter(|m| !m.has_percent()).map(|m| outer(m.resolve(0.0)));
        let most = most.map(|w| (w, w)).or(s.max_fit.map(of)).unwrap_or((f32::INFINITY, f32::INFINITY));
        let least = if l.has_automatic_minimum(k, 0) {
            let least = |most: f32, w: Option<f32>| b.content_min.min(most).min(w.unwrap_or(f32::INFINITY));
            (least(most.0, width.map(|w| w.0)), least(most.1, width.map(|w| w.1)))
        } else {
            known(&s.min_width).map(|w| (w, w)).or(s.min_fit.map(of)).unwrap_or((extra, extra))
        };
        let want = |base: f32, content: f32, width: Option<f32>, least: f32, most: f32| {
            // §9.9.3: its contribution.
            let mut size = content.max(width.unwrap_or(0.0));
            if s.flex_grow <= 0.0 {
                size = size.min(base);
            }
            if s.flex_shrink <= 0.0 {
                size = size.max(base);
            }
            let size = size.min(most).max(least);
            let more = size - base;
            let grow = s.flex_grow.min(MOST);
            let share = if more <= 0.0 {
                more
            } else if grow >= 1.0 {
                more / grow
            } else {
                more * grow
            };
            Want { base, size, share, grow, least, most, margins }
        };
        let w = (
            want(base.0, content.0, width.map(|w| w.0), least.0, most.0),
            want(base.1, content.1, width.map(|w| w.1), least.1, most.1),
        );
        largest.0 = largest.0.max(w.0.size + margins);
        wants.push(w);
    }
    if !row {
        let add = |mut line: LineSize, (_, shares, outer, baseline): &(BoxId, Option<bool>, f32, f32)| {
            line.add(*shares, *outer, *baseline);
            line
        };
        let limited = high.is_some() || crate::grid::limits(l, id, 1, None).1.is_some();
        if limited && style.flex_wrap != FlexWrap::NoWrap && columns.len() > 1 && wrapped_columns(l, id) < 3 {
            // §9.9.2: the lines add up, with items laid out as wide as the widest is at most.
            disturb(l, id);
            let (_, _, items, lines) = lay_out(l, id, (0.0, 0.0, largest.1), high, None);
            let by_id: rustc_hash::FxHashMap<BoxId, _> = columns.iter().map(|c| (c.0, c)).collect();
            let of = |i: &usize| by_id.get(&items[*i].id).copied();
            let all = lines.iter().map(|line| line.iter().filter_map(of).fold(LineSize::EMPTY, add).all());
            largest.1 = all.sum::<f32>() + gap * lines.len().saturating_sub(1) as f32;
        } else {
            // (There is only one if it can be as high as it wants.)
            largest.1 = columns.iter().fold(LineSize::EMPTY, add).all();
        }
        return largest;
    }
    let gaps = gap * wants.len().saturating_sub(1) as f32;
    let max = wants.iter().map(|w| &w.1);
    let min = match style.flex_wrap {
        FlexWrap::NoWrap => ideal_width(wants.iter().map(|w| &w.0)) + gaps,
        _ => largest.0,
    };
    (min, ideal_width(max) + gaps)
}

/// How wide an item of a row wants to be when that decides how wide the container is.
struct Want {
    base: f32,
    /// Its contribution,
    size: f32,
    /// and how much each part of its `grow` factor has to be for that.
    share: f32,
    grow: f32,
    least: f32,
    most: f32,
    margins: f32,
}

/// §9.9.1.1: how wide a line has to be for all of its items to have the size that they want, which takes
/// more than the sum of that if they grow by different amounts.
fn ideal_width<'a>(line: impl Iterator<Item = &'a Want> + Clone) -> f32 {
    let mut share = line.clone().map(|w| w.share).fold(0.0, f32::max);
    let parts: f32 = line.clone().map(|w| w.grow).sum();
    if parts > 0.0 && parts < 1.0 {
        share /= parts;
    }
    line.map(|w| {
        let size = if share > 0.0 { (w.base + w.grow * share).min(w.most).max(w.least) } else { w.size };
        size + w.margins
    })
    .sum()
}

/// How big a line is across (§9.4 step 8).
struct LineSize {
    largest: f32,
    /// What is before and after the baseline that items share, the first and the last one. (That can
    /// be less than nothing, where the baseline isn't in the item.)
    around: [(f32, f32); 2],
}

impl LineSize {
    const EMPTY: LineSize = LineSize { largest: 0.0, around: [(f32::NEG_INFINITY, f32::NEG_INFINITY); 2] };

    fn add(&mut self, shares: Option<bool>, outer: f32, baseline: f32) {
        match shares {
            Some(last) => {
                let (start, end) = &mut self.around[last as usize];
                *start = start.max(baseline);
                *end = end.max(outer - baseline);
            }
            None => self.largest = self.largest.max(outer),
        }
    }

    fn all(&self) -> f32 {
        self.around.iter().fold(self.largest, |size, (a, b)| size.max(a + b))
    }
}

/// Whether an item that is aligned like that is as big as its line across, if its limits let it.
fn stretches(s: &ComputedStyle, align: Cross, row: bool) -> bool {
    let (size, fit, margins) = match row {
        true => (&s.height, s.fit_height, [&s.margin[0], &s.margin[2]]),
        false => (&s.width, s.fit_width, [&s.margin[1], &s.margin[3]]),
    };
    align == Cross::Stretch && size.is_auto() && fit.is_none() && margins.iter().all(|m| !m.is_auto())
}

/// In how many columns that wrap container `id` is. Each of them makes for two widths of the next one: for
/// how high it is in its line, and for how wide the line is. That takes twice as long with each, so what
/// is in too many of them is only approximated.
fn wrapped_columns(l: &Layout, id: BoxId) -> usize {
    let mut n = 0;
    let mut at = l.tree.boxes[id].parent;
    while let Some(p) = at {
        let b = &l.tree.boxes[p];
        let wraps = matches!(b.kind, BoxKind::Flex) && b.style.flex_wrap != FlexWrap::NoWrap;
        n += (wraps && !Axes::of(&b.style).row) as usize;
        at = b.parent;
    }
    n
}

/// How the axes of a flex container are (§2, CSS Writing Modes 4 §6).
#[derive(Clone, Copy)]
pub struct Axes {
    /// Whether the main axis is horizontal,
    pub row: bool,
    /// and whether it is the one that text goes along.
    inline: bool,
    /// Whether items go from the end to the start of text or blocks, and whether lines do.
    reverse: bool,
    back: bool,
    /// Whether items go from the right or the bottom, and whether lines do.
    flips: (bool, bool),
}

impl Axes {
    pub fn of(s: &ComputedStyle) -> Axes {
        let inline = matches!(s.flex_direction, FlexDirection::Row | FlexDirection::RowReverse);
        let reverse = matches!(s.flex_direction, FlexDirection::RowReverse | FlexDirection::ColumnReverse);
        let back = s.flex_wrap == FlexWrap::WrapReverse;
        let row = inline == (s.writing_mode == WritingMode::HorizontalTb);
        let (main, cross) = (begins_late(s, row), begins_late(s, !row));
        Axes { row, inline, reverse, back, flips: (reverse != main, back != cross) }
    }

    /// Whether items go from the left to the right, if they go along either.
    fn left(self) -> Option<bool> {
        (self.row || self.inline).then_some(!self.flips.0)
    }
}

/// Whether the items or lines of a flex container with that style go from the right, and from the
/// bottom.
pub fn flips(s: &ComputedStyle) -> (bool, bool) {
    let Axes { row, flips: (main, cross), .. } = Axes::of(s);
    if row {
        (main, cross)
    } else {
        (cross, main)
    }
}

/// Where the first of `n` items or lines begins that leave some room `free`, and how much more than the
/// gap is between them (CSS Box Alignment 3 §5). `back` if they go from the end to the start; `left`
/// says whether they go from the left to the right, if they do either.
fn spread(how: Alignment, free: f32, n: f32, back: bool, left: Option<bool>) -> (f32, f32) {
    let baseline = matches!(how.at, Align::Baseline | Align::LastBaseline);
    if free < 0.0 && (how.safe == Some(true) || baseline) {
        // It is as `start` then.
        return (if back { free } else { 0.0 }, 0.0);
    }
    let to_end = match how.at {
        Align::FlexEnd => true,
        Align::End | Align::LastBaseline => !back,
        Align::Start | Align::Baseline => back,
        Align::Left => !left.unwrap_or(!back),
        Align::Right => left.unwrap_or(back),
        _ => false,
    };
    match how.at {
        _ if to_end => (free, 0.0),
        Align::Center => (free / 2.0, 0.0),
        Align::SpaceBetween if n > 1.0 && free > 0.0 => (0.0, free / (n - 1.0)),
        Align::SpaceAround if free > 0.0 => (free / n / 2.0, free / n),
        Align::SpaceEvenly if free > 0.0 => (free / (n + 1.0), free / (n + 1.0)),
        _ => (0.0, 0.0),
    }
}

/// How far from the left or the top of a flex container something absolutely positioned in it is that
/// has no insets, with `free` room around it: as if it were the only item (§4.1).
pub fn static_offset(item: &ComputedStyle, container: &ComputedStyle, axis: usize, free: f32) -> f32 {
    let axes = Axes::of(container);
    let back = axes.back;
    let at = if axes.row == (axis == 0) {
        let how = match container.justify_content {
            // (In the middle also if it is bigger, unlike items in the flow.)
            Alignment { at: Align::SpaceAround | Align::SpaceEvenly, .. } => Alignment::of(Align::Center),
            how => how,
        };
        spread(how, free, 1.0, axes.reverse, axes.left()).0
    } else {
        match effective_align(item, container) {
            (_, true) if free < 0.0 => {
                if back {
                    free
                } else {
                    0.0
                }
            }
            (Cross::End, _) => free,
            (Cross::Center, _) => free / 2.0,
            (Cross::LastBaseline, _) if !back => free,
            (Cross::Baseline, _) if back => free,
            _ => 0.0,
        }
    };
    let (x, y) = flips(container);
    if if axis == 0 { x } else { y } {
        free - at
    } else {
        at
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

/// Work out anew how wide `k` wants to be when that is needed, if it has another height than it had for
/// that, and something with a ratio in it is as high as a part of it.
fn mind_height(l: &mut Layout, k: BoxId) {
    let high = l.definite_height(k, 0).map(f32::to_bits);
    if std::mem::replace(&mut l.tree.boxes[k].widths_for, high) != high && forget_widths(l, k) {
        disturb(l, k);
    }
}

/// What is in `id` will be laid out for something else than its place: what is around it isn't as it was
/// laid out any more.
fn disturb(l: &mut Layout, id: BoxId) {
    let mut at = Some(id);
    while let Some(k) = at {
        l.flexed.remove(&k);
        l.laid.remove(&k);
        at = l.tree.boxes[k].parent;
    }
}

/// Forget how wide `k` wants to be if that goes by its height.
fn forget_widths(l: &mut Layout, k: BoxId) -> bool {
    let mut any = false;
    // (Its items can stretch.)
    let flex = matches!(l.tree.boxes[k].kind, BoxKind::Flex);
    for i in 0..l.tree.boxes[k].children.len() {
        let c = l.tree.boxes[k].children[i];
        let b = &l.tree.boxes[c];
        let percent = percent_high(&b.style);
        if percent && l.ratio(c).is_some() {
            l.tree.boxes[c].intrinsic = None;
            any = true;
        } else if percent || flex || b.anonymous || matches!(b.kind, BoxKind::Inline) {
            any |= forget_widths(l, c);
        }
    }
    if any {
        l.tree.boxes[k].intrinsic = None;
    }
    any
}

/// How wide the replaced item `k` is by itself, or by its height.
fn natural_width(l: &Layout, k: BoxId, ch: Option<f32>) -> f32 {
    let (w, h) = crate::intrinsic::natural_size(l, k);
    let (ratio, extra) = (l.ratio(k), l.extra(k));
    let by_ratio = |h: f32| ratio.map(|r| r.width(h, extra));
    let w = w.map(|w| w + extra.0).or(h.and_then(|h| by_ratio(h + extra.1))).unwrap_or(300.0);
    let h = l.specified_border_height(k, ch).map(|h| l.clamp_height(k, h, ch));
    h.and_then(by_ratio).unwrap_or_else(|| l.transferred(k, w, ch))
}

/// The "content-based minimum size" of item `k` of a row (§4.5), if that is what `min-width` says.
fn automatic_width(l: &mut Layout, k: BoxId, (cw, ch): (f32, Option<f32>)) -> Option<f32> {
    if !l.has_automatic_minimum(k, 0) {
        return None;
    }
    let content = if matches!(l.tree.boxes[k].kind, BoxKind::Replaced(_)) {
        natural_width(l, k, ch)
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
    let mut frozen = 0.0;
    for &i in line {
        let it = &items[i];
        let stays = factor(it) == 0.0 || if grows { it.base > it.hypo } else { it.base < it.hypo };
        if stays {
            frozen += it.main;
        } else {
            left.push(i);
        }
    }
    let room = room - sum(items, |it| it.margin_main);
    let free = |items: &[ItemInfo], left: &[usize], frozen: f32| {
        room - frozen - left.iter().map(|&i| items[i].base).sum::<f32>()
    };
    let initial = free(items, &left, frozen);
    while !left.is_empty() {
        let mut rest = free(items, &left, frozen);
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
        left.retain(|&i| {
            let v = v.next().copied().unwrap_or(0.0);
            let stays = if off > 0.01 {
                v > 0.0
            } else if off < -0.01 {
                v < 0.0
            } else {
                true
            };
            if stays {
                frozen += items[i].main;
            }
            !stays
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
    /// In a row: its first or last baseline is where that of others is.
    Baseline,
    LastBaseline,
}

impl ItemInfo {
    /// Whether it is aligned by a baseline (§8.3): the last one if true.
    fn shares_baseline(&self) -> Option<bool> {
        match self.align {
            _ if self.auto[1] != (false, false) => None,
            Cross::Baseline => Some(false),
            Cross::LastBaseline => Some(true),
            _ => None,
        }
    }
}

/// Whether text in a box with that style is vertical.
fn vertical(s: &ComputedStyle) -> bool {
    matches!(s.writing_mode, WritingMode::VerticalRl | WritingMode::VerticalLr)
}

/// Whether text or blocks in a box with that style begin at the right (or at the bottom).
fn begins_late(s: &ComputedStyle, horizontal: bool) -> bool {
    let mode = s.writing_mode;
    if horizontal == (mode == WritingMode::HorizontalTb) {
        s.direction_rtl != (mode == WritingMode::SidewaysLr)
    } else {
        horizontal && matches!(mode, WritingMode::VerticalRl | WritingMode::SidewaysRl)
    }
}

/// How an item is aligned in its line, and whether so only if it isn't bigger than that.
fn effective_align(s: &ComputedStyle, around: &ComputedStyle) -> (Cross, bool) {
    // The lines go the other way than text does (`flex-start` is where they begin, `start` where that
    // does).
    let Axes { row, back, flips: (_, turned), .. } = Axes::of(around);
    // Whether the item itself would begin at the right or the bottom.
    let own = begins_late(s, !row);
    let how = crate::grid::self_alignment(s, around, 1);
    let end = match how.at {
        Align::Normal | Align::Stretch | Align::Auto => return (Cross::Stretch, false),
        Align::Center => return (Cross::Center, how.safe == Some(true)),
        Align::Baseline => return (Cross::Baseline, false),
        Align::LastBaseline => return (Cross::LastBaseline, false),
        Align::FlexEnd => true,
        Align::End => !back,
        Align::Start => back,
        Align::SelfStart => own != turned,
        Align::SelfEnd => own == turned,
        _ => false,
    };
    (if end { Cross::End } else { Cross::Start }, how.safe == Some(true))
}

#[cfg(test)]
mod tests {
    use crate::tests::laid_out;
    use crate::*;

    /// Where the elements with class `k` are in #box, and how big they are.
    fn rects(html: &str) -> Vec<[f32; 4]> {
        let css = "<!doctype html><style>body,p{margin:0} p{width:20px;height:10px;flex:none}</style>";
        let (doc, tree) = laid_out(&format!("{css}{html}"));
        let of = |k| {
            let r = element_box(&tree, &doc, k).unwrap().border;
            [r.x, r.y, r.w, r.h]
        };
        let around = of(doc.get_element_by_id("box").unwrap());
        let all = doc.descendants(doc.root()).filter(|&n| doc.attr(n, "class") == Some("k"));
        all.map(of).map(|r| [r[0] - around[0], r[1] - around[1], r[2], r[3]]).collect()
    }

    /// Where `items` are in a container with this style, 100 px wide.
    fn places(style: &str, items: &str) -> Vec<(f32, f32)> {
        let html = format!("<div id=box style='display:flex;width:100px;{style}'>{items}</div>");
        rects(&html).iter().map(|r| (r[0], r[1])).collect()
    }

    fn items(n: usize) -> String {
        "<p class=k></p>".repeat(n)
    }

    /// CSS Flexbox 1 §8.1.
    #[test]
    fn auto_margins() {
        let one = |around: &str, style: &str| {
            places(&format!("height:50px;{around}"), &format!("<p class=k style='margin:{style}'></p>"))[0]
        };
        assert_eq!(one("", "auto"), (40.0, 20.0));
        assert_eq!(one("", "0 0 0 auto"), (80.0, 0.0));
        assert_eq!(one("", "auto 0 0"), (0.0, 40.0));
        assert_eq!(one("flex-direction:column", "auto"), (40.0, 20.0));
        assert_eq!(one("flex-direction:column", "0 0 0 auto"), (80.0, 0.0));
        // They leave nothing to the alignment.
        assert_eq!(one("justify-content:end;align-items:end", "0 auto auto 0"), (0.0, 0.0));
        // Without room they are nothing, and what is too big sticks out at the end.
        assert_eq!(one("height:4px;width:10px;align-items:center", "auto"), (0.0, 0.0));
        // Several share the room: a menu with something at its end.
        let menu = "<p class=k></p><p class=k></p><p class=k style='margin-left:auto'></p>";
        assert_eq!(places("", menu), [(0.0, 0.0), (20.0, 0.0), (80.0, 0.0)]);
        let two = "<p class=k style='margin:0 auto'></p>".repeat(2);
        assert_eq!(places("", &two), [(15.0, 0.0), (65.0, 0.0)]);
    }

    /// §8.4, in two lines of 10 px each.
    #[test]
    fn align_content() {
        let lines = |how: &str| {
            let p = places(&format!("height:60px;flex-wrap:wrap;align-content:{how}"), &items(6));
            (p[0].1, p[5].1)
        };
        assert_eq!(lines("normal"), (0.0, 30.0));
        assert_eq!(lines("stretch"), (0.0, 30.0));
        assert_eq!(lines("start"), (0.0, 10.0));
        assert_eq!(lines("flex-end"), (40.0, 50.0));
        assert_eq!(lines("center"), (20.0, 30.0));
        assert_eq!(lines("space-between"), (0.0, 50.0));
        assert_eq!(lines("space-around"), (10.0, 40.0));
        assert!((lines("space-evenly").0 - 40.0 / 3.0).abs() < 0.01);
        assert_eq!(lines("center;row-gap:10px"), (15.0, 35.0));
        // Too many lines stick out on both sides, or not.
        assert_eq!(lines("center;height:10px"), (-5.0, 5.0));
        assert_eq!(lines("safe center;height:10px"), (0.0, 10.0));
        assert_eq!(lines("space-around;height:10px"), (0.0, 10.0));
        // The other way round, and in columns.
        assert_eq!(lines("flex-start;flex-wrap:wrap-reverse"), (50.0, 40.0));
        assert_eq!(lines("start;flex-wrap:wrap-reverse"), (10.0, 0.0));
        let columns = places("height:20px;flex-flow:column wrap;align-content:center", &items(4));
        assert_eq!(columns, [(30.0, 0.0), (30.0, 10.0), (50.0, 0.0), (50.0, 10.0)]);
        // It does nothing in a container that doesn't wrap.
        assert_eq!(places("height:60px;align-content:end", &items(1)), [(0.0, 0.0)]);
    }

    /// §8.3, §9.4 step 8.
    #[test]
    fn baselines() {
        // (Boxes without text stand on theirs.)
        let two = "<p class=k></p><p class=k style='height:30px;margin-bottom:5px'></p>";
        assert_eq!(places("align-items:baseline", two), [(0.0, 20.0), (20.0, 0.0)]);
        assert_eq!(places("align-items:last baseline;height:50px", two), [(0.0, 35.0), (20.0, 15.0)]);
        let html = |how: &str| {
            let text =
                "<div class=k style='font-size:40px'>x</div><div class=k style='font-size:10px'>x</div>";
            rects(&format!("<div id=box style='display:flex;align-items:{how}'>{text}</div>"))
        };
        let r = html("baseline");
        assert!(r[0][1] == 0.0 && r[1][1] > 15.0 && r[1][1] + r[1][3] < r[0][3], "{r:?}");
        assert_eq!(html("start")[1][1], 0.0);
        // The container is as high as that takes.
        let r = rects(
            "<div id=box><div class=k style='display:flex;align-items:baseline'>\
             <p style='margin-bottom:20px'></p><p style='height:30px'></p></div></div>",
        );
        assert_eq!(r[0][3], 50.0);
    }

    /// Containers that are higher for `min-height`, or not as high for `max-height`.
    #[test]
    fn limited_heights() {
        let one = |style: &str| places(style, &items(1))[0];
        assert_eq!(one("min-height:50px;align-items:center"), (0.0, 20.0));
        assert_eq!(one("min-height:50px;flex-direction:column;justify-content:center"), (0.0, 20.0));
        assert_eq!(one("min-height:50px;flex-direction:column;justify-content:end"), (0.0, 40.0));
        // A footer at the bottom.
        let page = "<div class=k style='flex:1'></div><p class=k></p>";
        let html =
            format!("<div id=box style='display:flex;flex-direction:column;min-height:90px'>{page}</div>");
        assert_eq!(rects(&html), [[0.0, 0.0, 800.0, 80.0], [0.0, 80.0, 20.0, 10.0]]);
        let columns = places("max-height:25px;flex-flow:column wrap;align-content:start", &items(3));
        assert_eq!(columns, [(0.0, 0.0), (0.0, 10.0), (20.0, 0.0)]);
    }

    /// §4.1: as if they were alone in the container.
    #[test]
    fn positioned_children() {
        let one = |around: &str, style: &str| {
            let k = format!("<p></p><p class=k style='position:absolute;{style}'></p>");
            places(&format!("height:50px;padding:5px;{around}"), &k)[0]
        };
        assert_eq!(one("", ""), (5.0, 5.0));
        assert_eq!(one("justify-content:center;align-items:center", ""), (45.0, 25.0));
        assert_eq!(one("justify-content:end;align-items:end", ""), (85.0, 45.0));
        assert_eq!(one("justify-content:space-between", ""), (5.0, 5.0));
        assert_eq!(one("justify-content:space-around", ""), (45.0, 5.0));
        assert_eq!(one("flex-direction:row-reverse", ""), (85.0, 5.0));
        assert_eq!(one("flex-direction:column;justify-content:center", "align-self:flex-end"), (85.0, 25.0));
        assert_eq!(one("position:relative;justify-content:center", "top:0"), (45.0, 0.0));
    }

    /// §9.9: how wide containers are for what is in them.
    #[test]
    fn widths_by_contents() {
        let wide = |style: &str, items: &str| {
            let k = format!("<div class=k style='display:flex;float:left;{style}'>{items}</div>");
            rects(&format!("<div id=box>{k}</div>"))[0][2]
        };
        assert_eq!(wide("gap:5px", &items(3)), 70.0);
        assert_eq!(wide("flex-direction:column", &items(3)), 20.0);
        assert_eq!(wide("width:min-content;gap:5px", &items(3)), 70.0);
        assert_eq!(wide("width:min-content;flex-wrap:wrap", &items(3)), 20.0);
        // Columns that have to wrap for their height, next to each other.
        assert_eq!(wide("flex-flow:column wrap;height:20px;column-gap:4px", &items(5)), 68.0);
        // Those that grow get what the one that wants most for its part needs.
        let grow = |flex: &str| {
            format!("<div style='flex:{flex}'><p></p></div><div style='flex:{flex}'><p style='width:50px'></p></div>")
        };
        assert_eq!(wide("", &grow("1 1 0px")), 100.0);
        // (A percentage of a width that depends on the contents is as good as `content`.)
        assert_eq!(wide("", &grow("1")), 70.0);
    }
}
