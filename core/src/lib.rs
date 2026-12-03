//! The platform-independent heart of video-slicer: text normalization, word
//! timing from Whisper tokens, alignment against the audio, the planner and the
//! caption renderer. It does no I/O, so the same code runs in the native CLI and
//! compiled to WebAssembly in the browser.

pub mod align;
pub mod calibrate;
pub mod captions;
pub mod plan;
pub mod text;
pub mod transcript;

/// The caption font bundled with every build (Liberation Sans Bold, SIL OFL 1.1).
pub const DEFAULT_FONT: &[u8] = include_bytes!("../fonts/LiberationSans-Bold.ttf");
