//! Software rasteriser: draws a grid of character cells into a 0RGB pixel buffer.
//! Used by the GUI player. Pre-renders one coverage bitmap per shade, so drawing
//! a frame is just blitting small bitmaps – no terminal involved.

use crate::{Cell, Style};
use fontdue::{Font, FontSettings};

/// Bundled so ASCII styles work everywhere (DejaVu licence: assets/DejaVu-LICENSE.txt).
const MONO_FONT: &[u8] = include_bytes!("../assets/DejaVuSansMono.ttf");

/// (path, collection index) of common system fonts that contain kanji.
const CJK_FONTS: &[(&str, u32)] = &[
    // Windows
    ("C:\\Windows\\Fonts\\msgothic.ttc", 0),
    ("C:\\Windows\\Fonts\\YuGothM.ttc", 0),
    ("C:\\Windows\\Fonts\\meiryo.ttc", 0),
    ("C:\\Windows\\Fonts\\msyh.ttc", 0),
    ("C:\\Windows\\Fonts\\simsun.ttc", 0),
    ("C:\\Windows\\Fonts\\malgun.ttf", 0),
    // macOS
    ("/System/Library/Fonts/PingFang.ttc", 0),
    ("/System/Library/Fonts/ヒラギノ角ゴシック W3.ttc", 0),
    ("/Library/Fonts/Arial Unicode.ttf", 0),
    // Linux
    ("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc", 0),
    ("/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc", 0),
    ("/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc", 0),
    ("/usr/share/fonts/truetype/wqy/wqy-microhei.ttc", 0),
    ("/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc", 0),
    (
        "/usr/share/fonts/truetype/droid/DroidSansFallbackFull.ttf",
        0,
    ),
];

pub struct Atlas {
    pub cw: usize,
    pub ch: usize,
    glyphs: Vec<Vec<u8>>,     // per shade: cw*ch coverage values
    uniform: Vec<Option<u8>>, // shade has the same coverage everywhere (blocks): fast path
}

fn block_coverage(s: &str) -> Option<u8> {
    match s {
        "░" => Some(64),
        "▒" => Some(128),
        "▓" => Some(192),
        "█" => Some(255),
        _ => None,
    }
}

fn load_cjk(probe: char) -> Result<Font, String> {
    for &(path, index) in CJK_FONTS {
        if let Ok(bytes) = std::fs::read(path) {
            let settings = FontSettings {
                collection_index: index,
                ..FontSettings::default()
            };
            if let Ok(f) = Font::from_bytes(bytes, settings) {
                if f.lookup_glyph_index(probe) != 0 {
                    return Ok(f);
                }
            }
        }
    }
    Err(
        "no system font with kanji was found (styles 3 and 4 need one). Try styles 1, 2, 5 or 6."
            .into(),
    )
}

fn closest_supported_glyph(
    shades: &[&str],
    index: usize,
    is_supported: impl Fn(char) -> bool,
) -> Option<char> {
    let glyph_at = |i: usize| shades.get(i)?.chars().next();
    if let Some(glyph) = glyph_at(index).filter(|&glyph| is_supported(glyph)) {
        return Some(glyph);
    }

    for distance in 1..shades.len() {
        if let Some(glyph) = index
            .checked_sub(distance)
            .filter(|&i| i > 0)
            .and_then(glyph_at)
            .filter(|&glyph| is_supported(glyph))
        {
            return Some(glyph);
        }
        if let Some(glyph) = index
            .checked_add(distance)
            .filter(|&i| i < shades.len())
            .and_then(glyph_at)
            .filter(|&glyph| is_supported(glyph))
        {
            return Some(glyph);
        }
    }
    None
}

impl Atlas {
    /// `base` = width in pixels of a narrow cell; narrow cells are base x 2*base,
    /// full-width (kanji) cells are 2*base x 2*base.
    pub fn new(style: &Style, base: usize) -> Result<Atlas, String> {
        let base = base.max(1);
        let (cw, ch) = if style.fullwidth {
            (base * 2, base * 2)
        } else {
            (base, base * 2)
        };

        let needs_font = style
            .shades
            .iter()
            .skip(1)
            .any(|s| block_coverage(s).is_none());
        let mut font: Option<Font> = None;
        let mut px = 1.0f32;
        let (mut ascent, mut line_h) = (0.0f32, 0.0f32);
        if needs_font {
            let f = if style.fullwidth {
                load_cjk('一')?
            } else {
                Font::from_bytes(MONO_FONT, FontSettings::default()).map_err(|e| e.to_string())?
            };
            let measure = if style.fullwidth { '一' } else { 'M' };
            px = cw as f32 / f.metrics(measure, 1.0).advance_width.max(0.1);
            let lm = f
                .horizontal_line_metrics(px)
                .ok_or("font has no line metrics")?;
            ascent = lm.ascent;
            line_h = lm.ascent - lm.descent;
            font = Some(f);
        }
        let baseline = (ch as f32 - line_h) / 2.0 + ascent;

        let mut glyphs = Vec::new();
        let mut uniform = Vec::new();
        for (i, s) in style.shades.iter().enumerate() {
            let mut cov = vec![0u8; cw * ch];
            if i > 0 {
                if let Some(c) = block_coverage(s) {
                    cov.fill(c);
                } else if let (Some(f), Some(c)) = (font.as_ref(), s.chars().next()) {
                    let glyph = closest_supported_glyph(&style.shades, i, |candidate| {
                        f.lookup_glyph_index(candidate) != 0
                    })
                    .unwrap_or(c);
                    let (m, bmp) = f.rasterize(glyph, px);
                    let x0 = ((cw as f32 - m.advance_width) / 2.0).round() as i32 + m.xmin;
                    let y0 = (baseline - (m.ymin as f32 + m.height as f32)).round() as i32;
                    for row in 0..m.height {
                        for col in 0..m.width {
                            let (x, y) = (x0 + col as i32, y0 + row as i32);
                            if x >= 0 && y >= 0 && (x as usize) < cw && (y as usize) < ch {
                                cov[y as usize * cw + x as usize] = bmp[row * m.width + col];
                            }
                        }
                    }
                }
            }
            uniform.push(if i > 0 && cov.iter().all(|&v| v == cov[0]) {
                Some(cov[0])
            } else {
                None
            });
            glyphs.push(cov);
        }
        Ok(Atlas {
            cw,
            ch,
            glyphs,
            uniform,
        })
    }

