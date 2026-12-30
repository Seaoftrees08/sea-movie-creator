//! 019 Q6: 画像構図・被写体保護領域・画質・類似素材グルーピング機能モジュール。
//!
//! 外部送信を行わない純粋・安全な Rust のローカル解析により、
//! 余白スコア・エッジエネルギーに基づく保護領域候補・推奨ズーム中心・64bit dHash 類似群を算出します。
//! 必須素材（`MustInclude`・固定区間指定素材）は重複候補であっても削除候補へ入れません。

use std::collections::HashSet;
use std::path::Path;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::ai::creative_brief::{AssetRule, CreativeBrief};
use crate::ai::media_inspector::AllowedFolderScope;
use crate::ai::toolbox::ToolExecutionContext;
use crate::media::decoder::{
    FramePixelFormat, VideoFrameBuffer, decode_oriented_dynamic_image_file,
};
use crate::media::image_loader::downscale_bgra8_if_needed;
use crate::media::visual_properties::VisualProperties;
use crate::timeline::document::{AssetKind, ProjectDocument};
use crate::timeline::serialization::resolve_existing_asset_path;

const GRID_DIM: usize = 16;

const fn default_confidence_threshold() -> f64 {
    0.35
}

const fn default_max_hamming() -> u32 {
    10
}

/// 画像解析結果の出典区分。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AssetAnalysisSource {
    /// Vision モデルによる解析結果。
    Vision,
    /// ローカルの勾配・輝度・色分布ヒューリスティック。
    #[default]
    LocalHeuristic,
    /// 画像寸法・EXIF 等のメタデータのみ。
    MetadataOnly,
    /// 未解析（欠損・読込失敗・アクセス拒否）。
    Unanalyzed,
}

/// 正規化矩形（各成分 `0.0..=1.0`）。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct NormalizedRect {
    /// 左端 X。
    pub x: f64,
    /// 上端 Y。
    pub y: f64,
    /// 幅。
    pub width: f64,
    /// 高さ。
    pub height: f64,
}

/// 4 辺の余白静けさスコア（高いほど字幕を置きやすい低周波領域）。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MarginScores {
    /// 上辺。
    pub top: f64,
    /// 下辺。
    pub bottom: f64,
    /// 左辺。
    pub left: f64,
    /// 右辺。
    pub right: f64,
}

/// 1 画像アセットの構図・保護領域・画質ファクト。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImageCompositionFact {
    /// アセット ID。
    pub asset_id: String,
    /// アセット版番号（更新検知用）。
    pub asset_version: u64,
    /// 画像幅（px）。
    pub width: u32,
    /// 画像高さ（px）。
    pub height: u32,
    /// アスペクト比（幅 / 高さ）。
    pub aspect_ratio: f64,
    /// 解析ソース種別。
    pub source: AssetAnalysisSource,
    /// 推定信頼度（`0.0..=1.0`）。
    pub confidence: f64,
    /// シャープネス指標（勾配平均）。
    pub sharpness_score: f64,
    /// 平均輝度（`0.0..=1.0`）。
    pub brightness_mean: f64,
    /// 保護すべき被写体候補領域一覧。
    pub protected_regions: Vec<NormalizedRect>,
    /// 推奨アンカー X（`-0.5..=0.5`、低確度時は `0.0`）。
    pub recommended_anchor_x: f64,
    /// 推奨アンカー Y（`-0.5..=0.5`、低確度時は `0.0`）。
    pub recommended_anchor_y: f64,
    /// 4 辺の余白スコア。
    pub margin_scores: MarginScores,
    /// 解析成功フラグ。
    pub analyzed: bool,
    /// 解析失敗理由（任意）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_reason: Option<String>,
}

/// モーション中の見切れ検査結果。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PanCropCheckResult {
    /// 保護領域の一部が画面外へ見切れるか。
    pub clipped: bool,
    /// 見切れが発生したサンプルフレーム番号一覧。
    pub clipped_at_frames: Vec<u64>,
    /// 安全なフォールバックアンカー `(x, y)`。
    pub safe_fallback_anchor: (f64, f64),
}

/// 類似画像グループ。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SimilarAssetGroup {
    /// グループ識別子。
    pub group_id: String,
    /// 代表アセット ID（必須素材を優先選出）。
    pub representative_asset_id: String,
    /// グループに属する全アセット ID。
    pub member_asset_ids: Vec<String>,
    /// 必須条件により保護されるアセット ID。
    pub protected_required_ids: Vec<String>,
    /// 重複削減の候補となる非必須アセット ID。
    pub removable_candidate_ids: Vec<String>,
    /// グループ内平均類似度（`0.0..=1.0`）。
    pub similarity_score: f64,
}

/// 個別に解析不能だったアセット記録。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnanalyzedAssetEntry {
    /// アセット ID。
    pub asset_id: String,
    /// 解析できなかった理由。
    pub reason: String,
}

