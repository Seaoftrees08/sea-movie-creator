//! 019 Q7: 音声ビート・音量解析、許容範囲内カット吸着、会話区間 BGM 自動ダッキング機能モジュール。
//!
//! 固定尺・保護クリップ・`CreativeBrief` の固定区間を一切動かさず、
//! 許容ずれ幅内のみ隣接カット境界を調整し、発話区間のみ滑らかなフェード付きで音量を減衰させます。

use std::collections::HashSet;
use std::path::Path;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::ai::creative_brief::{CreativeBrief, SegmentPosition, seconds_to_frames_rational};
use crate::ai::media_inspector::AllowedFolderScope;
use crate::ai::toolbox::ToolExecutionContext;
use crate::core::animation::{AnimatedParameter, EasingCurve, ExtrapolationMode, Keyframe};
use crate::core::ids::{ClipId, ClipRef};
use crate::media::decoder::{BackendPreference, DecodedAudioPcm, open_audio_decoder};
use crate::timeline::command::{EditCommand, ParameterPath, ParameterTarget, ParameterValue};
use crate::timeline::document::{Clip, ClipKind, ProjectDocument};

const fn default_min_beat_interval() -> f64 {
    0.25
}

const fn default_max_shift_seconds() -> f64 {
    0.25
}

const fn default_min_clip_seconds() -> f64 {
    1.0
}

const fn default_duck_attenuation_db() -> f64 {
    8.0
}

const fn default_fade_in_frames() -> u64 {
    10
}

const fn default_fade_out_frames() -> u64 {
    15
}

/// 検出された 1 拍（ビート／オンセット）候補。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct BeatCandidate {
    /// 音声先頭からの時刻（秒）。
    pub time_seconds: f64,
    /// プロジェクト FPS 換算フレーム番号。
    pub frame_index: u64,
    /// 相対強度（`0.0..=1.0`）。
    pub strength: f64,
    /// 強拍（ダウンビート候補）か。
    #[serde(default)]
    pub is_downbeat: bool,
}

/// 音声ビート・音量解析レポート。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioBeatReport {
    /// アセット ID。
    pub asset_id: String,
    /// 総再生時間（秒）。
    pub duration_seconds: f64,
    /// サンプルレート（Hz）。
    pub sample_rate: u32,
    /// 推定 BPM（確度が低い／拍不足時は `None`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bpm: Option<f64>,
    /// 検出信頼度（`0.0..=1.0`）。
    pub confidence: f64,
    /// ピークレベル（dBFS）。
    pub peak_db: f64,
    /// RMS レベル（dBFS）。
    pub rms_db: f64,
    /// 検出された拍候補一覧。
    pub beats: Vec<BeatCandidate>,
}

/// ダッキング対象となる発話／ナレーション区間（タイムラインフレーム）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SpeechInterval {
    /// 開始フレーム（含む）。
    pub start_frame: u64,
    /// 終了フレーム（含まない）。
    pub end_frame: u64,
}

/// 1 箇所のカット境界吸着記録。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CutAdjustment {
    /// 左側クリップ ID。
    pub prev_clip_id: String,
    /// 右側クリップ ID。
    pub next_clip_id: String,
    /// 変更前の境界フレーム。
    pub original_cut_frame: u64,
    /// 変更後の境界フレーム。
    pub aligned_cut_frame: u64,
    /// シフト量（フレーム、正＝右・負＝左）。
    pub shift_frames: i64,
}

/// `align_cuts_to_beats` の生成結果。
#[derive(Debug, Clone, PartialEq)]
pub struct CutAlignmentResult {
    /// 実際に調整された境界一覧。
    pub adjustments: Vec<CutAdjustment>,
    /// 保護条件・固定区間によりスキップされた境界情報。
    pub skipped_protected: Vec<String>,
    /// 単一バッチコマンド。
    pub command: EditCommand,
}

