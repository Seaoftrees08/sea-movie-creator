//! `cosmic-text` を用いた純粋 Rust 字幕テキスト・アウトラインラスタライザ。

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex};

use cosmic_text::{
    Align, Attrs, Buffer, Color as CosmicColor, Family, FontSystem, Metrics, Shaping, SwashCache,
};

use crate::core::color::RgbaColor;

use super::decoder::VideoFrameBuffer;
use super::google_fonts::{
    DownloadedGoogleFont, FontCatalogEntry, build_font_catalog, download_google_font_ttf,
    user_downloaded_fonts_dir,
};
use super::visual_properties::{SubtitleProperties, TextAlignment};

const MAX_CACHED_SUBTITLES: usize = 128;

static GLOBAL_SUBTITLE_RENDERER: LazyLock<Mutex<SubtitleRenderer>> =
    LazyLock::new(|| Mutex::new(SubtitleRenderer::new()));

/// テキスト・書式・フォントサイズが同じ字幕をキャッシュ再利用するためのハッシュを算出する。
#[must_use]
pub fn subtitle_content_hash(sub: &SubtitleProperties, font_size: f32, max_width: u32) -> u64 {
    let mut hasher = DefaultHasher::new();
    sub.text.hash(&mut hasher);
    sub.font_family.hash(&mut hasher);
    font_size_quantized(font_size).hash(&mut hasher);
    max_width.hash(&mut hasher);
    sub.text_color.red.hash(&mut hasher);
    sub.text_color.green.hash(&mut hasher);
    sub.text_color.blue.hash(&mut hasher);
    sub.text_color.alpha.hash(&mut hasher);
    sub.outline_color.red.hash(&mut hasher);
    sub.outline_color.green.hash(&mut hasher);
    sub.outline_color.blue.hash(&mut hasher);
    sub.outline_color.alpha.hash(&mut hasher);
    outline_width_quantized(sub.outline_width).hash(&mut hasher);
    match sub.alignment {
        TextAlignment::Left => 0_u8.hash(&mut hasher),
        TextAlignment::Center => 1_u8.hash(&mut hasher),
        TextAlignment::Right => 2_u8.hash(&mut hasher),
    }
    hasher.finish()
}

/// グローバルの字幕キャッシュ付きラスタライザで BGRA8 画像を生成して返す。
#[must_use]
pub fn render_subtitle_cached(
    sub: &SubtitleProperties,
    font_size: f32,
    max_width: u32,
) -> Arc<VideoFrameBuffer> {
    match GLOBAL_SUBTITLE_RENDERER.lock() {
        Ok(mut renderer) => renderer.render_cached(sub, font_size, max_width),
        Err(poisoned) => poisoned
            .into_inner()
            .render_cached(sub, font_size, max_width),
    }
}

/// 実フォントと折り返し幅で計測した字幕レイアウト寸法。
#[derive(Debug, Clone, PartialEq)]
pub struct SubtitleLayoutMetrics {
    /// 折り返し後の行数。
    pub line_count: usize,
    /// 縁取りパディングを含む計測幅（px）。
    pub measured_width_px: u32,
    /// 縁取りパディングを含む計測高さ（px）。
    pub measured_height_px: u32,
    /// 計測に使用したフォントサイズ（px）。
    pub font_size_px: f32,
    /// 計測に使用した折り返し幅（px）。
    pub wrap_width_px: u32,
    /// 要求されたフォントファミリ名。
    pub requested_font_family: String,
    /// 明示フォントファミリが見つからず代替書体で計測された可能性が高いか。
    pub fallback_used: bool,
}

/// グローバルの字幕レンダラを使用して実フォント基準の字幕レイアウト寸法を計測する。
#[must_use]
pub fn measure_subtitle_layout(
    sub: &SubtitleProperties,
    font_size: f32,
    max_width: u32,
) -> SubtitleLayoutMetrics {
    match GLOBAL_SUBTITLE_RENDERER.lock() {
        Ok(mut renderer) => renderer.measure_subtitle(sub, font_size, max_width),
        Err(poisoned) => poisoned
            .into_inner()
            .measure_subtitle(sub, font_size, max_width),
    }
}