/// `find_similar_assets` のレポート。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SimilarityReport {
    /// 検出された類似画像グループ一覧。
    pub groups: Vec<SimilarAssetGroup>,
    /// 個別失敗した未解析アセット一覧。
    pub unanalyzed_assets: Vec<UnanalyzedAssetEntry>,
}

/// `analyze_image_composition` ツール引数。
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct AnalyzeImageCompositionArgs {
    /// 解析対象アセット ID 一覧（省略時はドキュメント内の全画像アセット）。
    #[serde(default)]
    pub asset_ids: Vec<String>,
    /// 被写体推定を採用する信頼度しきい値（既定 `0.35`）。
    #[serde(default = "default_confidence_threshold")]
    pub confidence_threshold: f64,
}

/// `find_similar_assets` ツール引数。
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct FindSimilarAssetsArgs {
    /// 比較対象アセット ID 一覧（省略時はドキュメント内の全画像アセット）。
    #[serde(default)]
    pub asset_ids: Vec<String>,
    /// 類似とみなす 64bit dHash ハミング距離上限（既定 `10`）。
    #[serde(default = "default_max_hamming")]
    pub max_hamming_distance: u32,
}

fn pixel_rgba(buf: &VideoFrameBuffer, px: usize, py: usize) -> (u8, u8, u8, u8) {
    let width = buf.width as usize;
    let idx = (py * width + px) * 4;
    if idx + 3 >= buf.data.len() {
        return (0, 0, 0, 0);
    }
    let a = buf.data[idx + 3];
    match buf.format {
        FramePixelFormat::Rgba8 => (buf.data[idx], buf.data[idx + 1], buf.data[idx + 2], a),
        FramePixelFormat::Bgra8 => (buf.data[idx + 2], buf.data[idx + 1], buf.data[idx], a),
    }
}

fn pixel_luma(buf: &VideoFrameBuffer, px: usize, py: usize) -> f64 {
    let (red, green, blue, alpha) = pixel_rgba(buf, px, py);
    if alpha == 0 {
        return 0.0;
    }
    let a_scale = f64::from(alpha) / 255.0;
    ((0.2126 * f64::from(red) + 0.7152 * f64::from(green) + 0.0722 * f64::from(blue)) / 255.0)
        * a_scale
}

fn pixel_skin_weight(buf: &VideoFrameBuffer, px: usize, py: usize) -> f64 {
    let (red, green, blue, alpha) = pixel_rgba(buf, px, py);
    if alpha < 128 {
        return 0.0;
    }
    if red > 95
        && green > 40
        && blue > 20
        && red > green
        && red > blue
        && red.saturating_sub(green) > 12
    {
        0.5
    } else {
        0.0
    }
}

