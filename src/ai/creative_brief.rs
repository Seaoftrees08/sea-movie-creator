//! 019 Q1: 制作要件 (`CreativeBrief`) の確定・矛盾検証・必須条件照合モジュール。
//!
//! AI の提案やメモリ更新パッチでユーザーの確定条件が上書きされないよう、
//! ホストが保有する [`CreativeBrief`] を正本として有理数 fps で検証します。

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::ai::toolbox::ToolExecutionContext;
use crate::core::animation::AnimatedParameter;
use crate::timeline::document::{Clip, ClipKind, ProjectDocument};

/// AI の表現裁量（承認モード `Manual` / `Autopilot` とは独立）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CreativeDiscretion {
    /// 指定外の演出を抑えて忠実に配置する。
    Faithful,
    /// 指定を守りつつ適度に構成を整える。
    #[default]
    Balanced,
    /// 必須条件を固定したうえで演出を広く委ねる。
    Auto,
}

/// 制作条件の優先度。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConstraintPriority {
    /// 必ず満たすべき確定条件。
    #[default]
    Required,
    /// 可能な限り満たす希望条件。
    Preferred,
    /// AI へ委任する項目。
    Delegated,
}

/// 条件の根拠元。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceSource {
    /// ユーザー発言本文。
    #[default]
    UserMessage,
    /// 希望確認フォームの入力。
    PreferenceForm,
    /// ホストによる正規化。
    SystemNormalized,
}

/// 個別条件の根拠情報。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConstraintEvidence {
    /// 根拠元種別。
    pub source: EvidenceSource,
    /// 根拠テキスト引用。
    pub quote: String,
}

/// 音声・BGM ポリシー。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioPolicy {
    /// 音楽・BGM の利用を許可する。
    #[default]
    AllowMusic,
    /// BGM 音楽の追加を禁止する（音声クリップ不可）。
    NoMusic,
    /// 全音声を禁止する。
    MuteAllAudio,
}

/// 固定区間の配置位置指定。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SegmentPosition {
    /// 先頭から配置。
    Start,
    /// 末尾に確保して配置。
    End,
    /// 明示フレーム範囲 `[start_frame, end_frame)` に配置。
    FrameRange {
        /// 開始フレーム（含む）。
        start_frame: u64,
        /// 終了フレーム（含まない）。
        end_frame: u64,
    },
}

/// 固定区間制約（例: 「最後の 10 秒は集合写真を静止」）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FixedSegmentConstraint {
    /// 安定した制約 ID。
    pub id: String,
    /// 人間向けラベル。
    pub label: String,
    /// 配置位置。
    pub position: SegmentPosition,
    /// 区間長（秒）。
    pub duration_seconds: f64,
    /// 必須とする素材名・パス部分一致キーまたはアセット ID（任意）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset_name_or_id: Option<String>,
    /// 区間内での移動・ズーム・回転アニメーションを禁止するか。
    #[serde(default)]
    pub forbid_motion: bool,
    /// 他画像やクロスフェードの侵入を禁止するか。
    #[serde(default)]
    pub forbid_transition_intrusion: bool,
    /// 優先度。
    #[serde(default)]
    pub priority: ConstraintPriority,
    /// 条件の根拠。
    #[serde(default)]
    pub evidence: ConstraintEvidence,
}

/// 素材に対するルール種別。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetRule {
    /// 必ず使用する素材。
    MustInclude,
    /// 使用を禁止する素材。
    Forbidden,
}

/// 素材単位の制約。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetConstraint {
    /// 素材名・パス部分一致キーまたはアセット ID。
    pub asset_key: String,
    /// 適用ルール。
    pub rule: AssetRule,
    /// 優先度。
    #[serde(default)]
    pub priority: ConstraintPriority,
    /// 条件の根拠。
    #[serde(default)]
    pub evidence: ConstraintEvidence,
}

/// 既存の手動編集を保護するための指定。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManualEditProtection {
    /// 削除・改変してはいけないクリップ ID 一覧。
    #[serde(default)]
    pub protected_clip_ids: Vec<String>,
    /// 改変・削除してはいけない確定字幕テキスト一覧。
    #[serde(default)]
    pub protected_subtitle_texts: Vec<String>,
}

/// 任意の追加制作条件項目。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BriefConstraintItem {
    /// 安定した条件 ID。
    pub id: String,
    /// 対象範囲（例: `"title"`, `"ending"`）。
    pub target: String,
    /// 優先度。
    #[serde(default)]
    pub priority: ConstraintPriority,
    /// 条件値。
    pub value: Value,
    /// 根拠情報。
    #[serde(default)]
    pub evidence: ConstraintEvidence,
}