/// 標準プリセット・OS 導入フォント・キャッシュ済み Google Fonts を統合したフォント候補一覧を返す。
#[must_use]
pub fn list_available_font_families() -> Vec<FontCatalogEntry> {
    match GLOBAL_SUBTITLE_RENDERER.lock() {
        Ok(renderer) => renderer.available_font_families(),
        Err(poisoned) => poisoned.into_inner().available_font_families(),
    }
}

/// Google Fonts から指定ファミリをユーザー指示により取得し、`fonts/` へ保存して字幕レンダラへ即時登録する。
///
/// # Errors
///
/// HTTP 取得または保存ディレクトリ書き込みに失敗した場合。
pub fn install_google_font_for_subtitles(family: &str) -> Result<DownloadedGoogleFont, String> {
    let dir = user_downloaded_fonts_dir()
        .ok_or_else(|| "フォント保存ディレクトリを取得できませんでした".to_owned())?;
    let downloaded = download_google_font_ttf(family, &dir)?;
    match GLOBAL_SUBTITLE_RENDERER.lock() {
        Ok(mut renderer) => {
            renderer.register_custom_font_files(&downloaded.font_bytes);
        }
        Err(poisoned) => {
            poisoned
                .into_inner()
                .register_custom_font_files(&downloaded.font_bytes);
        }
    }
    Ok(downloaded)
}

/// `user_downloaded_fonts_dir()` 配下のローカル TTF/OTF ファイルを再走査して字幕レンダラへ登録する。
///
/// 任意配布サイトからシェル経由等でフォントファイルを配置した直後に再起動なしで反映させる用途。
///
/// # Errors
///
/// フォント保存ディレクトリの解決に失敗した場合。
pub fn reload_user_downloaded_fonts() -> Result<usize, String> {
    let dir = user_downloaded_fonts_dir()
        .ok_or_else(|| "フォント保存ディレクトリを取得できませんでした".to_owned())?;
    let loaded = match GLOBAL_SUBTITLE_RENDERER.lock() {
        Ok(mut renderer) => renderer.reload_cached_fonts_from_dir(&dir),
        Err(poisoned) => poisoned.into_inner().reload_cached_fonts_from_dir(&dir),
    };
    Ok(loaded)
}

/// `FontSystem` / `SwashCache` とラスタライズ済みキャッシュを保持する字幕レンダラ。
pub struct SubtitleRenderer {
    font_system: FontSystem,
    swash_cache: SwashCache,
    cache: HashMap<u64, Arc<VideoFrameBuffer>>,
    order: VecDeque<u64>,
    cached_families: HashSet<String>,
}

impl Default for SubtitleRenderer {
    fn default() -> Self {
        Self::new()
    }
}

/// 字幕折り返し幅の共通正規化ヘルパー（`compositor` / `surface_bridge` / `canvas_ops` / `quality_review` で共有）。
#[must_use]
pub fn effective_subtitle_wrap_width(sub: &SubtitleProperties, canvas_w: u32) -> u32 {
    sub.max_width_px
        .map_or_else(|| canvas_w.clamp(64, 4096), |w| w.clamp(64, 4096))
}

fn contains_cjk(text: &str) -> bool {
    text.chars().any(|ch| {
        matches!(
            ch as u32,
            0x3000..=0x303F
                | 0x3040..=0x309F
                | 0x30A0..=0x30FF
                | 0x3400..=0x4DBF
                | 0x4E00..=0x9FFF
                | 0xF900..=0xFAFF
                | 0xFF00..=0xFFEF
        )
    })
}

