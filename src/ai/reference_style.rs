//! 019 Q8: 参考動画の集計特徴抽出とスコープ付き嗜好管理機能モジュール。
//!
//! 参考動画からはカット長分布・代表配色・テンポ感といった集計特徴のみを抽出し、
//! 明示条件 (`CreativeBrief`) と競合する場合は常に `CreativeBrief` を優先します。
//! 好みは「シーン → 作品 → ジャンル → 共通 → 参考動画」の優先順で参照し、
//! `save_outside_project == true` の項目のみ永続化・削除可能とします。

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ai::creative_brief::CreativeBrief;
use crate::ai::media_inspector::AllowedFolderScope;
use crate::ai::toolbox::ToolExecutionContext;
use crate::core::color::RgbaColor;
use crate::media::decoder::{BackendPreference, VideoFrameBuffer, open_video_decoder};
use crate::timeline::document::ProjectDocument;

const fn default_max_sample_frames() -> usize {
    60
}

const fn default_cut_diff_threshold() -> f64 {
    0.18
}

/// 参考動画から抽出した集計編集特徴（個別フレームや内容は保持しない）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReferenceStyleSummary {
    /// 参考動画アセット ID。
    pub asset_id: String,
    /// サンプリングフレーム数。
    pub sampled_frame_count: usize,
    /// 推定カット長一覧（秒）。
    pub cut_lengths_seconds: Vec<f64>,
    /// カット長中央値（秒）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub median_cut_seconds: Option<f64>,
    /// 最小カット長（秒）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_cut_seconds: Option<f64>,
    /// 最大カット長（秒）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_cut_seconds: Option<f64>,
    /// テンポ分類（`"fast"` / `"moderate"` / `"slow"` / `"unknown"`）。
    pub pacing_label: String,
    /// 集計された代表配色パレット（上位最大 4 色）。
    pub dominant_palette: Vec<RgbaColor>,
    /// 色調ムード（`"warm"` / `"cool"` / `"neutral"` / `"dark"` / `"bright"`）。
    pub color_mood: String,
    /// 推定信頼度（`0.0..=1.0`）。
    pub confidence: f64,
    /// 集計特徴のみ保持し元映像は保存していないことを示すフラグ。
    pub extracted_only_aggregate_features: bool,
}

/// 嗜好エントリの適用スコープ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PreferenceScope {
    /// 単一シーン限定。
    Scene {
        /// 対象シーン ID。
        scene_id: String,
    },
    /// 単一作品限定。
    Project {
        /// 対象プロジェクト ID。
        project_id: String,
    },
    /// ジャンル共通。
    Genre {
        /// ジャンル名（例: `"wedding_profile"`）。
        genre: String,
    },
    /// 全作品共通（明示許可時のみ永続化）。
    Global,
}

/// 保存可能なスタイル嗜好エントリ。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StylePreferenceEntry {
    /// エントリ ID（削除・上書き識別子）。
    pub id: String,
    /// 適用スコープ。
    pub scope: PreferenceScope,
    /// 好みのスタイルパック ID（任意）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_style_id: Option<String>,
    /// 好みの 1 枚あたり秒数（任意）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_seconds_per_slide: Option<f64>,
    /// 好みの色調ムード（任意）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_color_mood: Option<String>,
    /// 好みのテンポ（任意）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_pacing: Option<String>,
    /// 作品外（ディスク）へ永続保存することをユーザーが明示許可したか。
    #[serde(default)]
    pub save_outside_project: bool,
}

/// 優先順位解決後の実効スタイル嗜好。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EffectiveStylePreferences {
    /// 実効スタイル ID。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style_id: Option<String>,
    /// 実効 1 枚あたり秒数。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seconds_per_slide: Option<f64>,
    /// 実効色調ムード。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_mood: Option<String>,
    /// 実効テンポ。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pacing: Option<String>,
    /// 採用根拠のトレース。
    pub source_trace: Vec<String>,
    /// `CreativeBrief` の明示条件によって上書き・抑制された項目記録。
    pub overridden_by_brief: Vec<String>,
}

