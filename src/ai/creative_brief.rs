//! 019 Q1: 制作要件 (`CreativeBrief`) の確定・矛盾検証・必須条件照合モジュール。
//!
//! AI の提案やメモリ更新パッチでユーザーの確定条件が上書きされないよう、
//! ホストが保有する [`CreativeBrief`] を正本として有理数 fps で検証します。

use std::collections::HashMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ai::toolbox::ToolExecutionContext;
use crate::core::animation::AnimatedParameter;
use crate::timeline::document::{AssetKind, Clip, ClipKind, ProjectDocument};

const MAX_RATIONAL_FRAMES: f64 = 1e15;

/// AI の表現裁量（承認モード `Manual` / `Autopilot` とは独立）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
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
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ConstraintEvidence {
    /// 根拠元種別。
    pub source: EvidenceSource,
    /// 根拠テキスト引用。
    pub quote: String,
}

/// 音声・BGM ポリシー。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AudioPolicy {
    /// 音楽・BGM の利用を許可する。
    #[default]
    AllowMusic,
    /// BGM 音楽の追加を禁止する（音声専用クリップ不可、動画素材音声は許容）。
    NoMusic,
    /// 全音声を禁止する（未ミュートの音声クリップおよび未ミュート動画音声が不可）。
    MuteAllAudio,
}

/// 固定区間の配置位置指定。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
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
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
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
    /// 区間内での移動・ズーム・回転・アンカー・色調アニメーションを禁止するか。
    #[serde(default)]
    pub forbid_motion: bool,
    /// 他画像・動画やクロスフェードの侵入を禁止するか（同一素材の同区間ぼかし背景コピーは許容）。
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AssetRule {
    /// 必ず使用する素材。
    MustInclude,
    /// 使用を禁止する素材。
    Forbidden,
}

/// 素材単位の制約。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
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
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ManualEditProtection {
    /// 削除・改変してはいけないクリップ ID 一覧。
    #[serde(default)]
    pub protected_clip_ids: Vec<String>,
    /// 改変・削除してはいけない確定字幕テキスト一覧。
    #[serde(default)]
    pub protected_subtitle_texts: Vec<String>,
}

/// 任意の追加制作条件項目。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct BriefConstraintItem {
    /// 安定した条件 ID。
    pub id: String,
    /// 対象範囲（例: `"max_subtitle_clips"`, `"min_subtitle_font_size"`）。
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
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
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
    /// 希望画面比率（例: `"16:9"`, `"9:16"`, `"1:1"`）。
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
    /// 判定不能（情報不足・未解析・未対応条件）。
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
/// 非有限値・負数・上界超過（`> 1e15` フレーム）・`fps_num == 0` / `fps_den == 0` の場合にエラーを返す。
pub fn seconds_to_frames_rational(seconds: f64, fps_num: u32, fps_den: u32) -> Result<u64, String> {
    if !seconds.is_finite() || seconds < 0.0 {
        return Err(format!("seconds must be finite and >= 0 (got {seconds})"));
    }
    if fps_num == 0 || fps_den == 0 {
        return Err(format!("invalid fps {fps_num}/{fps_den}"));
    }
    let frames = (seconds * f64::from(fps_num) / f64::from(fps_den)).round();
    if !frames.is_finite() || frames < 0.0 || frames > MAX_RATIONAL_FRAMES {
        return Err(format!(
            "converted frame count is invalid or out of range: {frames}"
        ));
    }
    // frames は [0.0, MAX_RATIONAL_FRAMES] の有限整数に丸め済み
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Ok(frames as u64)
}

