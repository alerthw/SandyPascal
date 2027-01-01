use super::layout::{Block, COLUMN_GAP, LABEL, Layout, PAD, POOL_GAP, POOL_LABEL_X, ROW, TITLE, VALUE, gb, pool_rows};
use super::{FrameGeneration, Lows, Vram, graph};
use crate::text::{Face, TextStyle, baseline, fit, measure};
use crate::{Canvas, Picture, Point, Rect, Rgb, Theme, widgets};

impl Layout<'_> {
    pub fn draw(self, t: &Theme, scale: f32, opacity: u32) -> Picture {
        let mut canvas = Canvas::panel(self.size, scale, t.bg, opacity);
        for (r, block) in self.blocks {
            let y = r.center().y;
            match block {
                Block::Header(version) => {
                    widgets::logo(&mut canvas, t, Point::new(r.x, r.y), ROW);
                    let brand = TextStyle::new(Face::ItalicBlack, 15.0);
                    let end = left(&mut canvas, r.x + ROW + 7.0, y, "SandyPascal", brand, t.fg);
                    let version = fit(version, VALUE, r.right() - end - 10.0);
                    right(&mut canvas, r.right(), y, &version, VALUE, t.muted);
                }
                Block::Rate { displayed, real } => rate(&mut canvas, t, r, displayed, real),
                Block::Resolution(render, fg) => resolution(&mut canvas, t, r, render, fg),
                Block::Graph(view) => graph::draw(&mut canvas, t, r, view),
                Block::Lows(lows) => trio(&mut canvas, t, r, lows),
                Block::Limiter { heading, tip, urgent } => {
                    canvas.surface(r, 0.0, t.surface);
                    let mut middle = r.y + 9.0 + ROW / 2.0;
                    for line in heading {
                        left(&mut canvas, PAD, middle, &line, TITLE, if urgent { t.warn } else { t.fg });
                        middle += ROW;
                    }
                    for line in tip {
                        left(&mut canvas, PAD, middle, &line, LABEL, t.muted);
                        middle += ROW;
                    }
                }
                Block::Meter { label, value, fraction, warn } => {
                    let bar = Rect::new(r.x + 106.0, y - 2.5, r.width - 106.0 - 72.0, 5.0);
                    if let Some(f) = fraction.filter(|f| f.is_finite()) {
                        widgets::meter(&mut canvas, t, bar, f.clamp(0.0, 1.0), false);
                    }
                    left(&mut canvas, r.x, y, label, LABEL, t.muted);
                    let colour = if warn { t.warn } else { t.fg };
                    right(&mut canvas, r.right(), y, &fit(&value, VALUE, 62.0), VALUE, colour);
                }
                Block::Line { label, value, warn } => {
                    let end = left(&mut canvas, r.x, y, label, LABEL, t.muted);
                    let width = if label.is_empty() { r.width } else { r.right() - end - 10.0 };
                    let colour = if warn { t.warn } else { t.fg };
                    right(&mut canvas, r.right(), y, &fit(&value, VALUE, width), VALUE, colour);
                }
                Block::Memory(vram) => memory(&mut canvas, t, r, vram),
                Block::Divider => canvas.fill(r, t.line),
            }
        }
        let bar_w = (self.size.width - 20.0).max(0.0);
        let slices = 40usize;
        let sw = bar_w / slices as f32;
        for i in 0..slices {
            let k = i as f32 / (slices - 1) as f32;
            let col = Rgb([255, 166, 112])
                .mix(t.accent, (2.0 * k).min(1.0))
                .mix(Rgb([198, 60, 152]), (2.0 * k - 1.0).max(0.0));
            canvas.fill(Rect::new(10.0 + i as f32 * sw, 0.0, sw + 0.5, 2.5), col);
        }
        canvas.outline(Rect::new(0.0, 0.0, self.size.width, self.size.height), 10.0, 1.0, t.line_strong.mix(t.line, 0.45));
        canvas.finish(10.0)
    }
}

