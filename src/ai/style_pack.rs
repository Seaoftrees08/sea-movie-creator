//! 019 Q4: スタイルパック・複数写真レイアウト・実フォント計測ベース字幕フィット配置モジュール。
//!
//! 既存 3 スタイル（`wedding_warm` / `classic_mincho` / `modern_clean`）の互換性を維持しつつ、
//! 明るい余白主体の式場向け・雑誌風の旅行向け・縦型短尺向けを追加提供します。
//! 字幕は実フォント (`cosmic-text`) で幅・高さ・行数を計測し、
//! 「位置調整 → 改行 → 許容範囲縮小 → AI 短縮依頼（固定文は絶対に切らない）」の順で処理します。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::ai::blueprint::KenBurnsMotion;
use crate::ai::toolbox::ToolExecutionContext;
use crate::core::animation::AnimatedParameter;
use crate::core::color::RgbaColor;
use crate::core::ids::{ClipId, ClipRef};
use crate::media::subtitle_renderer::measure_subtitle_layout;
use crate::media::visual_properties::SubtitleProperties;
use crate::timeline::command::{EditCommand, ParameterPath, ParameterTarget, ParameterValue};
use crate::timeline::document::{AssetKind, Clip, ClipKind, ProjectDocument};

/// 対応するシーンレイアウト種別。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SceneLayoutKind {
    /// 全画面フィット表示。
    #[default]
    FullBleed,
    /// 左右分割表示（左に写真、右に字幕／補足）。
    SplitHorizontal,
    /// 余白を広めに取った額縁表示。
    FramedMargin,
    /// 2〜4 枚の複数写真を格子配置。
    MultiGrid,
}

/// 動画・シーン単位で適用できるスタイルパック定義。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StylePack {
    /// 安定したスタイルパック ID。
    pub id: String,
    /// カタログ版番号。
    pub version: u64,
    /// 表示名。
    pub display_name: String,
    /// 用途・特徴の説明。
    pub description: String,
    /// 推奨画面比率一覧。
    pub supported_aspect_ratios: Vec<String>,
    /// 背景色。
    pub background_color: RgbaColor,
    /// 本文文字色。
    pub text_color: RgbaColor,
    /// 縁取り色。
    pub outline_color: RgbaColor,
    /// アクセントカラー。
    pub accent_color: RgbaColor,
    /// 既定フォントファミリ。
    pub font_family: String,
    /// タイトル標準フォントサイズ（px）。
    pub title_font_size: f64,
    /// 本文標準フォントサイズ（px）。
    pub body_font_size: f64,
    /// 縮小許容の下限フォントサイズ（px）。
    pub min_body_font_size: f64,
    /// 縁取り幅（px）。
    pub outline_width: f64,
    /// 左右安全余白比率（キャンバス幅に対する割合）。
    pub safe_margin_x_ratio: f64,
    /// 上側安全余白比率（キャンバス高さに対する割合）。
    pub safe_margin_top_ratio: f64,
    /// 下側安全余白比率（キャンバス高さに対する割合）。
    pub safe_margin_bottom_ratio: f64,
    /// 既定レイアウト。
    pub default_layout: SceneLayoutKind,
    /// 対応レイアウト一覧。
    pub supported_layouts: Vec<SceneLayoutKind>,
    /// 対応モーション一覧。
    pub supported_motions: Vec<KenBurnsMotion>,
    /// 既定クロスフェード秒数。
    pub default_transition_overlap_seconds: f64,
    /// 既定スライド秒数。
    pub default_seconds_per_slide: f64,
}

/// キャンバス中心基準の字幕安全領域（px）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SafeBoxPx {
    /// 中心 X 座標（キャンバス中心基準）。
    pub x_center_px: f64,
    /// 中心 Y 座標（キャンバス中心基準）。
    pub y_center_px: f64,
    /// 最大許容幅（px）。
    pub max_width_px: u32,
    /// 最大許容高さ（px）。
    pub max_height_px: u32,
}