/// ホストが正本として管理する制作要件 (`CreativeBrief`)。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CreativeBrief {
    /// 要件版番号。
    #[serde(default = "default_brief_version")]
    pub version: u64,
    /// 制作目的・用途（例: `"wedding_profile"`, `"vertical_ad"`）。
    #[serde(default)]
    pub purpose: String,
    /// 想定視聴者。
    #[serde(default)]
    pub audience: String,
    /// 配信・上映媒体。
    #[serde(default)]
    pub platform: String,
    /// 希望画面比率（例: `"16:9"`, `"9:16"`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aspect_ratio: Option<String>,
    /// AI の表現裁量。
    #[serde(default)]
    pub discretion: CreativeDiscretion,
    /// 目標総尺（秒）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_duration_seconds: Option<f64>,
    /// 総尺の優先度。
    #[serde(default)]
    pub duration_priority: ConstraintPriority,
    /// 音声ポリシー。
    #[serde(default)]
    pub audio_policy: AudioPolicy,
    /// 音声ポリシーの優先度。
    #[serde(default)]
    pub audio_priority: ConstraintPriority,
    /// 固定区間制約一覧。
    #[serde(default)]
    pub fixed_segments: Vec<FixedSegmentConstraint>,
    /// 素材単位の必須／禁止制約一覧。
    #[serde(default)]
    pub asset_constraints: Vec<AssetConstraint>,
    /// 手動編集保護対象。
    #[serde(default)]
    pub manual_protection: ManualEditProtection,
    /// その他の構造化制約。
    #[serde(default)]
    pub extra_constraints: Vec<BriefConstraintItem>,
    /// 写真 1 枚あたりの最小表示秒数（実現可能性チェック用・任意）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_seconds_per_photo: Option<f64>,
    /// 写真の同時表示を禁止するか。
    #[serde(default)]
    pub forbid_simultaneous_photos: bool,
}

const fn default_brief_version() -> u64 {
    1
}

impl Default for CreativeBrief {
    fn default() -> Self {
        Self {
            version: default_brief_version(),
            purpose: String::new(),
            audience: String::new(),
            platform: String::new(),
            aspect_ratio: None,
            discretion: CreativeDiscretion::Balanced,
            target_duration_seconds: None,
            duration_priority: ConstraintPriority::Required,
            audio_policy: AudioPolicy::AllowMusic,
            audio_priority: ConstraintPriority::Required,
            fixed_segments: Vec::new(),
            asset_constraints: Vec::new(),
            manual_protection: ManualEditProtection::default(),
            extra_constraints: Vec::new(),
            min_seconds_per_photo: None,
            forbid_simultaneous_photos: false,
        }
    }
}

/// 個別検査結果のステータス。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    /// 合格。
    Pass,
    /// 違反。
    Fail,
    /// 判定不能（情報不足・未解析）。
    Unknown,
    /// 対象外。
    NotApplicable,
}

/// 矛盾や不足尺を解消するための質問候補。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClarificationCandidate {
    /// 識別子。
    pub id: String,
    /// 質問または矛盾対象。
    pub target: String,
    /// 不足量・競合内容の説明。
    pub reason: String,
    /// 提示する解決候補一覧。
    pub options: Vec<String>,
}

/// `validate_creative_brief` の検証レポート。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BriefValidationReport {
    /// 必須条件に矛盾・実現不能がないか。
    pub valid: bool,
    /// 検出された矛盾・エラー一覧。
    pub conflicts: Vec<String>,
    /// 不足秒数（尺不足がある場合）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shortage_seconds: Option<f64>,
    /// 不足フレーム数（尺不足がある場合）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shortage_frames: Option<u64>,
    /// ユーザー確認候補一覧。
    pub clarification_candidates: Vec<ClarificationCandidate>,
}

/// 個別の必須要件照合アイテム。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequirementCheckItem {
    /// 検査 ID。
    pub check_id: String,
    /// 検査状態。
    pub status: CheckStatus,
    /// 必須検査か。
    pub required: bool,
    /// 対象識別子。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// 期待値。
    pub expected: String,
    /// 実測値。
    pub actual: String,
    /// 説明・修正案。
    pub message: String,
}

/// `verify_user_requirements` およびホスト強制ゲートの照合レポート。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequirementVerificationReport {
    /// 照合した制作要件版番号。
    pub brief_version: u64,
    /// 必須検査がすべて合格（fail / unknown が 0 件）か。
    pub passed_required: bool,
    /// 必須検査の fail 件数。
    pub failed_required_count: usize,
    /// 必須検査の unknown 件数。
    pub unknown_required_count: usize,
    /// 各検査結果。
    pub checks: Vec<RequirementCheckItem>,
}

