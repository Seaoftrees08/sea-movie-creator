//! 019 Q0: AI 動画制作の現行ベースライン測定と回帰ケース評価モジュール。
//!
//! 固定素材・固定指示・決定論モック応答に対するタイムライン出力を測定し、
//! 現行の実測値（`measured`）と受け入れ目標値（`targets`）を明確に分離して記録します。

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::core::animation::AnimatedParameter;
use crate::core::ids::AssetId;
use crate::timeline::document::{ClipKind, ProjectDocument};

/// ベースライン検査違反の重要度。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViolationSeverity {
    /// 必須条件違反（適用不可・回帰失敗）。
    Required,
    /// 推奨条件未達（品質改善候補として記録）。
    Advisory,
}

/// ベースライン評価で照合する目標値・制約定義。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BaselineTargetThresholds {
    /// 期待する総尺（フレーム数）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_duration_frames: Option<u64>,
    /// 総尺の許容誤差（フレーム数）。
    #[serde(default)]
    pub duration_tolerance_frames: u64,
    /// タイムラインに含めてはいけない素材名・パス部分一致キー。
    #[serde(default)]
    pub forbidden_asset_names: Vec<String>,
    /// タイムラインに含まれているべき必須素材名・パス部分一致キー。
    #[serde(default)]
    pub required_asset_names: Vec<String>,
    /// 音声・BGM の配置を禁止するか。
    #[serde(default)]
    pub forbid_audio: bool,
    /// 仮字幕の残存を禁止するか。
    #[serde(default)]
    pub forbid_placeholder_subtitles: bool,
    /// 許容する LLM 呼び出し回数の上限。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_llm_calls: Option<u32>,
    /// 字幕の最小フォントサイズ目標（論理ピクセル）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_subtitle_font_size: Option<f64>,
}

/// ベースライン評価で検出された 1 件の違反記録。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BaselineViolation {
    /// 機械判別用違反コード。
    pub code: String,
    /// 違反の重要度。
    pub severity: ViolationSeverity,
    /// 人間向けの違反内容説明。
    pub message: String,
    /// 違反が発生したクリップ ID（該当する場合）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clip_id: Option<String>,
    /// 期待値表現。
    pub expected: String,
    /// 実測値表現。
    pub actual: String,
}

/// タイムライン文書と実行統計から抽出した現行ベースライン実測値。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BaselineRunMetrics {
    /// 全クリップの最大終了フレーム数。
    pub total_duration_frames: u64,
    /// フレームレート分子。
    pub fps_num: u32,
    /// フレームレート分母。
    pub fps_den: u32,
    /// 画像クリップ総数（背景コピー等を含む）。
    pub image_clip_count: usize,
    /// 画像クリップが参照するユニーク素材 ID 数。
    pub unique_image_asset_count: usize,
    /// 字幕クリップ総数。
    pub subtitle_clip_count: usize,
    /// 有効（未ミュート）な音声クリップおよび動画音声の数。
    pub audio_clip_count: usize,
    /// 仮字幕と判定された字幕クリップ数。
    pub placeholder_subtitle_count: usize,
    /// 字幕の静的最小フォントサイズ（該当なし／数式のみ時は `None`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_subtitle_font_size: Option<f64>,
    /// 実行中に発生した LLM 呼び出し回数。
    pub llm_call_count: u32,
    /// 実行中に発生したホストツール呼び出し回数。
    pub tool_call_count: u32,
    /// 実行所要時間（ミリ秒）。
    pub elapsed_ms: u64,
}

/// 実測値と目標値を分離保持した Q0 ベースライン評価レポート。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BaselineEvaluationReport {
    /// シナリオ識別子。
    pub scenario_id: String,
    /// 現行実測値。
    pub measured: BaselineRunMetrics,
    /// 照合に用いた目標値。
    pub targets: BaselineTargetThresholds,
    /// 検出された違反一覧。
    pub violations: Vec<BaselineViolation>,
    /// 必須違反が 0 件かどうか。
    pub passed_required: bool,
}

/// 字幕テキストが空または典型的な仮字幕パターンかどうかを判定する。
#[must_use]
pub fn is_placeholder_subtitle(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower == "todo"
        || lower == "tbd"
        || lower == "placeholder"
        || lower.starts_with("todo:")
        || lower.starts_with("tbd:")
        || lower.starts_with("slide #")
        || lower.starts_with("subtitle #")
        || lower.starts_with("caption #")
    {
        return true;
    }
    trimmed.contains("仮字幕")
        || trimmed.contains("テキストを入力")
        || trimmed == "未設定"
        || trimmed.starts_with("未設定:")
        || trimmed.starts_with("未設定：")
}

