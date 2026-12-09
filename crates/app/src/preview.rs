//! Preview pane: composites every visible track at the playhead, bottom
//! track first, as stacked images fitted (contain) into a canvas with the
//! project aspect ratio. A checkerboard (or black) background makes alpha
//! visible.

use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::*;
use timeline::ClipKind;

use crate::images::KEEP_PREVIEW;
use crate::state::AppState;
use crate::theme::{self, c};

struct Layer {
    image: Arc<RenderImage>,
    width: f32,
    height: f32,
}

/// Fits `(w, h)` into `outer` preserving aspect, centered.
pub fn contain(outer: Bounds<Pixels>, w: f32, h: f32) -> Bounds<Pixels> {
    let ow = f32::from(outer.size.width);
    let oh = f32::from(outer.size.height);
    if w <= 0.0 || h <= 0.0 || ow <= 0.0 || oh <= 0.0 {
        return outer;
    }
    let scale = (ow / w).min(oh / h);
    let (fw, fh) = (w * scale, h * scale);
    Bounds::new(
        point(
            outer.origin.x + px((ow - fw) / 2.0),
            outer.origin.y + px((oh - fh) / 2.0),
        ),
        size(px(fw), px(fh)),
    )
}

/// While playing, clips starting this soon get their first frame decoded
/// ahead of time, so a cut doesn't wait for a decoder to start.
const PREFETCH_S: f64 = 1.5;
/// While playing, a track whose clip has no frame decoded yet keeps showing
/// its previous frame for at most this long instead of going blank.
const HOLD: Duration = Duration::from_secs(1);

impl AppState {
    fn preview_layers(&mut self) -> Vec<Layer> {
        let tl = self.editor.timeline();
        let fr = tl.frame_rate;
        let playhead = self.playhead;
        let playing = self.playing;
        let horizon = playhead + fr.seconds_to_frame_round(PREFETCH_S).max(1);
        // (track, path, kind, source frame), bottom track first.
        let mut wanted = Vec::new();
        // (path, source frame) of upcoming clips.
        let mut upcoming = Vec::new();
        for track in tl.tracks.iter().rev().filter(|t| !t.hidden) {
            let mut pictures = track.clips.iter().filter(|c| c.has_picture());
            if let Some(clip) = pictures.find(|c| c.end() > playhead) {
                if let Ok(m) = tl.media(clip.media) {
                    let path = self.proxies.picture_path(m);
                    if clip.contains(playhead) {
                        wanted.push((track.id, path, clip.kind, clip.source_frame_at(playhead)));
                        if let Some(next) = pictures.next() {
                            if next.start <= horizon {
                                if let Ok(m) = tl.media(next.media) {
                                    upcoming.push((self.proxies.picture_path(m), next.source_in));
                                }
                            }
                        }
                    } else if clip.start <= horizon {
                        upcoming.push((path, clip.source_in));
                    }
                }
            }
        }
        if wanted.is_empty() && upcoming.is_empty() {
            self.preview_hold.clear();
            return Vec::new();
        }
        let Some(server) = self.media.frame_server(fr) else {
            return Vec::new();
        };
        let mut frames = Vec::new();
        let now = Instant::now();
        let mut hold = std::mem::take(&mut self.preview_hold);
        for (track, path, kind, src) in wanted {
            let frame = match kind {
                ClipKind::Image => server.image(&path),
                _ => server.video_frame(&path, src),
            };
            match frame {
                Some(f) => {
                    self.preview_hold.insert(track, (f.clone(), now));
                    frames.push(f);
                }
                None => {
                    if let Some((f, at)) = hold.remove(&track) {
                        if playing && now.duration_since(at) < HOLD {
                            self.preview_hold.insert(track, (f.clone(), at));
                            frames.push(f);
                        }
                    }
                }
            }
        }
        hold.clear();
        if playing {
            for (path, src) in upcoming {
                server.prefetch(&path, src);
            }
        }
        frames
            .into_iter()
            .map(|f| Layer {
                image: self.images.get(&f, KEEP_PREVIEW),
                width: f.width as f32,
                height: f.height as f32,
            })
            .collect()
    }

    pub fn render_preview(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let layers = self.preview_layers();
        let (pw, ph) = (
            self.timeline().width.max(1) as f32,
            self.timeline().height.max(1) as f32,
        );
        let checker = self.checkerboard;
        div()
            .flex_1()
            .min_h(px(120.))
            .w_full()
            .bg(c(theme::BG))
            .p_2()
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, _| {
                        let frame = contain(bounds, pw, ph);
                        window.paint_quad(fill(frame, c(0x000000)));
                        window.with_content_mask(Some(ContentMask { bounds: frame }), |window| {
                            if checker {
                                let cell = 12.0f32;
                                let (fw, fh) =
                                    (f32::from(frame.size.width), f32::from(frame.size.height));
                                let cols = (fw / cell).ceil() as i32;
                                let rows = (fh / cell).ceil() as i32;
                                window.paint_quad(fill(frame, c(0x2a2a2a)));
                                for r in 0..rows {
                                    for col in 0..cols {
                                        if (r + col) % 2 == 0 {
                                            continue;
                                        }
                                        let b = Bounds::new(
                                            point(
                                                frame.origin.x + px(col as f32 * cell),
                                                frame.origin.y + px(r as f32 * cell),
                                            ),
                                            size(px(cell), px(cell)),
                                        );
                                        window.paint_quad(fill(b, c(0x3a3a3a)));
                                    }
                                }
                            }
                            for layer in layers {
                                let b = contain(frame, layer.width, layer.height);
                                let _ = window.paint_image(
                                    b,
                                    Corners::default(),
                                    layer.image,
                                    0,
                                    false,
                                );
                            }
                        });
                        window.paint_quad(outline(frame, c(theme::BORDER), BorderStyle::Solid));
                    },
                )
                .size_full(),
            )
    }
}