/// `apply_audio_ducking` の生成結果。
#[derive(Debug, Clone, PartialEq)]
pub struct DuckingResult {
    /// 対象 BGM クリップ ID。
    pub bgm_clip_id: String,
    /// 統合後の発話区間数。
    pub merged_interval_count: usize,
    /// 生成されたキーフレーム数。
    pub keyframe_count: usize,
    /// 非発話時の基本ゲイン (dB)。
    pub base_gain_db: f64,
    /// 発話時の減衰後ゲイン (dB)。
    pub ducked_gain_db: f64,
    /// 基本ゲインがピーク警告域（`> 0.0 dB`）か。
    pub peak_warning: bool,
    /// 適用コマンド。
    pub command: EditCommand,
}

/// `analyze_audio_beats` ツール引数。
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct AnalyzeAudioBeatsArgs {
    /// 解析対象の音声アセット ID。
    pub asset_id: String,
    /// 拍の最小間隔（秒、既定 `0.25`）。
    #[serde(default = "default_min_beat_interval")]
    pub min_beat_interval_seconds: f64,
}

/// `align_cuts_to_beats` ツール引数。
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct AlignCutsToBeatsArgs {
    /// 対象クリップ ID 一覧（省略時は全レイヤーの隣接映像／画像境界）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clip_ids: Option<Vec<String>>,
    /// 吸着先の拍候補一覧。
    pub beats: Vec<BeatCandidate>,
    /// 許容する最大境界移動量（秒、既定 `0.25`）。
    #[serde(default = "default_max_shift_seconds")]
    pub max_shift_seconds: f64,
    /// 調整後に各クリップが維持すべき最小秒数（既定 `1.0`）。
    #[serde(default = "default_min_clip_seconds")]
    pub min_clip_seconds: f64,
    /// 境界移動を禁止する保護クリップ ID 一覧。
    #[serde(default)]
    pub protected_clip_ids: Vec<String>,
    /// 期待する `DraftSandbox` リビジョン。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_draft_revision: Option<u64>,
    /// 冪等操作 ID。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
}

/// `apply_audio_ducking` ツール引数。
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ApplyAudioDuckingArgs {
    /// ダッキング対象の BGM クリップ ID。
    pub bgm_clip_id: String,
    /// 発話区間一覧（タイムラインフレーム）。
    pub speech_intervals: Vec<SpeechInterval>,
    /// 通常時の基本ゲイン (dB、省略時は既存静的値または `0.0`)。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_gain_db: Option<f64>,
    /// 発話中の減衰量 (dB、正値、既定 `8.0`)。
    #[serde(default = "default_duck_attenuation_db")]
    pub duck_attenuation_db: f64,
    /// 減衰開始フェード長（フレーム、既定 `10`）。
    #[serde(default = "default_fade_in_frames")]
    pub fade_in_frames: u64,
    /// 復帰フェード長（フレーム、既定 `15`）。
    #[serde(default = "default_fade_out_frames")]
    pub fade_out_frames: u64,
    /// 期待する `DraftSandbox` リビジョン。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_draft_revision: Option<u64>,
    /// 冪等操作 ID。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
}

fn amplitude_to_db(amp: f64) -> f64 {
    if amp <= 1e-6 {
        -120.0
    } else {
        (20.0 * amp.log10()).max(-120.0)
    }
}