impl SubtitleRenderer {
    /// システムフォントおよびローカルキャッシュ済みフォントを読み込んだ新しい字幕レンダラを生成する。
    #[must_use]
    pub fn new() -> Self {
        let mut font_system = FontSystem::new();
        let cached_families = user_downloaded_fonts_dir()
            .map(|dir| load_cached_fonts_from_dir(&mut font_system, &dir))
            .unwrap_or_default();
        Self {
            font_system,
            swash_cache: SwashCache::new(),
            cache: HashMap::new(),
            order: VecDeque::new(),
            cached_families,
        }
    }

    /// ダウンロード済み等の TTF/OTF バイト列を登録し、既存字幕キャッシュを破棄する。
    pub fn register_custom_font_files(&mut self, files: &[Vec<u8>]) {
        let before = self.collect_db_family_names();
        for bytes in files {
            self.font_system.db_mut().load_font_data(bytes.clone());
        }
        let after = self.collect_db_family_names();
        for fam in after {
            if !before.contains(&fam) {
                self.cached_families.insert(fam);
            }
        }
        self.cache.clear();
        self.order.clear();
    }

    /// 指定ディレクトリ配下の TTF/OTF ファイルを再読込し、新規追加ファミリを登録してキャッシュを破棄する。
    pub fn reload_cached_fonts_from_dir(&mut self, dir: &std::path::Path) -> usize {
        let loaded_families = load_cached_fonts_from_dir(&mut self.font_system, dir);
        let count = loaded_families.len();
        for fam in loaded_families {
            self.cached_families.insert(fam);
        }
        self.cache.clear();
        self.order.clear();
        count
    }

    /// 字幕コンボボックス向けの利用可能フォント候補一覧を返す。
    #[must_use]
    pub fn available_font_families(&self) -> Vec<FontCatalogEntry> {
        let installed: Vec<String> = self.collect_db_family_names().into_iter().collect();
        build_font_catalog(&installed, &self.cached_families)
    }

    fn collect_db_family_names(&self) -> HashSet<String> {
        let mut names = HashSet::new();
        for face in self.font_system.db().faces() {
            for (fam, _) in &face.families {
                let clean = fam.trim();
                if !clean.is_empty() {
                    names.insert(clean.to_owned());
                }
            }
        }
        names
    }

    /// キャッシュを参照しつつ字幕テキストを BGRA8 へラスタライズする。
    pub fn render_cached(
        &mut self,
        sub: &SubtitleProperties,
        font_size: f32,
        max_width: u32,
    ) -> Arc<VideoFrameBuffer> {
        let key = subtitle_content_hash(sub, font_size, max_width);
        if let Some(hit) = self.cache.get(&key) {
            return Arc::clone(hit);
        }

        let frame = Arc::new(self.render_subtitle(sub, font_size, max_width));
        if self.cache.len() >= MAX_CACHED_SUBTITLES
            && let Some(oldest) = self.order.pop_front()
        {
            self.cache.remove(&oldest);
        }
        self.order.push_back(key);
        self.cache.insert(key, Arc::clone(&frame));
        frame
    }

