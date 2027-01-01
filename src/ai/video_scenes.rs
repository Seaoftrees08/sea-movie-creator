//! 019 Q9: 動画シーン境界検出・再生速度変更後の元尺境界検証・重複利用防止・補足映像配置機能モジュール。
//!
//! 動画素材の入出点を元尺および再生速度と厳密照合し、元尺外や重複利用を拒否します。
//! 補足映像挿入時は音声や `CreativeBrief` の固定シーン位置を保持します。

use std::fmt;
use std::path::Path;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ai::creative_brief::{
    AudioPolicy, CreativeBrief, SegmentPosition, seconds_to_frames_rational,
};
use crate::ai::media_inspector::AllowedFolderScope;
use crate::ai::toolbox::ToolExecutionContext;
use crate::core::ids::{AssetId, AssetRef, ClipId, LayerId, LayerRef};
use crate::core::time::{FrameCount, FrameIndex, PlaybackRate, RationalDuration};
use crate::media::decoder::{
    BackendPreference, FramePixelFormat, VideoFrameBuffer, open_video_decoder,
};
use crate::media::visual_properties::VisualProperties;
use crate::timeline::command::{EditCommand, NewClipKind, NewClipSpec};
use crate::timeline::document::{AssetKind, AudioProperties, ClipKind, ProjectDocument};
use crate::timeline::serialization::resolve_existing_asset_path;

const fn default_max_sample_frames() -> usize {
    90
}

const fn default_scene_threshold() -> f64 {
    0.20
}

/// 検出された 1 つの動画シーン区間候補。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VideoSceneCandidate {
    /// 候補 ID。
    pub candidate_id: String,
    /// 元動画アセット ID。
    pub asset_id: String,
    /// 元動画上の開始時刻（秒）。
    pub source_in_seconds: f64,
    /// 元動画上の終了時刻（秒）。
    pub source_out_seconds: f64,
    /// 区間長（秒）。
    pub duration_seconds: f64,
    /// 代表コマ時刻（秒）。
    pub representative_time_seconds: f64,
    /// 直前シーンとの変化スコア（`0.0..=1.0`）。
    pub change_score: f64,
    /// 平均輝度（`0.0..=1.0`）。
    pub avg_brightness: f64,
    /// 動きエネルギー（平均フレーム差分）。
    pub motion_energy: f64,
    /// 音声同期の初期妥当性フラグ。
    pub audio_sync_ok: bool,
}

/// `detect_video_scenes` の解析レポート。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VideoSceneDetectionReport {
    /// 動画アセット ID。
    pub asset_id: String,
    /// 元動画の総尺（秒）。
    pub source_duration_seconds: f64,
    /// 実際に解析した時間範囲 `(start, end)`（秒）。
    pub analyzed_range_seconds: (f64, f64),
    /// 検出されたシーン区間候補一覧。
    pub candidates: Vec<VideoSceneCandidate>,
}

/// 動画区間検証エラー。
#[derive(Debug, Clone, PartialEq)]
pub enum VideoSegmentValidationError {
    /// 再生速度や入力秒数が不正。
    InvalidPlaybackRate(String),
    /// 再生速度適用後の入出点が元尺外。
    OutOfSourceBounds {
        /// 要求された元動画上の終了時刻（秒）。
        requested_end_seconds: f64,
        /// 利用可能な元動画上の最大終了時刻（秒）。
        available_max_seconds: f64,
        /// 現在の再生速度で利用可能なタイムライン尺上限（秒）。
        available_timeline_duration_seconds: f64,
    },
    /// 同一動画の同一ソース区間が既にタイムラインで使用済み。
    DuplicateSegmentOverlap {
        /// 既存クリップ ID。
        existing_clip_id: String,
        /// 重複秒数。
        overlap_seconds: f64,
    },
}