impl RequirementVerificationReport {
    /// 必須違反を人間向けの短い要約文字列へ整形する。
    #[must_use]
    pub fn failure_summary(&self) -> String {
        let lines: Vec<String> = self
            .checks
            .iter()
            .filter(|c| c.required && matches!(c.status, CheckStatus::Fail | CheckStatus::Unknown))
            .map(|c| format!("- [{}] {}: {}", c.check_id, c.message, c.actual))
            .collect();
        if lines.is_empty() {
            "必須要件の照合に失敗しました".to_owned()
        } else {
            format!(
                "確定要件違反により適用を保留しました:\n{}",
                lines.join("\n")
            )
        }
    }
}

/// 有理数 FPS を用いて秒数を最も近い整数フレーム数へ決定論変換する。
///
/// # Errors
///
/// 非有限値・負数・`fps_num == 0` / `fps_den == 0` の場合にエラーを返す。
pub fn seconds_to_frames_rational(seconds: f64, fps_num: u32, fps_den: u32) -> Result<u64, String> {
    if !seconds.is_finite() || seconds < 0.0 {
        return Err(format!("seconds must be finite and >= 0 (got {seconds})"));
    }
    if fps_num == 0 || fps_den == 0 {
        return Err(format!("invalid fps {fps_num}/{fps_den}"));
    }
    let frames = (seconds * f64::from(fps_num) / f64::from(fps_den)).round();
    if !frames.is_finite() || frames < 0.0 {
        return Err(format!("converted frame count is invalid: {frames}"));
    }
    // frames は非負有限整数に丸め済み
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Ok(frames as u64)
}

/// 制作要件の矛盾・欠落・尺不足・候補ゼロを事前検証する。
#[must_use]
// 必須/禁止競合・候補ゼロ・固定区間超過・枚数×最小秒数を一括で整合判定するため許容
#[allow(clippy::too_many_lines)]
pub fn validate_creative_brief(
    brief: &CreativeBrief,
    available_asset_keys: &[String],
    fps_num: u32,
    fps_den: u32,
) -> BriefValidationReport {
    let mut conflicts = Vec::new();
    let mut clarifications = Vec::new();
    let mut shortage_seconds: Option<f64> = None;
    let mut shortage_frames: Option<u64> = None;

    // 1) 同一素材の MustInclude と Forbidden 競合検出
    let mut must_keys = HashSet::new();
    let mut forbid_keys = HashSet::new();
    for item in &brief.asset_constraints {
        let key = item.asset_key.trim().to_ascii_lowercase();
        if key.is_empty() {
            continue;
        }
        match item.rule {
            AssetRule::MustInclude => {
                must_keys.insert(key);
            }
            AssetRule::Forbidden => {
                forbid_keys.insert(key);
            }
        }
    }
    for key in must_keys.intersection(&forbid_keys) {
        conflicts.push(format!("素材 `{key}` が必須と禁止の両方に指定されています"));
        clarifications.push(ClarificationCandidate {
            id: format!("asset_conflict_{key}"),
            target: key.clone(),
            reason: "必須素材と禁止素材が競合しています".to_owned(),
            options: vec!["必須として残す".to_owned(), "禁止として除外する".to_owned()],
        });
    }

    // 2) 禁止素材除外後に利用可能候補がゼロにならないか確認
    if !available_asset_keys.is_empty() {
        let allowed_count = available_asset_keys
            .iter()
            .filter(|a| {
                let low = a.to_ascii_lowercase();
                !forbid_keys.iter().any(|fk| low.contains(fk))
            })
            .count();
        if allowed_count == 0 {
            conflicts.push("禁止素材を除外した結果、利用可能な素材候補が 0 件です".to_owned());
            clarifications.push(ClarificationCandidate {
                id: "no_allowed_assets".to_owned(),
                target: "assets".to_owned(),
                reason: "すべての素材が禁止条件に一致しています".to_owned(),
                options: vec![
                    "禁止条件を緩和する".to_owned(),
                    "新しい素材を追加する".to_owned(),
                ],
            });
        }
    }

    // 3) 固定区間合計尺 vs 目標総尺
    let fixed_total_sec: f64 = brief
        .fixed_segments
        .iter()
        .map(|s| s.duration_seconds.max(0.0))
        .sum();
    if let Some(target_sec) = brief.target_duration_seconds {
        if fixed_total_sec > target_sec + 1e-6 {
            let diff_sec = fixed_total_sec - target_sec;
            shortage_seconds = Some(diff_sec);
            shortage_frames = seconds_to_frames_rational(diff_sec, fps_num, fps_den).ok();
            conflicts.push(format!(
                "固定区間の合計尺 ({fixed_total_sec:.1}秒) が目標総尺 ({target_sec:.1}秒) を超過しています"
            ));
            clarifications.push(ClarificationCandidate {
                id: "fixed_exceeds_total".to_owned(),
                target: "duration".to_owned(),
                reason: format!("{diff_sec:.1}秒不足しています"),
                options: vec!["総尺を延長する".to_owned(), "固定区間を短縮する".to_owned()],
            });
        }

        // 4) 枚数 × 最小表示秒数 vs 目標総尺（同時表示禁止時）
        if brief.forbid_simultaneous_photos
            && let Some(min_per_photo) = brief.min_seconds_per_photo
            && min_per_photo.is_finite()
            && min_per_photo > 0.0
        {
            let allowed_count = available_asset_keys
                .iter()
                .filter(|a| {
                    let low = a.to_ascii_lowercase();
                    !forbid_keys.iter().any(|fk| low.contains(fk))
                })
                .count();
            let allowed_count_u32 = u32::try_from(allowed_count).unwrap_or(u32::MAX);
            let required_sec = f64::from(allowed_count_u32) * min_per_photo;
            if required_sec > target_sec + 1e-6 {
                let diff_sec = required_sec - target_sec;
                shortage_seconds = Some(shortage_seconds.map_or(diff_sec, |c| c.max(diff_sec)));
                shortage_frames = seconds_to_frames_rational(diff_sec, fps_num, fps_den).ok();
                conflicts.push(format!(
                    "同時表示禁止で {allowed_count} 枚 × {min_per_photo:.1}秒 = 最低 {required_sec:.1}秒必要ですが、目標総尺は {target_sec:.1}秒のため {diff_sec:.1}秒不足しています"
                ));
                clarifications.push(ClarificationCandidate {
                    id: "photo_duration_shortage".to_owned(),
                    target: "slides_duration".to_owned(),
                    reason: format!("最低 {required_sec:.1}秒必要（{diff_sec:.1}秒不足）"),
                    options: vec![
                        "写真を厳選して枚数を減らす".to_owned(),
                        "複数写真の同時表示を許可する".to_owned(),
                        "目標総尺を延長する".to_owned(),
                    ],
                });
            }
        }
    }

    BriefValidationReport {
        valid: conflicts.is_empty(),
        conflicts,
        shortage_seconds,
        shortage_frames,
        clarification_candidates: clarifications,
    }
}

