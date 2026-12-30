//! `backdrop-filter: blur()`: marks in the shape stream that the software
//! renderer turns into a blurred layer (`egui_software_backend::backdrop`
//! has the model).

use std::sync::Arc;

use egui::{PaintCallback, Painter, Rect, Shape};

/// One mark.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mark {
    /// The backdrop root starts here (`.app-shell`): what was painted before
    /// (the stand-in desktop of a scene run) is no part of any backdrop.
    Root,
    /// Opens a layer that starts as the backdrop blurred by `sigma` device
    /// pixels then `saturate`d, and lands at `opacity` on [`Mark::End`].
    /// With a `radius` (points) the backdrop is the element's own: cut to
    /// the mark's rect with that corner radius, blurred with mirrored edges
    /// there; `ppp` maps the rect to device pixels.
    Begin {
        sigma: f32,
        opacity: f32,
        saturate: f32,
        radius: Option<f32>,
        ppp: f32,
    },
    /// Opens a group (CSS `opacity` on an element): a layer that starts
    /// transparent and lands at `opacity` on [`Mark::End`].
    Group {
        opacity: f32,
    },
    End,
    /// `filter: blur(sigma) saturate(saturate)` and `transform:
    /// scale(scale)` on everything since [`Mark::Root`] (`.app-shell`
    /// obscured), `sigma` in device pixels. What comes after draws on top.
    /// An `amount` under 1 is the filter fading: it is drawn once and mixed
    /// with the sharp shapes, so a fade changes `amount` alone.
    Filter {
        sigma: f32,
        saturate: f32,
        scale: f32,
        amount: f32,
    },
    /// Opens a veil: the shapes up to [`Mark::VeilEnd`] show in the filtered
    /// shell only, and come with it.
    Veil,
    VeilEnd,
}

impl Mark {
    /// Adds the mark to `painter`'s layer.
    pub fn paint(self, painter: &Painter, rect: Rect) {
        painter.add(Shape::Callback(PaintCallback {
            rect,
            callback: Arc::new(self),
        }));
    }

    /// The mark a paint callback carries, if any.
    pub fn of(callback: &PaintCallback) -> Option<Mark> {
        callback.callback.downcast_ref::<Mark>().copied()
    }
}