/// 作品外漏れ防止付きの嗜好ストア。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PreferenceStore {
    entries: Vec<StylePreferenceEntry>,
}

impl PreferenceStore {
    /// 空のストアを生成する。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 嗜好エントリを登録（同一 ID は置換）する。
    pub fn save_entry(&mut self, entry: StylePreferenceEntry) {
        if let Some(pos) = self.entries.iter().position(|e| e.id == entry.id) {
            self.entries[pos] = entry;
        } else {
            self.entries.push(entry);
        }
    }

    /// 指定 ID の嗜好エントリを削除する。削除できたら `true` を返す。
    pub fn delete_entry(&mut self, id: &str) -> bool {
        let prev = self.entries.len();
        self.entries.retain(|e| e.id != id);
        self.entries.len() < prev
    }

    /// 指定スコープに一致するエントリを一括削除する。
    pub fn clear_scope(&mut self, scope: &PreferenceScope) {
        self.entries.retain(|e| &e.scope != scope);
    }

    /// 現在保持している全エントリを返す。
    #[must_use]
    pub fn entries(&self) -> &[StylePreferenceEntry] {
        &self.entries
    }

    /// `save_outside_project == true` のエントリのみを JSON ファイルへ保存する。
    ///
    /// # Errors
    ///
    /// シリアライズまたはファイル書き込み失敗時にエラーを返す。
    pub fn save_to_file(&self, path: &Path) -> Result<(), String> {
        let persistable: Vec<&StylePreferenceEntry> = self
            .entries
            .iter()
            .filter(|e| e.save_outside_project)
            .collect();
        let json = serde_json::to_string_pretty(&persistable).map_err(|e| e.to_string())?;
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        fs::write(path, json).map_err(|e| e.to_string())
    }

    /// JSON ファイルから永続化済み嗜好を読み込む。
    ///
    /// # Errors
    ///
    /// 読込またはデシリアライズ失敗時にエラーを返す。
    pub fn load_from_file(path: &Path) -> Result<Self, String> {
        let raw = fs::read_to_string(path).map_err(|e| e.to_string())?;
        let entries: Vec<StylePreferenceEntry> =
            serde_json::from_str(&raw).map_err(|e| e.to_string())?;
        Ok(Self { entries })
    }
}

/// `analyze_reference_video` ツール引数。
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct AnalyzeReferenceVideoArgs {
    /// 参考動画アセット ID。
    pub asset_id: String,
    /// サンプリング最大フレーム数（既定 `60`、`2..=180`）。
    #[serde(default = "default_max_sample_frames")]
    pub max_sample_frames: usize,
    /// カット境界と判定する平均画素差分しきい値（`0.0..=1.0`、既定 `0.18`）。
    #[serde(default = "default_cut_diff_threshold")]
    pub cut_diff_threshold: f64,
}

fn mean_frame_diff(a: &VideoFrameBuffer, b: &VideoFrameBuffer) -> f64 {
    let grid = 16_usize;
    if a.width == 0 || a.height == 0 || b.width == 0 || b.height == 0 {
        return 0.0;
    }
    let mut diff_sum = 0.0_f64;
    let mut count = 0_usize;
    for gy in 0..grid {
        let ay = (gy * a.height as usize / grid).min(a.height as usize - 1);
        let by = (gy * b.height as usize / grid).min(b.height as usize - 1);
        for gx in 0..grid {
            let ax = (gx * a.width as usize / grid).min(a.width as usize - 1);
            let bx = (gx * b.width as usize / grid).min(b.width as usize - 1);
            let aidx = (ay * a.width as usize + ax) * 4;
            let bidx = (by * b.width as usize + bx) * 4;
            if aidx + 2 < a.data.len() && bidx + 2 < b.data.len() {
                let db = (f64::from(a.data[aidx]) - f64::from(b.data[bidx])).abs();
                let dg = (f64::from(a.data[aidx + 1]) - f64::from(b.data[bidx + 1])).abs();
                let dr = (f64::from(a.data[aidx + 2]) - f64::from(b.data[bidx + 2])).abs();
                diff_sum += (db + dg + dr) / (3.0 * 255.0);
                count += 1;
            }
        }
    }
    if count > 0 {
        // count は 256 以下のため f64 変換安全
        #[allow(clippy::cast_precision_loss)]
        {
            diff_sum / count as f64
        }
    } else {
        0.0
    }
}

