//! Draws COLRv1 glyphs, the gradient emoji of newer fonts, which swash cannot.

use skrifa::{
    FontRef, GlyphId, MetadataProvider as _,
    color::{Brush, ColorGlyphFormat, ColorPainter, ColorStop, CompositeMode, Extend},
    instance::{LocationRef, Size},
    metrics::BoundingBox,
    outline::{DrawSettings, OutlinePen},
};
use swash::{
    scale::{
        Source,
        image::{Content, Image},
    },
    zeno::Placement,
};
use tiny_skia::{
    BlendMode, Color, FillRule, GradientStop, LinearGradient, Mask, Paint, Path, PathBuilder,
    Pixmap, PixmapPaint, Point, RadialGradient, Rect, Shader, SpreadMode, SweepGradient, Transform,
};

/// Larger than any glyph drawn from the atlas; keeps a broken font from
/// asking for a huge picture.
const MAX_SIDE: f32 = 2048.;

/// Glyph `glyph_id` of `font` at `size` device pixels per em, moved right and
/// down by `offset` pixels, in straight RGBA; none when it isn't COLRv1.
pub(crate) fn render(
    font: &FontRef,
    glyph_id: u16,
    size: f32,
    offset: (f32, f32),
) -> Option<Image> {
    let glyph_id = GlyphId::from(glyph_id);
    let glyph = font
        .color_glyphs()
        .get_with_format(glyph_id, ColorGlyphFormat::ColrV1)?;
    let units = f32::from(
        font.metrics(Size::unscaled(), LocationRef::default())
            .units_per_em,
    );
    if units <= 0. || size <= 0. {
        return None;
    }
    let scale = size / units;
    // A glyph without a clip box gets room around the em square.
    let bounds = glyph
        .bounding_box(LocationRef::default(), Size::unscaled())
        .unwrap_or(BoundingBox {
            x_min: -units / 4.,
            y_min: -units / 2.,
            x_max: units * 1.5,
            y_max: units * 1.25,
        });
    let left = (bounds.x_min * scale + offset.0).floor();
    let right = (bounds.x_max * scale + offset.0).ceil();
    let top = (-bounds.y_max * scale + offset.1).floor();
    let bottom = (-bounds.y_min * scale + offset.1).ceil();
    let (width, height) = (right - left, bottom - top);
    if !(1. ..=MAX_SIDE).contains(&width) || !(1. ..=MAX_SIDE).contains(&height) {
        return None;
    }
    let mut painter = Painter {
        font,
        palette: font
            .color_palettes()
            .get(0)
            .map(|palette| {
                palette
                    .colors()
                    .iter()
                    .map(|c| [c.red, c.green, c.blue, c.alpha])
                    .collect()
            })
            .unwrap_or_default(),
        transforms: vec![Transform::from_row(
            scale,
            0.,
            0.,
            -scale,
            offset.0 - left,
            offset.1 - top,
        )],
        clips: Vec::new(),
        layers: vec![Layer {
            pixels: Pixmap::new(width as u32, height as u32)?,
            blend: BlendMode::SourceOver,
        }],
    };
    if let Err(error) = glyph.paint(LocationRef::default(), &mut painter) {
        log::warn!("drawing colour glyph {glyph_id}: {error}");
        return None;
    }
    let pixels = painter.layers.into_iter().next()?.pixels;
    let data = pixels
        .pixels()
        .iter()
        .flat_map(|pixel| {
            let color = pixel.demultiply();
            [color.red(), color.green(), color.blue(), color.alpha()]
        })
        .collect();
    Some(Image {
        source: Source::ColorOutline(0),
        content: Content::Color,
        placement: Placement {
            left: left as i32,
            top: -top as i32,
            width: width as u32,
            height: height as u32,
        },
        data,
    })
}

struct Layer {
    pixels: Pixmap,
    /// How it goes onto the layer below.
    blend: BlendMode,
}

struct Painter<'a> {
    font: &'a FontRef<'a>,
    palette: Vec<[u8; 4]>,
    /// From font units to pixels, each on top of the last.
    transforms: Vec<Transform>,
    /// Each within the last.
    clips: Vec<Mask>,
    layers: Vec<Layer>,
}