/// 制作要件の矛盾・欠落・尺不足・候補ゼロを事前検証する。
#[must_use]
// 必須/禁止部分一致競合・固定区間素材競合・候補ゼロ・非有限値・固定区間超過・枚数×最小秒数を一括で整合判定するため許容
#[allow(clippy::too_many_lines)]
pub fn validate_creative_brief(
    brief: &CreativeBrief,
    available_asset_keys: &[String],
    fps_num: u32,
    fps_den: u32,
) -> BriefValidationReport {
    let mut conflicts = Vec::new();
    let mut clarifications = Vec::new();
    let mut max_shortage_sec: Option<f64> = None;

    // 1) 必須・禁止の同一および部分一致競合検出
    let mut must_keys = Vec::new();
    let mut forbid_keys = Vec::new();
    for item in &brief.asset_constraints {
        let key = item.asset_key.trim().to_ascii_lowercase();
        if key.is_empty() {
            continue;
        }
        match item.rule {
            AssetRule::MustInclude => must_keys.push(key),
            AssetRule::Forbidden => forbid_keys.push(key),
        }
    }
    for must in &must_keys {
        for forbid in &forbid_keys {
            if must == forbid || must.contains(forbid.as_str()) || forbid.contains(must.as_str()) {
                conflicts.push(format!(
                    "必須素材 `{must}` と禁止素材 `{forbid}` が競合しています"
                ));
                clarifications.push(ClarificationCandidate {
                    id: format!("asset_conflict_{must}_{forbid}"),
                    target: format!("{must} / {forbid}"),
                    reason: "必須素材と禁止素材の指定が重複・競合しています".to_owned(),
                    options: vec!["必須として残す".to_owned(), "禁止として除外する".to_owned()],
                });
            }
        }
    }

    // 2) 固定区間指定素材と Forbidden の競合検出 + 秒数の妥当性検証
    let mut fixed_total_sec = 0.0_f64;
    for seg in &brief.fixed_segments {
        if !seg.duration_seconds.is_finite() || seg.duration_seconds <= 0.0 {
            conflicts.push(format!(
                "固定区間「{}」の秒数が不正です ({})",
                seg.label, seg.duration_seconds
            ));
        } else {
            fixed_total_sec += seg.duration_seconds;
        }
        if let Some(ref seg_asset) = seg.asset_name_or_id {
            let needle = seg_asset.trim().to_ascii_lowercase();
            if !needle.is_empty() {
                for forbid in &forbid_keys {
                    if needle == *forbid
                        || needle.contains(forbid.as_str())
                        || forbid.contains(needle.as_str())
                    {
                        conflicts.push(format!(
                            "固定区間「{}」の指定素材 `{seg_asset}` が禁止素材 `{forbid}` と競合しています",
                            seg.label
                        ));
                        clarifications.push(ClarificationCandidate {
                            id: format!("fixed_asset_conflict_{}", seg.id),
                            target: seg.label.clone(),
                            reason: format!("固定区間の素材 `{seg_asset}` が禁止指定 `{forbid}` と競合しています"),
                            options: vec![
                                "固定区間の素材として許可する".to_owned(),
                                "別の素材へ差し替える".to_owned(),
                            ],
                        });
                    }
                }
            }
        }
    }

    // 3) 禁止素材除外後に利用可能候補がゼロにならないか確認
    let allowed_count = available_asset_keys
        .iter()
        .filter(|a| {
            let low = a.to_ascii_lowercase();
            !forbid_keys.iter().any(|fk| low.contains(fk.as_str()))
        })
        .count();
    if !available_asset_keys.is_empty() && allowed_count == 0 {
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

    // 4) 目標総尺と固定区間超過・写真枚数尺不足の検証
    if let Some(target_sec) = brief.target_duration_seconds {
        if !target_sec.is_finite() || target_sec <= 0.0 {
            conflicts.push(format!("目標総尺が不正です ({target_sec})"));
        } else {
            if fixed_total_sec > target_sec + 1e-6 {
                let diff_sec = fixed_total_sec - target_sec;
                max_shortage_sec = Some(max_shortage_sec.map_or(diff_sec, |c| c.max(diff_sec)));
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

            if brief.forbid_simultaneous_photos
                && let Some(min_per_photo) = brief.min_seconds_per_photo
                && min_per_photo.is_finite()
                && min_per_photo > 0.0
            {
                let allowed_count_u32 = u32::try_from(allowed_count).unwrap_or(u32::MAX);
                let required_sec = f64::from(allowed_count_u32) * min_per_photo;
                if required_sec > target_sec + 1e-6 {
                    let diff_sec = required_sec - target_sec;
                    max_shortage_sec = Some(max_shortage_sec.map_or(diff_sec, |c| c.max(diff_sec)));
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
    }

    let shortage_frames =
        max_shortage_sec.and_then(|s| seconds_to_frames_rational(s, fps_num, fps_den).ok());

    BriefValidationReport {
        valid: conflicts.is_empty(),
        conflicts,
        shortage_seconds: max_shortage_sec,
        shortage_frames,
        clarification_candidates: clarifications,
    }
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
        AnimatedParameter::Constant { value } => value.is_finite(),
        AnimatedParameter::Easing {
            start_value,
            end_value,
            ..
        } => {
            start_value.is_finite()
                && end_value.is_finite()
                && (start_value - end_value).abs() < 1e-6
        }
        AnimatedParameter::Keyframes { keyframes, .. } => {
            let Some(first) = keyframes.first() else {
                return false;
            };
            first.value.is_finite()
                && keyframes
                    .iter()
                    .all(|kf| kf.value.is_finite() && (kf.value - first.value).abs() < 1e-6)
        }
        AnimatedParameter::Expression { .. } => false,
    }
}

fn visual_is_static(visual: &crate::media::visual_properties::VisualProperties) -> bool {
    param_is_static(&visual.x)
        && param_is_static(&visual.y)
        && param_is_static(&visual.scale_x)
        && param_is_static(&visual.scale_y)
        && param_is_static(&visual.rotation_deg)
        && param_is_static(&visual.anchor_x)
        && param_is_static(&visual.anchor_y)
        && param_is_static(&visual.opacity)
        && param_is_static(&visual.brightness)
        && param_is_static(&visual.contrast)
        && param_is_static(&visual.saturation)
        && param_is_static(&visual.hue_deg)
        && param_is_static(&visual.gamma)
}

fn covers_interval_completely(
    mut spans: Vec<(u64, u64)>,
    range_start: u64,
    range_end: u64,
) -> bool {
    if range_start >= range_end || spans.is_empty() {
        return false;
    }
    spans.sort_unstable();
    let mut covered_until = range_start;
    for (s, e) in spans {
        if s > covered_until {
            return false;
        }
        if e > covered_until {
            covered_until = e;
            if covered_until >= range_end {
                return true;
            }
        }
    }
    covered_until >= range_end
}

fn parse_aspect_ratio(raw: &str) -> Option<f64> {
    let trimmed = raw.trim();
    let (w_str, h_str) = trimmed.split_once(':')?;
    let w: f64 = w_str.trim().parse().ok()?;
    let h: f64 = h_str.trim().parse().ok()?;
    if w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0 {
        Some(w / h)
    } else {
        None
    }
}

/// タイムライン文書をホスト所有の [`CreativeBrief`] と全件照合する。
#[must_use]
// 総尺・画面比率・音声ポリシー・固定区間連続カバー/侵入/静止・素材制約・手動保護・追加制約を1パスで照合するため許容
#[allow(clippy::too_many_lines)]
pub fn verify_document_against_brief(
    doc: &ProjectDocument,
    base_doc: Option<&ProjectDocument>,
    brief: &CreativeBrief,
) -> RequirementVerificationReport {
    let mut checks = Vec::new();
    let fps_num = doc.fps.numerator();
    let fps_den = doc.fps.denominator();
    let actual_total = doc.total_duration_frames();

    // 1) 目標総尺（TimelineLengthMode::Manual を含む doc.total_duration_frames() 基準）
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

    // 2) 希望画面比率
    if let Some(ref ratio_raw) = brief.aspect_ratio
        && !ratio_raw.trim().is_empty()
    {
        let actual_ratio =
            f64::from(doc.resolution.width.get()) / f64::from(doc.resolution.height.get());
        match parse_aspect_ratio(ratio_raw) {
            Some(expected_ratio) => {
                let ok = (actual_ratio - expected_ratio).abs() <= 0.02;
                checks.push(RequirementCheckItem {
                    check_id: "aspect_ratio".to_owned(),
                    status: if ok {
                        CheckStatus::Pass
                    } else {
                        CheckStatus::Fail
                    },
                    required: true,
                    target: Some(ratio_raw.trim().to_owned()),
                    expected: ratio_raw.trim().to_owned(),
                    actual: format!(
                        "{}x{} ({actual_ratio:.3})",
                        doc.resolution.width.get(),
                        doc.resolution.height.get()
                    ),
                    message: if ok {
                        "画面比率を満たしています".to_owned()
                    } else {
                        "タイムライン解像度の画面比率が指定と一致しません".to_owned()
                    },
                });
            }
            None => checks.push(RequirementCheckItem {
                check_id: "aspect_ratio".to_owned(),
                status: CheckStatus::Unknown,
                required: true,
                target: Some(ratio_raw.trim().to_owned()),
                expected: "W:H".to_owned(),
                actual: ratio_raw.clone(),
                message: "画面比率の書式を解釈できません".to_owned(),
            }),
        }
    }

    // 3) 音声ポリシー（NoMusic と MuteAllAudio を明確に区別）
    match brief.audio_policy {
        AudioPolicy::AllowMusic => {}
        AudioPolicy::NoMusic => {
            let required = brief.audio_priority == ConstraintPriority::Required;
            let audio_clip_count = doc
                .layers
                .iter()
                .flat_map(|l| l.clips.iter())
                .filter(|c| matches!(c.kind, ClipKind::Audio { .. }))
                .count();
            checks.push(RequirementCheckItem {
                check_id: "audio_policy".to_owned(),
                status: if audio_clip_count == 0 {
                    CheckStatus::Pass
                } else {
                    CheckStatus::Fail
                },
                required,
                target: None,
                expected: "0 audio-only clips (BGM none)".to_owned(),
                actual: format!("{audio_clip_count} audio clip(s)"),
                message: if audio_clip_count == 0 {
                    "音楽なし条件を満たしています".to_owned()
                } else {
                    "音楽なし条件に反して音声クリップが存在します".to_owned()
                },
            });
        }
        AudioPolicy::MuteAllAudio => {
            let required = brief.audio_priority == ConstraintPriority::Required;
            let mut active_audio_count = 0_usize;
            for layer in &doc.layers {
                for clip in &layer.clips {
                    match &clip.kind {
                        ClipKind::Audio { audio, .. } if !audio.muted && !layer.muted => {
                            active_audio_count += 1;
                        }
                        ClipKind::Video { audio: Some(a), .. } if !a.muted && !layer.muted => {
                            active_audio_count += 1;
                        }
                        _ => {}
                    }
                }
            }
            checks.push(RequirementCheckItem {
                check_id: "audio_policy".to_owned(),
                status: if active_audio_count == 0 {
                    CheckStatus::Pass
                } else {
                    CheckStatus::Fail
                },
                required,
                target: None,
                expected: "0 active audio / unmuted video audio".to_owned(),
                actual: format!("{active_audio_count} active audio source(s)"),
                message: if active_audio_count == 0 {
                    "全音声なし条件を満たしています".to_owned()
                } else {
                    "全音声なし条件に反して有効な音声または未ミュート動画音声が存在します"
                        .to_owned()
                },
            });
        }
    }

    // 4) 固定区間（連続カバー・侵入・静止・素材）
    for seg in &brief.fixed_segments {
        check_fixed_segment(doc, actual_total, fps_num, fps_den, seg, &mut checks);
    }

    // 5) 素材制約（禁止・必須）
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

    // 6) 手動編集保護（base_doc がある場合は完全一致差分も検証）
    check_manual_protection(doc, base_doc, &brief.manual_protection, &mut checks);

    // 7) 追加構造化制約（未対応ターゲットを黙殺せず Unknown とする）
    check_extra_constraints(doc, &brief.extra_constraints, &mut checks);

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

// 固定区間の範囲検証・連続カバー・侵入・静止判定を1関数で完結させて見通すため許容
#[allow(clippy::too_many_lines)]
fn check_fixed_segment(
    doc: &ProjectDocument,
    actual_total: u64,
    fps_num: u32,
    fps_den: u32,
    seg: &FixedSegmentConstraint,
    checks: &mut Vec<RequirementCheckItem>,
) {
    let required = seg.priority == ConstraintPriority::Required;
    let Ok(seg_frames) = seconds_to_frames_rational(seg.duration_seconds, fps_num, fps_den) else {
        checks.push(RequirementCheckItem {
            check_id: format!("fixed_segment:{}", seg.id),
            status: CheckStatus::Unknown,
            required,
            target: Some(seg.label.clone()),
            expected: format!("{}s", seg.duration_seconds),
            actual: "invalid fps/duration".to_owned(),
            message: "固定区間のフレーム換算に失敗しました".to_owned(),
        });
        return;
    };
    let (range_start, range_end) = match seg.position {
        SegmentPosition::Start => (0, seg_frames),
        SegmentPosition::End => {
            if actual_total < seg_frames {
                checks.push(RequirementCheckItem {
                    check_id: format!("fixed_segment:{}", seg.id),
                    status: CheckStatus::Fail,
                    required,
                    target: Some(seg.label.clone()),
                    expected: format!("timeline >= {seg_frames} frames"),
                    actual: format!("{actual_total} frames"),
                    message: format!("総尺が固定区間「{}」の長さより短いです", seg.label),
                });
                return;
            }
            (actual_total - seg_frames, actual_total)
        }
        SegmentPosition::FrameRange {
            start_frame,
            end_frame,
        } => {
            if start_frame >= end_frame {
                checks.push(RequirementCheckItem {
                    check_id: format!("fixed_segment:{}", seg.id),
                    status: CheckStatus::Fail,
                    required,
                    target: Some(seg.label.clone()),
                    expected: "start_frame < end_frame".to_owned(),
                    actual: format!("[{start_frame}, {end_frame})"),
                    message: format!("固定区間「{}」のフレーム範囲が不正です", seg.label),
                });
                return;
            }
            (start_frame, end_frame)
        }
    };

    let overlapping_visuals: Vec<&Clip> = doc
        .layers
        .iter()
        .flat_map(|l| l.clips.iter())
        .filter(|c| matches!(c.kind, ClipKind::Image { .. } | ClipKind::Video { .. }))
        .filter(|c| {
            let cs = c.timeline_start.get();
            let ce = cs.saturating_add(c.duration.get());
            cs < range_end && range_start < ce
        })
        .collect();

    let needle = seg
        .asset_name_or_id
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());

    let target_images: Vec<&Clip> = overlapping_visuals
        .iter()
        .copied()
        .filter(|c| matches!(c.kind, ClipKind::Image { .. }))
        .filter(|c| {
            needle
                .as_deref()
                .is_none_or(|n| clip_asset_label(doc, c).is_some_and(|lbl| lbl.contains(n)))
        })
        .collect();

    let target_spans: Vec<(u64, u64)> = target_images
        .iter()
        .map(|c| {
            let cs = c.timeline_start.get();
            let ce = cs.saturating_add(c.duration.get());
            (cs.max(range_start), ce.min(range_end))
        })
        .collect();

    let mut fail_reason: Option<String> = None;
    if target_images.is_empty() {
        fail_reason = Some(match needle {
            Some(_) => format!(
                "指定素材 `{}` が固定区間「{}」に配置されていません",
                seg.asset_name_or_id.as_deref().unwrap_or(""),
                seg.label
            ),
            None => format!("固定区間「{}」に画像が存在しません", seg.label),
        });
    } else if !covers_interval_completely(target_spans, range_start, range_end) {
        fail_reason = Some(format!(
            "固定区間「{}」[{range_start}, {range_end}) 全体が対象画像で連続カバーされていません",
            seg.label
        ));
    }

    if fail_reason.is_none() && seg.forbid_transition_intrusion {
        // 固定区間全体を単独で覆う代表クリップから単一の (asset_id, (start, end)) を確定する。
        // ぼかし背景コピー（同一アセット・同一区間）のみ例外許容し、別画像・動画・別区間重なりは侵入とみなす。
        let primary = target_images.iter().find_map(|c| {
            let cs = c.timeline_start.get();
            let ce = cs.saturating_add(c.duration.get());
            if cs <= range_start
                && ce >= range_end
                && let ClipKind::Image { asset_id, .. } = &c.kind
            {
                Some((asset_id.as_str(), (cs, ce)))
            } else {
                None
            }
        });

        if let Some((primary_asset, primary_bounds)) = primary {
            for clip in &overlapping_visuals {
                match &clip.kind {
                    ClipKind::Video { .. } => {
                        fail_reason = Some(format!(
                            "固定区間「{}」に動画クリップ `{}` が侵入しています",
                            seg.label, clip.id
                        ));
                        break;
                    }
                    ClipKind::Image { asset_id, .. } => {
                        let bounds = (
                            clip.timeline_start.get(),
                            clip.timeline_start
                                .get()
                                .saturating_add(clip.duration.get()),
                        );
                        let is_same_backdrop =
                            asset_id.as_str() == primary_asset && bounds == primary_bounds;
                        if !is_same_backdrop {
                            fail_reason = Some(format!(
                                "固定区間「{}」に別画像または遷移 `{}` が侵入しています",
                                seg.label, clip.id
                            ));
                            break;
                        }
                    }
                    _ => {}
                }
            }
        } else {
            fail_reason = Some(format!(
                "固定区間「{}」[{range_start}, {range_end}) を単独で覆う画像がなく、複数クリップまたは遷移が侵入しています",
                seg.label
            ));
        }
    }

    if fail_reason.is_none() && seg.forbid_motion {
        for clip in &target_images {
            if let ClipKind::Image { visual, .. } = &clip.kind
                && !visual_is_static(visual)
            {
                fail_reason = Some(format!(
                    "静止指定の固定区間クリップ `{}` に動き・フェード・非有限値が含まれています",
                    clip.id
                ));
                break;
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
        actual: format!("{} target image(s)", target_images.len()),
        message: fail_reason
            .unwrap_or_else(|| format!("固定区間「{}」を満たしています", seg.label)),
    });
}

fn check_manual_protection(
    doc: &ProjectDocument,
    base_doc: Option<&ProjectDocument>,
    protection: &ManualEditProtection,
    checks: &mut Vec<RequirementCheckItem>,
) {
    let cur_clips: HashMap<String, (&str, &Clip)> = doc
        .layers
        .iter()
        .flat_map(|l| {
            l.clips
                .iter()
                .map(move |c| (c.id.to_string(), (l.id.as_str(), c)))
        })
        .collect();
    let base_clips: Option<HashMap<String, (&str, &Clip)>> = base_doc.map(|b| {
        b.layers
            .iter()
            .flat_map(|l| {
                l.clips
                    .iter()
                    .map(move |c| (c.id.to_string(), (l.id.as_str(), c)))
            })
            .collect()
    });

    for protected_id in &protection.protected_clip_ids {
        let (status, actual, message) = match cur_clips.get(protected_id) {
            None => (
                CheckStatus::Fail,
                "missing".to_owned(),
                format!("保護対象クリップ `{protected_id}` が削除されています"),
            ),
            Some(&(cur_layer, cur_clip)) => {
                if let Some((base_layer, base_clip)) = base_clips
                    .as_ref()
                    .and_then(|map| map.get(protected_id).copied())
                {
                    if cur_layer == base_layer && cur_clip == base_clip {
                        (
                            CheckStatus::Pass,
                            "unchanged".to_owned(),
                            "保護クリップが改変されず維持されています".to_owned(),
                        )
                    } else {
                        (
                            CheckStatus::Fail,
                            "modified".to_owned(),
                            format!("保護対象クリップ `{protected_id}` が改変されています"),
                        )
                    }
                } else {
                    (
                        CheckStatus::Pass,
                        "present".to_owned(),
                        "保護クリップが維持されています".to_owned(),
                    )
                }
            }
        };
        checks.push(RequirementCheckItem {
            check_id: format!("protected_clip:{protected_id}"),
            status,
            required: true,
            target: Some(protected_id.clone()),
            expected: "unchanged".to_owned(),
            actual,
            message,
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
    for (idx, protected_text) in protection.protected_subtitle_texts.iter().enumerate() {
        let ok = all_subtitle_texts.contains(&protected_text.as_str());
        checks.push(RequirementCheckItem {
            check_id: format!("protected_subtitle:{idx}"),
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
}

fn check_extra_constraints(
    doc: &ProjectDocument,
    extras: &[BriefConstraintItem],
    checks: &mut Vec<RequirementCheckItem>,
) {
    for item in extras {
        let required = item.priority == ConstraintPriority::Required;
        match item.target.as_str() {
            "max_subtitle_clips" => {
                if let Some(max_count) = item.value.as_u64() {
                    let actual = doc
                        .layers
                        .iter()
                        .flat_map(|l| l.clips.iter())
                        .filter(|c| matches!(c.kind, ClipKind::Subtitle(_)))
                        .count() as u64;
                    checks.push(RequirementCheckItem {
                        check_id: format!("extra:{}", item.id),
                        status: if actual <= max_count {
                            CheckStatus::Pass
                        } else {
                            CheckStatus::Fail
                        },
                        required,
                        target: Some(item.target.clone()),
                        expected: format!("<= {max_count}"),
                        actual: actual.to_string(),
                        message: if actual <= max_count {
                            "字幕件数上限を満たしています".to_owned()
                        } else {
                            "字幕件数が上限を超過しています".to_owned()
                        },
                    });
                } else {
                    checks.push(RequirementCheckItem {
                        check_id: format!("extra:{}", item.id),
                        status: CheckStatus::Unknown,
                        required,
                        target: Some(item.target.clone()),
                        expected: "integer".to_owned(),
                        actual: item.value.to_string(),
                        message: "max_subtitle_clips の値が整数ではありません".to_owned(),
                    });
                }
            }
            other => {
                checks.push(RequirementCheckItem {
                    check_id: format!("extra:{}", item.id),
                    status: CheckStatus::Unknown,
                    required,
                    target: Some(other.to_owned()),
                    expected: item.value.to_string(),
                    actual: "unsupported_constraint_target".to_owned(),
                    message: format!("未対応の追加制約 `{other}` は自動検証できません"),
                });
            }
        }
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
    let brief: CreativeBrief = if let Some(b_val) = args.get("brief").filter(|v| !v.is_null()) {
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
                    .filter(|a| matches!(a.kind, AssetKind::Image { .. }))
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
        return Err(
            "verify_user_requirements: no host-confirmed CreativeBrief is registered".to_owned(),
        );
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
    use crate::core::time::{FrameCount, FrameIndex, FrameRate, PlaybackRate, RationalDuration};
    use crate::media::visual_properties::VisualProperties;
    use crate::timeline::document::{
        Asset, AssetPath, AssetStatus, AudioProperties, Layer, TimelineLengthMode,
    };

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
    fn rational_fps_conversion_handles_30_ntsc_and_overflow() -> Result<(), String> {
        assert_eq!(seconds_to_frames_rational(180.0, 30, 1)?, 5400);
        assert_eq!(seconds_to_frames_rational(10.0, 30, 1)?, 300);
        assert_eq!(seconds_to_frames_rational(180.0, 30_000, 1001)?, 5395);
        assert_eq!(seconds_to_frames_rational(10.0, 30_000, 1001)?, 300);
        assert!(seconds_to_frames_rational(-1.0, 30, 1).is_err());
        assert!(seconds_to_frames_rational(1e30, 30, 1).is_err());
        Ok(())
    }

    #[test]
    fn validate_detects_shortage_conflicts_and_invalid_durations() {
        let brief = CreativeBrief {
            target_duration_seconds: Some(180.0),
            min_seconds_per_photo: Some(4.0),
            forbid_simultaneous_photos: true,
            fixed_segments: vec![FixedSegmentConstraint {
                id: "fixed_big".to_owned(),
                label: "長大固定".to_owned(),
                position: SegmentPosition::End,
                duration_seconds: 250.0,
                asset_name_or_id: Some("forbidden_photo.jpg".to_owned()),
                forbid_motion: true,
                forbid_transition_intrusion: true,
                priority: ConstraintPriority::Required,
                evidence: ConstraintEvidence::default(),
            }],
            asset_constraints: vec![
                AssetConstraint {
                    asset_key: "photo_001.jpg".to_owned(),
                    rule: AssetRule::MustInclude,
                    priority: ConstraintPriority::Required,
                    evidence: ConstraintEvidence::default(),
                },
                AssetConstraint {
                    asset_key: "photo_001".to_owned(),
                    rule: AssetRule::Forbidden,
                    priority: ConstraintPriority::Required,
                    evidence: ConstraintEvidence::default(),
                },
                AssetConstraint {
                    asset_key: "forbidden_photo".to_owned(),
                    rule: AssetRule::Forbidden,
                    priority: ConstraintPriority::Required,
                    evidence: ConstraintEvidence::default(),
                },
            ],
            ..CreativeBrief::default()
        };
        let assets: Vec<String> = (0..100).map(|i| format!("photo_{i:03}.jpg")).collect();
        let report = validate_creative_brief(&brief, &assets, 30, 1);
        assert!(!report.valid);
        // 固定区間超過 70s と写真尺不足 (99*4 - 180 = 216s) の最大値とフレーム数が一致すること
        assert_eq!(report.shortage_seconds, Some(216.0));
        assert_eq!(report.shortage_frames, Some(6480));
        assert!(report.conflicts.iter().any(|c| c.contains("競合")));
        assert_ne!(report.clarification_candidates.len(), 0);

        let nan_brief = CreativeBrief {
            target_duration_seconds: Some(f64::NAN),
            ..CreativeBrief::default()
        };
        assert!(!validate_creative_brief(&nan_brief, &assets, 30, 1).valid);
    }

    #[test]
    // M3 の全境界ケース（ぼかし背景・保護改変・音声区別・Manual総尺・extra_constraints）を1シナリオで網羅検証するため許容
    #[allow(clippy::too_many_lines)]
    fn verify_checks_backdrop_coverage_audio_distinction_manual_length_and_protection()
    -> Result<(), String> {
        let mut doc = ProjectDocument::new("wedding_ok");
        doc.fps = FrameRate::new(30, 1).map_err(|e| e.to_string())?;
        let main_id = AssetId::new("a_main").map_err(|e| e.to_string())?;
        let group_id = AssetId::new("a_group").map_err(|e| e.to_string())?;
        let video_id = AssetId::new("a_vid").map_err(|e| e.to_string())?;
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
        doc.assets.push(Asset {
            id: video_id.clone(),
            name: "clip.mp4".to_owned(),
            path: AssetPath::from_absolute("/tmp/clip.mp4"),
            kind: AssetKind::Video {
                has_audio: true,
                default_fps: None,
                duration_frames: None,
                width: Some(1920),
                height: Some(1080),
                source_duration: RationalDuration::new(10, 1).map_err(|e| e.to_string())?,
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
                asset_id: group_id.clone(),
                visual: VisualProperties::default(),
            },
        });
        doc.layers.push(layer);

        // 同一素材・同一区間のぼかし背景コピーは侵入として誤検知されない
        let mut bg_layer = Layer::new(LayerId::new("l_bg").map_err(|e| e.to_string())?, "Backdrop");
        bg_layer.clips.push(Clip {
            id: ClipId::new("c_group_bg").map_err(|e| e.to_string())?,
            name: "Group BG".to_owned(),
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
        doc.layers.push(bg_layer);

        let mut brief = make_wedding_brief();
        brief.manual_protection.protected_clip_ids = vec!["c_main".to_owned()];
        let base_doc = doc.clone();
        assert!(verify_document_against_brief(&doc, Some(&base_doc), &brief).passed_required);

        // 保護クリップを改変すると Fail
        doc.layers[0].clips[0].name = "Tampered".to_owned();
        let mod_report = verify_document_against_brief(&doc, Some(&base_doc), &brief);
        assert!(!mod_report.passed_required);
        doc.layers[0].clips[0].name = "Main".to_owned();

        // 未ミュート動画音声: NoMusic では Pass、MuteAllAudio では Fail
        let mut vid_layer = Layer::new(LayerId::new("l_vid").map_err(|e| e.to_string())?, "Video");
        vid_layer.clips.push(Clip {
            id: ClipId::new("c_vid").map_err(|e| e.to_string())?,
            name: "V".to_owned(),
            timeline_start: FrameIndex::new(0),
            duration: FrameCount::new(100).map_err(|e| e.to_string())?,
            effect_offset_frames: 0,
            effect_duration_frames: None,
            midpoints: Vec::new(),
            kind: ClipKind::Video {
                asset_id: video_id,
                source_in: RationalDuration::ZERO,
                playback_rate: PlaybackRate::default(),
                preserve_pitch: true,
                visual: VisualProperties::default(),
                audio: Some(AudioProperties::default()),
            },
        });
        doc.layers.push(vid_layer);
        assert!(verify_document_against_brief(&doc, Some(&base_doc), &brief).passed_required);
        brief.audio_policy = AudioPolicy::MuteAllAudio;
        assert!(!verify_document_against_brief(&doc, Some(&base_doc), &brief).passed_required);
        brief.audio_policy = AudioPolicy::NoMusic;

        // Manual 総尺モードで乖離を検出
        doc.timeline_length = TimelineLengthMode::Manual {
            end_frame: FrameCount::new(1000).map_err(|e| e.to_string())?,
        };
        assert!(!verify_document_against_brief(&doc, Some(&base_doc), &brief).passed_required);
        doc.timeline_length = TimelineLengthMode::AutoToLastClip;

        // 未対応 extra_constraints が必須なら Unknown 保留
        brief.extra_constraints.push(BriefConstraintItem {
            id: "x1".to_owned(),
            target: "custom_mood_rule".to_owned(),
            priority: ConstraintPriority::Required,
            value: serde_json::json!("elegant"),
            evidence: ConstraintEvidence::default(),
        });
        let extra_report = verify_document_against_brief(&doc, Some(&base_doc), &brief);
        assert!(!extra_report.passed_required);
        assert_eq!(extra_report.unknown_required_count, 1);

        // NaN / 空 Keyframes / anchor_x アニメーションを static 扱いしないこと
        assert!(!param_is_static(&AnimatedParameter::Constant {
            value: f64::NAN
        }));
        assert!(!param_is_static(&AnimatedParameter::Keyframes {
            keyframes: Vec::new(),
            extrapolation: crate::core::animation::ExtrapolationMode::Clamp,
        }));
        Ok(())
    }

    #[test]
    // 固定区間の侵入判定 4 ケース（ぼかし背景許容・クロスフェード侵入・同キー別素材・同素材分割）を網羅検証するため許容
    #[allow(clippy::too_many_lines)]
    fn fixed_segment_forbid_transition_intrusion_detects_crossfade_and_allows_same_backdrop()
    -> Result<(), String> {
        let make_img_asset = |id: &str, name: &str| -> Result<Asset, String> {
            Ok(Asset {
                id: AssetId::new(id).map_err(|e| e.to_string())?,
                name: name.to_owned(),
                path: AssetPath::from_absolute(format!("/tmp/{name}")),
                kind: AssetKind::Image {
                    width: 1920,
                    height: 1080,
                },
                status: AssetStatus::Available,
            })
        };
        let make_img_clip =
            |id: &str, asset_id: &str, start: u64, dur: u64| -> Result<Clip, String> {
                Ok(Clip {
                    id: ClipId::new(id).map_err(|e| e.to_string())?,
                    name: id.to_owned(),
                    timeline_start: FrameIndex::new(start),
                    duration: FrameCount::new(dur).map_err(|e| e.to_string())?,
                    effect_offset_frames: 0,
                    effect_duration_frames: None,
                    midpoints: Vec::new(),
                    kind: ClipKind::Image {
                        asset_id: AssetId::new(asset_id).map_err(|e| e.to_string())?,
                        visual: VisualProperties::default(),
                    },
                })
            };

        let mut base_doc = ProjectDocument::new("intrusion_test");
        base_doc.fps = FrameRate::new(30, 1).map_err(|e| e.to_string())?;
        base_doc.assets.push(make_img_asset("a_prev", "prev.jpg")?);
        base_doc
            .assets
            .push(make_img_asset("a_group_1", "group_1.jpg")?);
        base_doc
            .assets
            .push(make_img_asset("a_group_2", "group_2.jpg")?);

        let brief_any = CreativeBrief {
            target_duration_seconds: Some(20.0),
            fixed_segments: vec![FixedSegmentConstraint {
                id: "end_static".to_owned(),
                label: "末尾10秒".to_owned(),
                position: SegmentPosition::End,
                duration_seconds: 10.0,
                asset_name_or_id: None,
                forbid_motion: true,
                forbid_transition_intrusion: true,
                priority: ConstraintPriority::Required,
                evidence: ConstraintEvidence::default(),
            }],
            ..CreativeBrief::default()
        };

        // 1) asset_name_or_id: None で単一画像 + 同一アセット・同一区間のぼかし背景コピーは Pass
        let mut ok_doc = base_doc.clone();
        let mut main_layer = Layer::new(LayerId::new("l_main").map_err(|e| e.to_string())?, "Main");
        main_layer
            .clips
            .push(make_img_clip("c_prev", "a_prev", 0, 300)?);
        main_layer
            .clips
            .push(make_img_clip("c_end", "a_group_1", 300, 300)?);
        let mut bg_layer = Layer::new(LayerId::new("l_bg").map_err(|e| e.to_string())?, "Backdrop");
        bg_layer
            .clips
            .push(make_img_clip("c_end_bg", "a_group_1", 300, 300)?);
        ok_doc.layers.push(main_layer);
        ok_doc.layers.push(bg_layer);
        assert!(verify_document_against_brief(&ok_doc, None, &brief_any).passed_required);

        // 2) 別画像のクロスフェード重なり [0, 330) が [300, 600) に侵入すると Fail
        let mut crossfade_doc = base_doc.clone();
        let mut cf_main = Layer::new(LayerId::new("l_main").map_err(|e| e.to_string())?, "Main");
        cf_main
            .clips
            .push(make_img_clip("c_prev", "a_prev", 0, 330)?);
        let mut cf_end = Layer::new(LayerId::new("l_end").map_err(|e| e.to_string())?, "End");
        cf_end
            .clips
            .push(make_img_clip("c_end", "a_group_1", 300, 300)?);
        crossfade_doc.layers.push(cf_main);
        crossfade_doc.layers.push(cf_end);
        assert!(!verify_document_against_brief(&crossfade_doc, None, &brief_any).passed_required);

        // 3) asset_name_or_id: Some("group") でも同キー一致する別アセット 2 枚が重なれば Fail
        let mut brief_group = brief_any.clone();
        brief_group.fixed_segments[0].asset_name_or_id = Some("group".to_owned());
        let mut two_group_doc = base_doc.clone();
        let mut g1_layer = Layer::new(LayerId::new("l_g1").map_err(|e| e.to_string())?, "G1");
        g1_layer
            .clips
            .push(make_img_clip("c_prev", "a_prev", 0, 300)?);
        g1_layer
            .clips
            .push(make_img_clip("c_g1", "a_group_1", 300, 300)?);
        let mut g2_layer = Layer::new(LayerId::new("l_g2").map_err(|e| e.to_string())?, "G2");
        g2_layer
            .clips
            .push(make_img_clip("c_g2", "a_group_2", 300, 300)?);
        two_group_doc.layers.push(g1_layer);
        two_group_doc.layers.push(g2_layer);
        assert!(!verify_document_against_brief(&two_group_doc, None, &brief_group).passed_required);

        // 4) 同一アセットを [300, 450) + [450, 600) に分割した場合は単独カバーなしのため Fail
        let mut split_doc = base_doc;
        let mut sp_layer = Layer::new(LayerId::new("l_main").map_err(|e| e.to_string())?, "Main");
        sp_layer
            .clips
            .push(make_img_clip("c_prev", "a_prev", 0, 300)?);
        sp_layer
            .clips
            .push(make_img_clip("c_s1", "a_group_1", 300, 150)?);
        sp_layer
            .clips
            .push(make_img_clip("c_s2", "a_group_1", 450, 150)?);
        split_doc.layers.push(sp_layer);
        assert!(!verify_document_against_brief(&split_doc, None, &brief_any).passed_required);

        Ok(())
    }

    #[test]
    fn mute_all_audio_respects_audio_clip_and_layer_muted_flags() -> Result<(), String> {
        let mut doc = ProjectDocument::new("mute_audio_test");
        doc.fps = FrameRate::new(30, 1).map_err(|e| e.to_string())?;
        let bgm_id = AssetId::new("a_bgm").map_err(|e| e.to_string())?;
        doc.assets.push(Asset {
            id: bgm_id.clone(),
            name: "bgm.wav".to_owned(),
            path: AssetPath::from_absolute("/tmp/bgm.wav"),
            kind: AssetKind::Audio {
                sample_rate_hz: 48_000,
                channels: 2,
                source_duration: RationalDuration::new(10, 1).map_err(|e| e.to_string())?,
            },
            status: AssetStatus::Available,
        });
        let mut layer = Layer::new(LayerId::new("l_aud").map_err(|e| e.to_string())?, "Audio");
        layer.clips.push(Clip {
            id: ClipId::new("c_bgm").map_err(|e| e.to_string())?,
            name: "BGM".to_owned(),
            timeline_start: FrameIndex::new(0),
            duration: FrameCount::new(300).map_err(|e| e.to_string())?,
            effect_offset_frames: 0,
            effect_duration_frames: None,
            midpoints: Vec::new(),
            kind: ClipKind::Audio {
                asset_id: bgm_id,
                source_in: RationalDuration::ZERO,
                playback_rate: PlaybackRate::default(),
                preserve_pitch: true,
                audio: AudioProperties::default(),
            },
        });
        doc.layers.push(layer);

        let brief = CreativeBrief {
            audio_policy: AudioPolicy::MuteAllAudio,
            ..CreativeBrief::default()
        };

        // 未ミュート音声クリップ -> Fail
        assert!(!verify_document_against_brief(&doc, None, &brief).passed_required);

        // クリップミュート -> Pass
        if let ClipKind::Audio { audio, .. } = &mut doc.layers[0].clips[0].kind {
            audio.muted = true;
        }
        assert!(verify_document_against_brief(&doc, None, &brief).passed_required);

        // レイヤーミュート -> Pass
        if let ClipKind::Audio { audio, .. } = &mut doc.layers[0].clips[0].kind {
            audio.muted = false;
        }
        doc.layers[0].muted = true;
        assert!(verify_document_against_brief(&doc, None, &brief).passed_required);

        Ok(())
    }
}