/// 実フォント計測による字幕フィット結果。
// API 境界の独立状態フラグ（収容可否・代替書体・AI短縮要否・固定文はみ出し）をそのまま表現するため許容
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubtitleFitResult {
    /// 安全領域内に収まったか。
    pub fits: bool,
    /// 最終フォントサイズ（px）。
    pub final_font_size: f64,
    /// 最終 X 座標（キャンバス中心基準）。
    pub final_x: f64,
    /// 最終 Y 座標（キャンバス中心基準）。
    pub final_y: f64,
    /// 実フォント計測幅（px）。
    pub measured_width_px: u32,
    /// 実フォント計測高さ（px）。
    pub measured_height_px: u32,
    /// 折り返し後の行数。
    pub line_count: usize,
    /// 安全領域幅（px）。
    pub box_width_px: u32,
    /// 安全領域高さ（px）。
    pub box_height_px: u32,
    /// 代替書体フォールバックが起きた可能性が高いか。
    pub fallback_font_used: bool,
    /// 収まらず AI による短縮案提案が必要か（固定文は `false`）。
    pub needs_ai_shortening: bool,
    /// 固定文のため変更できずはみ出しが残ったか。
    pub locked_overflow: bool,
    /// 短縮が必要な場合の目安文字数。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended_max_chars: Option<usize>,
}

/// `build_scene_layout_commands` の生成結果。
#[derive(Debug, Clone, PartialEq)]
pub struct SceneLayoutApplyResult {
    /// 適用したスタイルパック ID。
    pub style_id: String,
    /// 適用したレイアウト種別。
    pub layout_id: SceneLayoutKind,
    /// 更新対象クリップ ID 一覧。
    pub updated_clip_ids: Vec<String>,
    /// 字幕フィット計測結果（字幕対象指定時）。
    pub subtitle_fit: Option<SubtitleFitResult>,
    /// 生成された単一バッチコマンド。
    pub command: EditCommand,
}

/// `get_style_preset` ツール引数。
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct GetStylePresetArgs {
    /// 取得するスタイル ID（省略時は全スタイル一覧を返す）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style_id: Option<String>,
}

/// `apply_scene_layout` ツール引数。
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ApplySceneLayoutArgs {
    /// 適用するスタイルパック ID。
    pub style_id: String,
    /// 適用するレイアウト種別。
    pub layout: SceneLayoutKind,
    /// 配置対象の画像／動画クリップ ID 一覧。
    pub clip_ids: Vec<String>,
    /// 実測フィットを適用する字幕クリップ ID（任意）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle_clip_id: Option<String>,
    /// 字幕本文がロック済みか（`true` 時ははみ出しても `locked_overflow` 報告のみで短縮要求しない）。
    #[serde(default)]
    pub subtitle_locked: bool,
    /// 期待する `DraftSandbox` リビジョン（不一致時は拒否）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_draft_revision: Option<u64>,
    /// 冪等操作 ID。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
}

fn all_supported_motions() -> Vec<KenBurnsMotion> {
    vec![
        KenBurnsMotion::Static,
        KenBurnsMotion::ZoomIn,
        KenBurnsMotion::ZoomOut,
        KenBurnsMotion::PanLeft,
        KenBurnsMotion::PanRight,
    ]
}

fn all_supported_layouts() -> Vec<SceneLayoutKind> {
    vec![
        SceneLayoutKind::FullBleed,
        SceneLayoutKind::SplitHorizontal,
        SceneLayoutKind::FramedMargin,
        SceneLayoutKind::MultiGrid,
    ]
}