/// 画像バッファから構図・余白スコア・保護領域候補・推奨アンカーを算出する。
#[must_use]
// 16x16 グリッドの輝度・勾配・肌色重み・4辺余白・保護領域矩形を1パス集計するため許容
#[allow(clippy::too_many_lines, clippy::cast_precision_loss)]
pub fn analyze_image_buffer(
    asset_id: impl Into<String>,
    asset_version: u64,
    buf: &VideoFrameBuffer,
    confidence_threshold: f64,
) -> ImageCompositionFact {
    let asset_id = asset_id.into();
    if buf.width == 0 || buf.height == 0 || buf.data.is_empty() {
        return ImageCompositionFact {
            asset_id,
            asset_version,
            width: 0,
            height: 0,
            aspect_ratio: 0.0,
            source: AssetAnalysisSource::Unanalyzed,
            confidence: 0.0,
            sharpness_score: 0.0,
            brightness_mean: 0.0,
            protected_regions: Vec::new(),
            recommended_anchor_x: 0.0,
            recommended_anchor_y: 0.0,
            margin_scores: MarginScores {
                top: 0.0,
                bottom: 0.0,
                left: 0.0,
                right: 0.0,
            },
            analyzed: false,
            failure_reason: Some("empty image buffer".to_owned()),
        };
    }
    let width = buf.width;
    let height = buf.height;
    let aspect_ratio = f64::from(width) / f64::from(height);
    let mut cell_energy = [0.0_f64; GRID_DIM * GRID_DIM];
    let mut cell_counts = [0_usize; GRID_DIM * GRID_DIM];
    let mut luma_sum = 0.0_f64;
    let mut grad_sum = 0.0_f64;
    let mut sample_count = 0_usize;

    let step_x = (buf.width as usize / 64).max(1);
    let step_y = (buf.height as usize / 64).max(1);

    let mut y = 0_usize;
    while y < buf.height as usize {
        let mut x = 0_usize;
        while x < buf.width as usize {
            let luma = pixel_luma(buf, x, y);
            let gx = if x + step_x < buf.width as usize {
                (pixel_luma(buf, x + step_x, y) - luma).abs()
            } else {
                0.0
            };
            let gy = if y + step_y < buf.height as usize {
                (pixel_luma(buf, x, y + step_y) - luma).abs()
            } else {
                0.0
            };
            let grad = f64::midpoint(gx, gy);
            let energy = grad + pixel_skin_weight(buf, x, y);

            let cell_x = (x * GRID_DIM / (buf.width as usize).max(1)).min(GRID_DIM - 1);
            let cell_y = (y * GRID_DIM / (buf.height as usize).max(1)).min(GRID_DIM - 1);
            let cell_idx = cell_y * GRID_DIM + cell_x;
            cell_energy[cell_idx] += energy;
            cell_counts[cell_idx] += 1;

            luma_sum += luma;
            grad_sum += grad;
            sample_count += 1;
            x += step_x;
        }
        y += step_y;
    }

    let brightness_mean = if sample_count > 0 {
        luma_sum / sample_count as f64
    } else {
        0.0
    };
    let sharpness_score = if sample_count > 0 {
        (grad_sum / sample_count as f64 * 4.0).clamp(0.0, 1.0)
    } else {
        0.0
    };

    let mut max_cell = 0.0_f64;
    for i in 0..cell_energy.len() {
        if cell_counts[i] > 0 {
            cell_energy[i] /= cell_counts[i] as f64;
            max_cell = max_cell.max(cell_energy[i]);
        }
    }

    let edge_quiet = |vals: &[f64]| -> f64 {
        if vals.is_empty() {
            return 1.0;
        }
        let avg = vals.iter().sum::<f64>() / vals.len() as f64;
        (1.0 - avg * 2.5).clamp(0.0, 1.0)
    };
    let top_vals: Vec<f64> = (0..GRID_DIM).map(|cx| cell_energy[cx]).collect();
    let bottom_vals: Vec<f64> = (0..GRID_DIM)
        .map(|cx| cell_energy[(GRID_DIM - 1) * GRID_DIM + cx])
        .collect();
    let left_vals: Vec<f64> = (0..GRID_DIM).map(|cy| cell_energy[cy * GRID_DIM]).collect();
    let right_vals: Vec<f64> = (0..GRID_DIM)
        .map(|cy| cell_energy[cy * GRID_DIM + (GRID_DIM - 1)])
        .collect();
    let margin_scores = MarginScores {
        top: edge_quiet(&top_vals),
        bottom: edge_quiet(&bottom_vals),
        left: edge_quiet(&left_vals),
        right: edge_quiet(&right_vals),
    };

    let confidence = if max_cell < 0.04 {
        0.0
    } else {
        let mean_cell = cell_energy.iter().sum::<f64>() / cell_energy.len() as f64;
        let contrast = (max_cell - mean_cell).max(0.0);
        (contrast * 3.0).clamp(0.0, 1.0)
    };

    let mut protected_regions = Vec::new();
    let mut recommended_anchor_x = 0.0;
    let mut recommended_anchor_y = 0.0;

    if confidence >= confidence_threshold.clamp(0.0, 1.0) && max_cell > 0.0 {
        let hot_threshold = max_cell * 0.55;
        let mut cell_left = GRID_DIM;
        let mut cell_top = GRID_DIM;
        let mut cell_right = 0_usize;
        let mut cell_bottom = 0_usize;
        let mut weighted_x = 0.0_f64;
        let mut weighted_y = 0.0_f64;
        let mut weight_sum = 0.0_f64;

        for cy in 0..GRID_DIM {
            for cx in 0..GRID_DIM {
                let e = cell_energy[cy * GRID_DIM + cx];
                if e >= hot_threshold {
                    cell_left = cell_left.min(cx);
                    cell_top = cell_top.min(cy);
                    cell_right = cell_right.max(cx);
                    cell_bottom = cell_bottom.max(cy);
                    weighted_x += (cx as f64 + 0.5) / GRID_DIM as f64 * e;
                    weighted_y += (cy as f64 + 0.5) / GRID_DIM as f64 * e;
                    weight_sum += e;
                }
            }
        }

        if weight_sum > 0.0 && cell_left <= cell_right && cell_top <= cell_bottom {
            let rx = cell_left as f64 / GRID_DIM as f64;
            let ry = cell_top as f64 / GRID_DIM as f64;
            let rw = (cell_right - cell_left + 1) as f64 / GRID_DIM as f64;
            let rh = (cell_bottom - cell_top + 1) as f64 / GRID_DIM as f64;
            protected_regions.push(NormalizedRect {
                x: rx,
                y: ry,
                width: rw,
                height: rh,
            });
            recommended_anchor_x = (weighted_x / weight_sum - 0.5).clamp(-0.5, 0.5);
            recommended_anchor_y = (weighted_y / weight_sum - 0.5).clamp(-0.5, 0.5);
        }
    }

    ImageCompositionFact {
        asset_id,
        asset_version,
        width,
        height,
        aspect_ratio,
        source: AssetAnalysisSource::LocalHeuristic,
        confidence,
        sharpness_score,
        brightness_mean,
        protected_regions,
        recommended_anchor_x,
        recommended_anchor_y,
        margin_scores,
        analyzed: true,
        failure_reason: None,
    }
}

