//! Shared protocol types between layout, renderer, and runtime crates.

// The wide scene-/glyph-builder and FFI-index constructors in this crate
// (frame_glyphs) mirror fixed wire/data
// layouts; folding their parameters into structs is a separate refactor, so
// `too_many_arguments` is allowed crate-wide rather than at each of the ~15 sites.
#![allow(clippy::too_many_arguments)]

pub mod call_count;
pub mod animated_visual;
pub mod busy_logo;
pub mod cursor;
pub(crate) mod effect_command;
pub mod effect_config;
pub mod face;
pub mod font;
pub mod frame_glyphs;
pub mod frame_time;
pub mod geometry;
pub mod gradient;
pub mod image;
pub mod image_diagnostic;
pub mod input_progress;
pub mod interaction_projection;
pub mod key_repeat_log;
pub(crate) mod layer;
pub mod menu;
pub mod meter;
pub mod model;
pub mod document;
pub mod modifier_policy;
pub mod motion_spec;
pub mod present_mapping;
pub mod present_trace;
pub(crate) mod presented_frame;
pub mod scroll_input;
pub mod submission;
pub mod terminal_color;
pub mod text_animation;
pub mod types;
pub(crate) mod visual_config;
pub mod window_chrome;
pub mod x11_colors;
pub(crate) mod xterm_palette;

pub use effect_command::*;
pub use effect_config::*;
pub use face::*;
pub use frame_glyphs::*;
pub use geometry::*;
pub use gradient::*;
pub use image::*;
pub use interaction_projection::*;
pub use modifier_policy::*;
pub use present_mapping::*;
pub use window_chrome::*;

pub use layer::*;
pub use presented_frame::*;
pub use motion_spec::TransitionEasing;
pub use scroll_input::*;
pub use terminal_color::TerminalColor;
pub use types::*;
pub use menu::PopupMenuItem;
pub use visual_config::*;
pub use x11_colors::{x11_color_lookup, x11_color_spec_16bit, x11_color_value, X11_COLOR_NAMES};
pub use xterm_palette::xterm_256_rgb;

#[cfg(test)]
mod tests;
