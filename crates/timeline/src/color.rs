//! Colour correction: the parameters stored in the document and the pure
//! maths that turns them into pixels.
//!
//! A [`ColorCorrection`] works on gamma-encoded RGB in `0..=1` (what the
//! preview decodes and what an 8-bit export carries) in three stages:
//!
//! 1. **Tone**, per channel: exposure (in linear light), contrast around
//!    mid grey, highlights and shadows, then the master curve and the
//!    channel's own curve.
//! 2. **Colour**: a 3×3 matrix that rotates the hue around the grey axis
//!    and scales saturation (Rec. 709 luma weights, so greys stay grey).
//! 3. **Colour ranges** ("HSL" / selective colour): each [`ColorRange`]
//!    shifts hue, saturation and lightness of the pixels whose hue is near
//!    its target, with a smooth falloff and greys left alone.
//! 4. **Lightness**: mixes towards white (positive) or black (negative).
//!
//! The preview applies [`Grade`] (stage 1 as a 256-entry table per
//! channel) to 8-bit frames; the export samples [`eval_chain`] into a 3D
//! LUT for ffmpeg's `lut3d`. Both evaluate the same functions.
//!
//! Every field defaults to "no change", so `ColorCorrection::default()` is
//! the identity and a project file only needs the fields it changes.

use serde::{Deserialize, Serialize};

/// Most points one curve may have.
pub const MAX_CURVE_POINTS: usize = 16;

/// Most colour ranges one correction may have.
pub const MAX_COLOR_RANGES: usize = 16;

/// Full width (degrees of hue) of the preset ranges. Presets are 60° apart
/// with a raised-cosine falloff, so neighbouring presets sum to 1.
pub const PRESET_WIDTH: f32 = 120.0;

/// Allowed full width of a custom range, in degrees of hue.
pub const WIDTH_RANGE: (f32, f32) = (10.0, 180.0);

/// Width a new custom range starts with.
pub const DEFAULT_CUSTOM_WIDTH: f32 = 60.0;

/// Allowed range of each slider-like field, `(min, max)`.
pub const EXPOSURE_RANGE: (f32, f32) = (-4.0, 4.0);
pub const UNIT_RANGE: (f32, f32) = (-1.0, 1.0);
pub const HUE_RANGE: (f32, f32) = (-180.0, 180.0);

/// One control point of a curve, both coordinates in `0..=1`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct CurvePoint {
    pub x: f32,
    pub y: f32,
}

impl CurvePoint {
    pub fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }
}

/// A tone curve through its points (sorted by `x`, strictly increasing),
/// interpolated with a monotone cubic so it never overshoots. Before the
/// first point and after the last the curve is flat. An empty curve is the
/// identity.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Curve(pub Vec<CurvePoint>);

impl Curve {
    /// True if the curve maps every value to itself.
    pub fn is_identity(&self) -> bool {
        self.0.is_empty() || (self.0.len() == 2 && self.0[0] == CurvePoint::new(0.0, 0.0) && self.0[1] == CurvePoint::new(1.0, 1.0))
    }

    /// The points the curve is drawn through, with the identity's two end
    /// points when it is empty.
    pub fn points(&self) -> Vec<CurvePoint> {
        if self.0.is_empty() { vec![CurvePoint::new(0.0, 0.0), CurvePoint::new(1.0, 1.0)] } else { self.0.clone() }
    }

    fn validate(&self, name: &str) -> Result<(), String> {
        let p = &self.0;
        if p.is_empty() {
            return Ok(());
        }
        if p.len() < 2 {
            return Err(format!("{name} curve needs at least 2 points"));
        }
        if p.len() > MAX_CURVE_POINTS {
            return Err(format!("{name} curve has more than {MAX_CURVE_POINTS} points"));
        }
        for q in p {
            if !(q.x.is_finite() && q.y.is_finite() && (0.0..=1.0).contains(&q.x) && (0.0..=1.0).contains(&q.y)) {
                return Err(format!("{name} curve points must be within 0..1"));
            }
        }
        if p.windows(2).any(|w| w[1].x <= w[0].x) {
            return Err(format!("{name} curve points must have strictly increasing x"));
        }
        Ok(())
    }