impl fmt::Display for VideoSegmentValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPlaybackRate(msg) => write!(f, "invalid video segment parameter: {msg}"),
            Self::OutOfSourceBounds {
                requested_end_seconds,
                available_max_seconds,
                available_timeline_duration_seconds,
            } => write!(
                f,
                "requested video end {requested_end_seconds:.2}s exceeds source duration {available_max_seconds:.2}s (max timeline duration at current speed: {available_timeline_duration_seconds:.2}s)"
            ),
            Self::DuplicateSegmentOverlap {
                existing_clip_id,
                overlap_seconds,
            } => write!(
                f,
                "video source interval overlaps existing clip `{existing_clip_id}` by {overlap_seconds:.2}s"
            ),
        }
    }
}

impl std::error::Error for VideoSegmentValidationError {}

/// `detect_video_scenes` ツール引数。
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct DetectVideoScenesArgs {
    /// 解析対象の動画アセット ID。
    pub asset_id: String,
    /// 解析開始時刻（秒、省略時は先頭）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range_start_seconds: Option<f64>,
    /// 解析終了時刻（秒、省略時は末尾）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range_end_seconds: Option<f64>,
    /// 最大サンプルフレーム数（既定 `90`、`2..=240`）。
    #[serde(default = "default_max_sample_frames")]
    pub max_sample_frames: usize,
    /// シーン境界とみなす平均画素差分しきい値（既定 `0.20`）。
    #[serde(default = "default_scene_threshold")]
    pub scene_change_threshold: f64,
}

fn read_rgb(buf: &VideoFrameBuffer, idx: usize) -> (u8, u8, u8) {
    match buf.format {
        FramePixelFormat::Rgba8 => (buf.data[idx], buf.data[idx + 1], buf.data[idx + 2]),
        FramePixelFormat::Bgra8 => (buf.data[idx + 2], buf.data[idx + 1], buf.data[idx]),
    }
}

fn frame_diff_and_luma(a: &VideoFrameBuffer, b: &VideoFrameBuffer) -> (f64, f64) {
    let grid = 16_usize;
    if a.width == 0 || a.height == 0 || b.width == 0 || b.height == 0 {
        return (0.0, 0.0);
    }
    let mut diff_sum = 0.0_f64;
    let mut luma_sum = 0.0_f64;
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
                luma_sum +=
                    (0.2126 * f64::from(br) + 0.7152 * f64::from(bg) + 0.0722 * f64::from(bb))
                        / 255.0;
                count += 1;
            }
        }
    }
    if count == 0 {
        (0.0, 0.0)
    } else {
        // count は最大 256 のため f64 変換安全
        #[allow(clippy::cast_precision_loss)]
        let cf = count as f64;
        (diff_sum / cf, luma_sum / cf)
    }
}

/// サンプリング済み動画フレーム列からシーン区間候補を検出する。
#[must_use]
pub fn detect_video_scenes_from_frames(
    asset_id: impl Into<String>,
    source_duration_seconds: f64,
    frames: &[(f64, &VideoFrameBuffer)],
    scene_change_threshold: f64,
) -> VideoSceneDetectionReport {
    detect_video_scenes_from_frames_in_range(
        asset_id,
        source_duration_seconds,
        frames,
        scene_change_threshold,
        None,
    )
}