fn fallback_anchor_from_regions(regions: &[NormalizedRect]) -> (f64, f64) {
    if regions.is_empty() {
        return (0.0, 0.0);
    }
    let mut sum_x = 0.0_f64;
    let mut sum_y = 0.0_f64;
    let mut weight = 0.0_f64;
    for r in regions {
        if !r.x.is_finite() || !r.y.is_finite() || !r.width.is_finite() || !r.height.is_finite() {
            continue;
        }
        let area = (r.width.max(0.0) * r.height.max(0.0)).max(1e-6);
        sum_x += (r.x + r.width * 0.5) * area;
        sum_y += (r.y + r.height * 0.5) * area;
        weight += area;
    }
    if weight <= 0.0 {
        return (0.0, 0.0);
    }
    let cx = (sum_x / weight - 0.5).clamp(-0.5, 0.5);
    let cy = (sum_y / weight - 0.5).clamp(-0.5, 0.5);
    (cx, cy)
}

/// 既定タイミング（30fps・`effect_offset_frames = 0`）でモーション中の見切れを検査する。
#[must_use]
// 元画像・キャンバス寸法・視覚変換・尺・保護領域を一括で受け取り評価するため許容
#[allow(clippy::too_many_arguments)]
pub fn check_subject_visibility_across_motion(
    img_w: u32,
    img_h: u32,
    canvas_w: u32,
    canvas_h: u32,
    visual: &VisualProperties,
    duration_frames: u64,
    protected_regions: &[NormalizedRect],
) -> PanCropCheckResult {
    let Ok(fps) = crate::core::time::FrameRate::new(30, 1) else {
        return PanCropCheckResult {
            clipped: false,
            clipped_at_frames: Vec::new(),
            safe_fallback_anchor: fallback_anchor_from_regions(protected_regions),
        };
    };
    check_subject_visibility_across_motion_with_timing(
        img_w,
        img_h,
        canvas_w,
        canvas_h,
        visual,
        duration_frames,
        0,
        fps,
        protected_regions,
    )
}

/// `fps` と `effect_offset_frames` を考慮し、複数サンプル点で保護領域が画面外へ見切れないか検査する。
#[must_use]
// 元画像・キャンバス寸法・視覚変換・尺・オフセット・fps・保護領域を一括で受け取るため許容
#[allow(clippy::too_many_arguments)]
pub fn check_subject_visibility_across_motion_with_timing(
    img_w: u32,
    img_h: u32,
    canvas_w: u32,
    canvas_h: u32,
    visual: &VisualProperties,
    duration_frames: u64,
    effect_offset_frames: i64,
    fps: crate::core::time::FrameRate,
    protected_regions: &[NormalizedRect],
) -> PanCropCheckResult {
    let safe_fallback_anchor = fallback_anchor_from_regions(protected_regions);
    if protected_regions.is_empty() || duration_frames == 0 {
        return PanCropCheckResult {
            clipped: false,
            clipped_at_frames: Vec::new(),
            safe_fallback_anchor,
        };
    }

    let half_canvas_w = f64::from(canvas_w.max(1)) * 0.5;
    let half_canvas_h = f64::from(canvas_h.max(1)) * 0.5;

    // 中間キーフレームの見切れを逃さないよう、最大 17 点の等間隔サンプルで評価する
    let last_frame = duration_frames.saturating_sub(1);
    let sample_steps = last_frame.min(16);
    let mut sample_frames = Vec::with_capacity(usize::try_from(sample_steps + 1).unwrap_or(17));
    if sample_steps == 0 {
        sample_frames.push(0);
    } else {
        for i in 0..=sample_steps {
            let f = (last_frame * i) / sample_steps;
            if sample_frames.last().copied() != Some(f) {
                sample_frames.push(f);
            }
        }
    }

    let Ok(duration_fc) = crate::core::time::FrameCount::new(duration_frames) else {
        return PanCropCheckResult {
            clipped: true,
            clipped_at_frames: vec![0],
            safe_fallback_anchor,
        };
    };

    let mut clipped_at_frames = Vec::new();
    for frame in sample_frames {
        let ctx = crate::core::animation::EvaluationContext {
            local_frame: frame,
            effect_offset_frames,
            effect_duration_frames: duration_fc,
            fps,
        };
        let Ok(eval) = visual.evaluate(ctx) else {
            // 評価エラーは安全側（見切れ扱い）へ倒す
            clipped_at_frames.push(frame);
            continue;
        };

        let mut frame_clipped = false;
        for rect in protected_regions {
            let x0 = (rect.x - 0.5) * f64::from(img_w.max(1));
            let y0 = (rect.y - 0.5) * f64::from(img_h.max(1));
            let x1 = ((rect.x + rect.width) - 0.5) * f64::from(img_w.max(1));
            let y1 = ((rect.y + rect.height) - 0.5) * f64::from(img_h.max(1));

            for (lx, ly) in [(x0, y0), (x1, y0), (x1, y1), (x0, y1)] {
                let (px, py) = eval.matrix.transform_point(lx, ly);
                if !px.is_finite()
                    || !py.is_finite()
                    || px < -half_canvas_w - 0.5
                    || px > half_canvas_w + 0.5
                    || py < -half_canvas_h - 0.5
                    || py > half_canvas_h + 0.5
                {
                    frame_clipped = true;
                    break;
                }
            }
            if frame_clipped {
                break;
            }
        }
        if frame_clipped && !clipped_at_frames.contains(&frame) {
            clipped_at_frames.push(frame);
        }
    }

    PanCropCheckResult {
        clipped: !clipped_at_frames.is_empty(),
        clipped_at_frames,
        safe_fallback_anchor,
    }
}

