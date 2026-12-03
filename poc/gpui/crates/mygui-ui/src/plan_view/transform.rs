use gpui_kit::{Pixels, Point, point, px};

/// Zoom e deslocamento do diagrama: coordenadas do plano → pixels da área visível.
#[derive(Clone, Copy, Debug)]
pub(super) struct Transform {
    pub zoom: f32,
    pub offset: Point<Pixels>,
}

impl Transform {
    pub fn len(self, v: f64) -> Pixels {
        px(v as f32 * self.zoom)
    }

    pub fn at(self, x: f32, y: f32) -> Point<Pixels> {
        self.offset + point(px(x * self.zoom), px(y * self.zoom))
    }

    /// Aproxima por `factor` deixando parado o ponto `anchor` (o ponteiro).
    pub fn zoomed_at(self, factor: f32, anchor: Point<Pixels>) -> Self {
        let zoom = (self.zoom * factor).clamp(0.2, 3.0);
        let k = zoom / self.zoom;
        let offset = point(anchor.x - (anchor.x - self.offset.x) * k, anchor.y - (anchor.y - self.offset.y) * k);
        Transform { zoom, offset }
    }
}