/// 解析範囲終端クランプ付きで動画シーン区間候補を検出する。
#[must_use]
pub fn detect_video_scenes_from_frames_in_range(
    asset_id: impl Into<String>,
    source_duration_seconds: f64,
    frames: &[(f64, &VideoFrameBuffer)],
    scene_change_threshold: f64,
    range_end_clamp: Option<f64>,
) -> VideoSceneDetectionReport {
    let asset_id = asset_id.into();
    if frames.is_empty() {
        return VideoSceneDetectionReport {
            asset_id,
            source_duration_seconds,
            analyzed_range_seconds: (0.0, 0.0),
            candidates: Vec::new(),
        };
    }

    let thr = if scene_change_threshold.is_finite() {
        scene_change_threshold.clamp(0.05, 0.9)
    } else {
        default_scene_threshold()
    };
    let range_start = frames[0].0;
    let clamped_end = range_end_clamp
        .filter(|e| e.is_finite())
        .map_or(source_duration_seconds, |e| e.min(source_duration_seconds));
    let range_end = clamped_end.max(frames[frames.len() - 1].0).max(range_start);
    let mut split_indices = vec![0_usize];
    let mut change_scores = vec![0.0_f64];
    let mut lumas = vec![frame_diff_and_luma(frames[0].1, frames[0].1).1];
    let mut diffs = vec![0.0_f64];

    for i in 1..frames.len() {
        let (diff, luma) = frame_diff_and_luma(frames[i - 1].1, frames[i].1);
        diffs.push(diff);
        lumas.push(luma);
        if diff >= thr {
            split_indices.push(i);
            change_scores.push(diff.clamp(0.0, 1.0));
        }
    }

    let mut candidates = Vec::with_capacity(split_indices.len());
    for (pos, &start_idx) in split_indices.iter().enumerate() {
        let end_idx = split_indices.get(pos + 1).copied().unwrap_or(frames.len());
        let src_in = frames[start_idx].0;
        let src_out = if end_idx < frames.len() {
            frames[end_idx].0.min(range_end)
        } else {
            range_end
        };
        let dur = (src_out - src_in).max(0.0);
        if dur <= 1e-6 {
            continue;
        }
        let slice_len = end_idx.saturating_sub(start_idx).max(1);
        // サンプル件数は最大 240 のため f64 変換安全
        #[allow(clippy::cast_precision_loss)]
        let avg_brightness = lumas[start_idx..end_idx].iter().sum::<f64>() / slice_len as f64;
        // サンプル件数は最大 240 のため f64 変換安全
        #[allow(clippy::cast_precision_loss)]
        let motion_energy = diffs[start_idx..end_idx].iter().sum::<f64>() / slice_len as f64;

        candidates.push(VideoSceneCandidate {
            candidate_id: format!("{asset_id}_scene_{}", candidates.len() + 1),
            asset_id: asset_id.clone(),
            source_in_seconds: src_in,
            source_out_seconds: src_out,
            duration_seconds: dur,
            representative_time_seconds: src_in + dur * 0.5,
            change_score: change_scores[pos],
            avg_brightness,
            motion_energy,
            audio_sync_ok: dur > 0.0,
        });
    }

    VideoSceneDetectionReport {
        asset_id,
        source_duration_seconds,
        analyzed_range_seconds: (range_start, range_end),
        candidates,
    }
}

/// 動画アセットをデコードして指定範囲のシーン境界を検出する。
///
/// # Errors
///
/// アセット未存在、許可フォルダ外、範囲不正、動画デコード失敗時にエラーを返す。
pub fn detect_video_scenes_from_doc(
    doc: &ProjectDocument,
    scope: Option<&AllowedFolderScope>,
    args: &DetectVideoScenesArgs,
) -> Result<VideoSceneDetectionReport, String> {
    detect_video_scenes_from_doc_in_project(doc, scope, None, args)
}