impl Painter<'_> {
    fn transform(&self) -> Transform {
        self.transforms.last().copied().unwrap_or_default()
    }

    /// The outline of `glyph_id` in pixels; none when it is empty.
    fn outline(&self, glyph_id: GlyphId) -> Option<Path> {
        let mut pen = Pen(PathBuilder::new());
        self.font
            .outline_glyphs()
            .get(glyph_id)?
            .draw(
                DrawSettings::unhinted(Size::unscaled(), LocationRef::default()),
                &mut pen,
            )
            .ok()?;
        pen.0.finish()?.transform(self.transform())
    }

    /// Clips to `path` too, or to nothing without one.
    fn clip(&mut self, path: Option<Path>) {
        let Some(layer) = self.layers.last() else {
            return;
        };
        let Some(mut mask) = Mask::new(layer.pixels.width(), layer.pixels.height()) else {
            return;
        };
        if let Some(path) = path {
            match self.clips.last() {
                Some(outer) => {
                    mask = outer.clone();
                    mask.intersect_path(&path, FillRule::Winding, true, Transform::identity());
                }
                None => mask.fill_path(&path, FillRule::Winding, true, Transform::identity()),
            }
        }
        self.clips.push(mask);
    }

    fn color(&self, index: u16, alpha: f32) -> Color {
        // 0xFFFF is the text's colour, which a glyph in the atlas doesn't know.
        let [red, green, blue, own] = self
            .palette
            .get(usize::from(index))
            .copied()
            .unwrap_or([0, 0, 0, 255]);
        let mut color = Color::from_rgba8(red, green, blue, own);
        color.apply_opacity(alpha.clamp(0., 1.));
        color
    }

    fn stops(&self, stops: &[ColorStop]) -> Vec<GradientStop> {
        stops
            .iter()
            .map(|stop| GradientStop::new(stop.offset, self.color(stop.palette_index, stop.alpha)))
            .collect()
    }

    fn shader(&self, brush: Brush<'_>, transform: Transform) -> Option<Shader<'static>> {
        let point = |p: skrifa::raw::types::Point<f32>| Point::from_xy(p.x, p.y);
        match brush {
            Brush::Solid {
                palette_index,
                alpha,
            } => Some(Shader::SolidColor(self.color(palette_index, alpha))),
            Brush::LinearGradient {
                p0,
                p1,
                color_stops,
                extend,
            } => LinearGradient::new(
                point(p0),
                point(p1),
                self.stops(color_stops),
                spread(extend),
                transform,
            ),
            Brush::RadialGradient {
                c0,
                r0,
                c1,
                r1,
                color_stops,
                extend,
            } => {
                let (circles, moved) = from_zero_radius([(c0.x, c0.y, r0), (c1.x, c1.y, r1)]);
                let stops = color_stops
                    .iter()
                    .map(|stop| {
                        let color = self.color(stop.palette_index, stop.alpha);
                        GradientStop::new(moved(stop.offset), color)
                    })
                    .collect();
                let [(x0, y0, r0), (x1, y1, r1)] = circles;
                RadialGradient::new(
                    Point::from_xy(x0, y0),
                    r0,
                    Point::from_xy(x1, y1),
                    r1,
                    stops,
                    spread(extend),
                    transform,
                )
            }
            Brush::SweepGradient {
                c0,
                start_angle,
                end_angle,
                color_stops,
                extend,
            } => SweepGradient::new(
                point(c0),
                start_angle,
                end_angle,
                self.stops(color_stops),
                spread(extend),
                transform,
            ),
        }
    }

    fn paint(&mut self, path: &Path, brush: Brush<'_>, transform: Transform) {
        let Some(shader) = self.shader(brush, transform) else {
            return;
        };
        let paint = Paint {
            shader,
            anti_alias: true,
            ..Paint::default()
        };
        if let Some(layer) = self.layers.last_mut() {
            layer.pixels.fill_path(
                path,
                &paint,
                FillRule::Winding,
                Transform::identity(),
                self.clips.last(),
            );
        }
    }
}