/// プロジェクト文書と実行カウントから決定論的に実測値を集計する。
#[must_use]
pub fn measure_document_metrics(
    doc: &ProjectDocument,
    llm_call_count: u32,
    tool_call_count: u32,
    elapsed_ms: u64,
) -> BaselineRunMetrics {
    let total_duration_frames = doc.total_duration_frames();
    let mut image_clip_count = 0_usize;
    let mut unique_image_assets: HashSet<AssetId> = HashSet::new();
    let mut subtitle_clip_count = 0_usize;
    let mut audio_clip_count = 0_usize;
    let mut placeholder_subtitle_count = 0_usize;
    let mut min_subtitle_font_size: Option<f64> = None;

    for layer in &doc.layers {
        for clip in &layer.clips {
            match &clip.kind {
                ClipKind::Image { asset_id, .. } => {
                    image_clip_count += 1;
                    unique_image_assets.insert(asset_id.clone());
                }
                ClipKind::Subtitle(sub) => {
                    subtitle_clip_count += 1;
                    if is_placeholder_subtitle(&sub.text) {
                        placeholder_subtitle_count += 1;
                    }
                    if let Some(local_min) = min_static_param_value(&sub.font_size) {
                        min_subtitle_font_size = Some(match min_subtitle_font_size {
                            Some(cur) => cur.min(local_min),
                            None => local_min,
                        });
                    }
                }
                ClipKind::Audio { audio, .. } => {
                    if !audio.muted && !layer.muted {
                        audio_clip_count += 1;
                    }
                }
                ClipKind::Video { audio, .. } => {
                    if let Some(a) = audio
                        && !a.muted
                        && !layer.muted
                    {
                        audio_clip_count += 1;
                    }
                }
            }
        }
    }

    BaselineRunMetrics {
        total_duration_frames,
        fps_num: doc.fps.numerator(),
        fps_den: doc.fps.denominator(),
        image_clip_count,
        unique_image_asset_count: unique_image_assets.len(),
        subtitle_clip_count,
        audio_clip_count,
        placeholder_subtitle_count,
        min_subtitle_font_size,
        llm_call_count,
        tool_call_count,
        elapsed_ms,
    }
}

/// シナリオ単位で現行実測値と目標値を照合し、回帰評価レポートを作成する。
#[must_use]
pub fn evaluate_baseline_scenario(
    scenario_id: impl Into<String>,
    doc: &ProjectDocument,
    targets: BaselineTargetThresholds,
    llm_call_count: u32,
    tool_call_count: u32,
    elapsed_ms: u64,
) -> BaselineEvaluationReport {
    let measured = measure_document_metrics(doc, llm_call_count, tool_call_count, elapsed_ms);
    let mut violations = Vec::new();

    check_duration_target(&measured, &targets, &mut violations);
    check_audio_target(&measured, &targets, &mut violations);
    check_placeholder_subtitles(&measured, doc, &targets, &mut violations);
    check_asset_constraints(doc, &targets, &mut violations);
    check_llm_call_budget(&measured, &targets, &mut violations);
    check_min_font_size(&measured, &targets, &mut violations);

    let passed_required = !violations
        .iter()
        .any(|v| v.severity == ViolationSeverity::Required);

    BaselineEvaluationReport {
        scenario_id: scenario_id.into(),
        measured,
        targets,
        violations,
        passed_required,
    }
}

fn min_static_param_value(param: &AnimatedParameter) -> Option<f64> {
    match param {
        AnimatedParameter::Constant { value } => value.is_finite().then_some(*value),
        AnimatedParameter::Easing {
            start_value,
            end_value,
            ..
        } => {
            if start_value.is_finite() && end_value.is_finite() {
                Some(start_value.min(*end_value))
            } else {
                None
            }
        }
        AnimatedParameter::Keyframes { keyframes, .. } => keyframes
            .iter()
            .filter(|kf| kf.value.is_finite())
            .map(|kf| kf.value)
            .reduce(f64::min),
        AnimatedParameter::Expression { .. } => None,
    }
}

fn check_duration_target(
    measured: &BaselineRunMetrics,
    targets: &BaselineTargetThresholds,
    out: &mut Vec<BaselineViolation>,
) {
    let Some(expected) = targets.expected_duration_frames else {
        return;
    };
    let diff = measured.total_duration_frames.abs_diff(expected);
    if diff > targets.duration_tolerance_frames {
        out.push(BaselineViolation {
            code: "duration_mismatch".to_owned(),
            severity: ViolationSeverity::Required,
            message: format!(
                "総尺が目標から {diff} フレーム乖離しています（許容 {} フレーム）",
                targets.duration_tolerance_frames
            ),
            clip_id: None,
            expected: format!("{expected}±{} frames", targets.duration_tolerance_frames),
            actual: format!("{} frames", measured.total_duration_frames),
        });
    }
}

