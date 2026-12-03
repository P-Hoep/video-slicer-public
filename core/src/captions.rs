//! Burned-in captions: the short page of narration being spoken, with the current
//! word highlighted. Each slice voices exactly one narration word (or phrase), so a
//! slice's caption is a single still image, drawn here as transparent RGBA pixels
//! that the renderer overlays while the slice plays.

use crate::text::normalize;
use ab_glyph::{Font, FontVec, PxScale, PxScaleFont, ScaleFont};
use anyhow::{Context, Result};
use std::ops::Range;

/// A rendered caption: `width` x `height` straight-alpha RGBA pixels, to be drawn
/// at the frame's full width with its top at `position` of the frame height.
pub struct CaptionImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

const FILL: [u8; 3] = [255, 255, 255];
const HIGHLIGHT: [u8; 3] = [255, 214, 0];
/// Most rows of text shown at once; longer lines are split across pages.
const MAX_ROWS: usize = 2;

/// One whitespace-separated piece of the narration as displayed, and the
/// narration word indices (as produced by `text::narration_words`) it covers.
struct Token {
    text: String,
    words: Range<usize>,
}

pub struct Captioner {
    font: FontVec,
    font_id: String,
    pages: Vec<Vec<Token>>,
    /// Narration word index -> page index.
    page_of: Vec<usize>,
    width: u32,
    height: u32,
    /// Top of the caption block, as a fraction of the frame height.
    pub position: f32,
}

impl Captioner {
    /// `font_id` names the font in cache keys (e.g. its path).
    pub fn new(narration: &str, font: Vec<u8>, font_id: &str, width: u32, height: u32) -> Result<Self> {
        let font = FontVec::try_from_vec(font).context("unsupported font file")?;

        let scaled = font.as_scaled(PxScale::from(font_size(width, height)));
        let max_w = max_row_width(width);

        // Split each line into display tokens, numbering the narration words they
        // contain with the same separators `narration_words` uses, then split the
        // tokens into pages small enough to fit on screen.
        let mut pages = Vec::new();
        let mut page_of = Vec::new();
        let mut next_word = 0;
        for line in narration.lines() {
            let mut tokens = Vec::new();
            for raw in line.split_whitespace() {
                let n = raw
                    .split(|c: char| matches!(c, '-' | '\u{2013}' | '\u{2014}' | '/'))
                    .filter(|p| !normalize(p).is_empty())
                    .count();
                tokens.push(Token { text: raw.to_string(), words: next_word..next_word + n });
                next_word += n;
            }
            for page in paginate(tokens, &scaled, max_w) {
                page_of.extend(std::iter::repeat_n(pages.len(), page.iter().map(|t| t.words.len()).sum()));
                pages.push(page);
            }
        }

        Ok(Self {
            font,
            font_id: font_id.to_string(),
            pages,
            page_of,
            width,
            height,
            position: 0.68,
        })
    }

    /// A key identifying the image `image(words)` would draw, for caching. Keyed on
    /// the page's text, not just its position: another narration can have different
    /// words at the same spot.
    pub fn key(&self, words: Range<usize>) -> Option<String> {
        let &page = self.page_of.get(words.start)?;
        let tokens = &self.pages[page];
        let text: Vec<&str> = tokens.iter().map(|t| t.text.as_str()).collect();
        let lit = words.start.saturating_sub(tokens[0].words.start)..words.end.saturating_sub(tokens[0].words.start);
        Some(format!("v3|{}|{}x{}|{}|{lit:?}", self.font_id, self.width, self.height, text.join(" ")))
    }

