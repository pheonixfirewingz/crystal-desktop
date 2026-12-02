//! The Crystal compositor: desktop state and rendering, the inner Wayland
//! server that Crystal clients connect to, and the session backends.

pub mod a11y;
pub mod color;
pub mod desktop;
pub mod drm;
pub mod gpu;
pub mod inner;
pub mod lock;
pub mod nested;
pub mod overview;
pub mod paint;
pub mod phone;
pub mod session;
pub mod view;
pub mod wm;