fn doc_total_duration_frames(doc: &ProjectDocument) -> u64 {
    doc.layers
        .iter()
        .flat_map(|l| l.clips.iter())
        .map(|c| c.timeline_start.get().saturating_add(c.duration.get()))
        .max()
        .unwrap_or(0)
}

fn clip_asset_label(doc: &ProjectDocument, clip: &Clip) -> Option<String> {
    let asset_id = match &clip.kind {
        ClipKind::Image { asset_id, .. }
        | ClipKind::Video { asset_id, .. }
        | ClipKind::Audio { asset_id, .. } => asset_id,
        ClipKind::Subtitle(_) => return None,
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
                format!("{} {} {rel} {abs}", a.id, a.name)
            },
        )
        .to_ascii_lowercase();
    Some(label)
}

fn param_is_static(param: &AnimatedParameter) -> bool {
    match param {
        AnimatedParameter::Constant { .. } => true,
        AnimatedParameter::Easing {
            start_value,
            end_value,
            ..
        } => (start_value - end_value).abs() < 1e-6,
        AnimatedParameter::Keyframes { keyframes, .. } => keyframes.first().is_none_or(|first| {
            keyframes
                .iter()
                .all(|kf| (kf.value - first.value).abs() < 1e-6)
        }),
        AnimatedParameter::Expression { .. } => false,
    }
}

