//! Backend-agnostic types for openDHU. No GUI, process, or DHU knowledge lives here.

mod audio;
mod backend;
mod error;
mod key;
mod result;
mod status;
mod time;

pub use audio::AudioChannel;
pub use backend::{Capabilities, HeadUnitBackend, Support};
pub use error::{Error, Result};
pub use key::Key;

/// One sample of a single live pointer, in screenshot pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Touch {
    pub phase: TouchPhase,
    pub x: u32,
    pub y: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TouchPhase {
    Down,
    Move,
    Up,
}
pub use result::{FocusState, InputResult, OpStatus, OperationResult, ScreenshotResult};
pub use status::{HeadUnitStatus, SessionState, VideoFocusStatus};
pub use time::{iso8601_utc, unix_now};