/// 本体同梱の全スタイルパック（012 互換 3 種＋Q4 追加 3 種）を返す。
#[must_use]
// 6 つの組み込みスタイルパック定義を一覧で見渡せる定数カタログとして保持するため許容
#[allow(clippy::too_many_lines)]
pub fn builtin_style_packs() -> Vec<StylePack> {
    vec![
        StylePack {
            id: "wedding_warm".to_owned(),
            version: 1,
            display_name: "Wedding Warm".to_owned(),
            description: "012 互換の温かみある明朝・暗め背景スタイル".to_owned(),
            supported_aspect_ratios: vec!["16:9".to_owned(), "9:16".to_owned()],
            background_color: RgbaColor::new(16, 14, 18, 255),
            text_color: RgbaColor::new(255, 250, 244, 255),
            outline_color: RgbaColor::new(18, 16, 20, 220),
            accent_color: RgbaColor::new(212, 175, 118, 255),
            font_family: "serif".to_owned(),
            title_font_size: 68.0,
            body_font_size: 46.0,
            min_body_font_size: 32.0,
            outline_width: 3.0,
            safe_margin_x_ratio: 0.08,
            safe_margin_top_ratio: 0.08,
            safe_margin_bottom_ratio: 0.08,
            default_layout: SceneLayoutKind::FullBleed,
            supported_layouts: all_supported_layouts(),
            supported_motions: all_supported_motions(),
            default_transition_overlap_seconds: 0.8,
            default_seconds_per_slide: 5.0,
        },
        StylePack {
            id: "classic_mincho".to_owned(),
            version: 1,
            display_name: "Classic Mincho".to_owned(),
            description: "012 互換のフォーマル明朝スタイル".to_owned(),
            supported_aspect_ratios: vec!["16:9".to_owned(), "9:16".to_owned()],
            background_color: RgbaColor::new(10, 10, 14, 255),
            text_color: RgbaColor::WHITE,
            outline_color: RgbaColor::new(18, 16, 20, 220),
            accent_color: RgbaColor::new(196, 196, 204, 255),
            font_family: "serif".to_owned(),
            title_font_size: 66.0,
            body_font_size: 44.0,
            min_body_font_size: 32.0,
            outline_width: 3.0,
            safe_margin_x_ratio: 0.08,
            safe_margin_top_ratio: 0.08,
            safe_margin_bottom_ratio: 0.08,
            default_layout: SceneLayoutKind::FullBleed,
            supported_layouts: all_supported_layouts(),
            supported_motions: all_supported_motions(),
            default_transition_overlap_seconds: 0.8,
            default_seconds_per_slide: 5.0,
        },
        StylePack {
            id: "modern_clean".to_owned(),
            version: 1,
            display_name: "Modern Clean".to_owned(),
            description: "012 互換のすっきりしたサンセリフスタイル".to_owned(),
            supported_aspect_ratios: vec!["16:9".to_owned(), "9:16".to_owned(), "1:1".to_owned()],
            background_color: RgbaColor::new(18, 20, 24, 255),
            text_color: RgbaColor::WHITE,
            outline_color: RgbaColor::new(18, 16, 20, 220),
            accent_color: RgbaColor::new(96, 165, 250, 255),
            font_family: "sans-serif".to_owned(),
            title_font_size: 64.0,
            body_font_size: 44.0,
            min_body_font_size: 30.0,
            outline_width: 3.0,
            safe_margin_x_ratio: 0.07,
            safe_margin_top_ratio: 0.07,
            safe_margin_bottom_ratio: 0.08,
            default_layout: SceneLayoutKind::FullBleed,
            supported_layouts: all_supported_layouts(),
            supported_motions: all_supported_motions(),
            default_transition_overlap_seconds: 0.6,
            default_seconds_per_slide: 4.0,
        },
        StylePack {
            id: "wedding_bright_margin".to_owned(),
            version: 1,
            display_name: "Wedding Bright Margin".to_owned(),
            description: "明るいアイボリー余白主体の式場向け上品スタイル".to_owned(),
            supported_aspect_ratios: vec!["16:9".to_owned()],
            background_color: RgbaColor::new(247, 244, 238, 255),
            text_color: RgbaColor::new(42, 38, 34, 255),
            outline_color: RgbaColor::new(247, 244, 238, 230),
            accent_color: RgbaColor::new(178, 146, 98, 255),
            font_family: "serif".to_owned(),
            title_font_size: 64.0,
            body_font_size: 42.0,
            min_body_font_size: 30.0,
            outline_width: 2.0,
            safe_margin_x_ratio: 0.10,
            safe_margin_top_ratio: 0.10,
            safe_margin_bottom_ratio: 0.10,
            default_layout: SceneLayoutKind::FramedMargin,
            supported_layouts: vec![
                SceneLayoutKind::FramedMargin,
                SceneLayoutKind::SplitHorizontal,
                SceneLayoutKind::MultiGrid,
                SceneLayoutKind::FullBleed,
            ],
            supported_motions: all_supported_motions(),
            default_transition_overlap_seconds: 0.9,
            default_seconds_per_slide: 4.5,
        },
        StylePack {
            id: "travel_magazine".to_owned(),
            version: 1,
            display_name: "Travel Magazine".to_owned(),
            description: "雑誌風の余白と複数写真グリッドを活かす旅行・Vlog 向けスタイル".to_owned(),
            supported_aspect_ratios: vec!["16:9".to_owned(), "1:1".to_owned()],
            background_color: RgbaColor::new(240, 241, 243, 255),
            text_color: RgbaColor::new(24, 28, 36, 255),
            outline_color: RgbaColor::new(255, 255, 255, 220),
            accent_color: RgbaColor::new(34, 114, 128, 255),
            font_family: "sans-serif".to_owned(),
            title_font_size: 62.0,
            body_font_size: 42.0,
            min_body_font_size: 28.0,
            outline_width: 2.0,
            safe_margin_x_ratio: 0.08,
            safe_margin_top_ratio: 0.08,
            safe_margin_bottom_ratio: 0.09,
            default_layout: SceneLayoutKind::SplitHorizontal,
            supported_layouts: all_supported_layouts(),
            supported_motions: all_supported_motions(),
            default_transition_overlap_seconds: 0.5,
            default_seconds_per_slide: 3.5,
        },
        StylePack {
            id: "vertical_short".to_owned(),
            version: 1,
            display_name: "Vertical Short".to_owned(),
            description: "9:16 縦型短尺向け（UI 回避の上下安全余白と高コントラスト字幕）"
                .to_owned(),
            supported_aspect_ratios: vec!["9:16".to_owned()],
            background_color: RgbaColor::new(14, 14, 18, 255),
            text_color: RgbaColor::WHITE,
            outline_color: RgbaColor::new(0, 0, 0, 240),
            accent_color: RgbaColor::new(255, 198, 66, 255),
            font_family: "sans-serif".to_owned(),
            title_font_size: 66.0,
            body_font_size: 50.0,
            min_body_font_size: 34.0,
            outline_width: 4.0,
            safe_margin_x_ratio: 0.09,
            safe_margin_top_ratio: 0.12,
            safe_margin_bottom_ratio: 0.22,
            default_layout: SceneLayoutKind::FullBleed,
            supported_layouts: vec![
                SceneLayoutKind::FullBleed,
                SceneLayoutKind::FramedMargin,
                SceneLayoutKind::MultiGrid,
            ],
            supported_motions: all_supported_motions(),
            default_transition_overlap_seconds: 0.35,
            default_seconds_per_slide: 2.5,
        },
    ]
}