/// タイムライン文書をホスト所有の [`CreativeBrief`] と全件照合する。
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn verify_document_against_brief(
    doc: &ProjectDocument,
    _base_doc: Option<&ProjectDocument>,
    brief: &CreativeBrief,
) -> RequirementVerificationReport {
    let mut checks = Vec::new();
    let fps_num = doc.fps.numerator();
    let fps_den = doc.fps.denominator();
    let actual_total = doc_total_duration_frames(doc);

    // 1) 目標総尺
    if let Some(target_sec) = brief.target_duration_seconds {
        let required = brief.duration_priority == ConstraintPriority::Required;
        match seconds_to_frames_rational(target_sec, fps_num, fps_den) {
            Ok(expected_frames) => {
                let diff = actual_total.abs_diff(expected_frames);
                checks.push(RequirementCheckItem {
                    check_id: "target_duration".to_owned(),
                    status: if diff <= 1 {
                        CheckStatus::Pass
                    } else {
                        CheckStatus::Fail
                    },
                    required,
                    target: None,
                    expected: format!("{expected_frames}±1 frames"),
                    actual: format!("{actual_total} frames"),
                    message: if diff <= 1 {
                        "目標総尺を満たしています".to_owned()
                    } else {
                        format!("目標総尺から {diff} フレーム乖離しています")
                    },
                });
            }
            Err(err) => checks.push(RequirementCheckItem {
                check_id: "target_duration".to_owned(),
                status: CheckStatus::Unknown,
                required,
                target: None,
                expected: format!("{target_sec}s"),
                actual: err,
                message: "fps 換算に失敗しました".to_owned(),
            }),
        }
    }

    // 2) 音声ポリシー
    if matches!(
        brief.audio_policy,
        AudioPolicy::NoMusic | AudioPolicy::MuteAllAudio
    ) {
        let required = brief.audio_priority == ConstraintPriority::Required;
        let audio_count = doc
            .layers
            .iter()
            .flat_map(|l| l.clips.iter())
            .filter(|c| matches!(c.kind, ClipKind::Audio { .. }))
            .count();
        checks.push(RequirementCheckItem {
            check_id: "audio_policy".to_owned(),
            status: if audio_count == 0 {
                CheckStatus::Pass
            } else {
                CheckStatus::Fail
            },
            required,
            target: None,
            expected: "0 audio clips".to_owned(),
            actual: format!("{audio_count} audio clips"),
            message: if audio_count == 0 {
                "音楽・音声なし条件を満たしています".to_owned()
            } else {
                "音楽・音声禁止条件に反して音声クリップが存在します".to_owned()
            },
        });
    }

    // 3) 固定区間（静止・遷移侵入・素材）
    for seg in &brief.fixed_segments {
        let required = seg.priority == ConstraintPriority::Required;
        let Ok(seg_frames) = seconds_to_frames_rational(seg.duration_seconds, fps_num, fps_den)
        else {
            checks.push(RequirementCheckItem {
                check_id: format!("fixed_segment:{}", seg.id),
                status: CheckStatus::Unknown,
                required,
                target: Some(seg.label.clone()),
                expected: format!("{}s", seg.duration_seconds),
                actual: "invalid fps/duration".to_owned(),
                message: "固定区間のフレーム換算に失敗しました".to_owned(),
            });
            continue;
        };
        let (range_start, range_end) = match seg.position {
            SegmentPosition::Start => (0, seg_frames),
            SegmentPosition::End => (actual_total.saturating_sub(seg_frames), actual_total),
            SegmentPosition::FrameRange {
                start_frame,
                end_frame,
            } => (start_frame, end_frame),
        };
        let overlapping_images: Vec<&Clip> = doc
            .layers
            .iter()
            .flat_map(|l| l.clips.iter())
            .filter(|c| matches!(c.kind, ClipKind::Image { .. }))
            .filter(|c| {
                let cs = c.timeline_start.get();
                let ce = cs.saturating_add(c.duration.get());
                cs < range_end && range_start < ce
            })
            .collect();

        if overlapping_images.is_empty() {
            checks.push(RequirementCheckItem {
                check_id: format!("fixed_segment:{}", seg.id),
                status: CheckStatus::Fail,
                required,
                target: Some(seg.label.clone()),
                expected: format!("image in [{range_start}, {range_end})"),
                actual: "0 overlapping image clips".to_owned(),
                message: format!("固定区間「{}」に画像が存在しません", seg.label),
            });
            continue;
        }

        let mut fail_reason: Option<String> = None;
        if let Some(asset_key) = &seg.asset_name_or_id {
            let needle = asset_key.trim().to_ascii_lowercase();
            let has_match = overlapping_images
                .iter()
                .any(|c| clip_asset_label(doc, c).is_some_and(|lbl| lbl.contains(&needle)));
            if !has_match {
                fail_reason = Some(format!(
                    "指定素材 `{asset_key}` が固定区間に配置されていません"
                ));
            }
        }
        if fail_reason.is_none() && seg.forbid_transition_intrusion && overlapping_images.len() > 1
        {
            fail_reason = Some(format!(
                "固定区間内に他の画像クリップ/遷移が侵入しています（重複 {} 件）",
                overlapping_images.len()
            ));
        }
        if fail_reason.is_none() && seg.forbid_motion {
            for clip in &overlapping_images {
                if let ClipKind::Image { visual, .. } = &clip.kind {
                    let is_still = param_is_static(&visual.x)
                        && param_is_static(&visual.y)
                        && param_is_static(&visual.scale_x)
                        && param_is_static(&visual.scale_y)
                        && param_is_static(&visual.rotation_deg)
                        && param_is_static(&visual.opacity);
                    if !is_still {
                        fail_reason = Some(format!(
                            "静止指定の固定区間クリップ `{}` に動きまたはフェードが含まれています",
                            clip.id
                        ));
                        break;
                    }
                }
            }
        }

        checks.push(RequirementCheckItem {
            check_id: format!("fixed_segment:{}", seg.id),
            status: if fail_reason.is_none() {
                CheckStatus::Pass
            } else {
                CheckStatus::Fail
            },
            required,
            target: Some(seg.label.clone()),
            expected: format!("[{range_start}, {range_end})"),
            actual: format!("{} overlapping image(s)", overlapping_images.len()),
            message: fail_reason
                .unwrap_or_else(|| format!("固定区間「{}」を満たしています", seg.label)),
        });
    }

    // 4) 素材制約（禁止・必須）
    let all_clip_assets: Vec<(String, String)> = doc
        .layers
        .iter()
        .flat_map(|l| l.clips.iter())
        .filter_map(|c| clip_asset_label(doc, c).map(|lbl| (c.id.to_string(), lbl)))
        .collect();
    for constraint in &brief.asset_constraints {
        let needle = constraint.asset_key.trim().to_ascii_lowercase();
        if needle.is_empty() {
            continue;
        }
        let required = constraint.priority == ConstraintPriority::Required;
        let matches: Vec<&str> = all_clip_assets
            .iter()
            .filter(|(_, lbl)| lbl.contains(&needle))
            .map(|(cid, _)| cid.as_str())
            .collect();
        match constraint.rule {
            AssetRule::Forbidden => {
                checks.push(RequirementCheckItem {
                    check_id: format!("forbidden_asset:{needle}"),
                    status: if matches.is_empty() {
                        CheckStatus::Pass
                    } else {
                        CheckStatus::Fail
                    },
                    required,
                    target: Some(constraint.asset_key.clone()),
                    expected: "0 clips".to_owned(),
                    actual: format!("{} clip(s)", matches.len()),
                    message: if matches.is_empty() {
                        "禁止素材は含まれていません".to_owned()
                    } else {
                        format!("禁止素材 `{}` が使用されています", constraint.asset_key)
                    },
                });
            }
            AssetRule::MustInclude => {
                checks.push(RequirementCheckItem {
                    check_id: format!("required_asset:{needle}"),
                    status: if matches.is_empty() {
                        CheckStatus::Fail
                    } else {
                        CheckStatus::Pass
                    },
                    required,
                    target: Some(constraint.asset_key.clone()),
                    expected: ">= 1 clip".to_owned(),
                    actual: format!("{} clip(s)", matches.len()),
                    message: if matches.is_empty() {
                        format!("必須素材 `{}` が欠落しています", constraint.asset_key)
                    } else {
                        "必須素材が含まれています".to_owned()
                    },
                });
            }
        }
    }

    // 5) 手動編集保護
    let all_clip_ids: HashSet<String> = doc
        .layers
        .iter()
        .flat_map(|l| l.clips.iter())
        .map(|c| c.id.to_string())
        .collect();
    for protected_id in &brief.manual_protection.protected_clip_ids {
        let ok = all_clip_ids.contains(protected_id);
        checks.push(RequirementCheckItem {
            check_id: format!("protected_clip:{protected_id}"),
            status: if ok {
                CheckStatus::Pass
            } else {
                CheckStatus::Fail
            },
            required: true,
            target: Some(protected_id.clone()),
            expected: "present".to_owned(),
            actual: if ok { "present" } else { "missing" }.to_owned(),
            message: if ok {
                "保護クリップが維持されています".to_owned()
            } else {
                format!("保護対象クリップ `{protected_id}` が削除されています")
            },
        });
    }
    let all_subtitle_texts: Vec<&str> = doc
        .layers
        .iter()
        .flat_map(|l| l.clips.iter())
        .filter_map(|c| match &c.kind {
            ClipKind::Subtitle(sub) => Some(sub.text.as_str()),
            _ => None,
        })
        .collect();
    for protected_text in &brief.manual_protection.protected_subtitle_texts {
        let ok = all_subtitle_texts.contains(&protected_text.as_str());
        checks.push(RequirementCheckItem {
            check_id: "protected_subtitle".to_owned(),
            status: if ok {
                CheckStatus::Pass
            } else {
                CheckStatus::Fail
            },
            required: true,
            target: Some(protected_text.clone()),
            expected: "unchanged subtitle".to_owned(),
            actual: if ok { "present" } else { "missing_or_modified" }.to_owned(),
            message: if ok {
                "保護字幕が維持されています".to_owned()
            } else {
                format!("保護対象字幕「{protected_text}」が改変または削除されています")
            },
        });
    }

    let failed_required_count = checks
        .iter()
        .filter(|c| c.required && c.status == CheckStatus::Fail)
        .count();
    let unknown_required_count = checks
        .iter()
        .filter(|c| c.required && c.status == CheckStatus::Unknown)
        .count();

    RequirementVerificationReport {
        brief_version: brief.version,
        passed_required: failed_required_count == 0 && unknown_required_count == 0,
        failed_required_count,
        unknown_required_count,
        checks,
    }
}

