//! The Crystal compositor: desktop state and rendering, the inner Wayland
//! server that Crystal clients connect to, and the session backends.

pub mod desktop;
pub mod drm;
pub mod inner;
pub mod nested;
pub mod phone;
pub mod wm;