    /// Curve value at `x` (`0..=1`).
    pub fn eval(&self, x: f32) -> f32 {
        if self.is_identity() {
            return x;
        }
        let p = &self.0;
        let n = p.len();
        if x <= p[0].x {
            return p[0].y;
        }
        if x >= p[n - 1].x {
            return p[n - 1].y;
        }
        let i = p.partition_point(|q| q.x <= x) - 1;
        let tangents = self.tangents();
        let (a, b) = (p[i], p[i + 1]);
        let h = b.x - a.x;
        let t = (x - a.x) / h;
        let (t2, t3) = (t * t, t * t * t);
        let h00 = 2.0 * t3 - 3.0 * t2 + 1.0;
        let h10 = t3 - 2.0 * t2 + t;
        let h01 = -2.0 * t3 + 3.0 * t2;
        let h11 = t3 - t2;
        (h00 * a.y + h10 * h * tangents[i] + h01 * b.y + h11 * h * tangents[i + 1]).clamp(0.0, 1.0)
    }

    /// Fritsch–Carlson tangents: a cubic Hermite spline through the points
    /// that is monotone wherever the points are.
    fn tangents(&self) -> Vec<f32> {
        let p = &self.0;
        let n = p.len();
        let d: Vec<f32> = p.windows(2).map(|w| (w[1].y - w[0].y) / (w[1].x - w[0].x)).collect();
        let mut m = vec![0.0f32; n];
        m[0] = d[0];
        m[n - 1] = d[n - 2];
        for i in 1..n - 1 {
            m[i] = if d[i - 1] * d[i] <= 0.0 { 0.0 } else { (d[i - 1] + d[i]) / 2.0 };
        }
        for i in 0..n - 1 {
            if d[i] == 0.0 {
                m[i] = 0.0;
                m[i + 1] = 0.0;
                continue;
            }
            let (a, b) = (m[i] / d[i], m[i + 1] / d[i]);
            let s = a * a + b * b;
            if s > 9.0 {
                let tau = 3.0 / s.sqrt();
                m[i] = tau * a * d[i];
                m[i + 1] = tau * b * d[i];
            }
        }
        m
    }
}

/// Master and per-channel tone curves.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Curves {
    #[serde(skip_serializing_if = "Curve::is_identity")]
    pub master: Curve,
    #[serde(skip_serializing_if = "Curve::is_identity")]
    pub red: Curve,
    #[serde(skip_serializing_if = "Curve::is_identity")]
    pub green: Curve,
    #[serde(skip_serializing_if = "Curve::is_identity")]
    pub blue: Curve,
}

impl Curves {
    pub fn is_identity(&self) -> bool {
        self.master.is_identity() && self.red.is_identity() && self.green.is_identity() && self.blue.is_identity()
    }

    /// Curve by channel: 0 = master, 1 = red, 2 = green, 3 = blue.
    pub fn channel(&self, i: usize) -> &Curve {
        match i {
            1 => &self.red,
            2 => &self.green,
            3 => &self.blue,
            _ => &self.master,
        }
    }

    pub fn channel_mut(&mut self, i: usize) -> &mut Curve {
        match i {
            1 => &mut self.red,
            2 => &mut self.green,
            3 => &mut self.blue,
            _ => &mut self.master,
        }
    }
}

/// The six standard hue ranges.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColorPreset {
    Reds,
    Yellows,
    Greens,
    Cyans,
    Blues,
    Magentas,
}

impl ColorPreset {
    pub const ALL: [ColorPreset; 6] =
        [ColorPreset::Reds, ColorPreset::Yellows, ColorPreset::Greens, ColorPreset::Cyans, ColorPreset::Blues, ColorPreset::Magentas];

    pub fn name(self) -> &'static str {
        match self {
            ColorPreset::Reds => "Reds",
            ColorPreset::Yellows => "Yellows",
            ColorPreset::Greens => "Greens",
            ColorPreset::Cyans => "Cyans",
            ColorPreset::Blues => "Blues",
            ColorPreset::Magentas => "Magentas",
        }
    }

    /// Centre hue in degrees.
    pub fn hue(self) -> f32 {
        60.0 * ColorPreset::ALL.iter().position(|p| *p == self).unwrap_or(0) as f32
    }
}