    /// 実フォントのシェーピング結果から字幕の行数・幅・高さを計測する。
    #[must_use]
    // cosmic_text の f32 レイアウト座標を px 整数へ丸めるため許容
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    pub fn measure_subtitle(
        &mut self,
        sub: &SubtitleProperties,
        font_size: f32,
        max_width: u32,
    ) -> SubtitleLayoutMetrics {
        let size_px = if font_size.is_finite() {
            font_size.clamp(6.0, 240.0)
        } else {
            42.0
        };
        let wrap_width = max_width.clamp(64, 4096);
        let requested_font_family = sub.font_family.trim().to_owned();
        let mut fallback_used = self.is_font_fallback_likely(&requested_font_family);

        if sub.text.trim().is_empty() {
            return SubtitleLayoutMetrics {
                line_count: 0,
                measured_width_px: 0,
                measured_height_px: 0,
                font_size_px: size_px,
                wrap_width_px: wrap_width,
                requested_font_family,
                fallback_used,
            };
        }

        let line_height = (size_px * 1.35).max(8.0);
        let outline_px = if sub.outline_width.is_finite() {
            sub.outline_width.clamp(0.0, 16.0)
        } else {
            0.0
        };
        let pad = outline_pad_px(outline_px);
        let content_wrap_width = wrap_width.saturating_sub(pad.saturating_mul(2)).max(32);

        let mut buffer = Buffer::new(&mut self.font_system, Metrics::new(size_px, line_height));
        let mut borrowed = buffer.borrow_with(&mut self.font_system);
        // u32 折り返し幅は画面解像度範囲内で f32 へ安全に変換可能
        #[allow(clippy::cast_precision_loss)]
        borrowed.set_size(Some(content_wrap_width as f32), None);
        let family = resolve_font_family(&sub.font_family);
        let align = match sub.alignment {
            TextAlignment::Left => Align::Left,
            TextAlignment::Center => Align::Center,
            TextAlignment::Right => Align::Right,
        };
        borrowed.set_text(
            &sub.text,
            &Attrs::new().family(family),
            Shaping::Advanced,
            Some(align),
        );
        borrowed.shape_until_scroll(true);

        let mut line_count = 0_usize;
        let mut total_glyphs = 0_usize;
        let mut max_line_w = 0.0_f32;
        let mut max_bottom = 0.0_f32;
        for run in borrowed.layout_runs() {
            line_count += 1;
            total_glyphs += run.glyphs.len();
            max_line_w = max_line_w.max(run.line_w);
            max_bottom = max_bottom.max(run.line_top + run.line_height);
        }

        let mut measured_width_px = if line_count == 0 {
            0
        } else {
            (max_line_w.ceil().max(1.0) as u32).saturating_add(pad * 2)
        };
        let mut measured_height_px = if line_count == 0 {
            0
        } else {
            (max_bottom.ceil().max(line_height) as u32).saturating_add(pad * 2)
        };

        // ヘッドレス環境等で非空白テキストのグリフ解決に失敗した場合のみ決定論的フロア推定を使う
        let has_visible_chars = sub.text.chars().any(|c| !c.is_whitespace());
        let cjk_missing = contains_cjk(&sub.text) && max_line_w < size_px * 0.5;
        if has_visible_chars && (line_count == 0 || total_glyphs == 0 || cjk_missing) {
            let (est_lines, est_w, est_h) = estimate_subtitle_metrics_fallback(
                &sub.text,
                size_px,
                line_height,
                content_wrap_width,
            );
            line_count = est_lines;
            // 1 行折り返し不可時の幅超過を隠さないよう wrap_width でクランプしない
            measured_width_px = est_w.saturating_add(pad * 2);
            measured_height_px = est_h.saturating_add(pad * 2);
            fallback_used = true;
        }

        SubtitleLayoutMetrics {
            line_count,
            measured_width_px,
            measured_height_px,
            font_size_px: size_px,
            wrap_width_px: wrap_width,
            requested_font_family,
            fallback_used,
        }
    }

    fn is_font_fallback_likely(&self, requested: &str) -> bool {
        let lower = requested.trim().to_ascii_lowercase();
        if lower.is_empty() || lower == "serif" || lower == "sans-serif" || lower == "monospace" {
            return false;
        }
        !self
            .available_font_families()
            .iter()
            .any(|entry| entry.is_local && entry.family.eq_ignore_ascii_case(requested.trim()))
    }

