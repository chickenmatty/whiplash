//! Human readable `state --summary` output.

use std::fmt::Write;

use timeline::{ClipKind, Frame, MediaKind, SessionState, Timeline};

fn kind(k: ClipKind) -> &'static str {
    match k {
        ClipKind::Video => "video",
        ClipKind::Audio => "audio",
        ClipKind::Image => "image",
        ClipKind::Adjustment => "adjst",
    }
}

fn media_kind(k: MediaKind) -> &'static str {
    match k {
        MediaKind::Video => "video",
        MediaKind::Audio => "audio",
        MediaKind::Image => "image",
        MediaKind::Adjustment => "adjst",
    }
}

/// `exposure +0.50, saturation -1.00, curves master` style list of what a
/// correction changes.
fn grade_summary(cc: &timeline::ColorCorrection) -> String {
    let mut parts: Vec<String> = timeline::color::Param::ALL
        .iter()
        .filter(|p| cc.get(**p) != 0.0)
        .map(|p| format!("{} {:+.2}", p.name().to_lowercase(), cc.get(*p)))
        .collect();
    let curves: Vec<&str> = ["master", "red", "green", "blue"]
        .iter()
        .enumerate()
        .filter(|(i, _)| !cc.curves.channel(*i).is_identity())
        .map(|(_, n)| *n)
        .collect();
    if !curves.is_empty() {
        parts.push(format!("curves {}", curves.join("+")));
    }
    for r in &cc.colors {
        let name = match r.target {
            timeline::ColorTarget::Preset(p) => p.name().to_lowercase(),
            timeline::ColorTarget::Custom { hue, width } => format!("{hue:.0}°±{:.0}", width / 2.0),
        };
        let mut f = Vec::new();
        for (k, v) in [("hue", r.hue), ("sat", r.saturation), ("light", r.lightness)] {
            if v != 0.0 {
                f.push(format!("{k} {v:+.2}"));
            }
        }
        parts.push(format!("{name} [{}]", f.join(" ")));
    }
    parts.join(", ")
}

pub fn summary(tl: &Timeline, session: Option<&SessionState>) -> String {
    let r = tl.frame_rate;
    let tc = |f: Frame| r.timecode(f);
    let mut o = String::new();
    let _ = writeln!(
        o,
        "Project {}x{} @ {}/{} fps ({:.3}), duration {} frames ({})",
        tl.width,
        tl.height,
        r.num,
        r.den,
        r.as_f64(),
        tl.duration(),
        tc(tl.duration())
    );
    let _ = writeln!(o, "Encoding: {}", tl.encoding.summary());
    if !tl.use_proxies {
        let _ = writeln!(o, "Proxies: off (pictures play from the original files)");
    }
    if let Some(s) = session {
        let sel: Vec<String> = s.selected_clips.iter().map(|c| c.to_string()).collect();
        let _ = writeln!(
            o,
            "Session: playhead {} ({}), {}, selected [{}], zoom {} px/s, revision {}, undo {}, redo {}",
            s.playhead,
            tc(s.playhead),
            if s.playing { "playing" } else { "paused" },
            sel.join(", "),
            s.pixels_per_second,
            s.revision,
            if s.can_undo { "yes" } else { "no" },
            if s.can_redo { "yes" } else { "no" },
        );
    }

    let _ = writeln!(o, "\nMedia ({}):", tl.media.len());
    if tl.media.is_empty() {
        let _ = writeln!(o, "  (none)");
    } else {
        let _ = writeln!(o, "  {:>5}  {:<5}  {:>8}  {:>9}  {:<5}  PATH", "ID", "KIND", "FRAMES", "SECONDS", "ALPHA");
        for m in &tl.media {
            let frames = match tl.media_frames(m.id) {
                Ok(Some(f)) => f.to_string(),
                _ => "-".into(),
            };
            let secs = m.info.duration_seconds.map(|s| format!("{s:.3}")).unwrap_or_else(|| "-".into());
            let mut kind = media_kind(m.info.kind).to_string();
            if m.info.kind == MediaKind::Video && m.info.has_audio {
                kind.push_str("+a");
            }
            let _ = writeln!(
                o,
                "  {:>5}  {:<5}  {:>8}  {:>9}  {:<5}  {}",
                m.id.0,
                kind,
                frames,
                secs,
                if m.info.has_alpha { "yes" } else { "no" },
                m.info.path.display()
            );
            if let Some(cc) = m.color.as_ref().filter(|c| !c.is_identity()) {
                let _ = writeln!(o, "         color {}", grade_summary(cc));
            }
            if let Some(p) = &m.proxy {
                let state = if p.path.is_file() { "" } else { " (missing: using original)" };
                let _ = writeln!(o, "         proxy {}x{} {}{state}", p.width, p.height, p.path.display());
            }
        }
    }

    let _ = writeln!(o, "\nTracks ({}, top first):", tl.tracks.len());
    for (i, t) in tl.tracks.iter().enumerate() {
        let mut flags = String::new();
        if t.muted {
            flags.push_str(" [muted]");
        }
        if t.hidden {
            flags.push_str(" [hidden]");
        }
        let _ = writeln!(o, "\n#{i} track {} \"{}\"{flags} — {} clip(s)", t.id, t.name, t.clips.len());
        if t.clips.is_empty() {
            let _ = writeln!(o, "    (empty)");
        } else {
            let _ = writeln!(
                o,
                "  {:>5}  {:<5}  {:>7}  {:>7}  {:>6}  {:<11}  {:<11}  {:<11}  {:>6}  {:<6}  {:>5}  NAME",
                "CLIP", "KIND", "START", "END", "DUR", "START_TC", "END_TC", "DUR_TC", "SRC_IN", "LINKED", "MEDIA"
            );
            for c in &t.clips {
                let _ = writeln!(
                    o,
                    "  {:>5}  {:<5}  {:>7}  {:>7}  {:>6}  {:<11}  {:<11}  {:<11}  {:>6}  {:<6}  {:>5}  {}",
                    c.id.0,
                    kind(c.kind),
                    c.start,
                    c.end(),
                    c.duration,
                    tc(c.start),
                    tc(c.end()),
                    tc(c.duration),
                    c.source_in,
                    if c.linked_audio { "yes" } else { "no" },
                    c.media.0,
                    c.name
                );
                if let Some(cc) = c.grade() {
                    let _ = writeln!(o, "         color {}", grade_summary(cc));
                }
            }
        }
        let gaps = tl.gaps(t.id).unwrap_or_default();
        if !gaps.is_empty() {
            let _ = writeln!(o, "  gaps:");
            for g in gaps {
                let _ = writeln!(
                    o,
                    "    [{}, {}) {} frame(s)  {} – {}",
                    g.start,
                    g.end,
                    g.len(),
                    tc(g.start),
                    tc(g.end)
                );
            }
        }
    }
    o
}