/// Which pixels a [`ColorRange`] affects. JSON: `"reds"` for a preset, or
/// `{"hue":25,"width":60}` for a custom range (centre and full width in
/// degrees of hue).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ColorTarget {
    Preset(ColorPreset),
    Custom { hue: f32, width: f32 },
}

impl ColorTarget {
    pub fn center(self) -> f32 {
        match self {
            ColorTarget::Preset(p) => p.hue(),
            ColorTarget::Custom { hue, .. } => hue,
        }
    }

    pub fn width(self) -> f32 {
        match self {
            ColorTarget::Preset(_) => PRESET_WIDTH,
            ColorTarget::Custom { width, .. } => width,
        }
    }

    /// How much a pixel of hue `h` (degrees) belongs to the range, `0..=1`.
    pub fn weight(self, h: f32) -> f32 {
        let d = (h - self.center()).rem_euclid(360.0);
        let d = d.min(360.0 - d);
        let t = d / (self.width() / 2.0);
        if t >= 1.0 { 0.0 } else { 0.5 * (1.0 + (std::f32::consts::PI * t).cos()) }
    }
}

/// Hue, saturation and lightness changes for the pixels of one hue range.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct ColorRange {
    pub target: ColorTarget,
    /// Hue shift in degrees (`-180..=180`).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub hue: f32,
    /// Saturation change (`-1..=1`): -1 removes the colour.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub saturation: f32,
    /// Lightness change (`-1..=1`): towards white (+) or black (−).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub lightness: f32,
}

impl ColorRange {
    pub fn new(target: ColorTarget) -> Self {
        Self { target, hue: 0.0, saturation: 0.0, lightness: 0.0 }
    }

    /// True if it changes nothing.
    pub fn is_zero(&self) -> bool {
        self.hue == 0.0 && self.saturation == 0.0 && self.lightness == 0.0
    }

    fn validate(&self) -> Result<(), String> {
        let ok = |v: f32, (lo, hi): (f32, f32)| v.is_finite() && v >= lo && v <= hi;
        if !ok(self.hue, HUE_RANGE) || !ok(self.saturation, UNIT_RANGE) || !ok(self.lightness, UNIT_RANGE) {
            return Err("colour range hue must be within -180..180, saturation and lightness within -1..1".into());
        }
        if let ColorTarget::Custom { hue, width } = self.target {
            if !(hue.is_finite() && (0.0..360.0).contains(&hue)) {
                return Err(format!("custom colour range hue must be within 0..360 (got {hue})"));
            }
            if !ok(width, WIDTH_RANGE) {
                return Err(format!("custom colour range width must be within {}..{} (got {width})", WIDTH_RANGE.0, WIDTH_RANGE.1));
            }
        }
        Ok(())
    }
}

/// Colour correction of a clip, of every clip of a media item, or of an
/// adjustment layer. JSON: `{"exposure":0.5,"saturation":-0.2,
/// "curves":{"master":[{"x":0,"y":0.05},{"x":1,"y":1}]}}`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ColorCorrection {
    /// Exposure in stops (`-4..=4`), applied in linear light.
    #[serde(skip_serializing_if = "is_zero")]
    pub exposure: f32,
    /// Contrast around mid grey (`-1..=1`): ±1 scales by 4× or ¼.
    #[serde(skip_serializing_if = "is_zero")]
    pub contrast: f32,
    /// Brightens (positive) or recovers (negative) the bright tones (`-1..=1`).
    #[serde(skip_serializing_if = "is_zero")]
    pub highlights: f32,
    /// Lifts (positive) or deepens (negative) the dark tones (`-1..=1`).
    #[serde(skip_serializing_if = "is_zero")]
    pub shadows: f32,
    #[serde(skip_serializing_if = "Curves::is_identity")]
    pub curves: Curves,
    /// Hue rotation in degrees (`-180..=180`).
    #[serde(skip_serializing_if = "is_zero")]
    pub hue: f32,
    /// Saturation change (`-1..=1`): -1 is greyscale, 1 doubles it.
    #[serde(skip_serializing_if = "is_zero")]
    pub saturation: f32,
    /// Mix towards white (positive) or black (negative), `-1..=1`.
    #[serde(skip_serializing_if = "is_zero")]
    pub lightness: f32,
    /// Hue-range adjustments, applied after hue/saturation and before
    /// lightness. At most one entry per preset.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub colors: Vec<ColorRange>,
}