fn check_audio_target(
    measured: &BaselineRunMetrics,
    targets: &BaselineTargetThresholds,
    out: &mut Vec<BaselineViolation>,
) {
    if targets.forbid_audio && measured.audio_clip_count > 0 {
        out.push(BaselineViolation {
            code: "forbidden_audio_present".to_owned(),
            severity: ViolationSeverity::Required,
            message: format!(
                "音声禁止条件に反して音声クリップが {} 件含まれています",
                measured.audio_clip_count
            ),
            clip_id: None,
            expected: "0 audio clips".to_owned(),
            actual: format!("{} audio clips", measured.audio_clip_count),
        });
    }
}

fn check_placeholder_subtitles(
    measured: &BaselineRunMetrics,
    doc: &ProjectDocument,
    targets: &BaselineTargetThresholds,
    out: &mut Vec<BaselineViolation>,
) {
    if !targets.forbid_placeholder_subtitles || measured.placeholder_subtitle_count == 0 {
        return;
    }
    for layer in &doc.layers {
        for clip in &layer.clips {
            if let ClipKind::Subtitle(sub) = &clip.kind
                && is_placeholder_subtitle(&sub.text)
            {
                out.push(BaselineViolation {
                    code: "placeholder_subtitle_remaining".to_owned(),
                    severity: ViolationSeverity::Required,
                    message: format!("仮字幕 `{}` が残存しています", sub.text.trim()),
                    clip_id: Some(clip.id.to_string()),
                    expected: "confirmed subtitle text".to_owned(),
                    actual: sub.text.clone(),
                });
            }
        }
    }
}

fn check_asset_constraints(
    doc: &ProjectDocument,
    targets: &BaselineTargetThresholds,
    out: &mut Vec<BaselineViolation>,
) {
    let mut used_asset_labels: Vec<(String, String)> = Vec::new();
    for layer in &doc.layers {
        for clip in &layer.clips {
            let asset_id = match &clip.kind {
                ClipKind::Image { asset_id, .. }
                | ClipKind::Video { asset_id, .. }
                | ClipKind::Audio { asset_id, .. } => asset_id,
                ClipKind::Subtitle(_) => continue,
            };
            let label = doc
                .assets
                .iter()
                .find(|a| a.id == *asset_id)
                .map_or_else(
                    || asset_id.to_string(),
                    |a| {
                        let abs = a.path.absolute.as_deref().unwrap_or("");
                        let rel = a.path.relative.as_deref().unwrap_or("");
                        format!("{} {rel} {abs}", a.name)
                    },
                )
                .to_ascii_lowercase();
            used_asset_labels.push((clip.id.to_string(), label));
        }
    }

    for forbidden in &targets.forbidden_asset_names {
        let needle = forbidden.trim().to_ascii_lowercase();
        if needle.is_empty() {
            continue;
        }
        for (clip_id, label) in &used_asset_labels {
            if label.contains(&needle) {
                out.push(BaselineViolation {
                    code: "forbidden_asset_used".to_owned(),
                    severity: ViolationSeverity::Required,
                    message: format!(
                        "禁止素材 `{forbidden}` がクリップ `{clip_id}` に使用されています"
                    ),
                    clip_id: Some(clip_id.clone()),
                    expected: format!("exclude `{forbidden}`"),
                    actual: label.clone(),
                });
            }
        }
    }

    for required in &targets.required_asset_names {
        let needle = required.trim().to_ascii_lowercase();
        if needle.is_empty() {
            continue;
        }
        let found = used_asset_labels
            .iter()
            .any(|(_, label)| label.contains(&needle));
        if !found {
            out.push(BaselineViolation {
                code: "required_asset_missing".to_owned(),
                severity: ViolationSeverity::Required,
                message: format!("必須素材 `{required}` がタイムラインに含まれていません"),
                clip_id: None,
                expected: format!("include `{required}`"),
                actual: "not found".to_owned(),
            });
        }
    }
}