    /// Draw `cells` (gw x gh) centred into `buf` (win_w x win_h, 0RGB, black background).
    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &self,
        cells: &[Cell],
        gw: usize,
        gh: usize,
        color: bool,
        buf: &mut [u32],
        win_w: usize,
        win_h: usize,
    ) {
        buf.fill(0);
        let (cw, ch) = (self.cw, self.ch);
        let ox = win_w.saturating_sub(gw * cw) / 2;
        let oy = win_h.saturating_sub(gh * ch) / 2;
        let end = ((oy + gh * ch) * win_w).min(buf.len());
        let region = &mut buf[(oy * win_w).min(end)..end];

        let threads = crate::worker_threads(gw * gh);
        let band = gh.div_ceil(threads).max(1);
        if threads <= 1 {
            self.draw_rows(cells, gw, 0, region, win_w, ox, color);
        } else {
            std::thread::scope(|sc| {
                for (bi, chunk) in region.chunks_mut(band * ch * win_w).enumerate() {
                    sc.spawn(move || self.draw_rows(cells, gw, bi * band, chunk, win_w, ox, color));
                }
            });
        }
    }

    /// Draw cell rows starting at `cy0` into `rows` (a horizontal band of the pixel buffer).
    #[allow(clippy::too_many_arguments)]
    fn draw_rows(
        &self,
        cells: &[Cell],
        gw: usize,
        cy0: usize,
        rows: &mut [u32],
        win_w: usize,
        ox: usize,
        color: bool,
    ) {
        let (cw, ch) = (self.cw, self.ch);
        let band_rows = rows.len() / (ch * win_w);
        for r in 0..band_rows {
            let cell_row = &cells[(cy0 + r) * gw..(cy0 + r + 1) * gw];
            for (cx, &cell) in cell_row.iter().enumerate() {
                let idx = (cell >> 24) as usize;
                if idx == 0 {
                    continue;
                }
                let (cr, cg, cb) = if color {
                    ((cell >> 16) & 255, (cell >> 8) & 255, cell & 255)
                } else {
                    (255, 255, 255)
                };
                let x0 = ox + cx * cw;
                if x0 + cw > win_w {
                    continue;
                }
                if let Some(cov) = self.uniform[idx] {
                    let c = cov as u32;
                    let px = ((cr * c / 255) << 16) | ((cg * c / 255) << 8) | (cb * c / 255);
                    for row in 0..ch {
                        let o = (r * ch + row) * win_w + x0;
                        rows[o..o + cw].fill(px);
                    }
                } else {
                    let glyph = &self.glyphs[idx];
                    for row in 0..ch {
                        let o = (r * ch + row) * win_w + x0;
                        let gr = &glyph[row * cw..(row + 1) * cw];
                        for (d, &cov) in rows[o..o + cw].iter_mut().zip(gr) {
                            if cov > 0 {
                                let c = cov as u32;
                                *d =
                                    ((cr * c / 255) << 16) | ((cg * c / 255) << 8) | (cb * c / 255);
                            }
                        }
                    }
                }
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::closest_supported_glyph;

    #[test]
    fn missing_shade_uses_nearest_supported_nonblank_glyph() {
        let shades = [" ", "一", "二", "三", "龘"];
        let supported = |glyph| matches!(glyph, '一' | '二' | '三');

        assert_eq!(closest_supported_glyph(&shades, 4, supported), Some('三'));
    }

    #[test]
    fn missing_glyph_prefers_the_lower_shade_on_a_tie() {
        let shades = [" ", "一", "二", "三"];
        let supported = |glyph| matches!(glyph, '一' | '三');

        assert_eq!(closest_supported_glyph(&shades, 2, supported), Some('一'));
    }
}