fn is_zero(v: &f32) -> bool {
    *v == 0.0
}

/// Names and ranges of the scalar fields, in panel order. Lets the UI and
/// the CLI address them generically.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Param {
    Exposure,
    Contrast,
    Highlights,
    Shadows,
    Hue,
    Saturation,
    Lightness,
}

impl Param {
    pub const ALL: [Param; 7] =
        [Param::Exposure, Param::Contrast, Param::Highlights, Param::Shadows, Param::Hue, Param::Saturation, Param::Lightness];

    pub fn name(self) -> &'static str {
        match self {
            Param::Exposure => "Exposure",
            Param::Contrast => "Contrast",
            Param::Highlights => "Highlights",
            Param::Shadows => "Shadows",
            Param::Hue => "Hue",
            Param::Saturation => "Saturation",
            Param::Lightness => "Lightness",
        }
    }

    pub fn range(self) -> (f32, f32) {
        match self {
            Param::Exposure => EXPOSURE_RANGE,
            Param::Hue => HUE_RANGE,
            _ => UNIT_RANGE,
        }
    }
}

impl ColorCorrection {
    /// True if it changes nothing and holds nothing worth keeping: a custom
    /// colour range counts even at zero (the user picked its colour), a
    /// preset at zero doesn't.
    pub fn is_identity(&self) -> bool {
        Param::ALL.iter().all(|p| self.get(*p) == 0.0)
            && self.curves.is_identity()
            && self.colors.iter().all(|r| r.is_zero() && matches!(r.target, ColorTarget::Preset(_)))
    }

    /// The range for a preset, if the correction has one.
    pub fn preset(&self, p: ColorPreset) -> Option<&ColorRange> {
        self.colors.iter().find(|r| r.target == ColorTarget::Preset(p))
    }

    /// The range for a preset, added (at zero) if missing.
    pub fn preset_mut(&mut self, p: ColorPreset) -> &mut ColorRange {
        let i = match self.colors.iter().position(|r| r.target == ColorTarget::Preset(p)) {
            Some(i) => i,
            None => {
                self.colors.push(ColorRange::new(ColorTarget::Preset(p)));
                self.colors.len() - 1
            }
        };
        &mut self.colors[i]
    }

    /// Drops preset ranges that change nothing (custom ones are kept).
    pub fn tidy(&mut self) {
        self.colors.retain(|r| !(r.is_zero() && matches!(r.target, ColorTarget::Preset(_))));
    }

    pub fn get(&self, p: Param) -> f32 {
        match p {
            Param::Exposure => self.exposure,
            Param::Contrast => self.contrast,
            Param::Highlights => self.highlights,
            Param::Shadows => self.shadows,
            Param::Hue => self.hue,
            Param::Saturation => self.saturation,
            Param::Lightness => self.lightness,
        }
    }

    /// Sets a field, clamped to its range.
    pub fn set(&mut self, p: Param, v: f32) {
        let (lo, hi) = p.range();
        let v = if v.is_finite() { v.clamp(lo, hi) } else { 0.0 };
        *match p {
            Param::Exposure => &mut self.exposure,
            Param::Contrast => &mut self.contrast,
            Param::Highlights => &mut self.highlights,
            Param::Shadows => &mut self.shadows,
            Param::Hue => &mut self.hue,
            Param::Saturation => &mut self.saturation,
            Param::Lightness => &mut self.lightness,
        } = v;
    }