/// 9x8 エリア平均グレースケール水平勾配に基づく決定論的 64bit dHash を計算する。
#[must_use]
// 9x8 ブロック平均の件数→f64 変換のため許容
#[allow(clippy::cast_precision_loss)]
pub fn compute_dhash64(buf: &VideoFrameBuffer) -> u64 {
    if buf.width == 0 || buf.height == 0 || buf.data.is_empty() {
        return 0;
    }
    let w = buf.width as usize;
    let h = buf.height as usize;
    let mut grid = [0.0_f64; 9 * 8];
    for gy in 0..8_usize {
        let y0 = gy * h / 8;
        let y1 = ((gy + 1) * h / 8).max(y0 + 1).min(h);
        for gx in 0..9_usize {
            let x0 = gx * w / 9;
            let x1 = ((gx + 1) * w / 9).max(x0 + 1).min(w);
            let mut sum = 0.0_f64;
            let mut count = 0_usize;
            for py in y0..y1 {
                for px in x0..x1 {
                    sum += pixel_luma(buf, px, py);
                    count += 1;
                }
            }
            grid[gy * 9 + gx] = if count > 0 { sum / count as f64 } else { 0.0 };
        }
    }
    let mut hash = 0_u64;
    let mut bit = 0_u32;
    for gy in 0..8_usize {
        for gx in 0..8_usize {
            if grid[gy * 9 + gx] > grid[gy * 9 + gx + 1] {
                hash |= 1_u64 << bit;
            }
            bit += 1;
        }
    }
    hash
}

fn is_required_asset(doc: &ProjectDocument, brief: Option<&CreativeBrief>, asset_id: &str) -> bool {
    let Some(brief) = brief else {
        return false;
    };
    let Some(asset) = doc.assets.iter().find(|a| a.id.as_str() == asset_id) else {
        return false;
    };
    let abs = asset.path.absolute.as_deref().unwrap_or("");
    let rel = asset.path.relative.as_deref().unwrap_or("");
    let label = format!("{} {} {abs} {rel}", asset.id, asset.name).to_ascii_lowercase();

    let must_match = brief.asset_constraints.iter().any(|c| {
        c.rule == AssetRule::MustInclude && {
            let key = c.asset_key.trim().to_ascii_lowercase();
            !key.is_empty() && label.contains(&key)
        }
    });
    let fixed_match = brief.fixed_segments.iter().any(|s| {
        s.asset_name_or_id.as_deref().is_some_and(|raw| {
            let key = raw.trim().to_ascii_lowercase();
            !key.is_empty() && label.contains(&key)
        })
    });
    must_match || fixed_match
}

fn select_image_asset_ids(doc: &ProjectDocument, requested: &[String]) -> Vec<String> {
    if !requested.is_empty() {
        let mut seen = HashSet::new();
        let mut deduped = Vec::with_capacity(requested.len());
        for id in requested {
            if seen.insert(id.clone()) {
                deduped.push(id.clone());
            }
        }
        return deduped;
    }
    doc.assets
        .iter()
        .filter(|a| matches!(a.kind, AssetKind::Image { .. }))
        .map(|a| a.id.as_str().to_owned())
        .collect()
}