/// ホストツール `validate_creative_brief` 実行本体。
///
/// # Errors
///
/// 引数の `brief` デシリアライズ失敗時にエラーを返す。
pub fn execute_validate_creative_brief(
    args: &Value,
    ctx: &ToolExecutionContext<'_>,
) -> Result<Value, String> {
    let brief: CreativeBrief = if let Some(b_val) = args.get("brief") {
        serde_json::from_value(b_val.clone()).map_err(|e| format!("invalid creative brief: {e}"))?
    } else if let Some(hosted) = ctx.confirmed_brief {
        hosted.clone()
    } else {
        return Err(
            "validate_creative_brief requires `brief` or a host-confirmed brief".to_owned(),
        );
    };
    let available_assets: Vec<String> = args
        .get("available_asset_keys")
        .and_then(Value::as_array)
        .map_or_else(
            || {
                ctx.sandbox
                    .draft_document()
                    .assets
                    .iter()
                    .map(|a| a.name.clone())
                    .collect()
            },
            |arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            },
        );
    let doc = ctx.sandbox.draft_document();
    let report = validate_creative_brief(
        &brief,
        &available_assets,
        doc.fps.numerator(),
        doc.fps.denominator(),
    );
    serde_json::to_value(&report).map_err(|e| e.to_string())
}