/// デコード済み PCM 音声からエネルギー立ち上がりに基づいて拍・BPM・音量を解析する。
#[must_use]
// モノラル化・10ms包絡・適応ピーク検出・BPM中央値算出を1パス完結させるため許容
#[allow(clippy::too_many_lines, clippy::cast_precision_loss)]
pub fn analyze_audio_beats_from_pcm(
    asset_id: impl Into<String>,
    pcm: &DecodedAudioPcm,
    fps_num: u32,
    fps_den: u32,
    min_beat_interval_seconds: f64,
) -> AudioBeatReport {
    let asset_id = asset_id.into();
    let channels = usize::from(pcm.channels.max(1));
    let sample_rate = pcm.sample_rate.max(1);
    let total_samples = pcm.interleaved.len() / channels;
    let duration_seconds = total_samples as f64 / f64::from(sample_rate);

    if total_samples == 0 {
        return AudioBeatReport {
            asset_id,
            duration_seconds: 0.0,
            sample_rate,
            bpm: None,
            confidence: 0.0,
            peak_db: -120.0,
            rms_db: -120.0,
            beats: Vec::new(),
        };
    }

    let mut mono = Vec::with_capacity(total_samples);
    let mut peak = 0.0_f64;
    let mut sq_sum = 0.0_f64;
    for i in 0..total_samples {
        let mut sum = 0.0_f64;
        for ch in 0..channels {
            sum += f64::from(pcm.interleaved[i * channels + ch]);
        }
        let sample = sum / channels as f64;
        peak = peak.max(sample.abs());
        sq_sum += sample * sample;
        mono.push(sample);
    }

    let peak_db = amplitude_to_db(peak);
    let rms_db = amplitude_to_db((sq_sum / total_samples as f64).sqrt());

    // 10ms ホップの RMS エネルギー包絡を計算
    let hop = (sample_rate as usize / 100).max(1);
    let hop_count = mono.len().div_ceil(hop);
    let mut energy = Vec::with_capacity(hop_count);
    for chunk in mono.chunks(hop) {
        let e = (chunk.iter().map(|s| s * s).sum::<f64>() / chunk.len().max(1) as f64).sqrt();
        energy.push(e);
    }

    let mean_e = energy.iter().sum::<f64>() / energy.len().max(1) as f64;
    let var_e = energy
        .iter()
        .map(|e| {
            let d = e - mean_e;
            d * d
        })
        .sum::<f64>()
        / energy.len().max(1) as f64;
    let std_e = var_e.sqrt();
    let max_e = energy.iter().copied().fold(0.0_f64, f64::max);

    if max_e < 1e-4 || std_e < 1e-4 {
        return AudioBeatReport {
            asset_id,
            duration_seconds,
            sample_rate,
            bpm: None,
            confidence: 0.0,
            peak_db,
            rms_db,
            beats: Vec::new(),
        };
    }

    let min_gap_hops = ((min_beat_interval_seconds.clamp(0.1, 2.0) * f64::from(sample_rate))
        / hop as f64)
        .round()
        .max(1.0);
    // min_gap_hops >= 1.0 で通常音声長範囲内
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let min_gap = min_gap_hops as usize;
    let threshold = mean_e + std_e * 1.4;

    let mut beats = Vec::new();
    let mut last_beat_hop: Option<usize> = None;

    for i in 0..energy.len() {
        let cur = energy[i];
        let prev = if i > 0 { energy[i - 1] } else { 0.0 };
        let next = if i + 1 < energy.len() {
            energy[i + 1]
        } else {
            0.0
        };
        let is_peak = cur >= threshold && cur >= prev && cur >= next && (cur - prev) > std_e * 0.1;
        if !is_peak {
            continue;
        }
        if let Some(prev_h) = last_beat_hop
            && i.saturating_sub(prev_h) < min_gap
        {
            continue;
        }
        last_beat_hop = Some(i);
        let time_seconds = (i * hop) as f64 / f64::from(sample_rate);
        let frame_index = seconds_to_frames_rational(time_seconds, fps_num, fps_den).unwrap_or(0);
        let strength = (cur / max_e).clamp(0.0, 1.0);
        beats.push(BeatCandidate {
            time_seconds,
            frame_index,
            strength,
            is_downbeat: beats.len().is_multiple_of(4),
        });
    }

    let (bpm, confidence) = if beats.len() >= 2 {
        let mut intervals: Vec<f64> = beats
            .windows(2)
            .map(|w| w[1].time_seconds - w[0].time_seconds)
            .filter(|d| *d > 0.05)
            .collect();
        if intervals.is_empty() {
            (None, 0.0)
        } else {
            intervals.sort_by(f64::total_cmp);
            let median = intervals[intervals.len() / 2];
            let raw_bpm = 60.0 / median;
            let mean_i = intervals.iter().sum::<f64>() / intervals.len() as f64;
            let var_i = intervals
                .iter()
                .map(|d| (d - mean_i) * (d - mean_i))
                .sum::<f64>()
                / intervals.len() as f64;
            let cv = var_i.sqrt() / mean_i.max(1e-6);
            let conf = (1.0 - cv).clamp(0.2, 1.0);
            ((40.0..=240.0).contains(&raw_bpm).then_some(raw_bpm), conf)
        }
    } else {
        (None, if beats.is_empty() { 0.0 } else { 0.3 })
    };

    AudioBeatReport {
        asset_id,
        duration_seconds,
        sample_rate,
        bpm,
        confidence,
        peak_db,
        rms_db,
        beats,
    }
}