/// スタイルパックを ID（大文字小文字無視）で検索する。
#[must_use]
pub fn find_style_pack(id: &str) -> Option<StylePack> {
    let trimmed = id.trim();
    builtin_style_packs()
        .into_iter()
        .find(|p| p.id.eq_ignore_ascii_case(trimmed))
}

fn compute_subtitle_safe_box(
    canvas_w: u32,
    canvas_h: u32,
    style: &StylePack,
    layout: SceneLayoutKind,
) -> SafeBoxPx {
    let cw = f64::from(canvas_w.max(1));
    let ch = f64::from(canvas_h.max(1));
    let is_vertical = canvas_h > canvas_w;

    let margin_x = style.safe_margin_x_ratio.clamp(0.04, 0.25);
    let margin_top = style
        .safe_margin_top_ratio
        .max(if is_vertical { 0.12 } else { 0.06 })
        .clamp(0.04, 0.30);
    let margin_bottom = style
        .safe_margin_bottom_ratio
        .max(if is_vertical { 0.22 } else { 0.06 })
        .clamp(0.04, 0.35);

    let (x_center_px, y_center_px, max_w, max_h) = match layout {
        SceneLayoutKind::SplitHorizontal if !is_vertical => {
            let right_w = cw * (0.42 - margin_x * 0.5).max(0.24);
            let box_h = ch * (1.0 - margin_top - margin_bottom) * 0.65;
            (
                cw * 0.27,
                (margin_top - margin_bottom) * ch * 0.25,
                right_w,
                box_h,
            )
        }
        SceneLayoutKind::FramedMargin => {
            let box_w = cw * (1.0 - margin_x * 2.0);
            let box_h = ch * 0.20;
            let bottom_edge = ch * 0.5 - ch * margin_bottom;
            (0.0, bottom_edge - box_h * 0.5, box_w, box_h)
        }
        _ => {
            let box_w = cw * (1.0 - margin_x * 2.0);
            let box_h = ch * if is_vertical { 0.26 } else { 0.24 };
            let bottom_edge = ch * 0.5 - ch * margin_bottom;
            (0.0, bottom_edge - box_h * 0.5, box_w, box_h)
        }
    };

    // 安全領域サイズは解像度内の正の値に丸める
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    SafeBoxPx {
        x_center_px,
        y_center_px,
        max_width_px: max_w.round().max(64.0) as u32,
        max_height_px: max_h.round().max(32.0) as u32,
    }
}