/// ホストツール `verify_user_requirements` 実行本体。
///
/// # Errors
///
/// ホスト確定要件が未設定、またはシリアライズ失敗時にエラーを返す。
pub fn execute_verify_user_requirements(
    _args: &Value,
    ctx: &ToolExecutionContext<'_>,
) -> Result<Value, String> {
    let Some(brief) = ctx.confirmed_brief else {
        return Ok(json!({
            "brief_version": 0,
            "passed_required": true,
            "failed_required_count": 0,
            "unknown_required_count": 0,
            "checks": [],
            "note": "no host-confirmed CreativeBrief registered"
        }));
    };
    let report = verify_document_against_brief(
        ctx.sandbox.draft_document(),
        Some(ctx.sandbox.base_document()),
        brief,
    );
    serde_json::to_value(&report).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ids::{AssetId, ClipId, LayerId};
    use crate::core::time::{FrameCount, FrameIndex, FrameRate};
    use crate::media::visual_properties::VisualProperties;
    use crate::timeline::document::{Asset, AssetKind, AssetPath, AssetStatus, Layer};

    fn make_wedding_brief() -> CreativeBrief {
        CreativeBrief {
            version: 1,
            purpose: "wedding_profile".to_owned(),
            audience: "guests".to_owned(),
            platform: "hall_screen".to_owned(),
            aspect_ratio: Some("16:9".to_owned()),
            discretion: CreativeDiscretion::Balanced,
            target_duration_seconds: Some(180.0),
            duration_priority: ConstraintPriority::Required,
            audio_policy: AudioPolicy::NoMusic,
            audio_priority: ConstraintPriority::Required,
            fixed_segments: vec![FixedSegmentConstraint {
                id: "ending_group".to_owned(),
                label: "末尾集合写真".to_owned(),
                position: SegmentPosition::End,
                duration_seconds: 10.0,
                asset_name_or_id: Some("group_photo".to_owned()),
                forbid_motion: true,
                forbid_transition_intrusion: true,
                priority: ConstraintPriority::Required,
                evidence: ConstraintEvidence {
                    source: EvidenceSource::UserMessage,
                    quote: "最後の10秒は集合写真を静止".to_owned(),
                },
            }],
            asset_constraints: vec![AssetConstraint {
                asset_key: "forbidden_ex".to_owned(),
                rule: AssetRule::Forbidden,
                priority: ConstraintPriority::Required,
                evidence: ConstraintEvidence::default(),
            }],
            ..CreativeBrief::default()
        }
    }

    #[test]
    fn rational_fps_conversion_handles_30_and_ntsc_30000_1001() -> Result<(), String> {
        assert_eq!(seconds_to_frames_rational(180.0, 30, 1)?, 5400);
        assert_eq!(seconds_to_frames_rational(10.0, 30, 1)?, 300);
        assert_eq!(seconds_to_frames_rational(180.0, 30_000, 1001)?, 5395);
        assert_eq!(seconds_to_frames_rational(10.0, 30_000, 1001)?, 300);
        assert!(seconds_to_frames_rational(-1.0, 30, 1).is_err());
        Ok(())
    }

    #[test]
    fn validate_detects_100_photos_times_4s_shortage_of_220s() {
        let brief = CreativeBrief {
            target_duration_seconds: Some(180.0),
            min_seconds_per_photo: Some(4.0),
            forbid_simultaneous_photos: true,
            ..CreativeBrief::default()
        };
        let assets: Vec<String> = (0..100).map(|i| format!("photo_{i:03}.jpg")).collect();
        let report = validate_creative_brief(&brief, &assets, 30, 1);
        assert!(!report.valid);
        assert_eq!(report.shortage_seconds, Some(220.0));
        assert_eq!(report.shortage_frames, Some(6600));
        assert!(!report.clarification_candidates.is_empty());
    }

    #[test]
    fn verify_accepts_valid_3min_wedding_and_rejects_motion_intrusion() -> Result<(), String> {
        let mut doc = ProjectDocument::new("wedding_ok");
        doc.fps = FrameRate::new(30, 1).map_err(|e| e.to_string())?;
        let main_id = AssetId::new("a_main").map_err(|e| e.to_string())?;
        let group_id = AssetId::new("a_group").map_err(|e| e.to_string())?;
        doc.assets.push(Asset {
            id: main_id.clone(),
            name: "main.jpg".to_owned(),
            path: AssetPath::from_absolute("/tmp/main.jpg"),
            kind: AssetKind::Image {
                width: 1920,
                height: 1080,
            },
            status: AssetStatus::Available,
        });
        doc.assets.push(Asset {
            id: group_id.clone(),
            name: "group_photo.jpg".to_owned(),
            path: AssetPath::from_absolute("/tmp/group_photo.jpg"),
            kind: AssetKind::Image {
                width: 1920,
                height: 1080,
            },
            status: AssetStatus::Available,
        });
        let mut layer = Layer::new(LayerId::new("l_main").map_err(|e| e.to_string())?, "Main");
        layer.clips.push(Clip {
            id: ClipId::new("c_main").map_err(|e| e.to_string())?,
            name: "Main".to_owned(),
            timeline_start: FrameIndex::new(0),
            duration: FrameCount::new(5100).map_err(|e| e.to_string())?,
            effect_offset_frames: 0,
            effect_duration_frames: None,
            midpoints: Vec::new(),
            kind: ClipKind::Image {
                asset_id: main_id,
                visual: VisualProperties::default(),
            },
        });
        layer.clips.push(Clip {
            id: ClipId::new("c_group").map_err(|e| e.to_string())?,
            name: "Group".to_owned(),
            timeline_start: FrameIndex::new(5100),
            duration: FrameCount::new(300).map_err(|e| e.to_string())?,
            effect_offset_frames: 0,
            effect_duration_frames: None,
            midpoints: Vec::new(),
            kind: ClipKind::Image {
                asset_id: group_id,
                visual: VisualProperties::default(),
            },
        });
        doc.layers.push(layer);

        let brief = make_wedding_brief();
        let ok_report = verify_document_against_brief(&doc, None, &brief);
        assert!(ok_report.passed_required, "{}", ok_report.failure_summary());

        // 末尾集合写真にズームアニメを混入させると必須違反
        if let ClipKind::Image { visual, .. } = &mut doc.layers[0].clips[1].kind {
            visual.scale_x = AnimatedParameter::Easing {
                start_value: 1.0,
                end_value: 1.1,
                curve: crate::core::animation::EasingCurve::Linear,
                extrapolation: crate::core::animation::ExtrapolationMode::Clamp,
            };
        }
        let bad_report = verify_document_against_brief(&doc, None, &brief);
        assert!(!bad_report.passed_required);
        Ok(())
    }
}
