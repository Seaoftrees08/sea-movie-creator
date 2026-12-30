//! 019 Q8: 参考動画の集計特徴抽出とスコープ付き嗜好管理機能モジュール。
//!
//! 参考動画からはカット長分布・代表配色・テンポ感といった集計特徴のみを抽出し、
//! 明示条件 (`CreativeBrief`) と競合する場合は常に `CreativeBrief` を優先します。
//! 好みは「シーン → 作品 → ジャンル → 共通 → 参考動画」の優先順で参照し、
//! `save_outside_project == true` の項目のみ永続化・削除可能とします。

use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ai::creative_brief::CreativeBrief;
use crate::ai::media_inspector::AllowedFolderScope;
use crate::ai::toolbox::ToolExecutionContext;
use crate::core::color::RgbaColor;
use crate::media::decoder::{
    BackendPreference, FramePixelFormat, VideoFrameBuffer, open_video_decoder,
};
use crate::timeline::document::{AssetKind, ProjectDocument};
use crate::timeline::serialization::resolve_existing_asset_path;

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
    /// 単一シーン限定（プロジェクト跨ぎの同名 `scene_id` 衝突を防ぐ）。
    Scene {
        /// 対象プロジェクト ID。
        #[serde(default)]
        project_id: String,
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
    /// この嗜好を作成したプロジェクト ID（`save_outside_project == false` 時のメモリ内分離用）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_project_id: Option<String>,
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

static PREF_SAVE_SEQ: AtomicU64 = AtomicU64::new(0);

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

    /// `save_outside_project == true` のエントリのみを JSON ファイルへ原子保存する。
    ///
    /// # Errors
    ///
    /// シリアライズまたはファイル書き込み失敗時にエラーを返す。
    pub fn save_to_file(&self, path: &Path) -> Result<(), String> {
        let persistable: Vec<StylePreferenceEntry> = self
            .entries
            .iter()
            .filter(|e| e.save_outside_project)
            .cloned()
            .collect();
        let payload = Self {
            entries: persistable,
        };
        let json = serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())?;
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let seq = PREF_SAVE_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("preferences.json");
        let tmp_path = path.with_file_name(format!("{file_name}.tmp.{pid}.{seq}"));
        fs::write(&tmp_path, json).map_err(|e| e.to_string())?;
        // Windows を含め remove_file を挟まず直接 rename で原子置換し、データ消失ウィンドウを排除する
        fs::rename(&tmp_path, path).map_err(|e| {
            let _ = fs::remove_file(&tmp_path);
            e.to_string()
        })
    }

    /// JSON ファイルから永続化済み嗜好を読み込む（`{"entries": [...]}` および旧配列形式の両対応）。
    ///
    /// # Errors
    ///
    /// 読込またはデシリアライズ失敗時にエラーを返す。
    pub fn load_from_file(path: &Path) -> Result<Self, String> {
        let raw = fs::read_to_string(path).map_err(|e| e.to_string())?;
        if let Ok(store) = serde_json::from_str::<Self>(&raw) {
            return Ok(store);
        }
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

fn read_rgb(buf: &VideoFrameBuffer, idx: usize) -> (u8, u8, u8) {
    match buf.format {
        FramePixelFormat::Rgba8 => (buf.data[idx], buf.data[idx + 1], buf.data[idx + 2]),
        FramePixelFormat::Bgra8 => (buf.data[idx + 2], buf.data[idx + 1], buf.data[idx]),
    }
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
                let (ar, ag, ab) = read_rgb(a, aidx);
                let (br, bg, bb) = read_rgb(b, bidx);
                let db = (f64::from(ab) - f64::from(bb)).abs();
                let dg = (f64::from(ag) - f64::from(bg)).abs();
                let dr = (f64::from(ar) - f64::from(br)).abs();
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
                    let (red, green, blue) = read_rgb(buf, idx);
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
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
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

    let thr = if cut_diff_threshold.is_finite() {
        cut_diff_threshold.clamp(0.05, 0.9)
    } else {
        default_cut_diff_threshold()
    };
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
    analyze_reference_video_from_doc_in_project(doc, scope, None, args)
}

/// プロジェクトルートを考慮して動画全体から均等サンプリングしつつ参考スタイル特徴を集計する。
///
/// # Errors
///
/// アセット未存在、非動画、許可フォルダ外、動画デコード失敗時にエラーを返す。
pub fn analyze_reference_video_from_doc_in_project(
    doc: &ProjectDocument,
    scope: Option<&AllowedFolderScope>,
    project_dir: Option<&Path>,
    args: &AnalyzeReferenceVideoArgs,
) -> Result<ReferenceStyleSummary, String> {
    let asset = doc
        .assets
        .iter()
        .find(|a| a.id.as_str() == args.asset_id)
        .ok_or_else(|| format!("reference video asset not found: {}", args.asset_id))?;
    let meta_duration = match asset.kind {
        AssetKind::Video {
            source_duration, ..
        } => Some(source_duration.as_seconds_f64()),
        _ => {
            return Err(format!(
                "reference asset `{}` is not a video",
                args.asset_id
            ));
        }
    };
    let resolved = resolve_existing_asset_path(&asset.path, project_dir).ok_or_else(|| {
        format!(
            "reference video file not found: {}",
            asset
                .path
                .absolute
                .as_deref()
                .or(asset.path.relative.as_deref())
                .unwrap_or(&args.asset_id)
        )
    })?;
    let safe_path = if let Some(guard) = scope {
        guard
            .validate_path(&resolved)
            .map_err(|e| format!("reference video access denied: {e}"))?
    } else if resolved.is_file() {
        resolved
    } else {
        return Err(format!(
            "reference video file not found: {}",
            resolved.display()
        ));
    };

    let mut decoder = open_video_decoder(&safe_path, BackendPreference::Auto)
        .map_err(|e| format!("failed to open video decoder: {e}"))?;
    let limit = args.max_sample_frames.clamp(2, 180);
    let total_dur = decoder
        .info()
        .duration_seconds
        .filter(|d| d.is_finite() && *d > 0.0)
        .or_else(|| meta_duration.filter(|d| d.is_finite() && *d > 0.0));

    let mut owned_frames: Vec<(f64, VideoFrameBuffer)> = Vec::with_capacity(limit);
    if let Some(dur) = total_dur {
        let denom = u32::try_from(limit.saturating_sub(1)).unwrap_or(1).max(1);
        for i in 0..limit {
            let idx = u32::try_from(i).unwrap_or(denom);
            let t = (dur * f64::from(idx) / f64::from(denom)).min((dur - 0.001).max(0.0));
            match decoder.decode_frame_at_seconds(t) {
                Ok(Some(f)) => {
                    if owned_frames
                        .last()
                        .is_none_or(|(pt, _)| (f.pts_seconds - *pt).abs() > 1e-4)
                    {
                        owned_frames.push((f.pts_seconds, f.buffer));
                    }
                }
                Ok(None) => {}
                Err(err) => return Err(format!("failed to decode reference frame: {err}")),
            }
        }
    } else {
        while owned_frames.len() < limit {
            match decoder.decode_next_frame() {
                Ok(Some(f)) => owned_frames.push((f.pts_seconds, f.buffer)),
                Ok(None) => break,
                Err(err) => return Err(format!("failed to decode reference frame: {err}")),
            }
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
    entry: &StylePreferenceEntry,
    project_id: &str,
    genre: &str,
    scene_id: Option<&str>,
) -> Option<u8> {
    match &entry.scope {
        PreferenceScope::Scene {
            project_id: pid,
            scene_id: sid,
        } if pid == project_id && scene_id == Some(sid.as_str()) => Some(4),
        PreferenceScope::Project { project_id: pid } if pid == project_id => Some(3),
        PreferenceScope::Genre { genre: g } if g.eq_ignore_ascii_case(genre) => {
            if !entry.save_outside_project && entry.origin_project_id.as_deref() != Some(project_id)
            {
                None
            } else {
                Some(2)
            }
        }
        PreferenceScope::Global => {
            if !entry.save_outside_project && entry.origin_project_id.as_deref() != Some(project_id)
            {
                None
            } else {
                Some(1)
            }
        }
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
        .filter_map(|e| scope_rank(e, project_id, genre, scene_id).map(|r| (r, e)))
        .collect();
    // 低い優先度から適用して高いスコープが上書きする
    applicable.sort_by_key(|(rank, _)| *rank);
    for (_, entry) in applicable {
        if let Some(ref v) = entry.preferred_style_id {
            style_id = Some(v.clone());
        }
        if let Some(v) = entry.preferred_seconds_per_slide
            && v.is_finite()
            && v > 0.0
        {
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
            && min_sec.is_finite()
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
    let summary = analyze_reference_video_from_doc_in_project(
        ctx.sandbox.draft_document(),
        Some(ctx.folder_scope),
        ctx.project_dir,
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

    #[test]
    fn isolates_scene_and_private_preferences_and_roundtrips_json() -> Result<(), String> {
        let mut store = PreferenceStore::new();
        store.save_entry(StylePreferenceEntry {
            id: "scene_p1".to_owned(),
            scope: PreferenceScope::Scene {
                project_id: "proj_a".to_owned(),
                scene_id: "scene_1".to_owned(),
            },
            preferred_style_id: Some("style_a".to_owned()),
            preferred_seconds_per_slide: None,
            preferred_color_mood: None,
            preferred_pacing: None,
            save_outside_project: false,
            origin_project_id: Some("proj_a".to_owned()),
        });
        store.save_entry(StylePreferenceEntry {
            id: "private_global".to_owned(),
            scope: PreferenceScope::Global,
            preferred_style_id: None,
            preferred_seconds_per_slide: Some(5.0),
            preferred_color_mood: None,
            preferred_pacing: Some("slow".to_owned()),
            save_outside_project: false,
            origin_project_id: Some("proj_a".to_owned()),
        });
        store.save_entry(StylePreferenceEntry {
            id: "shared_global".to_owned(),
            scope: PreferenceScope::Global,
            preferred_style_id: Some("style_shared".to_owned()),
            preferred_seconds_per_slide: None,
            preferred_color_mood: None,
            preferred_pacing: None,
            save_outside_project: true,
            origin_project_id: Some("proj_a".to_owned()),
        });

        // 別作品の同名 scene_id・非公開グローバルは適用されない
        let proj_b = resolve_effective_style_preferences(
            None,
            None,
            &store,
            "proj_b",
            "wedding",
            Some("scene_1"),
        );
        assert_eq!(proj_b.style_id.as_deref(), Some("style_shared"));
        assert!(proj_b.seconds_per_slide.is_none());
        assert!(proj_b.pacing.is_none());

        // 同一作品なら scene_id と非公開グローバルも適用される
        let proj_a = resolve_effective_style_preferences(
            None,
            None,
            &store,
            "proj_a",
            "wedding",
            Some("scene_1"),
        );
        assert_eq!(proj_a.style_id.as_deref(), Some("style_a"));
        assert_eq!(proj_a.seconds_per_slide, Some(5.0));

        // JSON 形式が {"entries": [...]} でラウンドトリップし、上書き時に .tmp.* が残らないこと
        let tmp_dir =
            std::env::temp_dir().join(format!("sea_pref_roundtrip_{}", std::process::id()));
        let path = tmp_dir.join("prefs.json");
        store.save_to_file(&path)?;
        store.save_to_file(&path)?;
        let raw = fs::read_to_string(&path).map_err(|e| e.to_string())?;
        let parsed_val: Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
        assert!(parsed_val.get("entries").is_some());
        let loaded = PreferenceStore::load_from_file(&path)?;
        assert_eq!(loaded.entries().len(), 1);
        assert_eq!(loaded.entries()[0].id, "shared_global");
        let leftovers: Vec<_> = fs::read_dir(&tmp_dir)
            .map_err(|e| e.to_string())?
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
            .collect();
        assert_eq!(leftovers.len(), 0);
        let _ = fs::remove_dir_all(&tmp_dir);
        Ok(())
    }

    #[test]
    fn summarize_palette_is_deterministic_on_tie() {
        let c1 = VideoFrameBuffer::solid_bgra8(16, 16, RgbaColor::new(224, 64, 64, 255));
        let c2 = VideoFrameBuffer::solid_bgra8(16, 16, RgbaColor::new(64, 64, 224, 255));
        let frames = [(0.0, &c1), (1.0, &c2)];
        let first = summarize_palette(&frames);
        for _ in 0..8 {
            assert_eq!(summarize_palette(&frames), first);
        }
    }
}
