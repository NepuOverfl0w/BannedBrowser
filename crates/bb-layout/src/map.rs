//! Client-side image maps (HTML §4.8.14): the areas of `<map>` over an `<img usemap>`.

use bb_dom::{Document, NodeId};

use crate::LayoutTree;

/// The `<area>` of the map of image `img` at page point (x, y), the first one if there are more.
/// (`None` as well if `img` is something else.)
pub fn area_at(tree: &LayoutTree, doc: &Document, img: NodeId, x: f32, y: f32) -> Option<NodeId> {
    if !doc.is_html(img, "img") {
        return None;
    }
    // The rules for parsing a hash-name reference (§2.4.6): what is after the first "#".
    let (_, name) = doc.attr(img, "usemap")?.split_once('#').filter(|(_, name)| !name.is_empty())?;
    let maps = doc.descendants(Document::ROOT).filter(|&n| doc.is_html(n, "map"));
    let mut maps = maps.filter(|&n| [doc.attr(n, "name"), doc.attr(n, "id")].contains(&Some(name)));
    let map = maps.next()?;
    let at = tree.point_in(img, x, y)?;
    doc.descendants(map).find(|&n| doc.is_html(n, "area") && is_in(doc, n, at))
}

/// Whether (x, y) in an image is in the shape of `area` (§4.8.14.2).
fn is_in(doc: &Document, area: NodeId, (x, y): (f32, f32)) -> bool {
    let shape = doc.attr(area, "shape").unwrap_or("rect").to_ascii_lowercase();
    if shape == "default" {
        return true;
    }
    // (Nearly the rules for parsing a list of floating-point numbers, §2.4.4.5.)
    let between = |c: char| c.is_ascii_whitespace() || c == ',' || c == ';';
    let coords = doc.attr(area, "coords").unwrap_or("").split(between).filter(|v| !v.is_empty());
    let coords: Vec<f32> = coords.map(|v| v.parse().unwrap_or(0.0)).collect();
    match (shape.as_str(), coords.as_slice()) {
        ("circle" | "circ", &[cx, cy, r, ..]) => r > 0.0 && (x - cx).powi(2) + (y - cy).powi(2) <= r * r,
        ("poly" | "polygon", c) if c.len() >= 6 => {
            // By the even-odd rule.
            let points: Vec<(f32, f32)> = c.chunks_exact(2).map(|p| (p[0], p[1])).collect();
            let sides = points.iter().zip(points.iter().cycle().skip(1));
            let crosses = |&(&(ax, ay), &(bx, by)): &(&(f32, f32), &(f32, f32))| {
                (ay > y) != (by > y) && x < (bx - ax) * (y - ay) / (by - ay) + ax
            };
            sides.filter(crosses).count() % 2 == 1
        }
        ("circle" | "circ" | "poly" | "polygon", _) => false,
        (_, &[ax, ay, bx, by, ..]) => {
            (ax.min(bx)..ax.max(bx)).contains(&x) && (ay.min(by)..ay.max(by)).contains(&y)
        }
        _ => false,
    }
}