fn static_font_size(param: &AnimatedParameter, fallback: f64) -> f64 {
    match param {
        AnimatedParameter::Constant { value } if value.is_finite() && *value > 0.0 => *value,
        _ => fallback,
    }
}

/// 実フォント計測を用いて字幕を安全領域へ収める配置・フォントサイズを計算する。
///
/// 固定文も含め本文文字列そのものは一切変更しません。
#[must_use]
pub fn fit_subtitle_to_safe_box(
    sub: &SubtitleProperties,
    canvas_w: u32,
    canvas_h: u32,
    style: &StylePack,
    layout: SceneLayoutKind,
    text_locked: bool,
) -> SubtitleFitResult {
    let safe_box = compute_subtitle_safe_box(canvas_w, canvas_h, style, layout);
    let initial_size = if style.body_font_size.is_finite() && style.body_font_size > 0.0 {
        style.body_font_size.clamp(8.0, 240.0)
    } else {
        static_font_size(&sub.font_size, 42.0).clamp(8.0, 240.0)
    };
    let min_size = style.min_body_font_size.clamp(8.0, initial_size);

    let mut cur_size = initial_size;
    let mut last_metrics;
    let ch = f64::from(canvas_h.max(1));
    let is_vertical = canvas_h > canvas_w;
    let margin_top = style
        .safe_margin_top_ratio
        .max(if is_vertical { 0.12 } else { 0.06 })
        .clamp(0.04, 0.30);
    let margin_bottom = style
        .safe_margin_bottom_ratio
        .max(if is_vertical { 0.22 } else { 0.06 })
        .clamp(0.04, 0.35);
    let top_edge = -ch * 0.5 + ch * margin_top;
    let bottom_edge = ch * 0.5 - ch * margin_bottom;

    loop {
        // f64 フォントサイズを cosmic-text 用の f32 へ変換
        #[allow(clippy::cast_possible_truncation)]
        let size_f32 = cur_size as f32;
        last_metrics = measure_subtitle_layout(sub, size_f32, safe_box.max_width_px);

        let fits = last_metrics.measured_width_px <= safe_box.max_width_px
            && last_metrics.measured_height_px <= safe_box.max_height_px;
        let half_h = f64::from(last_metrics.measured_height_px) * 0.5;
        // 下端をはみ出す場合は先に上方向（安全域内）へ退避する（019 §4.4）
        let desired_y = safe_box.y_center_px;
        let max_safe_y = (bottom_edge - half_h).max(top_edge + half_h);
        let min_safe_y = top_edge + half_h;
        let adjusted_y = if desired_y + half_h > bottom_edge {
            max_safe_y.clamp(min_safe_y.min(max_safe_y), max_safe_y)
        } else {
            desired_y
        };
        if fits || cur_size <= min_size + 0.01 {
            let recommended_max_chars = if fits {
                None
            } else {
                let cur_chars = sub.text.chars().count().max(1);
                let ratio = (f64::from(safe_box.max_height_px)
                    / f64::from(last_metrics.measured_height_px.max(1)))
                .min(1.0);
                // ratio in (0, 1] のため安全
                #[allow(
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss,
                    clippy::cast_precision_loss
                )]
                Some(((cur_chars as f64) * ratio * 0.9).floor().max(4.0) as usize)
            };

            return SubtitleFitResult {
                fits,
                final_font_size: cur_size,
                final_x: safe_box.x_center_px,
                final_y: adjusted_y,
                measured_width_px: last_metrics.measured_width_px,
                measured_height_px: last_metrics.measured_height_px,
                line_count: last_metrics.line_count,
                box_width_px: safe_box.max_width_px,
                box_height_px: safe_box.max_height_px,
                fallback_font_used: last_metrics.fallback_used,
                needs_ai_shortening: !fits && !text_locked,
                locked_overflow: !fits && text_locked,
                recommended_max_chars,
            };
        }

        cur_size = (cur_size - 4.0).max(min_size);
    }
}

fn find_clip<'a>(doc: &'a ProjectDocument, clip_id: &str) -> Option<&'a Clip> {
    doc.layers
        .iter()
        .flat_map(|l| l.clips.iter())
        .find(|c| c.id.as_str() == clip_id)
}