impl ColorPainter for Painter<'_> {
    fn push_transform(&mut self, transform: skrifa::color::Transform) {
        self.transforms
            .push(self.transform().pre_concat(matrix(transform)));
    }

    fn pop_transform(&mut self) {
        self.transforms.pop();
    }

    fn push_clip_glyph(&mut self, glyph_id: GlyphId) {
        let path = self.outline(glyph_id);
        self.clip(path);
    }

    fn push_clip_box(&mut self, clip: BoundingBox) {
        let path = Rect::from_ltrb(clip.x_min, clip.y_min, clip.x_max, clip.y_max)
            .and_then(|rect| PathBuilder::from_rect(rect).transform(self.transform()));
        self.clip(path);
    }

    fn pop_clip(&mut self) {
        self.clips.pop();
    }

    fn fill(&mut self, brush: Brush<'_>) {
        let everything = self.layers.last().and_then(|layer| {
            Rect::from_xywh(
                0.,
                0.,
                layer.pixels.width() as f32,
                layer.pixels.height() as f32,
            )
        });
        if let Some(everything) = everything {
            self.paint(&PathBuilder::from_rect(everything), brush, self.transform());
        }
    }

    fn fill_glyph(
        &mut self,
        glyph_id: GlyphId,
        brush_transform: Option<skrifa::color::Transform>,
        brush: Brush<'_>,
    ) {
        if let Some(path) = self.outline(glyph_id) {
            let own = brush_transform.map(matrix).unwrap_or_default();
            self.paint(&path, brush, self.transform().pre_concat(own));
        }
    }

    fn push_layer(&mut self, mode: CompositeMode) {
        let pixels = self
            .layers
            .last()
            .and_then(|below| Pixmap::new(below.pixels.width(), below.pixels.height()));
        if let Some(pixels) = pixels {
            self.layers.push(Layer {
                pixels,
                blend: blend(mode),
            });
        }
    }

    fn pop_layer(&mut self) {
        if self.layers.len() < 2 {
            return;
        }
        if let Some(layer) = self.layers.pop()
            && let Some(below) = self.layers.last_mut()
        {
            below.pixels.draw_pixmap(
                0,
                0,
                layer.pixels.as_ref(),
                &PixmapPaint {
                    blend_mode: layer.blend,
                    ..PixmapPaint::default()
                },
                Transform::identity(),
                self.clips.last(),
            );
        }
    }
}

struct Pen(PathBuilder);

impl OutlinePen for Pen {
    fn move_to(&mut self, x: f32, y: f32) {
        self.0.move_to(x, y);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.0.line_to(x, y);
    }

    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        self.0.quad_to(cx0, cy0, x, y);
    }

    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        self.0.cubic_to(cx0, cy0, cx1, cy1, x, y);
    }

    fn close(&mut self) {
        self.0.close();
    }
}

type Circle = (f32, f32, f32);

/// The part of the gradient whose radius isn't negative, and how its stops'
/// offsets move: skrifa may give circles of negative radius, which are not
/// drawn.
fn from_zero_radius([first, last]: [Circle; 2]) -> ([Circle; 2], impl Fn(f32) -> f32) {
    let zero = first.2 / (first.2 - last.2);
    let point = (
        first.0 + (last.0 - first.0) * zero,
        first.1 + (last.1 - first.1) * zero,
        0.,
    );
    let (circles, from, to) = match (first.2 < 0., last.2 < 0.) {
        (true, false) => ([point, last], zero, 1.),
        (false, true) => ([first, point], 0., zero),
        _ => ([first, last], 0., 1.),
    };
    // Stops beyond the cut stay at its edge, where they have no width.
    (circles, move |offset| {
        ((offset - from) / (to - from).max(f32::EPSILON)).clamp(0., 1.)
    })
}

fn matrix(t: skrifa::color::Transform) -> Transform {
    Transform::from_row(t.xx, t.yx, t.xy, t.yy, t.dx, t.dy)
}

fn spread(extend: Extend) -> SpreadMode {
    match extend {
        Extend::Repeat => SpreadMode::Repeat,
        Extend::Reflect => SpreadMode::Reflect,
        _ => SpreadMode::Pad,
    }
}