    /// The caption for a slice voicing narration words `words`. An empty range
    /// shows the page of `words.start` with no highlight.
    pub fn image(&self, words: Range<usize>) -> Option<CaptionImage> {
        let &page = self.page_of.get(words.start)?;
        let tokens = &self.pages[page];
        let size = font_size(self.width, self.height);
        let font = self.font.as_scaled(PxScale::from(size));
        let space = font.h_advance(font.glyph_id(' '));
        let text_width = |s: &str| text_width(&font, s);
        let rows = wrap(tokens, &font, max_row_width(self.width));

        let stroke = (size * 0.09).round().max(1.0) as i32;
        let line_h = (font.height() + font.line_gap()) * 1.05;
        let pad = (size * 0.35).round();
        let (w, h) = (self.width as usize, (line_h * rows.len() as f32 + 2.0 * pad).ceil() as usize);
        let widest = rows
            .iter()
            .map(|row| text_width(&row.iter().map(|&k| tokens[k].text.as_str()).collect::<Vec<_>>().join(" ")))
            .fold(0f32, f32::max);
        let mut cov = vec![0f32; w * h];
        let mut col = vec![FILL; w * h];

        for (r, row) in rows.iter().enumerate() {
            let row_text: Vec<&str> = row.iter().map(|&k| tokens[k].text.as_str()).collect();
            let total = text_width(&row_text.join(" "));
            let mut x = (w as f32 - total) / 2.0;
            let baseline = pad + font.ascent() + line_h * r as f32;
            for &k in row {
                let t = &tokens[k];
                let lit = t.words.start < words.end && words.start < t.words.end;
                let color = if lit { HIGHLIGHT } else { FILL };
                for c in t.text.chars() {
                    let glyph = font.glyph_id(c).with_scale_and_position(size, ab_glyph::point(x, baseline));
                    x += font.h_advance(glyph.id);
                    let Some(outlined) = self.font.outline_glyph(glyph) else { continue };
                    let b = outlined.px_bounds();
                    outlined.draw(|gx, gy, v| {
                        let (px, py) = (b.min.x as i32 + gx as i32, b.min.y as i32 + gy as i32);
                        if px >= 0 && py >= 0 && (px as usize) < w && (py as usize) < h {
                            let i = py as usize * w + px as usize;
                            if v > cov[i] {
                                cov[i] = v;
                                col[i] = color;
                            }
                        }
                    });
                }
                x += space;
            }
        }

        // A translucent box behind the text keeps it readable over busy footage and
        // over captions that are already burned into the source videos.
        let (bx0, bx1) = ((w as f32 - widest) / 2.0 - pad, (w as f32 + widest) / 2.0 + pad);
        let radius = pad;
        let in_box = |x: f32, y: f32| -> bool {
            if x < bx0 || x > bx1 || y < 0.0 || y > h as f32 {
                return false;
            }
            let cx = x.clamp(bx0 + radius, bx1 - radius);
            let cy = y.clamp(radius, h as f32 - radius);
            (x - cx).powi(2) + (y - cy).powi(2) <= radius * radius
        };

        // Outline: the glyph coverage dilated by a disc of radius `stroke`.
        let mut out = vec![0u8; w * h * 4];
        for y in 0..h as i32 {
            for x in 0..w as i32 {
                let mut s = 0f32;
                for dy in -stroke..=stroke {
                    for dx in -stroke..=stroke {
                        if dx * dx + dy * dy > stroke * stroke {
                            continue;
                        }
                        let (sx, sy) = (x + dx, y + dy);
                        if sx >= 0 && sy >= 0 && (sx as usize) < w && (sy as usize) < h {
                            s = s.max(cov[sy as usize * w + sx as usize]);
                        }
                    }
                }
                let bg = if in_box(x as f32 + 0.5, y as f32 + 0.5) { 0.6 } else { 0.0 };
                let s = s + bg * (1.0 - s);
                let i = y as usize * w + x as usize;
                let f = cov[i];
                let a = f + s * (1.0 - f);
                if a <= 0.0 {
                    continue;
                }
                let rgb = col[i].map(|c| (c as f32 * f / a).round() as u8);
                out[i * 4..i * 4 + 4].copy_from_slice(&[rgb[0], rgb[1], rgb[2], (a * 255.0).round() as u8]);
            }
        }
        Some(CaptionImage { width: w as u32, height: h as u32, rgba: out })
    }
}

/// From the frame's shorter side, so captions stay on screen in landscape too.
fn font_size(width: u32, height: u32) -> f32 {
    width.min(height) as f32 * 0.075
}

fn max_row_width(width: u32) -> f32 {
    width as f32 * 0.9
}

fn text_width(font: &PxScaleFont<&FontVec>, s: &str) -> f32 {
    s.chars().map(|c| font.h_advance(font.glyph_id(c))).sum()
}

/// Greedy word wrap, as token indices per row.
fn wrap(tokens: &[Token], font: &PxScaleFont<&FontVec>, max_w: f32) -> Vec<Vec<usize>> {
    let space = font.h_advance(font.glyph_id(' '));
    let mut rows: Vec<Vec<usize>> = vec![vec![]];
    let mut row_w = 0.0;
    for (k, t) in tokens.iter().enumerate() {
        let w = text_width(font, &t.text);
        let row = rows.last_mut().unwrap();
        if !row.is_empty() && row_w + space + w > max_w {
            rows.push(vec![k]);
            row_w = w;
        } else {
            row_w += if row.is_empty() { w } else { space + w };
            row.push(k);
        }
    }
    rows
}

/// Split a line's tokens into pages of at most `MAX_ROWS` rows, ending a page at
/// the end of each sentence.
fn paginate(tokens: Vec<Token>, font: &PxScaleFont<&FontVec>, max_w: f32) -> Vec<Vec<Token>> {
    let mut pages = Vec::new();
    let mut page: Vec<Token> = Vec::new();
    for token in tokens {
        let ends_sentence = token.text.trim_end_matches(['"', '\'', '\u{201D}', '\u{2019}', ')']).ends_with(['.', '!', '?']);
        page.push(token);
        if wrap(&page, font, max_w).len() > MAX_ROWS {
            let last = page.pop().unwrap();
            pages.push(std::mem::take(&mut page));
            page.push(last);
        }
        if ends_sentence {
            pages.push(std::mem::take(&mut page));
        }
    }
    if !page.is_empty() {
        pages.push(page);
    }
    pages
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::narration_words;

    fn captioner(narration: &str, w: u32, h: u32) -> Captioner {
        Captioner::new(narration, crate::DEFAULT_FONT.to_vec(), "default", w, h).unwrap()
    }

    #[test]
    fn long_lines_split_into_short_pages() {
        let narration = "Short opener!\nThere is definitely some pretty fun content to be made from these videos. \
                         I had thought about doing an autotune thing like that but I'm not musical at all and this \
                         sentence just keeps on going for a long time.\n\nwell-known end";
        for (w, h) in [(576, 1024), (1920, 1080)] {
            let c = captioner(narration, w, h);
            let font = c.font.as_scaled(PxScale::from(font_size(w, h)));
            assert!(c.pages.len() > 4);
            assert_eq!(c.page_of.len(), narration_words(narration).len());
            assert!(c.page_of.windows(2).all(|p| p[1] == p[0] || p[1] == p[0] + 1));
            assert!(c.pages.iter().all(|p| wrap(p, &font, max_row_width(w)).len() <= MAX_ROWS));
        }
    }

    #[test]
    fn sentences_end_a_page() {
        let c = captioner("One two. Three \"four?\" Five", 576, 1024);
        let text: Vec<Vec<&str>> = c.pages.iter().map(|p| p.iter().map(|t| t.text.as_str()).collect()).collect();
        assert_eq!(text, [vec!["One", "two."], vec!["Three", "\"four?\""], vec!["Five"]]);
    }
}
