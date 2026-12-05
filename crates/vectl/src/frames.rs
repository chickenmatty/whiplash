//! Parsing of frame arguments: plain frames (`90`, `90f`), seconds (`2.5s`)
//! or timecode (`HH:MM:SS:FF`, also `MM:SS:FF` / `SS:FF`).

use std::str::FromStr;

use anyhow::{Result, bail};
use timeline::{Frame, FrameRate};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FrameArg {
    Frames(Frame),
    Seconds(f64),
    /// `(negative, [hh, mm, ss, ff])`
    Timecode(bool, [i64; 4]),
}

impl FrameArg {
    /// True if converting needs the project frame rate.
    pub fn needs_rate(&self) -> bool {
        !matches!(self, FrameArg::Frames(_))
    }

    /// Converts to frames at `rate`. Seconds round to the nearest frame;
    /// timecode uses the same nominal (non-drop) base as
    /// [`FrameRate::timecode`], so `vectl` input and output agree.
    pub fn to_frames(self, rate: FrameRate) -> Frame {
        match self {
            FrameArg::Frames(f) => f,
            FrameArg::Seconds(s) => rate.seconds_to_frame_round(s),
            FrameArg::Timecode(neg, [h, m, s, f]) => {
                let v = (h * 3600 + m * 60 + s) * rate.timecode_base() + f;
                if neg { -v } else { v }
            }
        }
    }
}

impl FromStr for FrameArg {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        let t = s.trim();
        if let Some(secs) = t.strip_suffix('s') {
            let v: f64 = secs.trim().parse().map_err(|_| anyhow::anyhow!("invalid seconds value `{s}`"))?;
            if !v.is_finite() {
                bail!("invalid seconds value `{s}`");
            }
            return Ok(FrameArg::Seconds(v));
        }
        if t.contains(':') {
            let (neg, body) = match t.strip_prefix('-') {
                Some(b) => (true, b),
                None => (false, t),
            };
            let parts: Vec<&str> = body.split(':').collect();
            if parts.len() > 4 {
                bail!("invalid timecode `{s}` (expected HH:MM:SS:FF)");
            }
            let mut out = [0i64; 4];
            for (slot, p) in out[4 - parts.len()..].iter_mut().zip(&parts) {
                *slot = p
                    .parse::<u32>()
                    .map_err(|_| anyhow::anyhow!("invalid timecode `{s}` (expected HH:MM:SS:FF)"))?
                    as i64;
            }
            return Ok(FrameArg::Timecode(neg, out));
        }
        let digits = t.strip_suffix('f').unwrap_or(t);
        let f: Frame = digits
            .parse()
            .map_err(|_| anyhow::anyhow!("invalid frame `{s}` (use frames, `2.5s` or `HH:MM:SS:FF`)"))?;
        Ok(FrameArg::Frames(f))
    }
}

/// `30`, `29.97`, `30000/1001`.
pub fn parse_rate(s: &str) -> Result<FrameRate> {
    if let Some((n, d)) = s.split_once('/') {
        let n: u32 = n.trim().parse()?;
        let d: u32 = d.trim().parse()?;
        if n == 0 || d == 0 {
            bail!("frame rate must be positive");
        }
        return Ok(FrameRate::new(n, d));
    }
    let v: f64 = s.trim().parse().map_err(|_| anyhow::anyhow!("invalid frame rate `{s}`"))?;
    if !(v.is_finite() && v > 0.0) {
        bail!("frame rate must be positive");
    }
    Ok(FrameRate::from_f64(v))
}

/// `1920x1080`.
pub fn parse_size(s: &str) -> Result<(u32, u32)> {
    let (w, h) = s.split_once(['x', 'X']).ok_or_else(|| anyhow::anyhow!("invalid size `{s}` (expected WxH)"))?;
    let (w, h): (u32, u32) = (w.trim().parse()?, h.trim().parse()?);
    if w == 0 || h == 0 {
        bail!("size must be positive");
    }
    Ok((w, h))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> FrameArg {
        s.parse().unwrap()
    }

    #[test]
    fn parses_all_forms() {
        let r30 = FrameRate::fps(30);
        assert_eq!(p("90").to_frames(r30), 90);
        assert_eq!(p("90f").to_frames(r30), 90);
        assert_eq!(p("-3").to_frames(r30), -3);
        assert_eq!(p("2.5s").to_frames(r30), 75);
        assert_eq!(p("0.049s").to_frames(r30), 1); // 1.47 -> 1
        assert_eq!(p("0.051s").to_frames(r30), 2); // 1.53 -> 2
        assert_eq!(p("00:00:02:15").to_frames(r30), 75);
        assert_eq!(p("01:00:00:00").to_frames(r30), 108_000);
        assert_eq!(p("02:15").to_frames(r30), 75);
        assert_eq!(p("1:02:15").to_frames(r30), 30 * 62 + 15);
        let ntsc = FrameRate::new(30000, 1001);
        assert_eq!(p("10s").to_frames(ntsc), 300); // 299.7 rounds to 300
        assert_eq!(p("00:00:10:00").to_frames(ntsc), 300);
        assert_eq!(ntsc.timecode(p("00:01:02:03").to_frames(ntsc)), "00:01:02:03");
        assert!(!p("5").needs_rate() && p("5s").needs_rate() && p("0:5").needs_rate());
    }

    #[test]
    fn rejects_garbage() {
        for s in ["", "abc", "1.5", "s", "1:2:3:4:5", "1:x", "nans", "infs"] {
            assert!(s.parse::<FrameArg>().is_err(), "{s}");
        }
    }

    #[test]
    fn rates_and_sizes() {
        assert_eq!(parse_rate("30").unwrap(), FrameRate::fps(30));
        assert_eq!(parse_rate("29.97").unwrap(), FrameRate::new(30000, 1001));
        assert_eq!(parse_rate("24000/1001").unwrap(), FrameRate::new(24000, 1001));
        assert!(parse_rate("0").is_err() && parse_rate("30/0").is_err() && parse_rate("x").is_err());
        assert_eq!(parse_size("1280x720").unwrap(), (1280, 720));
        assert!(parse_size("1280").is_err() && parse_size("0x5").is_err());
    }
}
