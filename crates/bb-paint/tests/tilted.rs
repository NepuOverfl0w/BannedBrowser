//! What is painted on planes that are turned, stretched or seen in perspective.

use bb_paint::{Color, DisplayList, Item, Paint, Plane, Radii, Rect, SoftwareCanvas, Stop};

const RED: Color = Color::rgb(255, 0, 0);

fn paint(items: Vec<Item>) -> SoftwareCanvas {
    use bb_paint::Canvas;
    let mut c = SoftwareCanvas::new(100, 100);
    c.clear(Color::WHITE);
    let list = DisplayList { items, width: 100.0, height: 100.0, background: Color::WHITE };
    bb_paint::render(&list, &mut c, (0.0, 0.0), 1.0);
    c
}

fn at(c: &SoftwareCanvas, x: usize, y: usize) -> [u8; 3] {
    let i = (y * c.w as usize + x) * 4;
    [c.pixels[i], c.pixels[i + 1], c.pixels[i + 2]]
}

/// Turned by `deg` around (50, 50).
fn turned(deg: f64) -> Plane {
    let (s, c) = deg.to_radians().sin_cos();
    let turn = Plane { m: [[c, -s, 0.0], [s, c, 0.0], [0.0, 0.0, 1.0]] };
    Plane::translate(50.0, 50.0).after(&turn).after(&Plane::translate(-50.0, -50.0))
}

fn on(p: Plane, items: Vec<Item>) -> Vec<Item> {
    let mut out = vec![Item::PushTransform(p)];
    out.extend(items);
    out.push(Item::PopTransform);
    out
}

#[test]
fn a_turned_square_is_a_diamond() {
    let c = paint(on(turned(45.0), vec![Item::Rect { rect: Rect::new(30.0, 30.0, 40.0, 40.0), color: RED }]));
    assert_eq!(at(&c, 50, 50), [255, 0, 0]);
    assert_eq!(at(&c, 50, 25), [255, 0, 0], "its corner points up");
    assert_eq!(at(&c, 32, 32), [255; 3], "and isn't where it was");
}

#[test]
fn clips_and_gradients_turn_too() {
    let stops = vec![Stop { offset: 0.0, color: RED }, Stop { offset: 1.0, color: Color::rgb(0, 0, 255) }];
    let paint_ = Paint::Linear { x0: 0.0, y0: 0.0, x1: 100.0, y1: 0.0, stops, repeating: false };
    let all = Rect::new(0.0, 0.0, 100.0, 100.0);
    let c = paint(on(
        turned(90.0),
        vec![
            Item::PushClip { rect: Rect::new(0.0, 0.0, 100.0, 50.0), radii: None },
            Item::Gradient { rect: all, radii: Radii::default(), paint: paint_ },
            Item::PopClip,
        ],
    ));
    // What was the upper half is the right one, and what went to the right goes down.
    assert_eq!(at(&c, 25, 50), [255; 3]);
    let (top, bottom) = (at(&c, 75, 5), at(&c, 75, 95));
    assert!(top[0] > 230 && top[2] < 25 && bottom[0] < 25 && bottom[2] > 230, "{top:?} {bottom:?}");
}

#[test]
fn images_and_shadows() {
    let pixels = [[255, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255], [0, 0, 0, 255]].concat();
    let image = bb_paint::ImageData { width: 2, height: 2, pixels: std::sync::Arc::new(pixels) };
    let r = Rect::new(30.0, 30.0, 40.0, 40.0);
    let c = paint(on(
        turned(90.0),
        vec![
            Item::Shadow {
                rect: r.inset(-10.0, -10.0, -10.0, -10.0),
                radii: Radii::default(),
                blur: 0.0,
                color: Color::rgb(9, 9, 9),
                box_rect: r,
                box_radii: Radii::default(),
            },
            Item::Image { image, dst: r, clip: r, opacity: 1.0, smooth: false },
        ],
    ));
    // Clockwise by a quarter: the first pixel is at the right.
    assert_eq!(at(&c, 60, 40), [255, 0, 0]);
    assert_eq!(at(&c, 60, 60), [0, 255, 0]);
    assert_eq!(at(&c, 40, 40), [0, 0, 255]);
    let shadow = at(&c, 25, 50);
    assert!(shadow[0] < 12, "{shadow:?}");
    assert_eq!(at(&c, 15, 50), [255; 3]);
}