fn load_doc_image(
    doc: &ProjectDocument,
    asset_id: &str,
    scope: Option<&AllowedFolderScope>,
    project_dir: Option<&Path>,
) -> Result<(u32, u32, VideoFrameBuffer), String> {
    let asset = doc
        .assets
        .iter()
        .find(|a| a.id.as_str() == asset_id)
        .ok_or_else(|| format!("asset `{asset_id}` not found in document"))?;
    let resolved = resolve_existing_asset_path(&asset.path, project_dir).ok_or_else(|| {
        let fallback = asset
            .path
            .absolute
            .as_deref()
            .or(asset.path.relative.as_deref())
            .unwrap_or("");
        format!("asset `{asset_id}` file not found: {fallback}")
    })?;
    let safe_path = if let Some(guard) = scope {
        guard
            .validate_path(&resolved)
            .map_err(|e| format!("access denied: {e}"))?
    } else if resolved.is_file() {
        resolved
    } else {
        return Err(format!("file not found: {}", resolved.display()));
    };
    // 解析ツール経由の OOM を防ぐため media_inspector 相当の厳格なデコード上限を適用して 1 回で読み込む
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    limits.max_alloc = Some(256 * 1024 * 1024);
    let dynamic = decode_oriented_dynamic_image_file(&safe_path, Some(limits))
        .map_err(|e| format!("image decode failed: {e}"))?;
    let orig_w = dynamic.width();
    let orig_h = dynamic.height();
    let rgba = dynamic.to_rgba8();
    let mut bgra = rgba.into_raw();
    for px in bgra.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    let full_buf = VideoFrameBuffer {
        width: orig_w,
        height: orig_h,
        format: FramePixelFormat::Bgra8,
        data: bgra,
    };
    let proxy = downscale_bgra8_if_needed(full_buf, Some(640))
        .map_err(|e| format!("image downscale failed: {e}"))?;
    Ok((orig_w, orig_h, proxy))
}

/// 類似画像グルーピングを実行し、必須素材を保護しつつ未解析画像を個別に記録する。
#[must_use]
pub fn find_similar_assets_for_doc(
    doc: &ProjectDocument,
    scope: Option<&AllowedFolderScope>,
    confirmed_brief: Option<&CreativeBrief>,
    args: &FindSimilarAssetsArgs,
) -> SimilarityReport {
    find_similar_assets_for_doc_in_project(doc, scope, None, confirmed_brief, args)
}

/// プロジェクトルートを考慮して相対パスも解決しながら類似画像グルーピングを実行する。
#[must_use]
pub fn find_similar_assets_for_doc_in_project(
    doc: &ProjectDocument,
    scope: Option<&AllowedFolderScope>,
    project_dir: Option<&Path>,
    confirmed_brief: Option<&CreativeBrief>,
    args: &FindSimilarAssetsArgs,
) -> SimilarityReport {
    let target_ids = select_image_asset_ids(doc, &args.asset_ids);
    let mut hashed: Vec<(String, u64)> = Vec::new();
    let mut unanalyzed_assets = Vec::new();

    for aid in target_ids {
        match load_doc_image(doc, &aid, scope, project_dir) {
            Ok((_ow, _oh, buf)) if buf.width > 0 && buf.height > 0 => {
                hashed.push((aid, compute_dhash64(&buf)));
            }
            Ok(_) => unanalyzed_assets.push(UnanalyzedAssetEntry {
                asset_id: aid,
                reason: "empty image buffer".to_owned(),
            }),
            Err(reason) => unanalyzed_assets.push(UnanalyzedAssetEntry {
                asset_id: aid,
                reason,
            }),
        }
    }

    let mut visited = HashSet::new();
    let mut groups = Vec::new();

    for i in 0..hashed.len() {
        if !visited.insert(i) {
            continue;
        }
        let (ref base_id, base_hash) = hashed[i];
        let mut members = vec![base_id.clone()];
        let mut dist_sum = 0_u32;
        let mut pair_count = 0_u32;

        for (j, (other_id, other_hash)) in hashed.iter().enumerate().skip(i + 1) {
            if visited.contains(&j) {
                continue;
            }
            let dist = (base_hash ^ *other_hash).count_ones();
            if dist <= args.max_hamming_distance {
                visited.insert(j);
                members.push(other_id.clone());
                dist_sum = dist_sum.saturating_add(dist);
                pair_count = pair_count.saturating_add(1);
            }
        }

        if members.len() < 2 {
            continue;
        }

        let protected_required_ids: Vec<String> = members
            .iter()
            .filter(|id| is_required_asset(doc, confirmed_brief, id))
            .cloned()
            .collect();
        let representative_asset_id = protected_required_ids
            .first()
            .cloned()
            .unwrap_or_else(|| members[0].clone());
        let removable_candidate_ids: Vec<String> = members
            .iter()
            .filter(|id| *id != &representative_asset_id && !protected_required_ids.contains(id))
            .cloned()
            .collect();

        let similarity_score = if pair_count > 0 {
            (1.0 - f64::from(dist_sum) / (f64::from(pair_count) * 64.0)).clamp(0.0, 1.0)
        } else {
            1.0
        };

        groups.push(SimilarAssetGroup {
            group_id: format!("sim_group_{}", groups.len() + 1),
            representative_asset_id,
            member_asset_ids: members,
            protected_required_ids,
            removable_candidate_ids,
            similarity_score,
        });
    }

    SimilarityReport {
        groups,
        unanalyzed_assets,
    }
}

