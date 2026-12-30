//! The Crystal compositor: desktop state and rendering, the inner Wayland
//! server that Crystal clients connect to, and the session backends.

pub mod a11y;
pub mod agent;
pub mod atspi;
pub mod capture;
pub mod color;
pub mod desktop;
pub mod drm;
pub mod gpu;
pub mod idle;
pub mod ime;
pub mod inner;
pub mod jelly;
pub mod lock;
pub mod nested;
pub mod outputs;
pub mod overview;
pub mod paint;
pub mod phone;
pub mod session;
mod sync;
pub mod view;
pub mod wm;
/// X11 apps through `xwayland-satellite`. Linux only: X11 is Linux's
/// legacy, so LunaOS builds none of it.
#[cfg(target_os = "linux")]
pub mod xwayland;