pub(super) fn left(c: &mut Canvas, x: f32, y: f32, text: &str, style: TextStyle, colour: Rgb) -> f32 {
    x + c.text(Point::new(x, baseline(y, style)), text, style, colour)
}

pub(super) fn right(c: &mut Canvas, x: f32, y: f32, text: &str, style: TextStyle, colour: Rgb) -> f32 {
    let start = x - measure(text, style);
    left(c, start, y, text, style, colour);
    start
}

fn rate(c: &mut Canvas, t: &Theme, r: Rect, displayed: f32, real: Option<f32>) {
    let width = if real.is_some() { (r.width - 10.0) / 2.0 } else { r.width };
    let label = TextStyle::new(Face::SemiBold, 12.0);
    for (i, fps) in [Some(displayed), real].into_iter().enumerate() {
        let Some(v) = fps else { continue };
        let x = r.x + i as f32 * (width + 10.0);
        let colour = if i == 0 { t.accent } else { t.ok };
        let card_rect = Rect::new(x, r.y, width, r.height);
        c.rounded(card_rect, 7.0, t.panel.mix(colour, 0.12));
        c.outline(card_rect, 7.0, 1.0, colour.mix(t.line, 0.58));
        let caption = if i == 1 { crate::tr("REAL FPS", "ИГРА FPS") }
            else if real.is_some() { crate::tr("DISPLAY FPS", "ЭКРАН FPS") } else { "FPS" };
        left(c,x+9.0,r.y+10.0,caption,label,colour);
        let number = format!("{:.0}",v.clamp(0.0,9999.0));
        let mut style = TextStyle::new(Face::ItalicBlack, (r.height-16.0).clamp(18.0,34.0));
        style.size *= ((width-18.0)/measure(&number,style)).min(1.0);
        left(c,x+9.0,r.center().y+7.0,&number,style,t.fg);
    }
}

pub(super) fn low(ms: f32) -> String {
    if ms.is_finite() && ms > 0.0 {
        format!("{:.0}", (1000.0 / ms).min(9999.0))
    } else {
        "-".to_owned()
    }
}

fn badge(fg: &FrameGeneration) -> String {
    let backend = if fg.backend.is_empty() { "Frame gen" } else { &fg.backend };
    let ratio = fg.ratio;
    let nearest = ratio.round();
    if (nearest - 0.15..=nearest + 0.15).contains(&ratio) {
        format!("{backend} {nearest:.0}x")
    } else {
        format!("{backend} {ratio:.1}x")
    }
}

fn resolution(c: &mut Canvas, t: &Theme, r: Rect, render: Option<([u32; 2], [u32; 2])>, fg: Option<&FrameGeneration>) {
    let y = r.center().y;
    let mut end = r.right();
    if let Some(fg) = fg {
        let width = if render.is_some() { r.width * 0.4 } else { r.width };
        end = right(c, end, y, &fit(&badge(fg), VALUE, width), VALUE, t.fg) - 10.0;
    }
    if let Some(([w, h], [ow, oh])) = render {
        let from = fit(&format!("{w}×{h}"), VALUE, (end - r.x) * 0.5);
        let x = left(c, r.x, y, &from, VALUE, t.fg);
        left(c, x, y, &fit(&format!(" to {ow}×{oh}"), LABEL, end - x), LABEL, t.muted);
    }
}

fn trio(c: &mut Canvas, t: &Theme, r: Rect, lows: Lows) {
    let labels = [
        crate::tr("1% low", "1% мин"),
        crate::tr("0.1% low", "0.1% мин"),
        crate::tr("Longest, last minute", "Макс. за мин"),
    ];
    let figures = [low(lows.one_percent_ms), low(lows.tenth_percent_ms), format!("{:.1} ms", lows.longest_ms)];
    let widths = labels.map(|s| measure(s, LABEL));
    let gap = (r.width - widths.iter().sum::<f32>()) / 2.0;
    let style = TextStyle::new(Face::Bold, 16.0);
    let mut x = r.x;
    for ((label, value), width) in labels.into_iter().zip(figures).zip(widths) {
        left(c, x, r.y + ROW / 2.0, label, LABEL, t.muted);
        let value = fit(&value, style, (r.right() - x).min(width + gap - 4.0));
        left(c, x, r.bottom() - ROW / 2.0, &value, style, t.fg);
        x += width + gap;
    }
}

