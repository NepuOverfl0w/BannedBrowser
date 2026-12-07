//! Colour-managed decoding: PNGs with embedded ICC profiles (matrix/TRC), the sRGB chunk
//! and untagged images.
use std::borrow::Cow;

use bb_image::color::{matrix_from_primaries, ColorSpace, Profile};

fn s15f16(v: f32) -> [u8; 4] {
    ((v * 65536.0).round() as i32).to_be_bytes()
}

/// A minimal ICC v4 profile: an RGB matrix/TRC model whose curves are the sRGB curve as
/// a parametric function (type 3), or one grey curve.
fn icc(matrix: Option<[[f32; 3]; 3]>) -> Vec<u8> {
    let xyz = |c: [f32; 3]| {
        let mut t = b"XYZ \0\0\0\0".to_vec();
        for v in c {
            t.extend(s15f16(v));
        }
        t
    };
    let mut para = b"para\0\0\0\0\0\x03\0\0".to_vec();
    for v in [2.4, 1.0 / 1.055, 0.055 / 1.055, 1.0 / 12.92, 0.04045] {
        para.extend(s15f16(v));
    }
    let tags: Vec<(&[u8; 4], Vec<u8>)> = match matrix {
        Some(m) => vec![
            (b"rXYZ", xyz([m[0][0], m[1][0], m[2][0]])),
            (b"gXYZ", xyz([m[0][1], m[1][1], m[2][1]])),
            (b"bXYZ", xyz([m[0][2], m[1][2], m[2][2]])),
            (b"rTRC", para.clone()),
            (b"gTRC", para.clone()),
            (b"bTRC", para),
        ],
        None => vec![(b"kTRC", b"curv\0\0\0\0\0\0\0\x01\x01\0".to_vec())],
    };
    let mut out = vec![0u8; 128];
    out[16..20].copy_from_slice(if matrix.is_some() { b"RGB " } else { b"GRAY" });
    out[20..24].copy_from_slice(b"XYZ ");
    out[36..40].copy_from_slice(b"acsp");
    out.extend((tags.len() as u32).to_be_bytes());
    let mut offset = 128 + 4 + tags.len() * 12;
    let mut data = Vec::new();
    for (sig, body) in &tags {
        out.extend(*sig);
        out.extend((offset as u32).to_be_bytes());
        out.extend((body.len() as u32).to_be_bytes());
        data.extend(body);
        while data.len() % 4 != 0 {
            data.push(0);
        }
        offset = 128 + 4 + tags.len() * 12 + data.len();
    }
    out.extend(data);
    let len = out.len() as u32;
    out[..4].copy_from_slice(&len.to_be_bytes());
    out
}

/// A 2×2 opaque PNG of one colour, with an optional iCCP profile.
fn png(rgb: [u8; 3], profile: Option<Vec<u8>>) -> Vec<u8> {
    let mut info = png::Info::with_size(2, 2);
    info.color_type = png::ColorType::Rgb;
    info.bit_depth = png::BitDepth::Eight;
    info.icc_profile = profile.map(Cow::Owned);
    let mut out = Vec::new();
    {
        let enc = png::Encoder::with_info(&mut out, info).unwrap();
        let mut w = enc.write_header().unwrap();
        w.write_image_data(&rgb.repeat(4)).unwrap();
    }
    out
}

const P3: [[f64; 2]; 3] = [[0.680, 0.320], [0.265, 0.690], [0.150, 0.060]];
const SRGB: [[f64; 2]; 3] = [[0.640, 0.330], [0.300, 0.600], [0.150, 0.060]];
const D65: [f64; 2] = [0.3127, 0.3290];

#[test]
fn a_display_p3_profile_is_parsed_and_converted_for_display() {
    let bytes = png([187, 0, 0], Some(icc(Some(matrix_from_primaries(P3, D65)))));
    let tagged = bb_image::decode_tagged(&bytes).unwrap();
    let p = tagged.profile.as_deref().expect("a Display P3 profile");
    assert!(p
        .to_xyz
        .iter()
        .flatten()
        .zip(ColorSpace::DisplayP3.profile().to_xyz.iter().flatten())
        .all(|(a, b)| (a - b).abs() < 0.001));
    // The encoded values are kept…
    assert_eq!(&tagged.pixels()[..4], &[187, 0, 0, 255]);
    // …and decode() shows them in sRGB.
    let shown = bb_image::decode(&bytes).unwrap();
    assert!(shown.profile.is_none());
    let px = &shown.pixels()[..4];
    assert!(px[0].abs_diff(205) <= 1 && px[1] == 0 && px[2] == 0 && px[3] == 255, "{px:?}");
}

#[test]
fn srgb_profiles_and_untagged_images_are_srgb() {
    let tagged =
        bb_image::decode_tagged(&png([10, 20, 30], Some(icc(Some(matrix_from_primaries(SRGB, D65))))))
            .unwrap();
    assert!(tagged.profile.is_none());
    let plain = bb_image::decode_tagged(&png([10, 20, 30], None)).unwrap();
    assert!(plain.profile.is_none());
    assert_eq!(&plain.pixels()[..4], &[10, 20, 30, 255]);
}

#[test]
fn grey_profiles_and_malformed_profiles() {
    let p = Profile::from_icc(&icc(None)).expect("a grey profile");
    // Gamma 1.0: equal channels map to Y times D50 white.
    let lin = bb_image::color::convert_color([0.5; 3], &p, ColorSpace::SrgbLinear.profile());
    assert!(lin.iter().all(|v| (v - 0.5).abs() < 0.01), "{lin:?}");
    let good = icc(Some(matrix_from_primaries(P3, D65)));
    for n in [0, 40, 100, 131, 150, good.len() - 1] {
        let _ = Profile::from_icc(&good[..n]);
    }
    let mut bad = good.clone();
    bad[36..40].copy_from_slice(b"nope");
    assert!(Profile::from_icc(&bad).is_none());
    // A broken profile leaves the image untagged rather than undecodable.
    let img = bb_image::decode_tagged(&png([1, 2, 3], Some(bad))).unwrap();
    assert!(img.profile.is_none());
}

#[test]
fn profiles_survive_their_number_form() {
    let p = Profile::from_icc(&icc(Some(matrix_from_primaries(P3, D65)))).unwrap();
    assert_eq!(Profile::from_numbers(&p.to_numbers()), Some(p));
    assert_eq!(Profile::from_numbers(&[1.0, 2.0]), None);
}