fn summarize_palette(frames: &[(f64, &VideoFrameBuffer)]) -> (Vec<RgbaColor>, String) {
    let mut buckets: HashMap<(u8, u8, u8), usize> = HashMap::new();
    let mut r_sum = 0.0_f64;
    let mut b_sum = 0.0_f64;
    let mut luma_sum = 0.0_f64;
    let mut count = 0_usize;

    for (_, buf) in frames {
        let step_x = (buf.width as usize / 16).max(1);
        let step_y = (buf.height as usize / 16).max(1);
        let mut row = 0_usize;
        while row < buf.height as usize {
            let mut col = 0_usize;
            while col < buf.width as usize {
                let idx = (row * buf.width as usize + col) * 4;
                if idx + 2 < buf.data.len() {
                    let blue = buf.data[idx];
                    let green = buf.data[idx + 1];
                    let red = buf.data[idx + 2];
                    let key = (red / 32 * 32, green / 32 * 32, blue / 32 * 32);
                    *buckets.entry(key).or_insert(0) += 1;
                    r_sum += f64::from(red);
                    b_sum += f64::from(blue);
                    luma_sum += (0.2126 * f64::from(red)
                        + 0.7152 * f64::from(green)
                        + 0.0722 * f64::from(blue))
                        / 255.0;
                    count += 1;
                }
                col += step_x;
            }
            row += step_y;
        }
    }

    let mut ranked: Vec<((u8, u8, u8), usize)> = buckets.into_iter().collect();
    ranked.sort_by_key(|a| std::cmp::Reverse(a.1));
    let dominant_palette = ranked
        .into_iter()
        .take(4)
        .map(|((r, g, b), _)| RgbaColor::new(r, g, b, 255))
        .collect();

    let mood = if count == 0 {
        "neutral"
    } else {
        // count はサンプリング画素数のため f64 変換安全
        #[allow(clippy::cast_precision_loss)]
        let cf = count as f64;
        let mean_luma = luma_sum / cf;
        let mean_r = r_sum / cf;
        let mean_b = b_sum / cf;
        if mean_luma < 0.28 {
            "dark"
        } else if mean_luma > 0.78 {
            "bright"
        } else if mean_r > mean_b + 18.0 {
            "warm"
        } else if mean_b > mean_r + 18.0 {
            "cool"
        } else {
            "neutral"
        }
    };

    (dominant_palette, mood.to_owned())
}

/// サンプルフレーム列からカット長分布・配色・テンポ感を集計する。
#[must_use]
pub fn analyze_reference_frames(
    asset_id: impl Into<String>,
    frames: &[(f64, &VideoFrameBuffer)],
    cut_diff_threshold: f64,
) -> ReferenceStyleSummary {
    let asset_id = asset_id.into();
    if frames.len() < 2 {
        return ReferenceStyleSummary {
            asset_id,
            sampled_frame_count: frames.len(),
            cut_lengths_seconds: Vec::new(),
            median_cut_seconds: None,
            min_cut_seconds: None,
            max_cut_seconds: None,
            pacing_label: "unknown".to_owned(),
            dominant_palette: Vec::new(),
            color_mood: "neutral".to_owned(),
            confidence: 0.0,
            extracted_only_aggregate_features: true,
        };
    }

    let thr = cut_diff_threshold.clamp(0.05, 0.9);
    let mut cut_times = vec![frames[0].0];
    for pair in frames.windows(2) {
        if mean_frame_diff(pair[0].1, pair[1].1) >= thr {
            cut_times.push(pair[1].0);
        }
    }
    let last_t = frames[frames.len() - 1].0;
    if cut_times.last().is_some_and(|&t| last_t > t + 1e-3) {
        cut_times.push(last_t);
    }

    let mut cut_lengths: Vec<f64> = cut_times
        .windows(2)
        .map(|w| w[1] - w[0])
        .filter(|d| *d > 0.01)
        .collect();
    cut_lengths.sort_by(f64::total_cmp);

    let median_cut_seconds = (!cut_lengths.is_empty()).then(|| cut_lengths[cut_lengths.len() / 2]);
    let min_cut_seconds = cut_lengths.first().copied();
    let max_cut_seconds = cut_lengths.last().copied();
    let pacing_label = match median_cut_seconds {
        Some(m) if m < 2.0 => "fast",
        Some(m) if m < 4.5 => "moderate",
        Some(_) => "slow",
        None => "unknown",
    }
    .to_owned();

    let (dominant_palette, color_mood) = summarize_palette(frames);
    // サンプリング数に応じた信頼度推定（最大 0.9）
    #[allow(clippy::cast_precision_loss)]
    let confidence = (frames.len() as f64 / 30.0).clamp(0.2, 0.9);

    ReferenceStyleSummary {
        asset_id,
        sampled_frame_count: frames.len(),
        cut_lengths_seconds: cut_lengths,
        median_cut_seconds,
        min_cut_seconds,
        max_cut_seconds,
        pacing_label,
        dominant_palette,
        color_mood,
        confidence,
        extracted_only_aggregate_features: true,
    }
}

