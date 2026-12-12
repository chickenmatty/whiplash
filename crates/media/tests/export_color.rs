//! Colour correction in the export (LUTs in the filter graph, real renders)
//! and on preview frames.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;

use timeline::{ColorCorrection, FrameRate, Timeline};

fn sample(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../samples").join(name)
}

fn tmpdir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("ve-color-test-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn cc(f: impl FnOnce(&mut ColorCorrection)) -> ColorCorrection {
    let mut c = ColorCorrection::default();
    f(&mut c);
    c
}

/// RGB of pixel `(x, y)` of frame `n` of a `w`×`h` export.
fn pixel(path: &Path, w: u32, h: u32, n: u32, x: u32, y: u32) -> [u8; 3] {
    let out = Command::new(media::ffmpeg_path())
        .args(["-v", "error", "-i"])
        .arg(path)
        .args(["-vf", &format!("select=eq(n\\,{n})"), "-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "rgb24", "-"])
        .output()
        .unwrap();
    assert_eq!(out.stdout.len(), (w * h * 3) as usize, "frame {n}");
    let i = ((y * w + x) * 3) as usize;
    [out.stdout[i], out.stdout[i + 1], out.stdout[i + 2]]
}

fn near(a: [u8; 3], b: [u8; 3], tol: i32) -> bool {
    a.iter().zip(b).all(|(x, y)| (*x as i32 - y as i32).abs() <= tol)
}

fn spread(p: [u8; 3]) -> i32 {
    let (lo, hi) = (p.iter().min().unwrap(), p.iter().max().unwrap());
    (*hi as i32) - (*lo as i32)
}

#[test]
fn plan_grades_clips_with_luts_enabled_per_run() {
    let mut tl = Timeline::new(FrameRate::fps(30), 320, 180);
    let circle = tl.add_media(media::probe(&sample("transparent_circle.png")).unwrap());
    let av = tl.add_media(media::probe(&sample("av_30fps.mp4")).unwrap());
    let t = tl.add_track(None, None);
    let img = tl.add_clip(t, circle, 0, Some(30)).unwrap();
    let v = tl.add_clip(t, av, 30, Some(30)).unwrap();
    let ctx = media::ExportContext { lut_dir: PathBuf::from("/luts"), ..Default::default() };

    // Nothing graded: no conversion to RGB at all.
    let plan = media::export_plan(&tl, &ctx).unwrap();
    assert!(!plan.video.filter.contains("lut3d"), "{}", plan.video.filter);

    // A clip grade covers the whole clip: one LUT, always on.
    let warm = cc(|c| c.hue = 15.0);
    tl.set_clip_color(img, Some(warm.clone())).unwrap();
    let plan = media::export_plan(&tl, &ctx).unwrap();
    let lut = media::color::lut_path(Path::new("/luts"), &[&warm]);
    assert_eq!(plan.video.filter.matches("lut3d").count(), 1, "{}", plan.video.filter);
    assert!(plan.video.filter.contains(&format!("lut3d=file='{}':interp=tetrahedral,", lut.display())), "{}", plan.video.filter);
    // Stills with alpha are graded with their alpha.
    assert!(plan.video.filter.contains("format=gbrap"), "{}", plan.video.filter);

    // An adjustment layer over 20..40 cuts both clips into runs.
    let grey = cc(|c| c.saturation = -1.0);
    tl.add_adjustment_layer(None, None, 20, Some(20), Some(grey.clone())).unwrap();
    let plan = media::export_plan(&tl, &ctx).unwrap();
    let f = &plan.video.filter;
    // Image: 0..20 warm, 20..30 warm then grey. Video: 30..40 grey.
    assert_eq!(f.matches("lut3d").count(), 3, "{f}");
    let both = media::color::lut_path(Path::new("/luts"), &[&warm, &grey]);
    assert!(f.contains(&format!("file='{}'", both.display())), "{f}");
    assert!(f.contains("enable='between(t,0.650000,0.983333)'"), "image run 20..30: {f}");
    let only_grey = media::color::lut_path(Path::new("/luts"), &[&grey]);
    assert!(f.contains(&format!("file='{}':interp=tetrahedral:enable='between(t,0.983333,1.316667)'", only_grey.display())), "{f}");
    // The adjustment layer itself opens no input.
    assert_eq!(plan.picture_clips, 2);
    let _ = v;
}

#[test]
fn exported_grades_match_the_preview_maths() {
    let mut tl = Timeline::new(FrameRate::fps(30), 400, 400);
    let circle = tl.add_media(media::probe(&sample("transparent_circle.png")).unwrap());
    let t = tl.add_track(None, None);
    tl.add_clip(t, circle, 0, Some(30)).unwrap();
    // Source grade: darker. Adjustment layer on frames 10..20: greyscale.
    let darker = cc(|c| c.exposure = -1.0);
    tl.set_media_color(circle, Some(darker.clone())).unwrap();
    let grey = cc(|c| c.saturation = -1.0);
    tl.add_adjustment_layer(None, None, 10, Some(10), Some(grey.clone())).unwrap();

    let dir = tmpdir("grade");
    let out = dir.join("out.mp4");
    media::export(&tl, &out, &AtomicBool::new(false), |_| {}).unwrap();

    // What the preview computes for the circle's colour (r 255, g 80, b 200).
    let preview = |chain: &[&ColorCorrection]| {
        let mut img = image::RgbaImage::new(1, 1);
        img.as_mut().copy_from_slice(&[200, 80, 255, 255]); // BGRA
        let f = media::color::grade_frame(&media::VideoFrame { width: 1, height: 1, image: img }, chain);
        let p = f.image.as_raw();
        [p[2], p[1], p[0]]
    };
    let dark = preview(&[&darker]);
    let dark_grey = preview(&[&darker, &grey]);
    assert!(spread(dark_grey) <= 1, "{dark_grey:?}");

    let centre = |n| pixel(&out, 400, 400, n, 200, 200);
    // 4:2:0 and limited range cost a few levels.
    assert!(near(centre(5), dark, 16), "source grade: {:?} vs {dark:?}", centre(5));
    assert!(near(centre(15), dark_grey, 10), "adjustment layer: {:?} vs {dark_grey:?}", centre(15));
    assert!(spread(centre(15)) <= 8, "greyscale while the layer covers it: {:?}", centre(15));
    assert!(near(centre(25), dark, 16), "layer is over: {:?}", centre(25));
    // Transparent corners stay black: the grade doesn't touch the canvas.
    assert!(pixel(&out, 400, 400, 15, 4, 4).iter().all(|v| *v < 12));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn grade_frame_keeps_alpha_and_size() {
    let mut img = image::RgbaImage::new(300, 300);
    for (i, px) in img.pixels_mut().enumerate() {
        px.0 = [(i % 256) as u8, 128, 30, (i % 7) as u8];
    }
    let frame = media::VideoFrame { width: 300, height: 300, image: img };
    let light = cc(|c| c.lightness = 1.0);
    let out = media::color::grade_frame(&frame, &[&light]);
    assert_eq!((out.width, out.height), (300, 300));
    for (a, b) in frame.image.pixels().zip(out.image.pixels()) {
        assert_eq!(b.0, [255, 255, 255, a.0[3]]);
    }
    // Tone-only fast path agrees with the general path.
    let tone = cc(|c| c.contrast = 0.4);
    let fast = media::color::grade_frame(&frame, &[&tone]);
    let general = media::color::grade_frame(&frame, &[&tone, &ColorCorrection::default()]);
    assert_eq!(fast.image.as_raw(), general.image.as_raw());
}

#[test]
fn exported_colour_range_greys_only_its_hue() {
    use timeline::{ColorRange, ColorTarget};
    let mut tl = Timeline::new(FrameRate::fps(30), 400, 400);
    let circle = tl.add_media(media::probe(&sample("transparent_circle.png")).unwrap());
    let t = tl.add_track(None, None);
    let c = tl.add_clip(t, circle, 0, Some(5)).unwrap();
    // The circle is pink (r 255, g 80, b 200, hue ≈ 319°): a custom range on its hue takes the colour away.
    let hue = timeline::color::hue_of([1.0, 80.0 / 255.0, 200.0 / 255.0]).unwrap();
    let mut range = ColorRange::new(ColorTarget::Custom { hue, width: 40.0 });
    range.saturation = -1.0;
    let grade = cc(|c| c.colors = vec![range]);
    tl.set_clip_color(c, Some(grade.clone())).unwrap();
    let dir = tmpdir("range");
    let out = dir.join("out.mp4");
    media::export(&tl, &out, &AtomicBool::new(false), |_| {}).unwrap();
    let mut img = image::RgbaImage::new(1, 1);
    img.as_mut().copy_from_slice(&[200, 80, 255, 255]);
    let f = media::color::grade_frame(&media::VideoFrame { width: 1, height: 1, image: img }, &[&grade]);
    let p = f.image.as_raw();
    let preview = [p[2], p[1], p[0]];
    assert!(spread(preview) <= 2, "preview greys it: {preview:?}");
    let got = pixel(&out, 400, 400, 2, 200, 200);
    assert!(near(got, preview, 10) && spread(got) <= 8, "export {got:?} vs preview {preview:?}");
    let _ = std::fs::remove_dir_all(&dir);
}