fn blend(mode: CompositeMode) -> BlendMode {
    match mode {
        CompositeMode::Clear => BlendMode::Clear,
        CompositeMode::Src => BlendMode::Source,
        CompositeMode::Dest => BlendMode::Destination,
        CompositeMode::DestOver => BlendMode::DestinationOver,
        CompositeMode::SrcIn => BlendMode::SourceIn,
        CompositeMode::DestIn => BlendMode::DestinationIn,
        CompositeMode::SrcOut => BlendMode::SourceOut,
        CompositeMode::DestOut => BlendMode::DestinationOut,
        CompositeMode::SrcAtop => BlendMode::SourceAtop,
        CompositeMode::DestAtop => BlendMode::DestinationAtop,
        CompositeMode::Xor => BlendMode::Xor,
        CompositeMode::Plus => BlendMode::Plus,
        CompositeMode::Screen => BlendMode::Screen,
        CompositeMode::Overlay => BlendMode::Overlay,
        CompositeMode::Darken => BlendMode::Darken,
        CompositeMode::Lighten => BlendMode::Lighten,
        CompositeMode::ColorDodge => BlendMode::ColorDodge,
        CompositeMode::ColorBurn => BlendMode::ColorBurn,
        CompositeMode::HardLight => BlendMode::HardLight,
        CompositeMode::SoftLight => BlendMode::SoftLight,
        CompositeMode::Difference => BlendMode::Difference,
        CompositeMode::Exclusion => BlendMode::Exclusion,
        CompositeMode::Multiply => BlendMode::Multiply,
        CompositeMode::HslHue => BlendMode::Hue,
        CompositeMode::HslSaturation => BlendMode::Saturation,
        CompositeMode::HslColor => BlendMode::Color,
        CompositeMode::HslLuminosity => BlendMode::Luminosity,
        _ => BlendMode::SourceOver,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_negative_radius_is_cut_off() {
        let ([first, last], moved) = from_zero_radius([(0., 0., -10.), (30., 0., 20.)]);
        assert_eq!((first, last), ((10., 0., 0.), (30., 0., 20.)));
        assert_eq!((moved(0.), moved(1.)), (0., 1.));
        assert!((moved(2. / 3.) - 0.5).abs() < 0.001);
        let ([first, last], moved) = from_zero_radius([(0., 0., 5.), (4., 0., 9.)]);
        assert_eq!((first, last, moved(0.3)), ((0., 0., 5.), (4., 0., 9.), 0.3));
    }

    /// Draws the emoji of the font COLR_FONT names into COLR_OUT, for a look.
    #[test]
    #[ignore = "needs a COLRv1 font"]
    fn draws_a_sheet() {
        let data = std::fs::read(std::env::var("COLR_FONT").unwrap()).unwrap();
        let font = FontRef::new(&data).unwrap();
        let text =
            std::env::var("COLR_TEXT").unwrap_or_else(|_| "😀😂🥰😎🤔👍🎉❤🔥🐱🍕🌈🚗⚽🎮📱".into());
        let side = 120;
        let mut sheet = Pixmap::new(side * 8, side * 4).unwrap();
        for (index, character) in text.chars().enumerate() {
            let glyph = font.charmap().map(character).unwrap();
            let started = std::time::Instant::now();
            let image = render(&font, glyph.to_u32() as u16, 80., (0., 0.)).unwrap();
            println!("{character} {:?} {:?}", image.placement, started.elapsed());
            assert!(image.data.chunks(4).any(|pixel| pixel[3] == 255));
            let mut pixels = Pixmap::new(image.placement.width, image.placement.height).unwrap();
            for (to, from) in pixels.pixels_mut().iter_mut().zip(image.data.chunks(4)) {
                *to =
                    tiny_skia::ColorU8::from_rgba(from[0], from[1], from[2], from[3]).premultiply();
            }
            let (column, row) = (index as u32 % 8 * side, index as u32 / 8 * side);
            sheet.draw_pixmap(
                column as i32 + image.placement.left,
                row as i32 + 90 - image.placement.top,
                pixels.as_ref(),
                &PixmapPaint::default(),
                Transform::identity(),
                None,
            );
        }
        let rgba: Vec<u8> = sheet
            .pixels()
            .iter()
            .flat_map(|p| {
                let c = p.demultiply();
                [c.red(), c.green(), c.blue(), c.alpha()]
            })
            .collect();
        std::fs::write(std::env::var("COLR_OUT").unwrap(), rgba).unwrap();
    }

    /// Every glyph of the font COLR_FONT names draws something.
    #[test]
    #[ignore = "needs a COLRv1 font"]
    fn draws_every_glyph() {
        let data = std::fs::read(std::env::var("COLR_FONT").unwrap()).unwrap();
        let font = FontRef::new(&data).unwrap();
        let (mut drawn, mut empty) = (0, 0);
        for (_, glyph) in font.charmap().mappings() {
            if let Some(image) = render(&font, glyph.to_u32() as u16, 40., (0.25, 0.)) {
                drawn += 1;
                empty += usize::from(image.data.chunks(4).all(|pixel| pixel[3] == 0));
            }
        }
        println!("{drawn} drawn, {empty} empty");
        assert!(drawn > 1000 && empty == 0);
    }
}