/// プロジェクト内の音声アセットをデコードしてビート解析を実行する。
///
/// # Errors
///
/// アセット未存在、許可フォルダ外、デコード失敗時にエラーを返す。
pub fn analyze_audio_beats_from_doc(
    doc: &ProjectDocument,
    scope: Option<&AllowedFolderScope>,
    args: &AnalyzeAudioBeatsArgs,
) -> Result<AudioBeatReport, String> {
    let asset = doc
        .assets
        .iter()
        .find(|a| a.id.as_str() == args.asset_id)
        .ok_or_else(|| format!("audio asset not found: {}", args.asset_id))?;
    let raw_path = asset
        .path
        .absolute
        .as_deref()
        .ok_or_else(|| format!("audio asset has no absolute path: {}", args.asset_id))?;
    let path = Path::new(raw_path);
    let safe_path = if let Some(guard) = scope {
        guard
            .validate_path(path)
            .map_err(|e| format!("audio access denied: {e}"))?
    } else if path.is_file() {
        path.to_path_buf()
    } else {
        return Err(format!("audio file not found: {raw_path}"));
    };

    let mut decoder = open_audio_decoder(&safe_path, BackendPreference::Auto)
        .map_err(|e| format!("failed to open audio decoder: {e}"))?;
    let pcm = decoder
        .decode_all_interleaved()
        .map_err(|e| format!("failed to decode audio PCM: {e}"))?;
    Ok(analyze_audio_beats_from_pcm(
        args.asset_id.clone(),
        &pcm,
        doc.fps.numerator(),
        doc.fps.denominator(),
        args.min_beat_interval_seconds,
    ))
}

fn fixed_segment_ranges(doc: &ProjectDocument, brief: Option<&CreativeBrief>) -> Vec<(u64, u64)> {
    let Some(brief) = brief else {
        return Vec::new();
    };
    let fps_num = doc.fps.numerator();
    let fps_den = doc.fps.denominator();
    let total = doc.total_duration_frames();
    let mut out = Vec::new();
    for seg in &brief.fixed_segments {
        match seg.position {
            SegmentPosition::Start => {
                if let Ok(len) = seconds_to_frames_rational(seg.duration_seconds, fps_num, fps_den)
                {
                    out.push((0, len));
                }
            }
            SegmentPosition::End => {
                if let Ok(len) = seconds_to_frames_rational(seg.duration_seconds, fps_num, fps_den)
                    && total >= len
                {
                    out.push((total - len, total));
                }
            }
            SegmentPosition::FrameRange {
                start_frame,
                end_frame,
            } if start_frame < end_frame => out.push((start_frame, end_frame)),
            SegmentPosition::FrameRange { .. } => {}
        }
    }
    out
}