fn image_dimensions(doc: &ProjectDocument, clip: &Clip) -> (f64, f64) {
    let (ClipKind::Image { asset_id, .. } | ClipKind::Video { asset_id, .. }) = &clip.kind else {
        return (1920.0, 1080.0);
    };
    doc.assets
        .iter()
        .find(|a| a.id == *asset_id)
        .map_or((1920.0, 1080.0), |a| match a.kind {
            AssetKind::Image { width, height } => {
                (f64::from(width.max(1)), f64::from(height.max(1)))
            }
            AssetKind::Video { width, height, .. } => (
                f64::from(width.unwrap_or(1920).max(1)),
                f64::from(height.unwrap_or(1080).max(1)),
            ),
            AssetKind::Audio { .. } => (1920.0, 1080.0),
        })
}

fn set_clip_param(clip_id: &ClipId, path: ParameterPath, value: ParameterValue) -> EditCommand {
    EditCommand::SetParameter {
        target: ParameterTarget::Clip {
            clip_id: ClipRef::Id(clip_id.clone()),
        },
        path,
        value,
    }
}

/// 指定シーンのクリップ群へスタイルパックとレイアウト（実フォント計測フィット含む）を適用するコマンドを生成する。
///
/// # Errors
///
/// 対象クリップ未存在・未対応レイアウト時にエラーを返す。
// 4 レイアウト配置計算と実フォント字幕フィット結果の SetParameter 展開を一括で生成するため許容
#[allow(clippy::too_many_lines)]
pub fn build_scene_layout_commands(
    doc: &ProjectDocument,
    clip_ids: &[String],
    subtitle_clip_id: Option<&str>,
    style: &StylePack,
    layout: SceneLayoutKind,
    subtitle_locked: bool,
) -> Result<SceneLayoutApplyResult, String> {
    if !style.supported_layouts.contains(&layout) {
        return Err(format!(
            "style `{}` does not support layout `{layout:?}`",
            style.id
        ));
    }

    let canvas_w = doc.resolution.width.get();
    let canvas_h = doc.resolution.height.get();
    let cw = f64::from(canvas_w.max(1));
    let ch = f64::from(canvas_h.max(1));
    let is_vertical = canvas_h > canvas_w;

    let mut commands = Vec::new();
    // 明色スタイル（wedding_bright_margin 等）で暗色文字が背景に溶けないよう背景色も同期する
    commands.push(EditCommand::SetProjectMeta {
        name: None,
        resolution: None,
        background_color: Some(style.background_color),
    });
    let mut updated_clip_ids = Vec::new();
    let count = clip_ids.len().max(1);

    for (idx, raw_id) in clip_ids.iter().enumerate() {
        let clip = find_clip(doc, raw_id)
            .ok_or_else(|| format!("clip not found for apply_scene_layout: {raw_id}"))?;
        let (img_w, img_h) = image_dimensions(doc, clip);
        let margin_x = style.safe_margin_x_ratio.clamp(0.04, 0.25);
        let margin_top = style
            .safe_margin_top_ratio
            .max(if is_vertical { 0.12 } else { 0.06 })
            .clamp(0.04, 0.30);
        let margin_bottom = style
            .safe_margin_bottom_ratio
            .max(if is_vertical { 0.22 } else { 0.06 })
            .clamp(0.04, 0.35);

        let (center_x, center_y, box_w, box_h) = match layout {
            SceneLayoutKind::FullBleed => (0.0, 0.0, cw, ch),
            SceneLayoutKind::FramedMargin => {
                let framed_w = cw * (1.0 - margin_x * 2.0);
                let framed_h = ch * (1.0 - margin_top - margin_bottom - 0.18).max(0.35);
                let cy = (margin_top - margin_bottom) * ch * 0.5 - ch * 0.06;
                (0.0, cy, framed_w, framed_h)
            }
            SceneLayoutKind::SplitHorizontal => {
                let split_w = cw * 0.50;
                let split_h = ch * (1.0 - margin_top - margin_bottom);
                (
                    -cw * 0.22,
                    (margin_top - margin_bottom) * ch * 0.25,
                    split_w,
                    split_h,
                )
            }
            SceneLayoutKind::MultiGrid => {
                let col_count = if count <= 2 { count } else { 2 };
                let row_count = count.div_ceil(col_count);
                let gap = cw.min(ch) * 0.02;
                let avail_w = cw * (1.0 - margin_x * 2.0);
                let avail_h = ch * (1.0 - margin_top - margin_bottom - 0.12).max(0.35);
                let cols_f = f64::from(u32::try_from(col_count).unwrap_or(2));
                let rows_f = f64::from(u32::try_from(row_count).unwrap_or(2));
                let cell_w = (avail_w - gap * (cols_f - 1.0)) / cols_f;
                let cell_h = (avail_h - gap * (rows_f - 1.0)) / rows_f;
                let col_idx = f64::from(u32::try_from(idx % col_count).unwrap_or(0));
                let row_idx = f64::from(u32::try_from(idx / col_count).unwrap_or(0));
                let start_x = -avail_w * 0.5 + cell_w * 0.5;
                let start_y = -ch * 0.5 + ch * margin_top + cell_h * 0.5;
                (
                    start_x + col_idx * (cell_w + gap),
                    start_y + row_idx * (cell_h + gap),
                    cell_w.max(32.0),
                    cell_h.max(32.0),
                )
            }
        };

        let scale = (box_w / img_w).min(box_h / img_h).max(0.01);
        commands.push(set_clip_param(
            &clip.id,
            ParameterPath::X,
            ParameterValue::Animated {
                param: AnimatedParameter::constant(center_x),
            },
        ));
        commands.push(set_clip_param(
            &clip.id,
            ParameterPath::Y,
            ParameterValue::Animated {
                param: AnimatedParameter::constant(center_y),
            },
        ));
        commands.push(set_clip_param(
            &clip.id,
            ParameterPath::ScaleX,
            ParameterValue::Animated {
                param: AnimatedParameter::constant(scale),
            },
        ));
        commands.push(set_clip_param(
            &clip.id,
            ParameterPath::ScaleY,
            ParameterValue::Animated {
                param: AnimatedParameter::constant(scale),
            },
        ));
        updated_clip_ids.push(clip.id.as_str().to_owned());
    }

    let subtitle_fit = if let Some(sub_id) = subtitle_clip_id {
        let clip =
            find_clip(doc, sub_id).ok_or_else(|| format!("subtitle clip not found: {sub_id}"))?;
        let ClipKind::Subtitle(sub) = &clip.kind else {
            return Err(format!("clip `{sub_id}` is not a subtitle clip"));
        };
        // 適用後のスタイル書体・縁取り幅・本文サイズを反映した候補で実測する
        let mut candidate_sub = sub.clone();
        candidate_sub.font_family.clone_from(&style.font_family);
        #[allow(clippy::cast_possible_truncation)]
        {
            candidate_sub.outline_width = style.outline_width as f32;
        }
        let fit = fit_subtitle_to_safe_box(
            &candidate_sub,
            canvas_w,
            canvas_h,
            style,
            layout,
            subtitle_locked,
        );
        commands.push(set_clip_param(
            &clip.id,
            ParameterPath::SubtitleMaxWidthPx,
            ParameterValue::Number {
                value: f64::from(fit.box_width_px),
            },
        ));
        commands.push(set_clip_param(
            &clip.id,
            ParameterPath::SubtitleFontFamily,
            ParameterValue::Text {
                value: style.font_family.clone(),
            },
        ));
        commands.push(set_clip_param(
            &clip.id,
            ParameterPath::SubtitleFontSize,
            ParameterValue::Animated {
                param: AnimatedParameter::constant(fit.final_font_size),
            },
        ));
        commands.push(set_clip_param(
            &clip.id,
            ParameterPath::SubtitleTextColor,
            ParameterValue::Color {
                value: style.text_color,
            },
        ));
        commands.push(set_clip_param(
            &clip.id,
            ParameterPath::SubtitleOutlineColor,
            ParameterValue::Color {
                value: style.outline_color,
            },
        ));
        commands.push(set_clip_param(
            &clip.id,
            ParameterPath::SubtitleOutlineWidth,
            ParameterValue::Number {
                value: style.outline_width,
            },
        ));
        commands.push(set_clip_param(
            &clip.id,
            ParameterPath::X,
            ParameterValue::Animated {
                param: AnimatedParameter::constant(fit.final_x),
            },
        ));
        commands.push(set_clip_param(
            &clip.id,
            ParameterPath::Y,
            ParameterValue::Animated {
                param: AnimatedParameter::constant(fit.final_y),
            },
        ));
        updated_clip_ids.push(clip.id.as_str().to_owned());
        Some(fit)
    } else {
        None
    };

    Ok(SceneLayoutApplyResult {
        style_id: style.id.clone(),
        layout_id: layout,
        updated_clip_ids,
        subtitle_fit,
        command: EditCommand::Batch { commands },
    })
}