fn check_llm_call_budget(
    measured: &BaselineRunMetrics,
    targets: &BaselineTargetThresholds,
    out: &mut Vec<BaselineViolation>,
) {
    if let Some(max_calls) = targets.max_llm_calls
        && measured.llm_call_count > max_calls
    {
        out.push(BaselineViolation {
            code: "llm_call_budget_exceeded".to_owned(),
            severity: ViolationSeverity::Advisory,
            message: format!(
                "LLM 呼び出し回数が目標上限 {max_calls} を超過しました（実測 {} 回）",
                measured.llm_call_count
            ),
            clip_id: None,
            expected: format!("<= {max_calls} calls"),
            actual: format!("{} calls", measured.llm_call_count),
        });
    }
}

fn check_min_font_size(
    measured: &BaselineRunMetrics,
    targets: &BaselineTargetThresholds,
    out: &mut Vec<BaselineViolation>,
) {
    if let Some(min_target) = targets.min_subtitle_font_size
        && let Some(actual_min) = measured.min_subtitle_font_size
        && actual_min + 1e-6 < min_target
    {
        out.push(BaselineViolation {
            code: "subtitle_font_size_below_target".to_owned(),
            severity: ViolationSeverity::Advisory,
            message: format!(
                "字幕最小フォントサイズ ({actual_min:.1}px) が目標 ({min_target:.1}px) 未満です"
            ),
            clip_id: None,
            expected: format!(">= {min_target:.1}px"),
            actual: format!("{actual_min:.1}px"),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ids::{ClipId, LayerId};
    use crate::core::time::{FrameCount, FrameIndex, PlaybackRate, RationalDuration};
    use crate::media::visual_properties::{SubtitleProperties, VisualProperties};
    use crate::timeline::document::{
        Asset, AssetKind, AssetPath, AssetStatus, AudioProperties, Clip, Layer,
    };

    fn make_clip(
        id: ClipId,
        name: &str,
        start: u64,
        dur: u64,
        kind: ClipKind,
    ) -> Result<Clip, String> {
        Ok(Clip {
            id,
            name: name.to_owned(),
            timeline_start: FrameIndex::new(start),
            duration: FrameCount::new(dur).map_err(|e| e.to_string())?,
            effect_offset_frames: 0,
            effect_duration_frames: None,
            midpoints: Vec::new(),
            kind,
        })
    }

    fn sample_doc() -> Result<ProjectDocument, String> {
        let mut doc = ProjectDocument::new("q0_sample");
        let asset_a = AssetId::new("a_ok").map_err(|e| e.to_string())?;
        let asset_b = AssetId::new("a_ng").map_err(|e| e.to_string())?;
        let asset_bgm = AssetId::new("a_bgm").map_err(|e| e.to_string())?;
        doc.assets.push(Asset {
            id: asset_a.clone(),
            name: "photo_ok.png".to_owned(),
            path: AssetPath::from_absolute("/tmp/photo_ok.png"),
            kind: AssetKind::Image {
                width: 1920,
                height: 1080,
            },
            status: AssetStatus::Available,
        });
        doc.assets.push(Asset {
            id: asset_b.clone(),
            name: "photo_ng.png".to_owned(),
            path: AssetPath::from_absolute("/tmp/photo_ng.png"),
            kind: AssetKind::Image {
                width: 1920,
                height: 1080,
            },
            status: AssetStatus::Available,
        });
        doc.assets.push(Asset {
            id: asset_bgm.clone(),
            name: "bgm.wav".to_owned(),
            path: AssetPath::from_absolute("/tmp/bgm.wav"),
            kind: AssetKind::Audio {
                sample_rate_hz: 48_000,
                channels: 2,
                source_duration: RationalDuration::new(10, 1).map_err(|e| e.to_string())?,
            },
            status: AssetStatus::Available,
        });

        let mut layer = Layer::new(LayerId::new("l_main").map_err(|e| e.to_string())?, "Main");
        layer.clips.push(make_clip(
            ClipId::new("c_1").map_err(|e| e.to_string())?,
            "Slide 1",
            0,
            300,
            ClipKind::Image {
                asset_id: asset_a,
                visual: VisualProperties::default(),
            },
        )?);
        layer.clips.push(make_clip(
            ClipId::new("c_2").map_err(|e| e.to_string())?,
            "Slide 2",
            300,
            300,
            ClipKind::Image {
                asset_id: asset_b,
                visual: VisualProperties::default(),
            },
        )?);
        let mut sub = SubtitleProperties::new("仮字幕テスト");
        sub.font_size = AnimatedParameter::Constant { value: 36.0 };
        layer.clips.push(make_clip(
            ClipId::new("c_sub").map_err(|e| e.to_string())?,
            "Sub 1",
            0,
            150,
            ClipKind::Subtitle(sub),
        )?);
        layer.clips.push(make_clip(
            ClipId::new("c_bgm").map_err(|e| e.to_string())?,
            "BGM",
            0,
            600,
            ClipKind::Audio {
                asset_id: asset_bgm,
                source_in: RationalDuration::ZERO,
                playback_rate: PlaybackRate::default(),
                preserve_pitch: true,
                audio: AudioProperties::default(),
            },
        )?);
        doc.layers.push(layer);
        Ok(doc)
    }

    #[test]
    fn placeholder_detector_identifies_common_placeholders() {
        assert!(is_placeholder_subtitle(""));
        assert!(is_placeholder_subtitle("   "));
        assert!(is_placeholder_subtitle("TODO: replace"));
        assert!(is_placeholder_subtitle("Slide #3"));
        assert!(is_placeholder_subtitle("仮字幕です"));
        assert!(is_placeholder_subtitle("未設定"));
        assert!(is_placeholder_subtitle("未設定: タイトル"));
        assert!(!is_placeholder_subtitle("二人の新しい門出"));
        assert!(!is_placeholder_subtitle(
            "会場の照明は未設定のまま雰囲気重視で撮影"
        ));
    }

    #[test]
    fn baseline_evaluation_separates_measured_and_targets_and_detects_violations()
    -> Result<(), String> {
        let doc = sample_doc()?;
        let targets = BaselineTargetThresholds {
            expected_duration_frames: Some(5400),
            duration_tolerance_frames: 1,
            forbidden_asset_names: vec!["photo_ng".to_owned()],
            required_asset_names: vec!["group_photo".to_owned()],
            forbid_audio: true,
            forbid_placeholder_subtitles: true,
            max_llm_calls: Some(2),
            min_subtitle_font_size: Some(48.0),
        };

        let report_1 = evaluate_baseline_scenario("s1", &doc, targets.clone(), 4, 3, 120);
        let report_2 = evaluate_baseline_scenario("s1", &doc, targets, 4, 3, 120);
        assert_eq!(report_1, report_2);
        assert_eq!(report_1.measured.total_duration_frames, 600);
        assert_eq!(report_1.measured.unique_image_asset_count, 2);
        assert_eq!(report_1.measured.audio_clip_count, 1);
        assert_eq!(report_1.measured.placeholder_subtitle_count, 1);
        assert!(!report_1.passed_required);

        let codes: Vec<&str> = report_1
            .violations
            .iter()
            .map(|v| v.code.as_str())
            .collect();
        for expected_code in [
            "duration_mismatch",
            "forbidden_audio_present",
            "placeholder_subtitle_remaining",
            "forbidden_asset_used",
            "required_asset_missing",
            "llm_call_budget_exceeded",
            "subtitle_font_size_below_target",
        ] {
            assert!(
                codes.contains(&expected_code),
                "missing violation code `{expected_code}` in {codes:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn measure_document_metrics_ignores_muted_audio_clips_and_muted_layers() -> Result<(), String> {
        let mut doc = sample_doc()?;
        let unmuted = measure_document_metrics(&doc, 0, 0, 0);
        assert_eq!(unmuted.audio_clip_count, 1);

        let targets = BaselineTargetThresholds {
            expected_duration_frames: None,
            duration_tolerance_frames: 1,
            forbidden_asset_names: Vec::new(),
            required_asset_names: Vec::new(),
            forbid_audio: true,
            forbid_placeholder_subtitles: false,
            max_llm_calls: None,
            min_subtitle_font_size: None,
        };

        // 音声クリップ自体がミュートされている場合は有効音声 0 件となり forbid_audio に合格する
        if let Some(ClipKind::Audio { audio, .. }) =
            doc.layers[0].clips.get_mut(3).map(|c| &mut c.kind)
        {
            audio.muted = true;
        } else {
            return Err("expected audio clip at index 3".to_owned());
        }
        let muted_clip_report =
            evaluate_baseline_scenario("s_muted_clip", &doc, targets.clone(), 0, 0, 0);
        assert_eq!(muted_clip_report.measured.audio_clip_count, 0);
        assert!(muted_clip_report.passed_required);

        // レイヤー側がミュートされている場合も有効音声 0 件となり forbid_audio に合格する
        if let Some(ClipKind::Audio { audio, .. }) =
            doc.layers[0].clips.get_mut(3).map(|c| &mut c.kind)
        {
            audio.muted = false;
        }
        doc.layers[0].muted = true;
        let muted_layer_report =
            evaluate_baseline_scenario("s_muted_layer", &doc, targets, 0, 0, 0);
        assert_eq!(muted_layer_report.measured.audio_clip_count, 0);
        assert!(muted_layer_report.passed_required);
        Ok(())
    }
}