fn touches_fixed_range(clip: &Clip, ranges: &[(u64, u64)]) -> bool {
    let cs = clip.timeline_start.get();
    let ce = cs.saturating_add(clip.duration.get());
    ranges.iter().any(|&(rs, re)| cs < re && rs < ce)
}

/// 許容ずれ幅内で隣接カット境界を拍候補へ吸着させるバッチコマンドを生成する。
///
/// 保護クリップ・`CreativeBrief` の固定区間は絶対に移動せず、結合後の総尺を厳密に保持します。
///
/// # Errors
///
/// FPS 換算エラーまたは不正なクリップ ID が含まれる場合にエラーを返す。
#[allow(clippy::too_many_lines)]
pub fn plan_cut_alignment_to_beats(
    doc: &ProjectDocument,
    confirmed_brief: Option<&CreativeBrief>,
    args: &AlignCutsToBeatsArgs,
) -> Result<CutAlignmentResult, String> {
    let fps_num = doc.fps.numerator();
    let fps_den = doc.fps.denominator();
    let max_shift = seconds_to_frames_rational(args.max_shift_seconds.max(0.0), fps_num, fps_den)?;
    let min_frames =
        seconds_to_frames_rational(args.min_clip_seconds.max(0.05), fps_num, fps_den)?.max(1);

    let mut protected: HashSet<&str> = args.protected_clip_ids.iter().map(String::as_str).collect();
    if let Some(brief) = confirmed_brief {
        for id in &brief.manual_protection.protected_clip_ids {
            protected.insert(id.as_str());
        }
    }
    let filter: Option<HashSet<&str>> = args
        .clip_ids
        .as_ref()
        .map(|ids| ids.iter().map(String::as_str).collect());
    let fixed_ranges = fixed_segment_ranges(doc, confirmed_brief);

    let mut commands = Vec::new();
    let mut adjustments = Vec::new();
    let mut skipped_protected = Vec::new();

    for layer in &doc.layers {
        let mut visuals: Vec<&Clip> = layer
            .clips
            .iter()
            .filter(|c| matches!(c.kind, ClipKind::Image { .. } | ClipKind::Video { .. }))
            .collect();
        visuals.sort_by_key(|c| c.timeline_start.get());

        for pair in visuals.windows(2) {
            let prev = pair[0];
            let next = pair[1];
            let prev_end = prev
                .timeline_start
                .get()
                .saturating_add(prev.duration.get());
            let next_start = next.timeline_start.get();
            if prev_end != next_start {
                continue;
            }
            if let Some(ref allow_set) = filter
                && !allow_set.contains(prev.id.as_str())
                && !allow_set.contains(next.id.as_str())
            {
                continue;
            }
            if protected.contains(prev.id.as_str())
                || protected.contains(next.id.as_str())
                || touches_fixed_range(prev, &fixed_ranges)
                || touches_fixed_range(next, &fixed_ranges)
            {
                skipped_protected.push(format!("{}:{}", prev.id, next.id));
                continue;
            }

            let Some(nearest_beat) = args
                .beats
                .iter()
                .map(|b| b.frame_index)
                .min_by_key(|&bf| bf.abs_diff(prev_end))
            else {
                continue;
            };
            let abs_diff = nearest_beat.abs_diff(prev_end);
            if abs_diff == 0 || abs_diff > max_shift {
                continue;
            }

            let shift =
                i64::try_from(nearest_beat).unwrap_or(0) - i64::try_from(prev_end).unwrap_or(0);
            let prev_new_dur = i64::try_from(prev.duration.get()).unwrap_or(0) + shift;
            let next_new_dur = i64::try_from(next.duration.get()).unwrap_or(0) - shift;
            let min_i64 = i64::try_from(min_frames).unwrap_or(1);
            if prev_new_dur < min_i64 || next_new_dur < min_i64 {
                continue;
            }

            let prev_ref =
                ClipRef::Id(ClipId::new(prev.id.as_str().to_owned()).map_err(|e| e.to_string())?);
            let next_ref =
                ClipRef::Id(ClipId::new(next.id.as_str().to_owned()).map_err(|e| e.to_string())?);

            if shift < 0 {
                // 左シフト: 左クリップ末尾を先に縮めてから右クリップを左へ伸ばす
                commands.push(EditCommand::TrimRight {
                    clip_id: prev_ref,
                    delta_frames: -shift,
                });
                commands.push(EditCommand::TrimLeft {
                    clip_id: next_ref,
                    delta_frames: shift,
                });
            } else {
                // 右シフト: 右クリップ先頭を先に縮めてから左クリップを右へ伸ばす
                commands.push(EditCommand::TrimLeft {
                    clip_id: next_ref,
                    delta_frames: shift,
                });
                commands.push(EditCommand::TrimRight {
                    clip_id: prev_ref,
                    delta_frames: -shift,
                });
            }

            adjustments.push(CutAdjustment {
                prev_clip_id: prev.id.as_str().to_owned(),
                next_clip_id: next.id.as_str().to_owned(),
                original_cut_frame: prev_end,
                aligned_cut_frame: nearest_beat,
                shift_frames: shift,
            });
        }
    }

    Ok(CutAlignmentResult {
        adjustments,
        skipped_protected,
        command: EditCommand::Batch { commands },
    })
}