/// `get_style_preset` ツールを実行する。
///
/// # Errors
///
/// 引数不正または指定スタイル ID が未存在の場合にエラーを返す。
pub fn execute_get_style_preset(
    args: &Value,
    _ctx: &mut ToolExecutionContext<'_>,
) -> Result<Value, String> {
    let parsed: GetStylePresetArgs = serde_json::from_value(args.clone())
        .map_err(|e| format!("invalid get_style_preset arguments: {e}"))?;
    if let Some(id) = parsed.style_id.as_deref().filter(|s| !s.trim().is_empty()) {
        let pack = find_style_pack(id).ok_or_else(|| format!("unknown style_id: {id}"))?;
        Ok(json!({ "style": pack }))
    } else {
        Ok(json!({ "styles": builtin_style_packs() }))
    }
}

/// `apply_scene_layout` ツールを実行する。
///
/// # Errors
///
/// 引数不正、リビジョン不一致、冪等 ID 衝突、未存在クリップ、適用失敗時にエラーを返す。
pub fn execute_apply_scene_layout(
    args: &Value,
    ctx: &mut ToolExecutionContext<'_>,
) -> Result<Value, String> {
    let parsed: ApplySceneLayoutArgs = serde_json::from_value(args.clone())
        .map_err(|e| format!("invalid apply_scene_layout arguments: {e}"))?;

    let fingerprint = format!(
        "apply_scene_layout::{}",
        serde_json::to_string(args).map_err(|e| e.to_string())?
    );
    if let Some(replayed) = ctx.sandbox.check_or_replay_operation(
        "apply_scene_layout",
        parsed.operation_id.as_deref(),
        &fingerprint,
    )? {
        return Ok(replayed);
    }
    ctx.sandbox
        .check_expected_revision(parsed.expected_draft_revision)?;

    let style = find_style_pack(&parsed.style_id)
        .ok_or_else(|| format!("unknown style_id: {}", parsed.style_id))?;
    let res = build_scene_layout_commands(
        ctx.sandbox.draft_document(),
        &parsed.clip_ids,
        parsed.subtitle_clip_id.as_deref(),
        &style,
        parsed.layout,
        parsed.subtitle_locked,
    )?;
    ctx.sandbox.apply_command_atomic(res.command)?;

    let output = json!({
        "applied_to_draft": true,
        "draft_revision": ctx.sandbox.draft_revision(),
        "style_id": res.style_id,
        "layout_id": res.layout_id,
        "updated_clip_ids": res.updated_clip_ids,
        "subtitle_fit": res.subtitle_fit,
    });
    ctx.sandbox.record_operation(
        "apply_scene_layout",
        parsed.operation_id.as_deref(),
        fingerprint,
        output.clone(),
    );
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_contains_legacy_and_q4_style_packs() {
        let packs = builtin_style_packs();
        assert_eq!(packs.len(), 6);
        for id in [
            "wedding_warm",
            "classic_mincho",
            "modern_clean",
            "wedding_bright_margin",
            "travel_magazine",
            "vertical_short",
        ] {
            assert!(find_style_pack(id).is_some(), "missing style pack `{id}`");
        }
    }

    #[test]
    fn long_locked_subtitle_never_truncates_and_reports_locked_overflow() -> Result<(), String> {
        let style = find_style_pack("vertical_short").ok_or("missing vertical_short")?;
        let very_long = "あいうえおかきくけこ".repeat(45);
        let sub = SubtitleProperties::new(very_long);
        let locked_fit =
            fit_subtitle_to_safe_box(&sub, 1080, 1920, &style, SceneLayoutKind::FullBleed, true);
        assert!(!locked_fit.fits);
        assert!(locked_fit.locked_overflow);
        assert!(!locked_fit.needs_ai_shortening);
        assert!(locked_fit.recommended_max_chars.is_some());

        let unlocked_fit =
            fit_subtitle_to_safe_box(&sub, 1080, 1920, &style, SceneLayoutKind::FullBleed, false);
        assert!(!unlocked_fit.fits);
        assert!(unlocked_fit.needs_ai_shortening);
        assert!(!unlocked_fit.locked_overflow);
        Ok(())
    }
}