/// 動画アセットをデコードして参考スタイル特徴を集計する。
///
/// # Errors
///
/// アセット未存在、許可フォルダ外、動画デコード失敗時にエラーを返す。
pub fn analyze_reference_video_from_doc(
    doc: &ProjectDocument,
    scope: Option<&AllowedFolderScope>,
    args: &AnalyzeReferenceVideoArgs,
) -> Result<ReferenceStyleSummary, String> {
    let asset = doc
        .assets
        .iter()
        .find(|a| a.id.as_str() == args.asset_id)
        .ok_or_else(|| format!("reference video asset not found: {}", args.asset_id))?;
    let raw_path = asset.path.absolute.as_deref().ok_or_else(|| {
        format!(
            "reference video asset has no absolute path: {}",
            args.asset_id
        )
    })?;
    let path = Path::new(raw_path);
    let safe_path = if let Some(guard) = scope {
        guard
            .validate_path(path)
            .map_err(|e| format!("reference video access denied: {e}"))?
    } else if path.is_file() {
        path.to_path_buf()
    } else {
        return Err(format!("reference video file not found: {raw_path}"));
    };

    let mut decoder = open_video_decoder(&safe_path, BackendPreference::Auto)
        .map_err(|e| format!("failed to open video decoder: {e}"))?;
    let limit = args.max_sample_frames.clamp(2, 180);
    let mut owned_frames = Vec::with_capacity(limit);
    while owned_frames.len() < limit {
        match decoder.decode_next_frame() {
            Ok(Some(f)) => owned_frames.push((f.pts_seconds, f.buffer)),
            Ok(None) => break,
            Err(err) => return Err(format!("failed to decode reference frame: {err}")),
        }
    }
    let refs: Vec<(f64, &VideoFrameBuffer)> = owned_frames.iter().map(|(t, b)| (*t, b)).collect();
    Ok(analyze_reference_frames(
        args.asset_id.clone(),
        &refs,
        args.cut_diff_threshold,
    ))
}

fn scope_rank(
    scope: &PreferenceScope,
    project_id: &str,
    genre: &str,
    scene_id: Option<&str>,
) -> Option<u8> {
    match scope {
        PreferenceScope::Scene { scene_id: sid } if scene_id == Some(sid.as_str()) => Some(4),
        PreferenceScope::Project { project_id: pid } if pid == project_id => Some(3),
        PreferenceScope::Genre { genre: g } if g.eq_ignore_ascii_case(genre) => Some(2),
        PreferenceScope::Global => Some(1),
        _ => None,
    }
}

