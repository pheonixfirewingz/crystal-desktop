//! Host-defined custom leaf widget hook with optional per-region damage.
//!
//! Used by specialized content surfaces such as Onyx's terminal cell grid,
//! allowing the app to draw directly onto `crystal_renderer::Canvas` using
//! `TextEngine` and adaptive `Theme` tokens while participating in retained
//! reconciliation, measure/arrange caching, pointer events, and partial damage.

use crate::event::Breakpoint;
use crate::geom::{Constraints, Rect, Scale, Size};
use crate::icon::IconCache;
use crate::text::TextEngine;
use crate::theme::Theme;
use crate::tree::WidgetState;
use crystal_renderer::Canvas;
use std::any::Any;
use std::fmt;
use std::sync::Arc;

/// Result of comparing a [`CustomWidget`] against its replacement during
/// `Tree::reconcile`.
#[derive(Clone, Debug, PartialEq)]
pub enum CustomDiff {
    /// Identical; emit no damage.
    None,
    /// Repaint only these widget-local logical rectangles.
    Damage(Vec<Rect>),
    /// Repaint the widget's full bounds without re-running layout.
    PaintAll,
    /// Re-measure, re-arrange, and repaint.
    Layout,
}

/// Trait implemented by app-specific leaf widgets hosted via [`crate::tree::Node::custom`].
pub trait CustomWidget: Send + Sync + fmt::Debug {
    /// Unique structural tag identifying this custom widget family.
    fn tag(&self) -> u64;

    /// Downcast handle for comparing against `next` in [`Self::diff`].
    fn as_any(&self) -> &dyn Any;

    /// Compares `self` (old) with `next` (new) given the widget's current
    /// logical rectangle `rect`, returning the minimal invalidation scope.
    fn diff(&self, next: &dyn CustomWidget, rect: Rect) -> CustomDiff;

    /// Returns the widget's desired logical size under `constraints`.
    fn measure(
        &self,
        constraints: Constraints,
        scale: Scale,
        breakpoint: Breakpoint,
        text: &TextEngine,
        theme: &Theme,
    ) -> Size;

    /// Paints into `canvas` within `rect` (logical coordinates); `canvas.clip()`
    /// is already restricted to the active physical damage rectangle.
    #[expect(
        clippy::too_many_arguments,
        reason = "widget paint borrows disjoint canvas, theme, text, icon, and node state"
    )]
    fn paint(
        &self,
        canvas: &mut Canvas<'_>,
        rect: Rect,
        scale: Scale,
        breakpoint: Breakpoint,
        state: &WidgetState,
        theme: &Theme,
        text: &mut TextEngine,
        icons: &mut IconCache,
    );

    /// Text a screen reader or agent may read for this widget. The default
    /// exports nothing beyond role `Custom`; widgets that show secrets must
    /// keep the default (or mark their node `Sensitivity::Secret`, which
    /// stops this from being called at all).
    fn describe(&self) -> Option<String> {
        None
    }
}

/// Shared handle stored inside [`crate::widgets::LeafWidget::Custom`].
#[derive(Clone, Debug)]
pub struct Custom(pub Arc<dyn CustomWidget>);
