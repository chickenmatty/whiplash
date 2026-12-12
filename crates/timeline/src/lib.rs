//! Frame-accurate timeline model and editing API for the video editor.
//!
//! This crate has no UI or media dependencies. It is the single source of
//! truth for the document: the GPUI app, the control socket and the `vectl`
//! CLI all edit through [`Editor::apply`] with [`Command`] values.
//!
//! * [`time`] — [`FrameRate`] and integer [`Frame`] positions.
//! * [`model`] — tracks, clips, media, gaps.
//! * [`color`] — colour correction parameters and their maths.
//! * [`timeline`] — the [`Timeline`] document and its operations.
//! * [`command`] — serializable [`Command`]s, [`Editor`] with undo/redo.
//! * [`protocol`] — JSON control protocol ([`Request`]/[`Response`]).

pub mod color;
pub mod command;
pub mod model;
pub mod protocol;
pub mod settings;
pub mod time;
pub mod timeline;

pub use color::{ColorCorrection, ColorPreset, ColorRange, ColorTarget, Curve, CurvePoint, Curves};
pub use command::{Command, Editor, Outcome};
pub use model::*;
pub use protocol::{Request, Response, SessionState};
pub use settings::{Encoding, Quality, SettingsChange, VideoCodec, FRAME_RATE_PRESETS};
pub use time::{Frame, FrameRate};
pub use timeline::{EditError, EditResult, Timeline, DEFAULT_IMAGE_SECONDS};