/// 明示条件 (`CreativeBrief`) → シーン → 作品 → ジャンル → 共通 → 参考動画の順で嗜好を解決する。
#[must_use]
pub fn resolve_effective_style_preferences(
    brief: Option<&CreativeBrief>,
    reference: Option<&ReferenceStyleSummary>,
    store: &PreferenceStore,
    project_id: &str,
    genre: &str,
    scene_id: Option<&str>,
) -> EffectiveStylePreferences {
    let mut style_id = None;
    let mut seconds_per_slide = None;
    let mut color_mood = None;
    let mut pacing = None;
    let mut source_trace = Vec::new();
    let mut overridden_by_brief = Vec::new();

    if let Some(ref_sum) = reference {
        seconds_per_slide = ref_sum.median_cut_seconds;
        color_mood = Some(ref_sum.color_mood.clone());
        pacing = Some(ref_sum.pacing_label.clone());
        source_trace.push(format!("reference:{}", ref_sum.asset_id));
    }

    let mut applicable: Vec<(u8, &StylePreferenceEntry)> = store
        .entries()
        .iter()
        .filter_map(|e| scope_rank(&e.scope, project_id, genre, scene_id).map(|r| (r, e)))
        .collect();
    // 低い優先度から適用して高いスコープが上書きする
    applicable.sort_by_key(|(rank, _)| *rank);
    for (_, entry) in applicable {
        if let Some(ref v) = entry.preferred_style_id {
            style_id = Some(v.clone());
        }
        if let Some(v) = entry.preferred_seconds_per_slide {
            seconds_per_slide = Some(v);
        }
        if let Some(ref v) = entry.preferred_color_mood {
            color_mood = Some(v.clone());
        }
        if let Some(ref v) = entry.preferred_pacing {
            pacing = Some(v.clone());
        }
        source_trace.push(format!("preference:{}", entry.id));
    }

    // CreativeBrief の明示条件は参考特徴・保存済み嗜好より常に優先する
    if let Some(b) = brief {
        if let Some(min_sec) = b.min_seconds_per_photo
            && seconds_per_slide.is_some_and(|cur| cur + 1e-6 < min_sec)
        {
            overridden_by_brief.push(format!(
                "seconds_per_slide adjusted from {seconds_per_slide:?} to >= {min_sec:.2}s by CreativeBrief"
            ));
            seconds_per_slide = Some(min_sec);
        }
        if b.fixed_segments.iter().any(|s| s.forbid_motion) && pacing.as_deref() == Some("fast") {
            overridden_by_brief.push(
                "pacing `fast` suppressed for fixed static segment in CreativeBrief".to_owned(),
            );
            pacing = Some("moderate".to_owned());
        }
    }

    EffectiveStylePreferences {
        style_id,
        seconds_per_slide,
        color_mood,
        pacing,
        source_trace,
        overridden_by_brief,
    }
}

/// `analyze_reference_video` ツールを実行する。
///
/// # Errors
///
/// 引数不正・アクセス違反・動画デコード失敗時にエラーを返す。
pub fn execute_analyze_reference_video(
    args: &Value,
    ctx: &mut ToolExecutionContext<'_>,
) -> Result<Value, String> {
    let parsed: AnalyzeReferenceVideoArgs = serde_json::from_value(args.clone())
        .map_err(|e| format!("invalid analyze_reference_video arguments: {e}"))?;
    let summary = analyze_reference_video_from_doc(
        ctx.sandbox.draft_document(),
        Some(ctx.folder_scope),
        &parsed,
    )?;
    serde_json::to_value(summary).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn analyzes_aggregate_cut_lengths_and_warm_palette() {
        let warm = VideoFrameBuffer::solid_bgra8(64, 36, RgbaColor::new(220, 140, 80, 255));
        let cool = VideoFrameBuffer::solid_bgra8(64, 36, RgbaColor::new(40, 110, 210, 255));
        let frames = [
            (0.0, &warm),
            (0.5, &warm),
            (1.0, &cool),
            (1.5, &cool),
            (2.0, &warm),
            (2.5, &warm),
        ];
        let summary = analyze_reference_frames("ref_1", &frames, 0.18);
        assert!(summary.extracted_only_aggregate_features);
        assert_eq!(summary.cut_lengths_seconds.len(), 3);
        assert_eq!(summary.pacing_label, "fast");
        assert_ne!(summary.dominant_palette.len(), 0);
    }
}