/// 発話区間のみ滑らかなフェードを伴って BGM 音量を減衰するキーフレームコマンドを生成する。
///
/// # Errors
///
/// BGM クリップ未存在・非音声クリップ・負の減衰量時にエラーを返す。
// 発話区間のクランプ・統合・フェード付き GainDb キーフレーム生成を1関数で完結させるため許容
#[allow(clippy::too_many_lines)]
pub fn build_audio_ducking_command(
    doc: &ProjectDocument,
    args: &ApplyAudioDuckingArgs,
) -> Result<DuckingResult, String> {
    if !args.duck_attenuation_db.is_finite() || args.duck_attenuation_db < 0.0 {
        return Err("duck_attenuation_db must be finite and >= 0".to_owned());
    }
    let clip = doc
        .layers
        .iter()
        .flat_map(|l| l.clips.iter())
        .find(|c| c.id.as_str() == args.bgm_clip_id)
        .ok_or_else(|| format!("BGM clip not found: {}", args.bgm_clip_id))?;

    let existing_gain = match &clip.kind {
        ClipKind::Audio { audio, .. }
        | ClipKind::Video {
            audio: Some(audio), ..
        } => match audio.gain_db {
            AnimatedParameter::Constant { value } if value.is_finite() => value,
            _ => 0.0,
        },
        _ => {
            return Err(format!(
                "clip `{}` has no audio track for ducking",
                args.bgm_clip_id
            ));
        }
    };

    let base_gain = args.base_gain_db.unwrap_or(existing_gain);
    let ducked_gain = (base_gain - args.duck_attenuation_db).max(-60.0);
    let clip_start = clip.timeline_start.get();
    let clip_end = clip_start.saturating_add(clip.duration.get());
    let clip_last_local = clip.duration.get().saturating_sub(1);
    let merge_gap = args.fade_in_frames.saturating_add(args.fade_out_frames);

    // クリップ範囲内へクランプし、フェード長より近い発話区間を統合する
    let mut clipped: Vec<(u64, u64)> = args
        .speech_intervals
        .iter()
        .filter_map(|iv| {
            let s = iv.start_frame.max(clip_start);
            let e = iv.end_frame.min(clip_end);
            (s < e).then_some((s - clip_start, e - clip_start))
        })
        .collect();
    clipped.sort_unstable();

    let mut merged: Vec<(u64, u64)> = Vec::new();
    for (s, e) in clipped {
        if let Some(last) = merged.last_mut()
            && s <= last.1.saturating_add(merge_gap)
        {
            last.1 = last.1.max(e);
        } else {
            merged.push((s, e));
        }
    }

    let mut keyframes = Vec::new();
    if merged.is_empty() {
        keyframes.push(Keyframe::new(0, base_gain));
    } else {
        for &(s, e) in &merged {
            let pre = s.saturating_sub(args.fade_in_frames);
            let post = e.saturating_add(args.fade_out_frames).min(clip_last_local);
            let pre_i = i64::try_from(pre).unwrap_or(0);
            let s_i = i64::try_from(s).unwrap_or(0);
            let e_i = i64::try_from(e).unwrap_or(0);
            let post_i = i64::try_from(post).unwrap_or(0);

            if keyframes.is_empty() && pre > 0 {
                keyframes.push(Keyframe::new(0, base_gain));
            }
            if pre_i < s_i {
                keyframes.push(Keyframe::with_easing(
                    pre_i,
                    base_gain,
                    EasingCurve::EaseInOut,
                ));
            }
            keyframes.push(Keyframe::new(s_i, ducked_gain));
            if e_i > s_i {
                keyframes.push(Keyframe::with_easing(
                    e_i,
                    ducked_gain,
                    EasingCurve::EaseInOut,
                ));
            }
            if post_i > e_i {
                keyframes.push(Keyframe::new(post_i, base_gain));
            }
        }
        let last_i = i64::try_from(clip_last_local).unwrap_or(0);
        if keyframes.last().is_some_and(|kf| kf.frame < last_i) {
            keyframes.push(Keyframe::new(last_i, base_gain));
        }
    }

    let keyframe_count = keyframes.len();
    let clip_id = ClipId::new(clip.id.as_str().to_owned()).map_err(|e| e.to_string())?;
    let command = EditCommand::SetParameter {
        target: ParameterTarget::Clip {
            clip_id: ClipRef::Id(clip_id),
        },
        path: ParameterPath::GainDb,
        value: ParameterValue::Animated {
            param: AnimatedParameter::Keyframes {
                keyframes,
                extrapolation: ExtrapolationMode::Clamp,
            },
        },
    };

    Ok(DuckingResult {
        bgm_clip_id: args.bgm_clip_id.clone(),
        merged_interval_count: merged.len(),
        keyframe_count,
        base_gain_db: base_gain,
        ducked_gain_db: ducked_gain,
        peak_warning: base_gain > 0.0,
        command,
    })
}