    /// Checks every field is finite and in range and the curves are well
    /// formed.
    pub fn validate(&self) -> Result<(), String> {
        for p in Param::ALL {
            let (lo, hi) = p.range();
            let v = self.get(p);
            if !v.is_finite() || v < lo || v > hi {
                return Err(format!("{} must be within {lo}..{hi} (got {v})", p.name().to_lowercase()));
            }
        }
        for (i, name) in ["master", "red", "green", "blue"].iter().enumerate() {
            self.curves.channel(i).validate(name)?;
        }
        if self.colors.len() > MAX_COLOR_RANGES {
            return Err(format!("at most {MAX_COLOR_RANGES} colour ranges"));
        }
        for (i, r) in self.colors.iter().enumerate() {
            r.validate()?;
            if let ColorTarget::Preset(p) = r.target
                && self.colors[..i].iter().any(|q| q.target == r.target)
            {
                return Err(format!("the {} range appears twice", p.name().to_lowercase()));
            }
        }
        Ok(())
    }

    /// Per-channel tone function (stage 1) for channel 0 = R, 1 = G, 2 = B.
    pub fn tone(&self, channel: usize, v: f32) -> f32 {
        let mut v = v.clamp(0.0, 1.0);
        if self.exposure != 0.0 {
            v = linear_to_srgb(srgb_to_linear(v) * self.exposure.exp2());
        }
        if self.contrast != 0.0 {
            v = 0.5 + (v - 0.5) * (2.0 * self.contrast).exp2();
        }
        if self.highlights != 0.0 || self.shadows != 0.0 {
            let u = v.clamp(0.0, 1.0);
            // Bumps peaking at 2/3 (highlights) and 1/3 (shadows), zero at black and white.
            let hi = 6.75 * u * u * (1.0 - u);
            let lo = 6.75 * u * (1.0 - u) * (1.0 - u);
            v = u + 0.25 * (self.highlights * hi + self.shadows * lo);
        }
        v = self.curves.master.eval(v.clamp(0.0, 1.0));
        let own = self.curves.channel(channel + 1);
        own.eval(v).clamp(0.0, 1.0)
    }

    /// Stage 2: hue rotation and saturation as one row-major matrix.
    pub fn matrix(&self) -> [[f32; 3]; 3] {
        let (lr, lg, lb) = (0.2126f32, 0.7152f32, 0.0722f32);
        // Hue rotation around the luma axis (as in SVG `feColorMatrix hueRotate`).
        let (s, c) = self.hue.to_radians().sin_cos();
        let hue = [
            [lr + c * (1.0 - lr) - s * lr, lg - c * lg - s * lg, lb - c * lb + s * (1.0 - lb)],
            [lr - c * lr + s * 0.143, lg + c * (1.0 - lg) + s * 0.140, lb - c * lb - s * 0.283],
            [lr - c * lr - s * (1.0 - lr), lg - c * lg + s * lg, lb + c * (1.0 - lb) + s * lb],
        ];
        let k = 1.0 + self.saturation;
        let sat = [
            [lr + (1.0 - lr) * k, lg - lg * k, lb - lb * k],
            [lr - lr * k, lg + (1.0 - lg) * k, lb - lb * k],
            [lr - lr * k, lg - lg * k, lb + (1.0 - lb) * k],
        ];
        mul(&sat, &hue)
    }

    /// Stage 3 on one channel value.
    pub fn light(&self, v: f32) -> f32 {
        let l = self.lightness;
        let v = v.clamp(0.0, 1.0);
        if l >= 0.0 { v + (1.0 - v) * l } else { v * (1.0 + l) }
    }

    /// The whole correction on one RGB triple (`0..=1`).
    pub fn eval(&self, rgb: [f32; 3]) -> [f32; 3] {
        Grade::new(self).eval(rgb)
    }
}

/// Stage 3: hue-range adjustments on one RGB triple.
pub fn apply_ranges(ranges: &[ColorRange], rgb: [f32; 3]) -> [f32; 3] {
    let rgb = rgb.map(|v| v.clamp(0.0, 1.0));
    let max = rgb[0].max(rgb[1]).max(rgb[2]);
    let min = rgb[0].min(rgb[1]).min(rgb[2]);
    let chroma = max - min;
    // Greys have no hue: leave them (and nearly-greys, gradually) alone.
    let colourful = smoothstep(0.02, 0.12, chroma);
    if colourful == 0.0 {
        return rgb;
    }
    let [h, s, l] = rgb_to_hsl(rgb);
    let (mut dh, mut ds, mut dl) = (0.0, 0.0, 0.0);
    for r in ranges {
        let w = r.target.weight(h) * colourful;
        dh += w * r.hue;
        ds += w * r.saturation;
        dl += w * r.lightness;
    }
    if dh == 0.0 && ds == 0.0 && dl == 0.0 {
        return rgb;
    }
    let s = (s * (1.0 + ds)).clamp(0.0, 1.0);
    let l = if dl >= 0.0 { l + (1.0 - l) * dl } else { l * (1.0 + dl) }.clamp(0.0, 1.0);
    hsl_to_rgb([(h + dh).rem_euclid(360.0), s, l])
}