#[test]
fn perspective_makes_the_far_side_smaller() {
    // Leaning away at the top.
    let p = Plane { m: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, -0.005, 1.5]] };
    let p = Plane::translate(50.0, 50.0).after(&p).after(&Plane::translate(-50.0, -50.0));
    let c = paint(on(p, vec![Item::Rect { rect: Rect::new(0.0, 0.0, 100.0, 100.0), color: RED }]));
    let wide = |y: usize| (0..100).filter(|&x| at(&c, x, y) == [255, 0, 0]).count();
    assert!(wide(25) + 5 < wide(75), "{} {}", wide(25), wide(75));
}

#[test]
fn a_plane_seen_from_its_edge_shows_nothing() {
    let flat = Plane { m: [[0.0, 0.0, 50.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]] };
    let all = Rect::new(0.0, 0.0, 100.0, 100.0);
    let mut items = on(
        flat,
        vec![Item::PushClip { rect: all, radii: None }, Item::Rect { rect: all, color: RED }, Item::PopClip],
    );
    items.push(Item::Rect { rect: Rect::new(0.0, 0.0, 10.0, 10.0), color: RED });
    let c = paint(items);
    assert_eq!(at(&c, 50, 50), [255; 3]);
    assert_eq!(at(&c, 5, 5), [255, 0, 0], "the clip is gone");
}

#[test]
fn upright_planes_stay_crisp() {
    let r = Rect::new(10.0, 10.0, 10.0, 10.0);
    let c = paint(on(Plane::upright(2.0, 0.3, 0.3), vec![Item::Rect { rect: r, color: RED }]));
    assert_eq!((at(&c, 19, 20), at(&c, 20, 20), at(&c, 39, 39), at(&c, 40, 40)), {
        ([255; 3], [255, 0, 0], [255, 0, 0], [255; 3])
    });
}

#[test]
fn turned_text_has_ink() {
    let mut fs = bb_text::FontSystem::lock();
    let fonts = fs.resolve(&["sans-serif".to_string()], 400, false);
    let shaped = fs.shape("H", &fonts, 60.0);
    drop(fs);
    let glyphs = shaped.glyphs.iter().map(|g| (g.font, g.id, 30.0, 70.0)).collect();
    let run = bb_paint::GlyphRun { glyphs, size: 60.0, color: Color::BLACK, bold: false, italic: false };
    let ink = |c: &SoftwareCanvas| c.pixels.chunks(4).filter(|p| p[0] < 128).count() as i32;
    let (straight, tilted) =
        (paint(vec![Item::Text(run.clone())]), paint(on(turned(30.0), vec![Item::Text(run)])));
    let (a, b) = (ink(&straight), ink(&tilted));
    assert!(a > 200 && (a - b).abs() < a / 10, "{a} {b}");
}

#[test]
fn the_sides_of_a_round_border_have_their_own_colors() {
    use bb_paint::display::{BorderSide, BorderStyle};
    let side = |color| Some(BorderSide { width: 10.0, color, style: BorderStyle::Solid });
    let (blue, rect) = (Color::rgb(0, 0, 255), Rect::new(10.0, 10.0, 80.0, 80.0));
    let radii = Radii::uniform(40.0);
    let ring = |sides| paint(vec![Item::Border { rect, radii, sides }]);
    let c = ring([side(RED), side(blue), side(blue), side(blue)]);
    let ([r, b], white) = ([[255, 0, 0], [0, 0, 255]], [255; 3]);
    // The sides meet halfway around the corners.
    assert_eq!([at(&c, 50, 15), at(&c, 30, 22), at(&c, 22, 30)], [r, r, b]);
    assert_eq!([at(&c, 15, 50), at(&c, 85, 50), at(&c, 50, 85)], [b; 3]);
    assert_eq!([at(&c, 50, 50), at(&c, 12, 12)], [white; 2]);
    // With one side, that is all there is.
    let c = ring([side(RED), None, None, None]);
    assert_eq!([at(&c, 50, 15), at(&c, 15, 50), at(&c, 50, 88)], [r, white, white]);
}