/// `analyze_audio_beats` ツールを実行する。
///
/// # Errors
///
/// 引数不正・アクセス違反・デコード失敗時にエラーを返す。
pub fn execute_analyze_audio_beats(
    args: &Value,
    ctx: &mut ToolExecutionContext<'_>,
) -> Result<Value, String> {
    let parsed: AnalyzeAudioBeatsArgs = serde_json::from_value(args.clone())
        .map_err(|e| format!("invalid analyze_audio_beats arguments: {e}"))?;
    let report = analyze_audio_beats_from_doc(
        ctx.sandbox.draft_document(),
        Some(ctx.folder_scope),
        &parsed,
    )?;
    serde_json::to_value(report).map_err(|e| e.to_string())
}

/// `align_cuts_to_beats` ツールを実行する。
///
/// # Errors
///
/// 引数不正・リビジョン不一致・冪等衝突・適用失敗時にエラーを返す。
pub fn execute_align_cuts_to_beats(
    args: &Value,
    ctx: &mut ToolExecutionContext<'_>,
) -> Result<Value, String> {
    let parsed: AlignCutsToBeatsArgs = serde_json::from_value(args.clone())
        .map_err(|e| format!("invalid align_cuts_to_beats arguments: {e}"))?;
    ctx.sandbox
        .check_expected_revision(parsed.expected_draft_revision)?;
    let fp = serde_json::to_string(args).map_err(|e| e.to_string())?;
    if let Some(replayed) = ctx
        .sandbox
        .check_or_replay_operation(parsed.operation_id.as_deref(), &fp)?
    {
        return Ok(replayed);
    }

    let plan =
        plan_cut_alignment_to_beats(ctx.sandbox.draft_document(), ctx.confirmed_brief, &parsed)?;
    if let EditCommand::Batch { ref commands } = plan.command
        && !commands.is_empty()
    {
        ctx.sandbox.apply_command_atomic(plan.command)?;
    }

    let out = json!({
        "applied_to_draft": true,
        "draft_revision": ctx.sandbox.draft_revision(),
        "adjustments": plan.adjustments,
        "skipped_protected": plan.skipped_protected,
    });
    ctx.sandbox
        .record_operation(parsed.operation_id.as_deref(), fp, out.clone());
    Ok(out)
}