    /// キャッシュを介さず字幕テキストと縁取りを BGRA8 バッファへ直接描画する。
    #[must_use]
    pub fn render_subtitle(
        &mut self,
        sub: &SubtitleProperties,
        font_size: f32,
        max_width: u32,
    ) -> VideoFrameBuffer {
        if sub.text.trim().is_empty() {
            return VideoFrameBuffer::solid_bgra8(2, 2, RgbaColor::TRANSPARENT);
        }

        let size_px = if font_size.is_finite() {
            font_size.clamp(6.0, 240.0)
        } else {
            42.0
        };
        let line_height = (size_px * 1.35).max(8.0);
        let wrap_width = max_width.clamp(64, 4096);
        let outline_px = if sub.outline_width.is_finite() {
            sub.outline_width.clamp(0.0, 16.0)
        } else {
            0.0
        };
        let pad = outline_pad_px(outline_px);
        let content_wrap_width = wrap_width.saturating_sub(pad.saturating_mul(2)).max(32);

        let raster = self.rasterize_text_glyphs(sub, size_px, line_height, content_wrap_width, pad);
        let Some(bounds) = raster.bounds else {
            return VideoFrameBuffer::solid_bgra8(2, 2, RgbaColor::TRANSPARENT);
        };

        let outline_mask = if outline_px > 0.05 && sub.outline_color.alpha > 0 {
            compute_outline_alpha(&raster.fg, raster.width, raster.height, outline_px, bounds)
        } else {
            Vec::new()
        };

        composite_cropped_subtitle(&raster, bounds, &outline_mask, sub.outline_color, pad)
    }

    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    fn rasterize_text_glyphs(
        &mut self,
        sub: &SubtitleProperties,
        size_px: f32,
        line_height: f32,
        wrap_width: u32,
        pad: u32,
    ) -> GlyphRasterCanvas {
        let mut buffer = Buffer::new(&mut self.font_system, Metrics::new(size_px, line_height));
        let mut borrowed = buffer.borrow_with(&mut self.font_system);
        borrowed.set_size(Some(wrap_width as f32), None);

        let family = resolve_font_family(&sub.font_family);
        let align = match sub.alignment {
            TextAlignment::Left => Align::Left,
            TextAlignment::Center => Align::Center,
            TextAlignment::Right => Align::Right,
        };
        borrowed.set_text(
            &sub.text,
            &Attrs::new().family(family),
            Shaping::Advanced,
            Some(align),
        );
        borrowed.shape_until_scroll(true);

        let layout_bottom = borrowed
            .layout_runs()
            .map(|run| run.line_top + run.line_height)
            .fold(line_height, f32::max);
        let canvas_w = wrap_width.saturating_add(pad * 2).min(4096);
        let canvas_h = (layout_bottom.ceil() as u32)
            .saturating_add(pad * 2 + 12)
            .clamp(16, 4096);

        let mut canvas = GlyphRasterCanvas::new(canvas_w, canvas_h);
        let text_color = CosmicColor::rgba(
            sub.text_color.red,
            sub.text_color.green,
            sub.text_color.blue,
            sub.text_color.alpha,
        );
        let pad_i32 = i32::try_from(pad).unwrap_or(8);

        borrowed.draw(&mut self.swash_cache, text_color, |x, y, w, h, color| {
            canvas.paint_span(x + pad_i32, y + pad_i32, w, h, color);
        });
        canvas
    }
}

#[derive(Clone, Copy)]
struct PixelBounds {
    min_x: u32,
    min_y: u32,
    max_x: u32,
    max_y: u32,
}

struct GlyphRasterCanvas {
    width: u32,
    height: u32,
    fg: Vec<[u8; 4]>,
    bounds: Option<PixelBounds>,
}

impl GlyphRasterCanvas {
    fn new(width: u32, height: u32) -> Self {
        let len = (width as usize).saturating_mul(height as usize);
        Self {
            width,
            height,
            fg: vec![[0, 0, 0, 0]; len],
            bounds: None,
        }
    }

    fn paint_span(&mut self, x: i32, y: i32, w: u32, h: u32, color: CosmicColor) {
        let alpha = color.a();
        if alpha == 0 || w == 0 || h == 0 {
            return;
        }
        let max_w = i32::try_from(self.width).unwrap_or(i32::MAX);
        let max_h = i32::try_from(self.height).unwrap_or(i32::MAX);
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = x.saturating_add_unsigned(w).min(max_w);
        let y1 = y.saturating_add_unsigned(h).min(max_h);
        if x0 >= x1 || y0 >= y1 {
            return;
        }

        let src = [color.r(), color.g(), color.b(), alpha];
        for py_i in y0..y1 {
            let Ok(py) = u32::try_from(py_i) else {
                continue;
            };
            for px_i in x0..x1 {
                let Ok(px) = u32::try_from(px_i) else {
                    continue;
                };
                let idx = (py as usize) * (self.width as usize) + (px as usize);
                blend_straight_rgba(&mut self.fg[idx], src);
                self.expand_bounds(px, py);
            }
        }
    }