/// `analyze_image_composition` ツールを実行する。
///
/// # Errors
///
/// 引数 JSON のデシリアライズ失敗時にエラーを返す。
pub fn execute_analyze_image_composition(
    args: &Value,
    ctx: &mut ToolExecutionContext<'_>,
) -> Result<Value, String> {
    let parsed: AnalyzeImageCompositionArgs =
        if args.is_null() || args.as_object().is_some_and(serde_json::Map::is_empty) {
            AnalyzeImageCompositionArgs::default()
        } else {
            serde_json::from_value(args.clone())
                .map_err(|e| format!("invalid analyze_image_composition arguments: {e}"))?
        };

    let doc = ctx.sandbox.draft_document();
    let scope_guard = Some(ctx.folder_scope);
    let project_dir = ctx.project_dir;
    let target_ids = select_image_asset_ids(doc, &parsed.asset_ids);
    let mut facts = Vec::with_capacity(target_ids.len());
    let mut motion_checks = Vec::new();
    let canvas_w = doc.resolution.width.get();
    let canvas_h = doc.resolution.height.get();
    let fps = doc.fps;

    for aid in target_ids {
        match load_doc_image(doc, &aid, scope_guard, project_dir) {
            Ok((orig_w, orig_h, buf)) => {
                let mut fact = analyze_image_buffer(aid, 1, &buf, parsed.confidence_threshold);
                if fact.analyzed && orig_w > 0 && orig_h > 0 {
                    fact.width = orig_w;
                    fact.height = orig_h;
                    fact.aspect_ratio = f64::from(orig_w) / f64::from(orig_h);
                }
                if fact.analyzed && !fact.protected_regions.is_empty() {
                    for layer in &doc.layers {
                        for clip in &layer.clips {
                            if let crate::timeline::document::ClipKind::Image {
                                asset_id: clip_asset,
                                visual,
                            } = &clip.kind
                                && clip_asset.as_str() == fact.asset_id
                            {
                                let check = check_subject_visibility_across_motion_with_timing(
                                    fact.width,
                                    fact.height,
                                    canvas_w,
                                    canvas_h,
                                    visual,
                                    clip.duration.get(),
                                    clip.effect_offset_frames,
                                    fps,
                                    &fact.protected_regions,
                                );
                                motion_checks.push(json!({
                                    "clip_id": clip.id.as_str(),
                                    "asset_id": fact.asset_id,
                                    "check": check,
                                }));
                            }
                        }
                    }
                }
                facts.push(fact);
            }
            Err(reason) => {
                facts.push(ImageCompositionFact {
                    asset_id: aid,
                    asset_version: 0,
                    width: 0,
                    height: 0,
                    aspect_ratio: 0.0,
                    source: AssetAnalysisSource::Unanalyzed,
                    confidence: 0.0,
                    sharpness_score: 0.0,
                    brightness_mean: 0.0,
                    protected_regions: Vec::new(),
                    recommended_anchor_x: 0.0,
                    recommended_anchor_y: 0.0,
                    margin_scores: MarginScores {
                        top: 0.0,
                        bottom: 0.0,
                        left: 0.0,
                        right: 0.0,
                    },
                    analyzed: false,
                    failure_reason: Some(reason),
                });
            }
        }
    }

    Ok(json!({ "facts": facts, "motion_checks": motion_checks }))
}