/// `apply_audio_ducking` ツールを実行する。
///
/// # Errors
///
/// 引数不正・リビジョン不一致・冪等衝突・適用失敗時にエラーを返す。
pub fn execute_apply_audio_ducking(
    args: &Value,
    ctx: &mut ToolExecutionContext<'_>,
) -> Result<Value, String> {
    let parsed: ApplyAudioDuckingArgs = serde_json::from_value(args.clone())
        .map_err(|e| format!("invalid apply_audio_ducking arguments: {e}"))?;
    ctx.sandbox
        .check_expected_revision(parsed.expected_draft_revision)?;
    let fp = serde_json::to_string(args).map_err(|e| e.to_string())?;
    if let Some(replayed) = ctx
        .sandbox
        .check_or_replay_operation(parsed.operation_id.as_deref(), &fp)?
    {
        return Ok(replayed);
    }

    let res = build_audio_ducking_command(ctx.sandbox.draft_document(), &parsed)?;
    ctx.sandbox.apply_command_atomic(res.command)?;

    let out = json!({
        "applied_to_draft": true,
        "draft_revision": ctx.sandbox.draft_revision(),
        "bgm_clip_id": res.bgm_clip_id,
        "merged_interval_count": res.merged_interval_count,
        "keyframe_count": res.keyframe_count,
        "base_gain_db": res.base_gain_db,
        "ducked_gain_db": res.ducked_gain_db,
        "peak_warning": res.peak_warning,
    });
    ctx.sandbox
        .record_operation(parsed.operation_id.as_deref(), fp, out.clone());
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_periodic_synthetic_beat_pulses_at_120_bpm() {
        let sr = 48_000_u32;
        let duration_secs = 4_usize;
        let mut samples = vec![0.0_f32; sr as usize * duration_secs];
        // 0.5 秒おき (120 BPM) に 20ms の強いパルスを配置
        for beat_idx in 0..8_usize {
            let start = beat_idx * (sr as usize / 2);
            let len = sr as usize / 50;
            for s in samples.iter_mut().skip(start).take(len) {
                *s = 0.8;
            }
        }
        let pcm = DecodedAudioPcm {
            sample_rate: sr,
            channels: 1,
            interleaved: samples,
        };
        let report = analyze_audio_beats_from_pcm("a_click", &pcm, 30, 1, 0.25);
        assert!(report.beats.len() >= 7);
        let bpm = report.bpm.unwrap_or(0.0);
        assert!((bpm - 120.0).abs() < 6.0, "expected ~120 BPM, got {bpm}");
        assert!(report.confidence > 0.7);
    }

    #[test]
    fn silence_returns_zero_confidence_and_no_beats() {
        let pcm = DecodedAudioPcm {
            sample_rate: 48_000,
            channels: 2,
            interleaved: vec![0.0_f32; 48_000 * 2 * 2],
        };
        let report = analyze_audio_beats_from_pcm("a_silent", &pcm, 30, 1, 0.25);
        assert_eq!(report.beats.len(), 0);
        assert_eq!(report.confidence, 0.0);
        assert!(report.bpm.is_none());
    }
}
