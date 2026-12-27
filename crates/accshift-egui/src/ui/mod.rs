//! The foundation every ported component builds on: CSS boxes painted like
//! Chromium ([`paint`]) on its device-pixel grid ([`snap`]), the CSS values
//! that describe them ([`css`]) and CSS animation timing ([`anim`]).

pub mod a11y;
pub mod anim;
pub mod backdrop_filter;
pub mod components;
pub mod dashed_border;
pub mod smooth_scroll;
pub mod text;
pub mod text_shadow;

pub use accshift_paint as paint;
pub use accshift_paint::{css, liquid, resample, snap};