    fn expand_bounds(&mut self, px: u32, py: u32) {
        self.bounds = Some(match self.bounds {
            None => PixelBounds {
                min_x: px,
                min_y: py,
                max_x: px,
                max_y: py,
            },
            Some(b) => PixelBounds {
                min_x: b.min_x.min(px),
                min_y: b.min_y.min(py),
                max_x: b.max_x.max(px),
                max_y: b.max_y.max(py),
            },
        });
    }
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    clippy::cast_precision_loss
)]
fn compute_outline_alpha(
    fg: &[[u8; 4]],
    width: u32,
    height: u32,
    radius_px: f32,
    bounds: PixelBounds,
) -> Vec<u8> {
    let mut mask = vec![0_u8; fg.len()];
    let r_ceil = radius_px.ceil() as i32;
    let mut disk: Vec<(i32, i32, f32)> = Vec::new();
    for dy in -r_ceil..=r_ceil {
        for dx in -r_ceil..=r_ceil {
            let radius_len = ((dx * dx + dy * dy) as f32).sqrt();
            if radius_len <= radius_px + 0.5 {
                let falloff = (radius_px + 0.5 - radius_len).clamp(0.0, 1.0);
                disk.push((dx, dy, falloff));
            }
        }
    }

    let w_i32 = i32::try_from(width).unwrap_or(i32::MAX);
    let h_i32 = i32::try_from(height).unwrap_or(i32::MAX);
    for sy in bounds.min_y..=bounds.max_y {
        for sx in bounds.min_x..=bounds.max_x {
            let src_a = fg[(sy as usize) * (width as usize) + (sx as usize)][3];
            if src_a == 0 {
                continue;
            }
            for &(dx, dy, falloff) in &disk {
                let nx = (sx as i32) + dx;
                let ny = (sy as i32) + dy;
                if nx < 0 || ny < 0 || nx >= w_i32 || ny >= h_i32 {
                    continue;
                }
                let contrib = (f32::from(src_a) * falloff).round().clamp(0.0, 255.0) as u8;
                let dst_idx = (ny as usize) * (width as usize) + (nx as usize);
                mask[dst_idx] = mask[dst_idx].max(contrib);
            }
        }
    }
    mask
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn composite_cropped_subtitle(
    raster: &GlyphRasterCanvas,
    bounds: PixelBounds,
    outline_mask: &[u8],
    outline_color: RgbaColor,
    pad: u32,
) -> VideoFrameBuffer {
    let x0 = bounds.min_x.saturating_sub(pad);
    let y0 = bounds.min_y.saturating_sub(pad);
    let x1 = bounds.max_x.saturating_add(pad + 1).min(raster.width);
    let y1 = bounds.max_y.saturating_add(pad + 1).min(raster.height);
    let crop_w = x1.saturating_sub(x0).max(2);
    let crop_h = y1.saturating_sub(y0).max(2);

    let mut out = vec![0_u8; (crop_w as usize) * (crop_h as usize) * 4];
    for ry in 0..crop_h {
        let sy = (y0 + ry).min(raster.height.saturating_sub(1));
        for rx in 0..crop_w {
            let sx = (x0 + rx).min(raster.width.saturating_sub(1));
            let src_idx = (sy as usize) * (raster.width as usize) + (sx as usize);
            let fg = raster.fg[src_idx];
            let outline_coverage = outline_mask.get(src_idx).copied().unwrap_or(0);
            let out_a =
                ((u16::from(outline_coverage) * u16::from(outline_color.alpha)) / 255) as u8;
            let outline = [
                outline_color.red,
                outline_color.green,
                outline_color.blue,
                out_a,
            ];
            let blended = composite_fg_over_bg(fg, outline);
            let dst_idx = ((ry as usize) * (crop_w as usize) + (rx as usize)) * 4;
            out[dst_idx] = blended[2];
            out[dst_idx + 1] = blended[1];
            out[dst_idx + 2] = blended[0];
            out[dst_idx + 3] = blended[3];
        }
    }

    VideoFrameBuffer::new_bgra8(crop_w, crop_h, out)
        .unwrap_or_else(|_| VideoFrameBuffer::solid_bgra8(2, 2, RgbaColor::TRANSPARENT))
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn blend_straight_rgba(dst: &mut [u8; 4], src: [u8; 4]) {
    if src[3] == 0 {
        return;
    }
    if dst[3] == 0 {
        *dst = src;
        return;
    }
    *dst = composite_fg_over_bg(src, *dst);
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn composite_fg_over_bg(fg: [u8; 4], bg: [u8; 4]) -> [u8; 4] {
    let fa = f64::from(fg[3]) / 255.0;
    let ba = f64::from(bg[3]) / 255.0;
    let inv_fa = 1.0 - fa;
    let out_a = fa + ba * inv_fa;
    if out_a <= 1e-4 {
        return [0, 0, 0, 0];
    }
    let mix = |fc: u8, bc: u8| -> u8 {
        let premul = f64::from(fc) * fa + f64::from(bc) * ba * inv_fa;
        (premul / out_a).clamp(0.0, 255.0).round() as u8
    };
    [
        mix(fg[0], bg[0]),
        mix(fg[1], bg[1]),
        mix(fg[2], bg[2]),
        (out_a * 255.0).clamp(0.0, 255.0).round() as u8,
    ]
}

fn resolve_font_family(font_family: &str) -> Family<'_> {
    let trimmed = font_family.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("sans-serif") {
        Family::SansSerif
    } else if trimmed.eq_ignore_ascii_case("serif") {
        Family::Serif
    } else if trimmed.eq_ignore_ascii_case("monospace") {
        Family::Monospace
    } else {
        Family::Name(trimmed)
    }
}

fn load_cached_fonts_from_dir(font_system: &mut FontSystem, dir: &Path) -> HashSet<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return HashSet::new();
    };
    let mut before = HashSet::new();
    for face in font_system.db().faces() {
        for (fam, _) in &face.families {
            before.insert(fam.clone());
        }
    }
    for entry in entries.flatten() {
        let path = entry.path();
        let is_font = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("ttf") || e.eq_ignore_ascii_case("otf"));
        if is_font && let Ok(bytes) = std::fs::read(&path) {
            font_system.db_mut().load_font_data(bytes);
        }
    }
    let mut cached = HashSet::new();
    for face in font_system.db().faces() {
        for (fam, _) in &face.families {
            if !before.contains(fam) {
                cached.insert(fam.clone());
            }
        }
    }
    cached
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn outline_pad_px(outline_width: f32) -> u32 {
    (outline_width.ceil() as u32).saturating_add(4)
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn font_size_quantized(size: f32) -> u32 {
    (size.clamp(1.0, 500.0) * 10.0).round() as u32
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn outline_width_quantized(width: f32) -> u32 {
    (width.clamp(0.0, 100.0) * 10.0).round() as u32
}

// フォント欠落環境（ヘッドレス Linux CI 等）向けの文字幅ベース決定論折り返し推定
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
fn estimate_subtitle_metrics_fallback(
    text: &str,
    size_px: f32,
    line_height: f32,
    content_wrap_width: u32,
) -> (usize, u32, u32) {
    let wrap_f = content_wrap_width.max(32) as f32;
    let mut lines = 0_usize;
    let mut max_w = 0.0_f32;
    for raw_line in text.lines() {
        if raw_line.is_empty() {
            lines += 1;
            continue;
        }
        let mut cur_w = 0.0_f32;
        let mut line_started = false;
        for ch in raw_line.chars() {
            let adv = if ch.is_ascii() {
                size_px * 0.55
            } else {
                size_px
            };
            if line_started && cur_w + adv > wrap_f {
                lines += 1;
                max_w = max_w.max(cur_w);
                cur_w = adv;
            } else {
                cur_w += adv;
                line_started = true;
            }
        }
        if line_started {
            lines += 1;
            max_w = max_w.max(cur_w);
        }
    }
    let final_lines = lines.max(1);
    let est_w = max_w.ceil().max(1.0) as u32;
    let est_h = (line_height * final_lines as f32).ceil().max(line_height) as u32;
    (final_lines, est_w, est_h)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::animation::AnimatedParameter;
    use crate::media::visual_properties::VisualProperties;

    #[test]
    fn renders_japanese_multiline_subtitle_with_outline_pixels() {
        let mut renderer = SubtitleRenderer::new();
        let sub = SubtitleProperties {
            text: "テスト字幕テスト\nSecond Line".to_owned(),
            font_family: "sans-serif".to_owned(),
            font_size: AnimatedParameter::constant(36.0),
            text_color: RgbaColor::new(255, 255, 255, 255),
            outline_color: RgbaColor::new(255, 0, 0, 255),
            outline_width: 3.0,
            max_width_px: None,
            alignment: TextAlignment::Center,
            visual: VisualProperties::default(),
        };

        let first = renderer.render_cached(&sub, 36.0, 640);
        assert!(first.width > 40);
        assert!(first.height > 40);

        let mut opaque_count = 0_usize;
        let mut has_red_outline = false;
        let mut has_white_fill = false;
        for px in first.data.as_chunks::<4>().0 {
            if px[3] > 200 {
                opaque_count += 1;
            }
            if px[3] > 180 && px[2] > 200 && px[0] < 60 && px[1] < 60 {
                has_red_outline = true;
            }
            if px[3] > 200 && px[0] > 200 && px[1] > 200 && px[2] > 200 {
                has_white_fill = true;
            }
        }

        assert!(opaque_count > 100);
        assert!(has_white_fill, "expected white fill glyph pixels");
        assert!(has_red_outline, "expected red outline pixels around glyphs");

        let second = renderer.render_cached(&sub, 36.0, 640);
        assert!(Arc::ptr_eq(&first, &second));
    }

    #[test]
    fn empty_subtitle_produces_minimal_transparent_buffer() {
        let mut renderer = SubtitleRenderer::new();
        let sub = SubtitleProperties::new("   ");
        let frame = renderer.render_subtitle(&sub, 32.0, 640);
        assert_eq!((frame.width, frame.height), (2, 2));
        assert!(frame.data.as_chunks::<4>().0.iter().all(|px| px[3] == 0));
    }

    #[test]
    fn measure_subtitle_grows_with_text_and_wraps_on_narrow_width() {
        let mut renderer = SubtitleRenderer::new();
        let short = SubtitleProperties::new("短い字幕");
        let long =
            SubtitleProperties::new("とても長い日本語の字幕テキストで自動改行を確認する文章です");
        let m_short = renderer.measure_subtitle(&short, 40.0, 1200);
        let m_long_wide = renderer.measure_subtitle(&long, 40.0, 1200);
        let m_long_narrow = renderer.measure_subtitle(&long, 40.0, 320);
        let m_big = renderer.measure_subtitle(&short, 72.0, 1200);

        assert!(m_short.line_count >= 1);
        assert!(m_long_wide.measured_width_px > m_short.measured_width_px);
        assert!(m_long_narrow.line_count > m_long_wide.line_count);
        assert!(m_big.measured_height_px > m_short.measured_height_px);
        assert!(!m_short.fallback_used);

        let missing_font = SubtitleProperties {
            font_family: "NonExistentFontXYZ_999".to_owned(),
            ..short
        };
        assert!(
            renderer
                .measure_subtitle(&missing_font, 40.0, 800)
                .fallback_used
        );
    }
}
