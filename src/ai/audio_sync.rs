//! 019 Q7: 音声ビート・音量解析、許容範囲内カット吸着、会話区間 BGM 自動ダッキング機能モジュール。
//!
//! 固定尺・保護クリップ・`CreativeBrief` の固定区間を一切動かさず、
//! 許容ずれ幅内のみ隣接カット境界を調整し、発話区間のみ滑らかなフェード付きで音量を減衰させます。

use std::collections::{HashMap, HashSet};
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
use crate::timeline::serialization::resolve_existing_asset_path;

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
    /// ビート解析の信頼度（指定時、`min_confidence` 未満なら 0 件調整で戻る）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub beat_confidence: Option<f64>,
    /// 吸着を許可する最小信頼度しきい値（省略時は制限なし）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_confidence: Option<f64>,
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
// 10msホップのストリーミングRMS/ピーク集計・適応オンセット検出・BPM中央値算出を1パス完結させるため許容
#[allow(clippy::too_many_lines, clippy::cast_precision_loss)]
pub fn analyze_audio_beats_from_pcm(
    asset_id: impl Into<String>,
    pcm: &DecodedAudioPcm,
    fps_num: u32,
    fps_den: u32,
    min_beat_interval_seconds: f64,
) -> AudioBeatReport {
    let asset_id = asset_id.into();
    if pcm.sample_rate == 0 || pcm.channels == 0 {
        return AudioBeatReport {
            asset_id,
            duration_seconds: 0.0,
            sample_rate: pcm.sample_rate,
            bpm: None,
            confidence: 0.0,
            peak_db: -120.0,
            rms_db: -120.0,
            beats: Vec::new(),
        };
    }
    let channels = usize::from(pcm.channels);
    let sample_rate = pcm.sample_rate;
    let total_samples_raw = pcm.interleaved.len() / channels;
    // 極端な長尺音声での過度な負荷を防ぐ（最大 10 分）
    let max_frames = (sample_rate as usize).saturating_mul(600);
    let total_samples = total_samples_raw.min(max_frames);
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

    // 10ms ホップ単位でストリーミング集計（全サンプル Vec<f64> コピーと逆相相殺を回避）
    let hop = (sample_rate as usize / 100).max(1);
    let hop_count = total_samples.div_ceil(hop);
    let mut energy = Vec::with_capacity(hop_count);
    let mut peak = 0.0_f64;
    let mut total_sq_sum = 0.0_f64;
    let mut total_channel_samples = 0_usize;

    let mut frame_idx = 0_usize;
    while frame_idx < total_samples {
        let hop_end = (frame_idx + hop).min(total_samples);
        let mut hop_sq_sum = 0.0_f64;
        let mut hop_count_samples = 0_usize;
        for i in frame_idx..hop_end {
            let base = i * channels;
            for ch in 0..channels {
                let raw = f64::from(pcm.interleaved[base + ch]);
                let s = if raw.is_finite() { raw } else { 0.0 };
                peak = peak.max(s.abs());
                let sq = s * s;
                hop_sq_sum += sq;
                total_sq_sum += sq;
                hop_count_samples += 1;
                total_channel_samples += 1;
            }
        }
        let e = if hop_count_samples > 0 {
            (hop_sq_sum / hop_count_samples as f64).sqrt()
        } else {
            0.0
        };
        energy.push(e);
        frame_idx = hop_end;
    }

    let peak_db = amplitude_to_db(peak);
    let rms_db = if total_channel_samples > 0 {
        amplitude_to_db((total_sq_sum / total_channel_samples as f64).sqrt())
    } else {
        -120.0
    };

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

    let safe_min_interval = if min_beat_interval_seconds.is_finite() {
        min_beat_interval_seconds.clamp(0.1, 2.0)
    } else {
        default_min_beat_interval()
    };
    let min_gap_hops = ((safe_min_interval * f64::from(sample_rate)) / hop as f64)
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
        let prev2 = if i > 1 { energy[i - 2] } else { prev };
        let next = if i + 1 < energy.len() {
            energy[i + 1]
        } else {
            0.0
        };
        let rising = (cur - prev.min(prev2)) > std_e * 0.1;
        let is_peak = cur >= threshold && cur >= prev && cur >= next && rising;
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
            let bpm_opt = (40.0..=240.0).contains(&raw_bpm).then_some(raw_bpm);
            let mean_i = intervals.iter().sum::<f64>() / intervals.len() as f64;
            let var_i = intervals
                .iter()
                .map(|d| (d - mean_i) * (d - mean_i))
                .sum::<f64>()
                / intervals.len() as f64;
            let cv = var_i.sqrt() / mean_i.max(1e-6);
            let mut conf = (1.0 - cv).clamp(0.2, 1.0);
            // 拍数が 3 未満または BPM 推定不可時は過信を防ぐ
            if beats.len() < 3 || bpm_opt.is_none() {
                conf = conf.min(0.35);
            }
            (bpm_opt, conf)
        }
    } else {
        (None, if beats.is_empty() { 0.0 } else { 0.25 })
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
    analyze_audio_beats_from_doc_in_project(doc, scope, None, args)
}