/// プロジェクトルートを考慮して指定範囲 `[start, end]` を均等サンプリングしながらシーン境界を検出する。
///
/// # Errors
///
/// アセット未存在、許可フォルダ外、範囲不正、動画デコード失敗時にエラーを返す。
pub fn detect_video_scenes_from_doc_in_project(
    doc: &ProjectDocument,
    scope: Option<&AllowedFolderScope>,
    project_dir: Option<&Path>,
    args: &DetectVideoScenesArgs,
) -> Result<VideoSceneDetectionReport, String> {
    let asset = doc
        .assets
        .iter()
        .find(|a| a.id.as_str() == args.asset_id)
        .ok_or_else(|| format!("video asset not found: {}", args.asset_id))?;
    let source_dur = match asset.kind {
        AssetKind::Video {
            source_duration, ..
        } => source_duration.as_seconds_f64(),
        _ => return Err(format!("asset `{}` is not a video", args.asset_id)),
    };
    if !source_dur.is_finite() || source_dur <= 0.0 {
        return Err(format!(
            "video asset `{}` has invalid source duration: {source_dur}",
            args.asset_id
        ));
    }

    let raw_start = args.range_start_seconds.unwrap_or(0.0);
    let raw_end = args.range_end_seconds.unwrap_or(source_dur);
    if !raw_start.is_finite() || !raw_end.is_finite() || raw_start < 0.0 || raw_end <= raw_start {
        return Err(format!(
            "invalid video scene range [{raw_start}, {raw_end}]"
        ));
    }
    let effective_start = raw_start.min(source_dur);
    let effective_end = raw_end.min(source_dur);
    if effective_end <= effective_start + 1e-6 {
        return Err(format!(
            "empty video scene range after clamping to source duration {source_dur:.2}s"
        ));
    }

    let resolved = resolve_existing_asset_path(&asset.path, project_dir).ok_or_else(|| {
        format!(
            "video file not found: {}",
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
            .map_err(|e| format!("video access denied: {e}"))?
    } else if resolved.is_file() {
        resolved
    } else {
        return Err(format!("video file not found: {}", resolved.display()));
    };

    let mut decoder = open_video_decoder(&safe_path, BackendPreference::Auto)
        .map_err(|e| format!("failed to open video decoder: {e}"))?;
    let limit = args.max_sample_frames.clamp(2, 240);
    let span = effective_end - effective_start;
    let denom = u32::try_from(limit.saturating_sub(1)).unwrap_or(1).max(1);
    let mut owned: Vec<(f64, VideoFrameBuffer)> = Vec::with_capacity(limit);

    for i in 0..limit {
        let idx = u32::try_from(i).unwrap_or(denom);
        let t = (effective_start + span * f64::from(idx) / f64::from(denom))
            .min((effective_end - 0.001).max(effective_start));
        match decoder.decode_frame_at_seconds(t) {
            Ok(Some(f)) => {
                if f.pts_seconds + 1e-6 >= effective_start && f.pts_seconds <= effective_end + 1e-6
                {
                    let clamped_pts = f.pts_seconds.clamp(effective_start, effective_end);
                    if owned
                        .last()
                        .is_none_or(|(pt, _)| (clamped_pts - *pt).abs() > 1e-4)
                    {
                        owned.push((clamped_pts, f.buffer));
                    }
                }
            }
            Ok(None) => {}
            Err(err) => return Err(format!("failed to decode video frame: {err}")),
        }
    }
    let refs: Vec<(f64, &VideoFrameBuffer)> = owned.iter().map(|(t, b)| (*t, b)).collect();
    Ok(detect_video_scenes_from_frames_in_range(
        args.asset_id.clone(),
        source_dur,
        &refs,
        args.scene_change_threshold,
        Some(effective_end),
    ))
}

/// 再生速度変更時の音声同期妥当性を検査する。
#[must_use]
pub fn check_video_audio_sync(
    has_audio: bool,
    playback_rate: PlaybackRate,
    preserve_pitch: bool,
) -> bool {
    if !has_audio {
        return true;
    }
    let rate = playback_rate.as_f64();
    if !rate.is_finite() || rate <= 0.0 {
        return false;
    }
    if preserve_pitch {
        (0.25..=4.0).contains(&rate)
    } else {
        (0.5..=2.0).contains(&rate)
    }
}

/// 再生速度を考慮した入出点が元動画尺内に収まるか検証する。
///
/// # Errors
///
/// 負値・非有限値・元尺超過時に利用可能範囲付きの [`VideoSegmentValidationError`] を返す。
pub fn validate_video_segment_range(
    source_duration_seconds: f64,
    source_in_seconds: f64,
    timeline_duration_seconds: f64,
    playback_rate: PlaybackRate,
) -> Result<(), VideoSegmentValidationError> {
    let rate = playback_rate.as_f64();
    if !rate.is_finite() || rate <= 0.0 {
        return Err(VideoSegmentValidationError::InvalidPlaybackRate(format!(
            "playback rate must be positive and finite (got {rate})"
        )));
    }
    if !source_duration_seconds.is_finite()
        || source_duration_seconds <= 0.0
        || !source_in_seconds.is_finite()
        || !timeline_duration_seconds.is_finite()
        || source_in_seconds < 0.0
        || timeline_duration_seconds <= 0.0
    {
        return Err(VideoSegmentValidationError::InvalidPlaybackRate(
            "source_duration, source_in, and timeline_duration must be finite and positive"
                .to_owned(),
        ));
    }

    let requested_end = source_in_seconds + timeline_duration_seconds * rate;
    if requested_end > source_duration_seconds + 1e-6 {
        let max_timeline_dur = ((source_duration_seconds - source_in_seconds).max(0.0)) / rate;
        return Err(VideoSegmentValidationError::OutOfSourceBounds {
            requested_end_seconds: requested_end,
            available_max_seconds: source_duration_seconds,
            available_timeline_duration_seconds: max_timeline_dur,
        });
    }
    Ok(())
}

/// 同一動画アセットの既存クリップとソース使用区間が重複していないか検査する。
///
/// # Errors
///
/// 重複がある場合は既存クリップ ID と重複秒数を伴う [`VideoSegmentValidationError`] を返す。
pub fn check_duplicate_video_segment(
    doc: &ProjectDocument,
    asset_id: &AssetId,
    source_in_seconds: f64,
    source_out_seconds: f64,
) -> Result<(), VideoSegmentValidationError> {
    let fps = doc.fps.as_f64().max(1.0);
    for layer in &doc.layers {
        for clip in &layer.clips {
            if let ClipKind::Video {
                asset_id: cid_asset,
                source_in,
                playback_rate,
                ..
            } = &clip.kind
                && cid_asset == asset_id
            {
                let existing_in = source_in.as_seconds_f64();
                // クリップ尺を f64 秒へ換算
                #[allow(clippy::cast_precision_loss)]
                let existing_dur_sec = clip.duration.get() as f64 / fps;
                let existing_out = existing_in + existing_dur_sec * playback_rate.as_f64();
                let overlap =
                    existing_out.min(source_out_seconds) - existing_in.max(source_in_seconds);
                if overlap > 1e-3 {
                    return Err(VideoSegmentValidationError::DuplicateSegmentOverlap {
                        existing_clip_id: clip.id.as_str().to_owned(),
                        overlap_seconds: overlap,
                    });
                }
            }
        }
    }
    Ok(())
}

/// 音声と固定シーン位置を保持したまま補足映像クリップの挿入コマンドを生成する。
///
/// # Errors
///
/// 元尺超過・重複使用・固定区間侵入時にエラーを返す。
// 元尺境界・重複・レイヤーロック・固定区間・丸め再検証・AudioPolicy・音声同期を一貫して事前検証するため許容
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub fn plan_supplemental_video_insertion(
    doc: &ProjectDocument,
    asset_id: &AssetId,
    source_in_seconds: f64,
    timeline_start_frame: u64,
    timeline_duration_frames: u64,
    playback_rate: PlaybackRate,
    target_layer_id: &LayerId,
    confirmed_brief: Option<&CreativeBrief>,
) -> Result<EditCommand, String> {
    let asset = doc
        .assets
        .iter()
        .find(|a| a.id == *asset_id)
        .ok_or_else(|| format!("video asset not found: {asset_id}"))?;
    let (source_dur, has_audio) = match asset.kind {
        AssetKind::Video {
            source_duration,
            has_audio,
            ..
        } => (source_duration.as_seconds_f64(), has_audio),
        _ => return Err(format!("asset `{asset_id}` is not a video")),
    };

    let fps = doc.fps.as_f64().max(1.0);
    // タイムラインフレーム尺を秒へ換算
    #[allow(clippy::cast_precision_loss)]
    let timeline_dur_sec = timeline_duration_frames as f64 / fps;
    validate_video_segment_range(
        source_dur,
        source_in_seconds,
        timeline_dur_sec,
        playback_rate,
    )
    .map_err(|e| e.to_string())?;

    let source_out_sec = source_in_seconds + timeline_dur_sec * playback_rate.as_f64();
    check_duplicate_video_segment(doc, asset_id, source_in_seconds, source_out_sec)
        .map_err(|e| e.to_string())?;

    let ins_end = timeline_start_frame.saturating_add(timeline_duration_frames);
    // 挿入先レイヤーの存在・非ロック・非重複を確認する
    let target_layer = doc
        .layers
        .iter()
        .find(|l| l.id == *target_layer_id)
        .ok_or_else(|| format!("target layer not found: {}", target_layer_id.as_str()))?;
    if target_layer.locked {
        return Err(format!(
            "target layer `{}` is locked",
            target_layer_id.as_str()
        ));
    }
    if let Some(conflict) = target_layer.clips.iter().find(|c| {
        let cs = c.timeline_start.get();
        let ce = cs.saturating_add(c.duration.get());
        timeline_start_frame < ce && cs < ins_end
    }) {
        return Err(format!(
            "supplemental video [{timeline_start_frame}, {ins_end}) overlaps existing clip `{}` on layer `{}`",
            conflict.id.as_str(),
            target_layer_id.as_str()
        ));
    }

    // 固定区間への補足映像侵入・末尾固定区間より後ろへの押し出しを拒否する
    if let Some(brief) = confirmed_brief {
        let fps_num = doc.fps.numerator();
        let fps_den = doc.fps.denominator();
        let total = doc.total_duration_frames();
        for seg in &brief.fixed_segments {
            let (rs, re) = match seg.position {
                SegmentPosition::Start => {
                    let Ok(len) =
                        seconds_to_frames_rational(seg.duration_seconds, fps_num, fps_den)
                    else {
                        continue;
                    };
                    (0, len)
                }
                SegmentPosition::End => {
                    if total == 0 {
                        return Err(format!(
                            "cannot insert supplemental video with fixed End segment `{}` on empty timeline",
                            seg.label
                        ));
                    }
                    if ins_end > total || timeline_start_frame >= total {
                        return Err(format!(
                            "supplemental video [{timeline_start_frame}, {ins_end}) would push past fixed End segment `{}`",
                            seg.label
                        ));
                    }
                    let Ok(len) =
                        seconds_to_frames_rational(seg.duration_seconds, fps_num, fps_den)
                    else {
                        continue;
                    };
                    (total.saturating_sub(len), total)
                }
                SegmentPosition::FrameRange {
                    start_frame,
                    end_frame,
                } => (start_frame, end_frame),
            };
            if timeline_start_frame < re && rs < ins_end {
                return Err(format!(
                    "supplemental video [{timeline_start_frame}, {ins_end}) would intrude into fixed segment `{}` [{rs}, {re})",
                    seg.label
                ));
            }
        }
    }

    // 秒をミリ秒単位の有理数へ変換し、丸め後の元尺境界を再検証する
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let source_in_ms = (source_in_seconds.max(0.0) * 1000.0).round() as u64;
    let source_in = RationalDuration::from_millis(source_in_ms);
    let rounded_end = source_in.as_seconds_f64() + timeline_dur_sec * playback_rate.as_f64();
    if rounded_end > source_dur + 1e-6 {
        return Err(format!(
            "rounded video segment end {rounded_end:.3}s exceeds source duration {source_dur:.3}s"
        ));
    }

    // AudioPolicy および既存音声トラックとの衝突に応じて B-Roll 音声を制御する
    let mute_by_policy =
        confirmed_brief.is_some_and(|b| b.audio_policy == AudioPolicy::MuteAllAudio);
    let has_overlapping_audio = doc.layers.iter().flat_map(|l| l.clips.iter()).any(|c| {
        let cs = c.timeline_start.get();
        let ce = cs.saturating_add(c.duration.get());
        if !(timeline_start_frame < ce && cs < ins_end) {
            return false;
        }
        matches!(
            &c.kind,
            ClipKind::Audio { audio, .. } | ClipKind::Video { audio: Some(audio), .. }
                if !audio.muted
        )
    });
    let keep_audio = has_audio && !mute_by_policy && !has_overlapping_audio;
    if keep_audio && !check_video_audio_sync(true, playback_rate, true) {
        return Err(format!(
            "playback rate {:.2}x is out of audio-sync safe range for B-Roll",
            playback_rate.as_f64()
        ));
    }

    let duration = FrameCount::new(timeline_duration_frames).map_err(|e| e.to_string())?;
    let clip_id = ClipId::new(format!(
        "c_broll_{}_{}",
        asset_id.as_str(),
        timeline_start_frame
    ))
    .map_err(|e| e.to_string())?;

    Ok(EditCommand::AddClip {
        temp_id: None,
        id: Some(clip_id),
        layer_id: LayerRef::Id(target_layer_id.clone()),
        clip: Box::new(NewClipSpec {
            name: format!("B-Roll: {}", asset.name),
            timeline_start: FrameIndex::new(timeline_start_frame),
            duration,
            effect_offset_frames: 0,
            effect_duration_frames: None,
            midpoints: Vec::new(),
            kind: NewClipKind::Video {
                asset_id: AssetRef::Id(asset_id.clone()),
                source_in,
                playback_rate,
                preserve_pitch: true,
                visual: VisualProperties::default(),
                audio: keep_audio.then(AudioProperties::default),
            },
        }),
    })
}

/// `detect_video_scenes` ツールを実行する。
///
/// # Errors
///
/// 引数不正・アクセス違反・動画デコード失敗時にエラーを返す。
pub fn execute_detect_video_scenes(
    args: &Value,
    ctx: &mut ToolExecutionContext<'_>,
) -> Result<Value, String> {
    let parsed: DetectVideoScenesArgs = serde_json::from_value(args.clone())
        .map_err(|e| format!("invalid detect_video_scenes arguments: {e}"))?;
    let report = detect_video_scenes_from_doc_in_project(
        ctx.sandbox.draft_document(),
        Some(ctx.folder_scope),
        ctx.project_dir,
        &parsed,
    )?;
    serde_json::to_value(report).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::color::RgbaColor;

    #[test]
    fn detects_scene_boundaries_on_synthetic_frames() {
        let dark = VideoFrameBuffer::solid_bgra8(64, 36, RgbaColor::new(20, 20, 25, 255));
        let bright = VideoFrameBuffer::solid_bgra8(64, 36, RgbaColor::new(230, 220, 200, 255));
        let frames = [(0.0, &dark), (1.0, &dark), (2.0, &bright), (3.0, &bright)];
        let report = detect_video_scenes_from_frames("v1", 4.0, &frames, 0.20);
        assert_eq!(report.candidates.len(), 2);
        assert!((report.candidates[0].source_out_seconds - 2.0).abs() < 1e-6);
        assert!((report.candidates[1].source_in_seconds - 2.0).abs() < 1e-6);
    }

    #[test]
    fn validates_out_of_source_bounds_after_playback_rate_change() -> Result<(), String> {
        let speed_2x = PlaybackRate::new(2, 1).map_err(|e| e.to_string())?;
        // 元尺 10 秒、開始 4 秒、2 倍速でタイムライン 4 秒 → 必要終端 12 秒（上限 3 秒）
        let err = validate_video_segment_range(10.0, 4.0, 4.0, speed_2x);
        assert!(matches!(
            err,
            Err(VideoSegmentValidationError::OutOfSourceBounds {
                requested_end_seconds,
                available_max_seconds,
                available_timeline_duration_seconds,
            }) if (requested_end_seconds - 12.0).abs() < 1e-6
                && (available_max_seconds - 10.0).abs() < 1e-6
                && (available_timeline_duration_seconds - 3.0).abs() < 1e-6
        ));
        Ok(())
    }

    #[test]
    fn clamps_scene_out_to_range_end_and_rejects_zero_source_duration() -> Result<(), String> {
        let dark = VideoFrameBuffer::solid_bgra8(32, 32, RgbaColor::new(20, 20, 25, 255));
        let bright = VideoFrameBuffer::solid_bgra8(32, 32, RgbaColor::new(230, 220, 200, 255));
        let frames = [(10.0, &dark), (12.0, &bright), (14.0, &bright)];
        let report =
            detect_video_scenes_from_frames_in_range("v1", 120.0, &frames, 0.20, Some(15.0));
        assert_eq!(report.candidates.len(), 2);
        assert!(
            report
                .candidates
                .iter()
                .all(|c| c.source_in_seconds >= 10.0 && c.source_out_seconds <= 15.0 + 1e-6)
        );
        let speed_1x = PlaybackRate::new(1, 1).map_err(|e| e.to_string())?;
        assert!(matches!(
            validate_video_segment_range(0.0, 0.0, 1.0, speed_1x),
            Err(VideoSegmentValidationError::InvalidPlaybackRate(_))
        ));
        assert!(!check_video_audio_sync(
            true,
            PlaybackRate::new(5, 1).map_err(|e| e.to_string())?,
            true
        ));
        Ok(())
    }
}