fn smoothstep(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// RGB (`0..=1`) → (hue in degrees, saturation, lightness).
pub fn rgb_to_hsl([r, g, b]: [f32; 3]) -> [f32; 3] {
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) / 2.0;
    let c = max - min;
    if c <= 0.0 {
        return [0.0, 0.0, l];
    }
    let s = c / (1.0 - (2.0 * l - 1.0).abs()).max(1e-6);
    let h = if max == r {
        60.0 * ((g - b) / c).rem_euclid(6.0)
    } else if max == g {
        60.0 * ((b - r) / c + 2.0)
    } else {
        60.0 * ((r - g) / c + 4.0)
    };
    [h, s.min(1.0), l]
}

/// (hue in degrees, saturation, lightness) → RGB (`0..=1`).
pub fn hsl_to_rgb([h, s, l]: [f32; 3]) -> [f32; 3] {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let hp = h.rem_euclid(360.0) / 60.0;
    let x = c * (1.0 - (hp.rem_euclid(2.0) - 1.0).abs());
    let (r, g, b) = match hp as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c / 2.0;
    [r + m, g + m, b + m]
}

/// Hue of a colour in degrees, or `None` if it is too grey to have one.
pub fn hue_of(rgb: [f32; 3]) -> Option<f32> {
    let max = rgb[0].max(rgb[1]).max(rgb[2]);
    let min = rgb[0].min(rgb[1]).min(rgb[2]);
    (max - min >= 0.04).then(|| rgb_to_hsl(rgb)[0])
}

/// Parses `#rgb`, `#rrggbb` (the `#` is optional) into RGB `0..=1`.
pub fn parse_hex(s: &str) -> Option<[f32; 3]> {
    let s = s.trim().trim_start_matches('#');
    let v = |t: &str| u8::from_str_radix(t, 16).ok().map(|n| n as f32 / 255.0);
    match s.len() {
        6 => Some([v(&s[0..2])?, v(&s[2..4])?, v(&s[4..6])?]),
        3 => {
            let d = |i: usize| v(&s[i..i + 1].repeat(2));
            Some([d(0)?, d(1)?, d(2)?])
        }
        _ => None,
    }
}

/// `#rrggbb` of an RGB colour in `0..=1`.
pub fn to_hex(rgb: [f32; 3]) -> String {
    let [r, g, b] = rgb.map(to_u8);
    format!("#{r:02x}{g:02x}{b:02x}")
}