/// プロジェクトルートを考慮して相対パスも解決しながらビート解析を実行する。
///
/// # Errors
///
/// アセット未存在、許可フォルダ外、デコード失敗時にエラーを返す。
pub fn analyze_audio_beats_from_doc_in_project(
    doc: &ProjectDocument,
    scope: Option<&AllowedFolderScope>,
    project_dir: Option<&Path>,
    args: &AnalyzeAudioBeatsArgs,
) -> Result<AudioBeatReport, String> {
    let asset = doc
        .assets
        .iter()
        .find(|a| a.id.as_str() == args.asset_id)
        .ok_or_else(|| format!("audio asset not found: {}", args.asset_id))?;
    let resolved = resolve_existing_asset_path(&asset.path, project_dir).ok_or_else(|| {
        format!(
            "audio asset file not found: {}",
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
            .map_err(|e| format!("audio access denied: {e}"))?
    } else if resolved.is_file() {
        resolved
    } else {
        return Err(format!("audio file not found: {}", resolved.display()));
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
                    && total > 0
                {
                    out.push((total.saturating_sub(len), total));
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

struct ClipTrack<'a> {
    clip: &'a Clip,
    layer_id: &'a str,
    layer_locked: bool,
    start: u64,
    dur: u64,
    video_source_in_sec: Option<f64>,
    video_source_dur_sec: Option<f64>,
    video_rate: f64,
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

    // 低確度拍検出時は無理に境界を動かさずフォールバック
    if let (Some(conf), Some(min_conf)) = (args.beat_confidence, args.min_confidence)
        && (!conf.is_finite() || conf < min_conf)
    {
        return Ok(CutAlignmentResult {
            adjustments,
            skipped_protected,
            command: EditCommand::Batch { commands },
        });
    }

    // クリップごとの更新後状態（累積 start/dur・Video の累積 source_in/元尺/速度）を追跡
    let fps_f = doc.fps.as_f64().max(1.0);
    let mut tracks: HashMap<&str, ClipTrack<'_>> = HashMap::new();
    let mut all_layer_clips: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut unlocked_visual_by_layer: Vec<(&str, Vec<&str>)> = Vec::new();
    let mut handled_pairs: HashSet<(&str, &str)> = HashSet::new();

    for layer in &doc.layers {
        let mut layer_all = Vec::with_capacity(layer.clips.len());
        let mut layer_visual = Vec::new();
        for clip in &layer.clips {
            let (v_in, v_dur, v_rate) = if let ClipKind::Video {
                asset_id: vid_asset_id,
                source_in,
                playback_rate,
                ..
            } = &clip.kind
            {
                let asset_dur = doc
                    .assets
                    .iter()
                    .find(|a| a.id == *vid_asset_id)
                    .and_then(|a| match a.kind {
                        crate::timeline::document::AssetKind::Video {
                            source_duration, ..
                        } => Some(source_duration.as_seconds_f64()),
                        _ => None,
                    });
                (
                    Some(source_in.as_seconds_f64()),
                    asset_dur,
                    playback_rate.as_f64().max(0.001),
                )
            } else {
                (None, None, 1.0)
            };
            tracks.insert(
                clip.id.as_str(),
                ClipTrack {
                    clip,
                    layer_id: layer.id.as_str(),
                    layer_locked: layer.locked,
                    start: clip.timeline_start.get(),
                    dur: clip.duration.get(),
                    video_source_in_sec: v_in,
                    video_source_dur_sec: v_dur,
                    video_rate: v_rate,
                },
            );
            layer_all.push(clip.id.as_str());
            if matches!(clip.kind, ClipKind::Image { .. } | ClipKind::Video { .. }) {
                layer_visual.push(clip.id.as_str());
            }
        }
        all_layer_clips.insert(layer.id.as_str(), layer_all);
        if !layer.locked && !layer_visual.is_empty() {
            layer_visual.sort_by_key(|cid| tracks.get(cid).map_or(0, |t| t.start));
            unlocked_visual_by_layer.push((layer.id.as_str(), layer_visual));
        }
    }

    let check_video_bounds = |tr: &ClipTrack<'_>, shift: i64, is_right_clip: bool| -> bool {
        let Some(src_in) = tr.video_source_in_sec else {
            return true;
        };
        if is_right_clip && shift < 0 {
            // フレーム数→秒の換算（通常動画長範囲内）
            #[allow(clippy::cast_precision_loss)]
            let back_sec = (shift.unsigned_abs() as f64 / fps_f) * tr.video_rate;
            if src_in + 1e-6 < back_sec {
                return false;
            }
        }
        if !is_right_clip
            && shift > 0
            && let Some(src_dur) = tr.video_source_dur_sec
        {
            let new_dur = i64::try_from(tr.dur).unwrap_or(0) + shift;
            // フレーム数→秒の換算（通常動画長範囲内）
            #[allow(clippy::cast_precision_loss)]
            let new_sec = new_dur.max(0) as f64 / fps_f;
            if src_in + new_sec * tr.video_rate > src_dur + 1e-6 {
                return false;
            }
        }
        true
    };

    let has_layer_collision = |tracks_map: &HashMap<&str, ClipTrack<'_>>,
                               layer_id: &str,
                               self_id: &str,
                               cand_start: u64,
                               cand_end: u64|
     -> bool {
        all_layer_clips.get(layer_id).is_some_and(|cids| {
            cids.iter().any(|&cid| {
                cid != self_id
                    && tracks_map.get(cid).is_some_and(|other| {
                        let oe = other.start.saturating_add(other.dur);
                        cand_start < oe && other.start < cand_end
                    })
            })
        })
    };

    let mut apply_pair = |tracks: &mut HashMap<&str, ClipTrack<'_>>,
                          prev_id: &str,
                          next_id: &str,
                          cut_anchor: u64,
                          nearest_beat: u64,
                          is_cross_layer: bool,
                          prev_companions: &[&str],
                          next_companions: &[&str]|
     -> Result<bool, String> {
        let Some(p_tr) = tracks.get(prev_id) else {
            return Ok(false);
        };
        let Some(n_tr) = tracks.get(next_id) else {
            return Ok(false);
        };
        let prev_start = p_tr.start;
        let prev_dur = p_tr.dur;
        let prev_layer = p_tr.layer_id;
        let next_start = n_tr.start;
        let next_dur = n_tr.dur;
        let next_layer = n_tr.layer_id;

        if p_tr.layer_locked
            || n_tr.layer_locked
            || protected.contains(prev_id)
            || protected.contains(next_id)
            || touches_fixed_range(p_tr.clip, &fixed_ranges)
            || touches_fixed_range(n_tr.clip, &fixed_ranges)
        {
            skipped_protected.push(format!("{prev_id}:{next_id}"));
            return Ok(false);
        }

        let shift =
            i64::try_from(nearest_beat).unwrap_or(0) - i64::try_from(cut_anchor).unwrap_or(0);
        let prev_new_dur = i64::try_from(prev_dur).unwrap_or(0) + shift;
        let next_new_dur = i64::try_from(next_dur).unwrap_or(0) - shift;
        let min_i64 = i64::try_from(min_frames).unwrap_or(1);
        if prev_new_dur < min_i64 || next_new_dur < min_i64 {
            return Ok(false);
        }
        if !check_video_bounds(p_tr, shift, false) || !check_video_bounds(n_tr, shift, true) {
            skipped_protected.push(format!("{prev_id}:{next_id}"));
            return Ok(false);
        }
        if is_cross_layer {
            let new_prev_end = u64::try_from(
                i64::try_from(prev_start.saturating_add(prev_dur)).unwrap_or(0) + shift,
            )
            .unwrap_or(prev_start.saturating_add(prev_dur));
            let new_next_start =
                u64::try_from(i64::try_from(next_start).unwrap_or(0) + shift).unwrap_or(next_start);
            if (shift > 0
                && has_layer_collision(tracks, prev_layer, prev_id, prev_start, new_prev_end))
                || (shift < 0
                    && has_layer_collision(
                        tracks,
                        next_layer,
                        next_id,
                        new_next_start,
                        next_start.saturating_add(next_dur),
                    ))
            {
                return Ok(false);
            }
        }

        // 同時刻の随伴クリップ群（非対称 Backdrop / l_sp_extra_* を含む）を原子検証し、1 件でも制約があれば境界全体をスキップ
        let mut right_trim_ids = vec![prev_id.to_owned()];
        let mut left_trim_ids = vec![next_id.to_owned()];
        for &cp in prev_companions {
            let Some(cp_tr) = tracks.get(cp) else {
                continue;
            };
            let cp_new_dur = i64::try_from(cp_tr.dur).unwrap_or(0) + shift;
            let cp_end = u64::try_from(
                i64::try_from(cp_tr.start.saturating_add(cp_tr.dur)).unwrap_or(0) + shift,
            )
            .unwrap_or(cp_tr.start.saturating_add(cp_tr.dur));
            let cp_ok = !cp_tr.layer_locked
                && !protected.contains(cp)
                && !touches_fixed_range(cp_tr.clip, &fixed_ranges)
                && cp_new_dur >= min_i64
                && check_video_bounds(cp_tr, shift, false)
                && (shift <= 0
                    || !has_layer_collision(tracks, cp_tr.layer_id, cp, cp_tr.start, cp_end));
            if !cp_ok {
                skipped_protected.push(format!("{prev_id}:{next_id}"));
                return Ok(false);
            }
            right_trim_ids.push(cp.to_owned());
        }
        for &cn in next_companions {
            let Some(cn_tr) = tracks.get(cn) else {
                continue;
            };
            let cn_new_dur = i64::try_from(cn_tr.dur).unwrap_or(0) - shift;
            let cn_start = u64::try_from(i64::try_from(cn_tr.start).unwrap_or(0) + shift)
                .unwrap_or(cn_tr.start);
            let cn_ok = !cn_tr.layer_locked
                && !protected.contains(cn)
                && !touches_fixed_range(cn_tr.clip, &fixed_ranges)
                && cn_new_dur >= min_i64
                && check_video_bounds(cn_tr, shift, true)
                && (shift >= 0
                    || !has_layer_collision(
                        tracks,
                        cn_tr.layer_id,
                        cn,
                        cn_start,
                        cn_tr.start.saturating_add(cn_tr.dur),
                    ));
            if !cn_ok {
                skipped_protected.push(format!("{prev_id}:{next_id}"));
                return Ok(false);
            }
            left_trim_ids.push(cn.to_owned());
        }

        let push_right = |cmds: &mut Vec<EditCommand>, id: &str| -> Result<(), String> {
            let cid = ClipRef::Id(ClipId::new(id.to_owned()).map_err(|e| e.to_string())?);
            cmds.push(EditCommand::TrimRight {
                clip_id: cid,
                delta_frames: -shift,
            });
            Ok(())
        };
        let push_left = |cmds: &mut Vec<EditCommand>, id: &str| -> Result<(), String> {
            let cid = ClipRef::Id(ClipId::new(id.to_owned()).map_err(|e| e.to_string())?);
            cmds.push(EditCommand::TrimLeft {
                clip_id: cid,
                delta_frames: shift,
            });
            Ok(())
        };
        if shift < 0 {
            for pid in &right_trim_ids {
                push_right(&mut commands, pid)?;
            }
            for nid in &left_trim_ids {
                push_left(&mut commands, nid)?;
            }
        } else {
            for nid in &left_trim_ids {
                push_left(&mut commands, nid)?;
            }
            for pid in &right_trim_ids {
                push_right(&mut commands, pid)?;
            }
        }
        for pid in &right_trim_ids {
            if let Some(tr) = tracks.get_mut(pid.as_str())
                && let Ok(d) = u64::try_from(i64::try_from(tr.dur).unwrap_or(0) + shift)
            {
                tr.dur = d;
            }
        }
        for nid in &left_trim_ids {
            if let Some(tr) = tracks.get_mut(nid.as_str())
                && let Ok(d) = u64::try_from(i64::try_from(tr.dur).unwrap_or(0) - shift)
                && let Ok(ns) = u64::try_from(i64::try_from(tr.start).unwrap_or(0) + shift)
            {
                tr.start = ns;
                tr.dur = d;
                if let Some(ref mut si) = tr.video_source_in_sec {
                    // フレーム数→秒の換算（通常動画長範囲内）
                    #[allow(clippy::cast_precision_loss)]
                    let delta_sec = (shift as f64 / fps_f) * tr.video_rate;
                    *si = (*si + delta_sec).max(0.0);
                }
            }
        }

        adjustments.push(CutAdjustment {
            prev_clip_id: prev_id.to_owned(),
            next_clip_id: next_id.to_owned(),
            original_cut_frame: cut_anchor,
            aligned_cut_frame: nearest_beat,
            shift_frames: shift,
        });
        Ok(true)
    };

    // Pass 1: 同一レイヤー単位の隣接カット検出（別レイヤーのオーバーレイで分断されない）
    for &(_layer_id, ref layer_visual) in &unlocked_visual_by_layer {
        for pair in layer_visual.windows(2) {
            let prev_id = pair[0];
            let next_id = pair[1];
            let Some(p_tr) = tracks.get(prev_id) else {
                continue;
            };
            let Some(n_tr) = tracks.get(next_id) else {
                continue;
            };
            let prev_end = p_tr.start.saturating_add(p_tr.dur);
            if prev_end != n_tr.start {
                continue;
            }
            if let Some(ref allow_set) = filter
                && (!allow_set.contains(prev_id) || !allow_set.contains(next_id))
            {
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
            if apply_pair(
                &mut tracks,
                prev_id,
                next_id,
                prev_end,
                nearest_beat,
                false,
                &[],
                &[],
            )? {
                handled_pairs.insert((prev_id, next_id));
            }
        }
    }

    // Pass 2: 明示的な交互 A/B レイヤーのクロスフェード境界（ID・layer.name 両対応、既定 0.8s 重なり対応）
    let max_crossfade_frames = seconds_to_frames_rational(2.0, fps_num, fps_den).unwrap_or(60);
    let known_ab_id_pairs: &[(&str, &str)] =
        &[("l_sp_main_a", "l_sp_main_b"), ("l_photo_a", "l_photo_b")];
    let known_ab_name_pairs: &[(&str, &str)] = &[
        ("photos a", "photos b"),
        ("photo a", "photo b"),
        ("story main a", "story main b"),
    ];
    let mut ab_layer_pairs: Vec<(&str, &str)> = Vec::new();
    for &(la, lb) in known_ab_id_pairs {
        if unlocked_visual_by_layer.iter().any(|(id, _)| *id == la)
            && unlocked_visual_by_layer.iter().any(|(id, _)| *id == lb)
            && !ab_layer_pairs.contains(&(la, lb))
        {
            ab_layer_pairs.push((la, lb));
        }
    }
    for &(na, nb) in known_ab_name_pairs {
        let first_opt = doc
            .layers
            .iter()
            .find(|l| !l.locked && l.name.trim().eq_ignore_ascii_case(na))
            .map(|l| l.id.as_str());
        let second_opt = doc
            .layers
            .iter()
            .find(|l| !l.locked && l.name.trim().eq_ignore_ascii_case(nb))
            .map(|l| l.id.as_str());
        if let (Some(la), Some(lb)) = (first_opt, second_opt)
            && la != lb
            && unlocked_visual_by_layer.iter().any(|(id, _)| *id == la)
            && unlocked_visual_by_layer.iter().any(|(id, _)| *id == lb)
            && !ab_layer_pairs.contains(&(la, lb))
        {
            ab_layer_pairs.push((la, lb));
        }
    }
    for (la, lb) in ab_layer_pairs {
        let mut seq: Vec<&str> = unlocked_visual_by_layer
            .iter()
            .filter(|(id, _)| *id == la || *id == lb)
            .flat_map(|(_, ids)| ids.iter().copied())
            .collect();
        seq.sort_by_key(|cid| tracks.get(cid).map_or(0, |t| t.start));
        for pair in seq.windows(2) {
            let prev_id = pair[0];
            let next_id = pair[1];
            if handled_pairs.contains(&(prev_id, next_id)) {
                continue;
            }
            let (Some(p_tr), Some(n_tr)) = (tracks.get(prev_id), tracks.get(next_id)) else {
                continue;
            };
            if p_tr.layer_id == n_tr.layer_id || p_tr.start >= n_tr.start {
                continue;
            }
            let prev_end = p_tr.start.saturating_add(p_tr.dur);
            if prev_end < n_tr.start {
                continue;
            }
            let overlap = prev_end - n_tr.start;
            let max_overlap = max_crossfade_frames.min(p_tr.dur.min(n_tr.dur) / 2);
            if overlap > max_overlap {
                continue;
            }
            let cut_anchor = n_tr.start;
            if let Some(ref allow_set) = filter
                && (!allow_set.contains(prev_id) || !allow_set.contains(next_id))
            {
                continue;
            }
            let Some(nearest_beat) = args
                .beats
                .iter()
                .map(|b| b.frame_index)
                .min_by_key(|&bf| bf.abs_diff(cut_anchor))
            else {
                continue;
            };
            let abs_diff = nearest_beat.abs_diff(cut_anchor);
            if abs_diff == 0 || abs_diff > max_shift {
                continue;
            }
            // prev / next それぞれと同時刻の他視覚レイヤー随伴クリップ群をロックレイヤー込みで独立収集
            let ps = p_tr.start;
            let pd = p_tr.dur;
            let ns = n_tr.start;
            let nd = n_tr.dur;
            let mut prev_companions: Vec<&str> = Vec::new();
            let mut next_companions: Vec<&str> = Vec::new();
            for other_layer in &doc.layers {
                let other_lid = other_layer.id.as_str();
                if other_lid == la || other_lid == lb {
                    continue;
                }
                for clip in &other_layer.clips {
                    if !matches!(clip.kind, ClipKind::Image { .. } | ClipKind::Video { .. }) {
                        continue;
                    }
                    let cid = clip.id.as_str();
                    if let Some(tr) = tracks.get(cid) {
                        if tr.start == ps && tr.dur == pd {
                            prev_companions.push(cid);
                        }
                        if tr.start == ns && tr.dur == nd {
                            next_companions.push(cid);
                        }
                    }
                }
            }
            if apply_pair(
                &mut tracks,
                prev_id,
                next_id,
                cut_anchor,
                nearest_beat,
                true,
                &prev_companions,
                &next_companions,
            )? {
                handled_pairs.insert((prev_id, next_id));
            }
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
    if !base_gain.is_finite() {
        return Err("base_gain_db must be finite".to_owned());
    }
    // 低音量 BGM（例: -70dB / -100dB）で減衰後に逆ブーストしないよう先に下限クランプしてから base_gain 上限を保証
    let ducked_gain = (base_gain - args.duck_attenuation_db)
        .max(-96.0)
        .min(base_gain);
    let clip_start = clip.timeline_start.get();
    let clip_end = clip_start.saturating_add(clip.duration.get());
    let clip_last_local = clip.duration.get().saturating_sub(1);
    let eff_start = clip.effect_offset_frames;
    let eff_last = clip.effect_bounds().1;
    let merge_gap = args.fade_in_frames.saturating_add(args.fade_out_frames);

    // クリップ範囲内へクランプし、フェード長より近い発話区間を統合する
    let mut clipped: Vec<(u64, u64)> = args
        .speech_intervals
        .iter()
        .filter_map(|iv| {
            let s = iv.start_frame.max(clip_start);
            let e = iv.end_frame.min(clip_end);
            (s < e).then_some((s - clip_start, (e - clip_start).min(clip_last_local)))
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

    let to_eff_i64 = |local: u64| -> i64 {
        let local_i = i64::try_from(local).unwrap_or(0);
        eff_start.saturating_add(local_i).min(eff_last)
    };
    let eff_start_i = to_eff_i64(0);
    let eff_last_i = eff_last;

    let mut keyframes = Vec::new();
    if merged.is_empty() {
        keyframes.push(Keyframe::new(eff_start_i, base_gain));
    } else {
        for &(s, e) in &merged {
            let pre = s.saturating_sub(args.fade_in_frames);
            let post = e.saturating_add(args.fade_out_frames).min(clip_last_local);
            let pre_i = to_eff_i64(pre);
            let s_i = to_eff_i64(s);
            let e_i = to_eff_i64(e);
            let post_i = to_eff_i64(post);

            if keyframes.is_empty() && pre > 0 {
                keyframes.push(Keyframe::new(eff_start_i, base_gain));
            }
            if pre_i < s_i {
                keyframes.push(Keyframe::with_easing(
                    pre_i,
                    base_gain,
                    EasingCurve::EaseInOut,
                ));
            } else if s > 0 {
                // fade_in == 0 のとき直前フレームに base_gain ホールドを置いて全体減衰を防ぐ
                let hold_i = to_eff_i64(s - 1);
                if keyframes
                    .last()
                    .is_none_or(|kf: &Keyframe| kf.frame < hold_i)
                {
                    keyframes.push(Keyframe::new(hold_i, base_gain));
                }
            }
            keyframes.push(Keyframe::new(s_i, ducked_gain));
            if post_i > e_i {
                if e_i > s_i {
                    keyframes.push(Keyframe::with_easing(
                        e_i,
                        ducked_gain,
                        EasingCurve::EaseInOut,
                    ));
                }
                keyframes.push(Keyframe::new(post_i, base_gain));
            } else if e < clip_last_local {
                // fade_out == 0 のとき発話終端（半開区間 [s, e)）で減衰維持→e で即復帰
                if e > s {
                    let hold_duck = to_eff_i64(e.saturating_sub(1));
                    if hold_duck > s_i
                        && keyframes
                            .last()
                            .is_none_or(|kf: &Keyframe| kf.frame < hold_duck)
                    {
                        keyframes.push(Keyframe::new(hold_duck, ducked_gain));
                    }
                    if e_i > hold_duck {
                        keyframes.push(Keyframe::new(e_i, base_gain));
                    }
                } else {
                    let resume_i = to_eff_i64((e + 1).min(clip_last_local));
                    if resume_i > e_i {
                        keyframes.push(Keyframe::new(resume_i, base_gain));
                    }
                }
            } else if e_i > s_i {
                keyframes.push(Keyframe::new(e_i, ducked_gain));
            }
        }
        if keyframes.last().is_some_and(|kf| kf.frame < eff_last_i) {
            keyframes.push(Keyframe::new(eff_last_i, base_gain));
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
    let report = analyze_audio_beats_from_doc_in_project(
        ctx.sandbox.draft_document(),
        Some(ctx.folder_scope),
        ctx.project_dir,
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
    let fp = crate::ai::toolbox::DraftSandbox::operation_fingerprint("align_cuts_to_beats", args)?;
    if let Some(replayed) = ctx.sandbox.check_or_replay_operation(
        "align_cuts_to_beats",
        parsed.operation_id.as_deref(),
        &fp,
    )? {
        return Ok(replayed);
    }
    ctx.sandbox
        .check_expected_revision(parsed.expected_draft_revision)?;

    let plan =
        plan_cut_alignment_to_beats(ctx.sandbox.draft_document(), ctx.confirmed_brief, &parsed)?;
    let has_commands =
        matches!(plan.command, EditCommand::Batch { ref commands } if !commands.is_empty());
    if has_commands {
        ctx.sandbox.apply_command_atomic(plan.command)?;
    }

    let out = json!({
        "applied_to_draft": has_commands,
        "draft_revision": ctx.sandbox.draft_revision(),
        "adjustments": plan.adjustments,
        "skipped_protected": plan.skipped_protected,
    });
    ctx.sandbox.record_operation(
        "align_cuts_to_beats",
        parsed.operation_id.as_deref(),
        fp,
        out.clone(),
    );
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
    let fp = crate::ai::toolbox::DraftSandbox::operation_fingerprint("apply_audio_ducking", args)?;
    if let Some(replayed) = ctx.sandbox.check_or_replay_operation(
        "apply_audio_ducking",
        parsed.operation_id.as_deref(),
        &fp,
    )? {
        return Ok(replayed);
    }
    ctx.sandbox
        .check_expected_revision(parsed.expected_draft_revision)?;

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
    ctx.sandbox.record_operation(
        "apply_audio_ducking",
        parsed.operation_id.as_deref(),
        fp,
        out.clone(),
    );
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

    #[test]
    fn handles_zero_rate_nan_and_antiphase_stereo_pcm() {
        let bad = DecodedAudioPcm {
            sample_rate: 0,
            channels: 2,
            interleaved: vec![0.5; 100],
        };
        let bad_report = analyze_audio_beats_from_pcm("a_zero", &bad, 30, 1, 0.25);
        assert_eq!(bad_report.confidence, 0.0);
        assert_eq!(bad_report.beats.len(), 0);

        // 逆相ステレオ (+0.9, -0.9) と NaN 混入でもピークが過小評価／NaN 汚染されない
        let mut antiphase = Vec::with_capacity(4800 * 2);
        for i in 0..4800_usize {
            let v = if i == 100 { f32::NAN } else { 0.9_f32 };
            antiphase.push(v);
            antiphase.push(-v);
        }
        let pcm = DecodedAudioPcm {
            sample_rate: 48_000,
            channels: 2,
            interleaved: antiphase,
        };
        let report = analyze_audio_beats_from_pcm("a_anti", &pcm, 30, 1, 0.25);
        assert!(report.peak_db.is_finite());
        assert!(report.rms_db.is_finite());
        assert!(
            report.peak_db > -2.0,
            "expected near 0 dBFS, got {}",
            report.peak_db
        );
    }

    #[test]
    fn ducking_respects_effect_offset_zero_fade_and_low_base_gain() -> Result<(), String> {
        use crate::core::ids::{AssetId, LayerId};
        use crate::core::time::{FrameCount, FrameIndex, RationalDuration};
        use crate::timeline::document::{Asset, AssetKind, AssetPath, AudioProperties, Layer};

        let mut doc = ProjectDocument::new("duck_test");
        let asset_id = AssetId::new("a_bgm").map_err(|e| e.to_string())?;
        doc.assets.push(Asset {
            id: asset_id.clone(),
            name: "bgm.wav".to_owned(),
            path: AssetPath::from_absolute("bgm.wav"),
            kind: AssetKind::Audio {
                source_duration: RationalDuration::from_millis(60_000),
                sample_rate_hz: 48_000,
                channels: 2,
            },
            status: crate::timeline::document::AssetStatus::Available,
        });
        let bgm_clip_id = ClipId::new("c_bgm").map_err(|e| e.to_string())?;
        doc.layers.push(Layer {
            id: LayerId::new("l_bgm").map_err(|e| e.to_string())?,
            name: "BGM".to_owned(),
            visible: true,
            muted: false,
            locked: false,
            clips: vec![Clip {
                id: bgm_clip_id,
                name: "BGM".to_owned(),
                timeline_start: FrameIndex::new(0),
                duration: FrameCount::new(300).map_err(|e| e.to_string())?,
                effect_offset_frames: 300,
                effect_duration_frames: None,
                midpoints: Vec::new(),
                kind: ClipKind::Audio {
                    asset_id,
                    source_in: RationalDuration::ZERO,
                    playback_rate: crate::core::time::PlaybackRate::new(1, 1)
                        .map_err(|e| e.to_string())?,
                    preserve_pitch: true,
                    audio: AudioProperties::default(),
                },
            }],
        });

        let res = build_audio_ducking_command(
            &doc,
            &ApplyAudioDuckingArgs {
                bgm_clip_id: "c_bgm".to_owned(),
                speech_intervals: vec![SpeechInterval {
                    start_frame: 100,
                    end_frame: 150,
                }],
                base_gain_db: Some(-70.0),
                duck_attenuation_db: 8.0,
                fade_in_frames: 0,
                fade_out_frames: 0,
                expected_draft_revision: None,
                operation_id: None,
            },
        )?;
        // -70 dB から 8 dB 減衰しても -60 dB へ逆ブーストしない
        assert!((res.ducked_gain_db - (-78.0)).abs() < 1e-6);
        let EditCommand::SetParameter {
            value: ParameterValue::Animated { param },
            ..
        } = res.command
        else {
            return Err("expected animated parameter".to_owned());
        };
        let fps = doc.fps;
        let eval_at = |local: u64| -> Result<f64, String> {
            let ctx = crate::core::animation::EvaluationContext {
                local_frame: local,
                effect_offset_frames: 300,
                effect_duration_frames: FrameCount::new(300).map_err(|e| e.to_string())?,
                fps,
            };
            param.evaluate(ctx).map_err(|e| e.to_string())
        };
        // 非発話区間は -70 dB を維持、発話区間は -78 dB
        assert!((eval_at(50)? - (-70.0)).abs() < 1e-6);
        assert!((eval_at(99)? - (-70.0)).abs() < 1e-6);
        assert!((eval_at(100)? - (-78.0)).abs() < 1e-6);
        assert!((eval_at(125)? - (-78.0)).abs() < 1e-6);
        assert!((eval_at(150)? - (-70.0)).abs() < 1e-6);

        // -100 dB でも .max(-96.0).min(base_gain) の順序により逆ブーストしない
        let very_low = build_audio_ducking_command(
            &doc,
            &ApplyAudioDuckingArgs {
                bgm_clip_id: "c_bgm".to_owned(),
                speech_intervals: vec![SpeechInterval {
                    start_frame: 100,
                    end_frame: 150,
                }],
                base_gain_db: Some(-100.0),
                duck_attenuation_db: 8.0,
                fade_in_frames: 0,
                fade_out_frames: 0,
                expected_draft_revision: None,
                operation_id: None,
            },
        )?;
        assert!(very_low.ducked_gain_db <= -100.0);
        Ok(())
    }

    #[test]
    fn pass2_matches_blueprint_names_and_handles_asymmetric_and_locked_companions()
    -> Result<(), String> {
        use crate::core::ids::{AssetId, LayerId};
        use crate::core::time::{FrameCount, FrameIndex};
        use crate::media::visual_properties::VisualProperties;
        use crate::timeline::document::Layer;

        let make_img_clip = |id: &str, start: u64, dur: u64| -> Result<Clip, String> {
            Ok(Clip {
                id: ClipId::new(id).map_err(|e| e.to_string())?,
                name: id.to_owned(),
                timeline_start: FrameIndex::new(start),
                duration: FrameCount::new(dur).map_err(|e| e.to_string())?,
                effect_offset_frames: 0,
                effect_duration_frames: None,
                midpoints: Vec::new(),
                kind: ClipKind::Image {
                    asset_id: AssetId::new("a1").map_err(|e| e.to_string())?,
                    visual: VisualProperties::default(),
                },
            })
        };

        let mut doc = ProjectDocument::new("bp_ab");
        doc.layers.push(Layer {
            id: LayerId::new("layer_1").map_err(|e| e.to_string())?,
            name: "Backdrop A".to_owned(),
            visible: true,
            muted: false,
            locked: false,
            clips: vec![make_img_clip("c_bg_1", 0, 120)?],
        });
        doc.layers.push(Layer {
            id: LayerId::new("layer_2").map_err(|e| e.to_string())?,
            name: "Photos A".to_owned(),
            visible: true,
            muted: false,
            locked: false,
            clips: vec![make_img_clip("c_fg_1", 0, 120)?],
        });
        doc.layers.push(Layer {
            id: LayerId::new("layer_3").map_err(|e| e.to_string())?,
            name: "Photos B".to_owned(),
            visible: true,
            muted: false,
            locked: false,
            clips: vec![make_img_clip("c_fg_2", 96, 120)?],
        });

        let args = AlignCutsToBeatsArgs {
            clip_ids: None,
            beats: vec![BeatCandidate {
                time_seconds: 3.4,
                frame_index: 102,
                strength: 1.0,
                is_downbeat: true,
            }],
            max_shift_seconds: 0.25,
            min_clip_seconds: 1.0,
            protected_clip_ids: Vec::new(),
            beat_confidence: None,
            min_confidence: None,
            expected_draft_revision: None,
            operation_id: None,
        };
        // 非対称 Backdrop A（prev のみ存在）が Photos A と一緒に同期トリムされること
        let res = plan_cut_alignment_to_beats(&doc, None, &args)?;
        assert_eq!(res.adjustments.len(), 1);
        assert_eq!(res.adjustments[0].original_cut_frame, 96);
        assert_eq!(res.adjustments[0].aligned_cut_frame, 102);
        assert_eq!(res.adjustments[0].shift_frames, 6);
        let EditCommand::Batch { ref commands } = res.command else {
            return Err("expected batch".to_owned());
        };
        assert_eq!(commands.len(), 3); // c_fg_2 Left, c_fg_1 Right, c_bg_1 Right

        // 随伴 Backdrop A が protected_clip_ids にある場合は主クリップもスキップされること
        let mut prot_args = args.clone();
        prot_args.protected_clip_ids = vec!["c_bg_1".to_owned()];
        let prot_res = plan_cut_alignment_to_beats(&doc, None, &prot_args)?;
        assert_eq!(prot_res.adjustments.len(), 0);
        assert_eq!(prot_res.skipped_protected.len(), 1);

        // 随伴 Backdrop A のレイヤーがロックされている場合も境界全体がスキップされること
        doc.layers[0].locked = true;
        let lock_res = plan_cut_alignment_to_beats(&doc, None, &args)?;
        assert_eq!(lock_res.adjustments.len(), 0);
        assert_eq!(lock_res.skipped_protected.len(), 1);
        Ok(())
    }
}