fn memory(c: &mut Canvas, t: &Theme, r: Rect, vram: &Vram) {
    let y = r.y + ROW / 2.0;
    left(c, r.x, y, crate::tr("VRAM", "Видеопамять"), LABEL, t.muted);
    let target = vram.target.filter(|&n| n > 0).unwrap_or(vram.budget);
    let of = if target > 0 {
        format!(" {} {:.1} {}", crate::tr("of", "из"), gb(target), crate::tr("GB", "ГБ"))
    } else {
        format!(" {}", crate::tr("GB", "ГБ"))
    };
    let end = right(c, r.right(), y, &of, LABEL, t.muted);
    let colour = if target > 0 && vram.used > target { t.warn } else { t.fg };
    right(c, end, y, &format!("{:.1}", gb(vram.used)), VALUE, colour);

    let bar = Rect::new(r.x, r.y + ROW + 6.0, r.width, 8.0);
    widgets::vram_bar(c, t, bar, vram);
    let mut index = 0;
    let mut y = bar.bottom() + 8.0 + ROW / 2.0;
    for row in pool_rows(&vram.pools, r.width) {
        let column = if row.len() == 1 { r.width } else { (r.width - COLUMN_GAP) / 2.0 };
        let mut x = r.x;
        for pool in row {
            let colour = widgets::segment_colour(t, index, vram.pools.len());
            c.rounded(Rect::new(x, y - 4.0, 8.0, 8.0), 2.0, colour);
            let amount = fit(&format!("{:.1}", gb(pool.bytes)), VALUE, column * 0.5);
            let end = right(c, x + column, y, &amount, VALUE, t.fg);
            let label = fit(&pool.name, LABEL, end - x - POOL_LABEL_X - POOL_GAP);
            left(c, x + POOL_LABEL_X, y, &label, LABEL, t.muted);
            index += 1;
            x += column + COLUMN_GAP;
        }
        y += ROW + 1.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn four_digit_rate_keeps_the_side_column_inside_the_padding() {
        let theme = Theme::EMBER;
        let mut canvas = Canvas::new(crate::Size::new(280.0, 40.0), 1.0, theme.bg);
        rate(&mut canvas, &theme, Rect::new(PAD, 0.0, 280.0 - 2.0 * PAD, 40.0), 1248.0, Some(312.0));
        let picture = canvas.finish(0.0);
        let rows = picture.pixels.chunks_exact(280);
        for row in rows {
            assert!(row[264..].iter().all(|pixel| *pixel == theme.bg.0));
        }
        // The real rate and its label both occupy the bottom line.
        let ink = |x| picture.pixels.chunks_exact(280).skip(18).any(|row| row[x] != theme.bg.0);
        assert!((250..264).any(ink));
    }

    #[test]
    fn generation_badge_snaps_near_whole_multipliers() {
        let badge_for = |backend: &str, ratio| badge(&FrameGeneration { backend: backend.into(), ratio, fps: 124.0 });
        for ratio in [1.85, 2.0, 2.15] {
            assert_eq!(badge_for("DLSS", ratio), "DLSS 2x");
        }
        assert_eq!(badge_for("FSR", 3.0), "FSR 3x");
        assert_eq!(badge_for("DLSS", 3.99), "DLSS 4x");
        assert_eq!(badge_for("XeSS", 1.6), "XeSS 1.6x");
        assert_eq!(badge_for("", 2.0), "Frame gen 2x");
    }
}