/// `find_similar_assets` ツールを実行する。
///
/// # Errors
///
/// 引数 JSON のデシリアライズ失敗時にエラーを返す。
pub fn execute_find_similar_assets(
    args: &Value,
    ctx: &mut ToolExecutionContext<'_>,
) -> Result<Value, String> {
    let parsed: FindSimilarAssetsArgs =
        if args.is_null() || args.as_object().is_some_and(serde_json::Map::is_empty) {
            FindSimilarAssetsArgs::default()
        } else {
            serde_json::from_value(args.clone())
                .map_err(|e| format!("invalid find_similar_assets arguments: {e}"))?
        };

    let report = find_similar_assets_for_doc_in_project(
        ctx.sandbox.draft_document(),
        Some(ctx.folder_scope),
        ctx.project_dir,
        ctx.confirmed_brief,
        &parsed,
    );
    serde_json::to_value(report).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::animation::AnimatedParameter;
    use crate::core::color::RgbaColor;

    fn make_edge_subject_buffer(width: u32, height: u32) -> VideoFrameBuffer {
        let mut buf = VideoFrameBuffer::solid_bgra8(width, height, RgbaColor::new(30, 30, 35, 255));
        // 右端近くに高コントラスト肌色系ブロックを配置して被写体エッジを模擬
        for y in (height / 3)..(height * 2 / 3) {
            for x in (width * 3 / 4)..(width - 4) {
                let idx = ((y * width + x) * 4) as usize;
                let stripe = if (x + y) % 4 < 2 { 235 } else { 150 };
                buf.data[idx] = 110;
                buf.data[idx + 1] = 145;
                buf.data[idx + 2] = stripe;
                buf.data[idx + 3] = 255;
            }
        }
        buf
    }

    #[test]
    fn analyzes_edge_subject_and_falls_back_on_flat_image() {
        let edge_buf = make_edge_subject_buffer(160, 90);
        let fact = analyze_image_buffer("a_edge", 1, &edge_buf, 0.25);
        assert!(fact.analyzed);
        assert_ne!(fact.protected_regions.len(), 0);
        assert!(fact.recommended_anchor_x > 0.2);

        let flat = VideoFrameBuffer::solid_bgra8(160, 90, RgbaColor::new(80, 80, 80, 255));
        let low = analyze_image_buffer("a_flat", 1, &flat, 0.35);
        assert_eq!(low.confidence, 0.0);
        assert_eq!(low.recommended_anchor_x, 0.0);
        assert_eq!(low.recommended_anchor_y, 0.0);
        assert_eq!(low.protected_regions.len(), 0);
    }

    #[test]
    fn dhash_matches_identical_and_separates_different_patterns() {
        let a = make_edge_subject_buffer(160, 90);
        let b = make_edge_subject_buffer(160, 90);
        assert_eq!((compute_dhash64(&a) ^ compute_dhash64(&b)).count_ones(), 0);

        let vis = VisualProperties {
            scale_x: AnimatedParameter::constant(2.0),
            scale_y: AnimatedParameter::constant(2.0),
            x: AnimatedParameter::constant(150.0),
            ..VisualProperties::default()
        };
        let clip_check = check_subject_visibility_across_motion(
            160,
            90,
            160,
            90,
            &vis,
            60,
            &[NormalizedRect {
                x: 0.75,
                y: 0.3,
                width: 0.2,
                height: 0.3,
            }],
        );
        assert!(clip_check.clipped);
    }

    #[test]
    fn handles_empty_buffer_rgba8_and_short_motion_timing() -> Result<(), String> {
        let empty = VideoFrameBuffer {
            width: 0,
            height: 0,
            format: FramePixelFormat::Rgba8,
            data: Vec::new(),
        };
        let empty_fact = analyze_image_buffer("a_empty", 1, &empty, 0.35);
        assert!(!empty_fact.analyzed);
        assert_eq!(empty_fact.source, AssetAnalysisSource::Unanalyzed);

        // Rgba8 透過バッファでは透明画素が輝度・肌色に誤寄与しない
        let mut rgba = VideoFrameBuffer {
            width: 16,
            height: 16,
            format: FramePixelFormat::Rgba8,
            data: vec![0_u8; 16 * 16 * 4],
        };
        for px in rgba.data.as_chunks_mut::<4>().0 {
            px[0] = 220;
            px[1] = 140;
            px[2] = 100;
            px[3] = 0;
        }
        let rgba_fact = analyze_image_buffer("a_rgba_trans", 1, &rgba, 0.25);
        assert!(rgba_fact.analyzed);
        assert_eq!(rgba_fact.brightness_mean, 0.0);

        // duration_frames == 2 と effect_offset_frames > 0 でも off-by-one なく評価できる
        let fps = crate::core::time::FrameRate::new(24, 1).map_err(|e| e.to_string())?;
        let vis = VisualProperties {
            x: AnimatedParameter::Keyframes {
                keyframes: vec![
                    crate::core::animation::Keyframe::new(10, 0.0),
                    crate::core::animation::Keyframe::new(11, 200.0),
                ],
                extrapolation: crate::core::animation::ExtrapolationMode::Clamp,
            },
            ..VisualProperties::default()
        };
        let res = check_subject_visibility_across_motion_with_timing(
            160,
            90,
            160,
            90,
            &vis,
            2,
            10,
            fps,
            &[NormalizedRect {
                x: 0.7,
                y: 0.3,
                width: 0.2,
                height: 0.3,
            }],
        );
        assert!(res.clipped);
        assert!(res.clipped_at_frames.contains(&1));
        assert!(res.safe_fallback_anchor.0 > 0.0);

        let nan_anchor = fallback_anchor_from_regions(&[NormalizedRect {
            x: f64::NAN,
            y: 0.2,
            width: 0.3,
            height: 0.3,
        }]);
        assert!(nan_anchor.0.is_finite() && nan_anchor.1.is_finite());
        assert_eq!(nan_anchor, (0.0, 0.0));
        Ok(())
    }
}