fn mul(a: &[[f32; 3]; 3], b: &[[f32; 3]; 3]) -> [[f32; 3]; 3] {
    let mut out = [[0.0; 3]; 3];
    for (i, row) in out.iter_mut().enumerate() {
        for (j, v) in row.iter_mut().enumerate() {
            *v = (0..3).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    out
}

pub fn srgb_to_linear(v: f32) -> f32 {
    if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
}

pub fn linear_to_srgb(v: f32) -> f32 {
    let v = v.max(0.0);
    if v <= 0.003_130_8 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 }
}

/// A correction prepared for fast evaluation: the tone stage tabulated at
/// the 256 8-bit input levels, plus the colour matrix and lightness.
#[derive(Clone, Debug)]
pub struct Grade {
    source: ColorCorrection,
    /// `tone[channel][level]`, channel 0 = R.
    pub tone: [[f32; 256]; 3],
    /// `None` when hue and saturation are untouched.
    pub matrix: Option<[[f32; 3]; 3]>,
    /// Colour ranges that change something.
    pub ranges: Vec<ColorRange>,
    pub lightness: f32,
}

impl Grade {
    pub fn new(cc: &ColorCorrection) -> Self {
        let mut tone = [[0.0f32; 256]; 3];
        for (ch, table) in tone.iter_mut().enumerate() {
            for (i, v) in table.iter_mut().enumerate() {
                *v = cc.tone(ch, i as f32 / 255.0);
            }
        }
        let matrix = (cc.hue != 0.0 || cc.saturation != 0.0).then(|| cc.matrix());
        let ranges = cc.colors.iter().filter(|r| !r.is_zero()).copied().collect();
        Self { source: cc.clone(), tone, matrix, ranges, lightness: cc.lightness }
    }

    pub fn correction(&self) -> &ColorCorrection {
        &self.source
    }

    /// Stages 2 and 3 on a toned RGB triple.
    #[inline]
    pub fn finish(&self, [r, g, b]: [f32; 3]) -> [f32; 3] {
        let [r, g, b] = match &self.matrix {
            Some(m) => [
                m[0][0] * r + m[0][1] * g + m[0][2] * b,
                m[1][0] * r + m[1][1] * g + m[1][2] * b,
                m[2][0] * r + m[2][1] * g + m[2][2] * b,
            ],
            None => [r, g, b],
        };
        let [r, g, b] = if self.ranges.is_empty() { [r, g, b] } else { apply_ranges(&self.ranges, [r, g, b]) };
        let l = self.lightness;
        let light = |v: f32| {
            let v = v.clamp(0.0, 1.0);
            if l >= 0.0 { v + (1.0 - v) * l } else { v * (1.0 + l) }
        };
        [light(r), light(g), light(b)]
    }

    /// The correction on an RGB triple in `0..=1` (exact, not tabulated).
    pub fn eval(&self, [r, g, b]: [f32; 3]) -> [f32; 3] {
        let cc = &self.source;
        self.finish([cc.tone(0, r), cc.tone(1, g), cc.tone(2, b)])
    }

    /// The correction on an 8-bit RGB triple, using the tables. Matches
    /// [`eval`](Self::eval) at the 256 levels.
    #[inline]
    pub fn eval_u8(&self, r: u8, g: u8, b: u8) -> [u8; 3] {
        let [r, g, b] = self.finish([self.tone[0][r as usize], self.tone[1][g as usize], self.tone[2][b as usize]]);
        [to_u8(r), to_u8(g), to_u8(b)]
    }
}

#[inline]
pub fn to_u8(v: f32) -> u8 {
    (v * 255.0 + 0.5).clamp(0.0, 255.0) as u8
}

/// Several corrections applied one after the other (first = innermost).
pub fn eval_chain(chain: &[Grade], rgb: [f32; 3]) -> [f32; 3] {
    chain.iter().fold(rgb, |v, g| g.eval(v))
}

/// A `size`³ 3D LUT of `chain` in the `.cube` format (red varies fastest),
/// as read by ffmpeg's `lut3d` filter.
pub fn cube_lut(chain: &[Grade], size: usize) -> String {
    let size = size.max(2);
    let mut out = String::with_capacity(size * size * size * 27 + 64);
    out.push_str(&format!("LUT_3D_SIZE {size}\nDOMAIN_MIN 0 0 0\nDOMAIN_MAX 1 1 1\n"));
    let step = 1.0 / (size - 1) as f32;
    for b in 0..size {
        for g in 0..size {
            for r in 0..size {
                let [r, g, b] = eval_chain(chain, [r as f32 * step, g as f32 * step, b as f32 * step]);
                out.push_str(&format!("{r:.6} {g:.6} {b:.6}\n"));
            }
        }
    }
    out
}

/// Stable key of a chain of corrections (for caches): equal chains give
/// equal keys.
pub fn chain_key(chain: &[&ColorCorrection]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for cc in chain {
        for p in Param::ALL {
            cc.get(p).to_bits().hash(&mut h);
        }
        for i in 0..4 {
            for q in &cc.curves.channel(i).0 {
                (q.x.to_bits(), q.y.to_bits()).hash(&mut h);
            }
            u32::MAX.hash(&mut h);
        }
        for r in &cc.colors {
            let t = r.target;
            (t.center().to_bits(), t.width().to_bits(), r.hue.to_bits(), r.saturation.to_bits(), r.lightness.to_bits()).hash(&mut h);
        }
    }
    h.finish()
}
