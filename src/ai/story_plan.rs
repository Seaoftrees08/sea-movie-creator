//! 019 Q3: 章構成・絵コンテ (`StoryPlan`)・決定論尺配分・シーン単位再生成モジュール。
//!
//! AI は章・シーンの目的、順序、字幕、スタイル ID を提案し、
//! Rust 本体が有理数 FPS で尺配分（固定区間優先 → 最小尺確保 → 重み配分 → 上限再配分 →
//! 剰余順端数配分）と遷移重なりの非二重計上、シーン ID と実クリップ ID の対応付けを担います。

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::Path;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::ai::blueprint::{BgmBlueprintSpec, KenBurnsMotion};
use crate::ai::creative_brief::{
    AssetRule, AudioPolicy, ConstraintPriority, CreativeBrief, seconds_to_frames_rational,
};
use crate::ai::media_inspector::AllowedFolderScope;
use crate::ai::toolbox::ToolExecutionContext;
use crate::core::animation::{AnimatedParameter, EasingCurve, ExtrapolationMode, Keyframe};
use crate::core::color::RgbaColor;
use crate::core::ids::{AssetId, AssetRef, ClipId, ClipRef, LayerId, LayerRef};
use crate::core::time::{FrameCount, FrameIndex};
use crate::media::visual_properties::{SubtitleProperties, TextAlignment, VisualProperties};
use crate::timeline::command::{EditCommand, NewClipKind, NewClipSpec};
use crate::timeline::document::{AssetKind, AssetPath, ClipKind, ProjectDocument};
use crate::timeline::serialization::resolve_existing_asset_path;

const MAX_STORY_SCENES: usize = 1_000;
const MAX_TARGET_DURATION_SECONDS: f64 = 86_400.0;

const fn default_plan_version() -> u64 {
    1
}

const fn default_weight() -> f64 {
    1.0
}

const fn default_overlap_seconds() -> f64 {
    0.8
}

fn default_style_id() -> String {
    "wedding_warm".to_owned()
}

/// 絵コンテの最小単位となる 1 シーン定義。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StoryScene {
    /// 順序変更や部分再生成をまたいで維持される安定したシーン ID。
    pub scene_id: String,
    /// シーンの役割・演出意図。
    #[serde(default)]
    pub purpose: String,
    /// 使用するアセット ID・既存素材名・許可フォルダ内ファイルパス一覧（複数指定時は同時配置対応）。
    #[serde(default)]
    pub asset_paths_or_ids: Vec<String>,
    /// 表示する字幕テキスト（省略・空時は字幕なし）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    /// 確定字幕として保護するか（`true` 時は再生成で本文を書き換えない）。
    #[serde(default)]
    pub subtitle_locked: bool,
    /// 使用素材をロックするか（`true` 時は再生成で素材を差し替えない）。
    #[serde(default)]
    pub asset_locked: bool,
    /// 固定表示秒数（指定時は重み配分より優先して確保）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fixed_duration_seconds: Option<f64>,
    /// 最小表示秒数。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_duration_seconds: Option<f64>,
    /// 最大表示秒数。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_duration_seconds: Option<f64>,
    /// 柔軟区間の配分重み（`> 0.0`、既定 `1.0`）。
    #[serde(default = "default_weight")]
    pub weight: f64,
    /// 写真へ適用するモーション種別。
    #[serde(default)]
    pub motion: KenBurnsMotion,
    /// 隣接シーンからのクロスフェード侵入を禁止するか。
    #[serde(default)]
    pub forbid_transition_intrusion: bool,
    /// シーン単位のスタイル上書き（任意）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style_id: Option<String>,
    /// シーン単位のレイアウト上書き（任意）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout_id: Option<String>,
}

/// シーンを束ねる章定義。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StoryChapter {
    /// 安定した章 ID。
    pub chapter_id: String,
    /// 章タイトル。
    pub title: String,
    /// 章の目的・構成意図。
    #[serde(default)]
    pub purpose: String,
    /// 章全体をロックして再生成対象外にするか。
    #[serde(default)]
    pub locked: bool,
    /// 章に属するシーン一覧。
    #[serde(default)]
    pub scenes: Vec<StoryScene>,
}

/// 動画全体の章構成・絵コンテ仕様。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StoryPlan {
    /// 絵コンテ版番号。
    #[serde(default = "default_plan_version")]
    pub version: u64,
    /// プロジェクト名の上書き（任意）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_name: Option<String>,
    /// 目標総尺（秒）。
    pub target_duration_seconds: f64,
    /// 隣接シーン間のクロスフェード重複秒数（既定 `0.8`）。
    #[serde(default = "default_overlap_seconds")]
    pub transition_overlap_seconds: f64,
    /// 既定のスタイルパック ID（既定 `"wedding_warm"`）。
    #[serde(default = "default_style_id")]
    pub style_id: String,
    /// 明示フォントファミリ（任意）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font_family: Option<String>,
    /// 章一覧。
    #[serde(default)]
    pub chapters: Vec<StoryChapter>,
    /// BGM 音声配置（任意）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bgm: Option<BgmBlueprintSpec>,
}

impl StoryPlan {
    /// すべての章に含まれるシーンを `(chapter, scene)` の順序付き一覧として返す。
    #[must_use]
    pub fn flatten_scenes(&self) -> Vec<(&StoryChapter, &StoryScene)> {
        let mut out = Vec::new();
        for chapter in &self.chapters {
            for scene in &chapter.scenes {
                out.push((chapter, scene));
            }
        }
        out
    }
}

/// 尺配分のみを解決した 1 シーン分の枠情報。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AllocatedSceneSlot {
    /// シーン ID。
    pub scene_id: String,
    /// 重なりを含まない基準スロット開始フレーム。
    pub slot_start_frame: u64,
    /// 重なりを含まない基準スロット終了フレーム（排他的）。
    pub slot_end_frame: u64,
    /// 基準スロットフレーム長（全シーン合計が目標総フレーム数と一致）。
    pub slot_frames: u64,
    /// 遷移重なりを反映した実クリップ開始フレーム。
    pub clip_start_frame: u64,
    /// 遷移重なりを反映した実クリップ尺（フレーム）。
    pub clip_duration_frames: u64,
    /// 先頭フェードイン長（フレーム）。
    pub fade_in_frames: u64,
    /// 末尾フェードアウト長（フレーム）。
    pub fade_out_frames: u64,
}

/// コンパイル済みの 1 シーン配置結果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedScenePlacement {
    /// シーン ID。
    pub scene_id: String,
    /// 所属章 ID。
    pub chapter_id: String,
    /// 基準スロット開始フレーム。
    pub slot_start_frame: u64,
    /// 基準スロット終了フレーム（排他的）。
    pub slot_end_frame: u64,
    /// 基準スロット尺（フレーム）。
    pub slot_frames: u64,
    /// 遷移重なりを反映した実クリップ開始フレーム。
    pub clip_start_frame: u64,
    /// 遷移重なりを反映した実クリップ尺（フレーム）。
    pub clip_duration_frames: u64,
    /// 先頭フェードイン長（フレーム）。
    pub fade_in_frames: u64,
    /// 末尾フェードアウト長（フレーム）。
    pub fade_out_frames: u64,
    /// 紐付いたクリップ ID 一覧。
    pub clip_ids: Vec<String>,
    /// 解決済みアセット ID 一覧。
    pub asset_ids: Vec<String>,
    /// 適用スタイル ID。
    pub style_id: String,
    /// 適用レイアウト ID（任意）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout_id: Option<String>,
}

/// `compile_story_plan_to_edit_command` のコンパイル出力。
#[derive(Debug, Clone, PartialEq)]
pub struct CompiledStoryPlanResult {
    /// そのまま `DraftSandbox` へ適用できる `EditCommand::Batch`。
    pub command: EditCommand,
    /// 目標総フレーム数。
    pub total_frames: u64,
    /// 各シーンの解決済み配置一覧。
    pub resolved_scenes: Vec<ResolvedScenePlacement>,
    /// シーン ID からクリップ ID 一覧への対応表。
    pub scene_clip_map: HashMap<String, Vec<String>>,
    /// 結果要約。
    pub summary: String,
}

/// `compile_story_plan` ツール引数。
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct CompileStoryPlanArgs {
    /// コンパイルする絵コンテ (`StoryPlan`)。
    pub plan: StoryPlan,
    /// 部分再生成対象のシーン ID 一覧（省略時は全体コンパイル）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_scene_ids: Option<Vec<String>>,
    /// 期待する `DraftSandbox` リビジョン（不一致時は拒否）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_draft_revision: Option<u64>,
    /// 冪等操作 ID（同じ引数での再送時は二重適用せず前回結果を返却）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
}

/// 絵コンテ検証・コンパイル時のエラー。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoryPlanError {
    /// 総尺・秒数・重み・fps の値が不正。
    InvalidDuration(String),
    /// シーンが空。
    EmptyPlan,
    /// シーン ID の重複。
    DuplicateSceneId(String),
    /// 部分再生成対象シーンが未存在または対応表に無い。
    UnknownTargetScene(String),
    /// ロックされた章・字幕・素材の変更が要求された。
    LockedSceneViolation(String),
    /// 確定要件の禁止素材が参照されている。
    ForbiddenAsset(String),
    /// 許可フォルダ外または読取不能なアセットパス。
    AssetAccessDenied(String),
    /// 固定尺・最小尺の合計が目標総尺を超過。
    InsufficientDuration {
        /// 最低必要フレーム数。
        required_frames: u64,
        /// 目標総フレーム数。
        target_frames: u64,
        /// 不足フレーム数。
        shortage_frames: u64,
    },
    /// すべてのシーンが最大尺に到達しても目標総尺に届かない。
    ExcessDuration {
        /// 最大可能フレーム数。
        max_possible_frames: u64,
        /// 目標総フレーム数。
        target_frames: u64,
        /// 過剰フレーム数。
        excess_frames: u64,
    },
    /// コマンド組立時の内部エラー。
    CompileFailed(String),
}

impl fmt::Display for StoryPlanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDuration(msg) => write!(f, "invalid story plan duration: {msg}"),
            Self::EmptyPlan => write!(f, "story plan has no scenes"),
            Self::DuplicateSceneId(id) => write!(f, "duplicate scene_id: {id}"),
            Self::UnknownTargetScene(id) => write!(f, "unknown target scene_id: {id}"),
            Self::LockedSceneViolation(msg) => write!(f, "locked scene violation: {msg}"),
            Self::ForbiddenAsset(key) => {
                write!(f, "forbidden asset referenced in story plan: {key}")
            }
            Self::AssetAccessDenied(msg) => write!(f, "asset access denied: {msg}"),
            Self::InsufficientDuration {
                required_frames,
                target_frames,
                shortage_frames,
            } => write!(
                f,
                "insufficient duration: required {required_frames} frames > target {target_frames} frames (shortage {shortage_frames} frames)"
            ),
            Self::ExcessDuration {
                max_possible_frames,
                target_frames,
                excess_frames,
            } => write!(
                f,
                "excess duration: max possible {max_possible_frames} frames < target {target_frames} frames (excess {excess_frames} frames)"
            ),
            Self::CompileFailed(msg) => write!(f, "story plan compile failed: {msg}"),
        }
    }
}

impl std::error::Error for StoryPlanError {}

struct SceneConstraintFrames {
    fixed: Option<u64>,
    min: u64,
    max: Option<u64>,
    weight: f64,
}

/// 有理数 FPS 基準でシーン尺を決定論的に配分する。
///
/// 固定区間と各シーンの最小尺を先に確保し、残りを重みで比例配分します。
/// 上限到達分を再配分し、端数は剰余の大きい順（同値はシーン順）で `+1` フレームずつ割り当てます。
/// 遷移重なりは総尺へ二重計上せず、`forbid_transition_intrusion` が指定された境界には侵入させません。
///
/// # Errors
///
/// 空計画、不正秒数・重み、最小＞最大、固定＋最小超過、上限到達による過剰尺時にエラーを返す。
// 固定・最小確保→上限付き重み再配分→剰余順端数調整→境界非侵入オーバーラップ算出を1関数で完結させるため許容
#[allow(clippy::too_many_lines)]
pub fn allocate_scene_durations_rational(
    scenes: &[&StoryScene],
    target_total_frames: u64,
    fps_num: u32,
    fps_den: u32,
    overlap_frames: u64,
) -> Result<Vec<AllocatedSceneSlot>, StoryPlanError> {
    if scenes.is_empty() {
        return Err(StoryPlanError::EmptyPlan);
    }
    if scenes.len() > MAX_STORY_SCENES {
        return Err(StoryPlanError::InvalidDuration(format!(
            "too many scenes ({} > {MAX_STORY_SCENES})",
            scenes.len()
        )));
    }
    if target_total_frames == 0 {
        return Err(StoryPlanError::InvalidDuration(
            "target_total_frames must be > 0".to_owned(),
        ));
    }

    let mut constraints = Vec::with_capacity(scenes.len());
    let mut slots = vec![0_u64; scenes.len()];
    let mut reserved = 0_u64;

    for (idx, scene) in scenes.iter().enumerate() {
        if !scene.weight.is_finite() || scene.weight <= 0.0 {
            return Err(StoryPlanError::InvalidDuration(format!(
                "scene `{}` has invalid weight {}",
                scene.scene_id, scene.weight
            )));
        }
        let min_f = match scene.min_duration_seconds {
            Some(sec) => seconds_to_frames_rational(sec, fps_num, fps_den)
                .map_err(StoryPlanError::InvalidDuration)?
                .max(1),
            None => 1,
        };
        let max_f = match scene.max_duration_seconds {
            Some(sec) => {
                let val = seconds_to_frames_rational(sec, fps_num, fps_den)
                    .map_err(StoryPlanError::InvalidDuration)?;
                if val < min_f {
                    return Err(StoryPlanError::InvalidDuration(format!(
                        "scene `{}` max ({val}) < min ({min_f})",
                        scene.scene_id
                    )));
                }
                Some(val)
            }
            None => None,
        };
        let fixed_f = match scene.fixed_duration_seconds {
            Some(sec) => {
                let val = seconds_to_frames_rational(sec, fps_num, fps_den)
                    .map_err(StoryPlanError::InvalidDuration)?
                    .max(1);
                if scene.min_duration_seconds.is_some() && val < min_f {
                    return Err(StoryPlanError::InvalidDuration(format!(
                        "scene `{}` fixed ({val}) < min ({min_f})",
                        scene.scene_id
                    )));
                }
                if let Some(m) = max_f
                    && val > m
                {
                    return Err(StoryPlanError::InvalidDuration(format!(
                        "scene `{}` fixed ({val}) > max ({m})",
                        scene.scene_id
                    )));
                }
                Some(val)
            }
            None => None,
        };

        let base = fixed_f.unwrap_or(min_f);
        slots[idx] = base;
        reserved = reserved.saturating_add(base);
        constraints.push(SceneConstraintFrames {
            fixed: fixed_f,
            min: min_f,
            max: max_f,
            weight: scene.weight,
        });
    }

    if reserved > target_total_frames {
        return Err(StoryPlanError::InsufficientDuration {
            required_frames: reserved,
            target_frames: target_total_frames,
            shortage_frames: reserved - target_total_frames,
        });
    }

    let mut remaining = target_total_frames - reserved;
    let mut active: Vec<usize> = constraints
        .iter()
        .enumerate()
        .filter(|(_, c)| c.fixed.is_none() && c.max.is_none_or(|m| m > c.min))
        .map(|(i, _)| i)
        .collect();

    // 上限へ到達したシーンを固定して残りフレームを再配分する
    while remaining > 0 {
        if active.is_empty() {
            return Err(StoryPlanError::ExcessDuration {
                max_possible_frames: target_total_frames - remaining,
                target_frames: target_total_frames,
                excess_frames: remaining,
            });
        }
        let weight_sum: f64 = active.iter().map(|&i| constraints[i].weight).sum();
        if weight_sum <= 0.0 || !weight_sum.is_finite() {
            return Err(StoryPlanError::InvalidDuration(
                "total flexible weight must be positive and finite".to_owned(),
            ));
        }

        // remaining を f64 へ変換（通常タイムライン規模で安全）
        #[allow(clippy::cast_precision_loss)]
        let rem_f64 = remaining as f64;

        let mut capped_any = false;
        let mut additions = vec![0_u64; active.len()];
        let mut remainders: Vec<(usize, f64)> = Vec::with_capacity(active.len());

        for (pos, &idx) in active.iter().enumerate() {
            let exact = rem_f64 * (constraints[idx].weight / weight_sum);
            // exact >= 0.0 の有限値なので floor 後の u64 変換は安全
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let base_add = exact.floor().max(0.0) as u64;
            let frac = exact - exact.floor();
            let headroom = constraints[idx]
                .max
                .map_or(u64::MAX, |m| m.saturating_sub(slots[idx]));
            if base_add >= headroom {
                additions[pos] = headroom;
                capped_any = true;
            } else {
                additions[pos] = base_add;
                remainders.push((pos, frac));
            }
        }

        if capped_any {
            let mut consumed = 0_u64;
            let mut next_active = Vec::with_capacity(active.len());
            for (pos, &idx) in active.iter().enumerate() {
                let headroom = constraints[idx]
                    .max
                    .map_or(u64::MAX, |m| m.saturating_sub(slots[idx]));
                if additions[pos] >= headroom {
                    slots[idx] = slots[idx].saturating_add(headroom);
                    consumed = consumed.saturating_add(headroom);
                } else {
                    next_active.push(idx);
                }
            }
            if consumed == 0 {
                return Err(StoryPlanError::ExcessDuration {
                    max_possible_frames: target_total_frames - remaining,
                    target_frames: target_total_frames,
                    excess_frames: remaining,
                });
            }
            remaining = remaining.saturating_sub(consumed);
            active = next_active;
            continue;
        }

        let mut floor_sum = 0_u64;
        for (pos, &idx) in active.iter().enumerate() {
            slots[idx] = slots[idx].saturating_add(additions[pos]);
            floor_sum = floor_sum.saturating_add(additions[pos]);
        }
        remaining = remaining.saturating_sub(floor_sum);

        // 端数は剰余の大きい順、同値はシーン順（index 昇順）で +1 ずつ配分
        remainders.sort_by(|(pa, fa), (pb, fb)| {
            fb.total_cmp(fa).then_with(|| active[*pa].cmp(&active[*pb]))
        });
        for (pos, _) in remainders {
            if remaining == 0 {
                break;
            }
            let idx = active[pos];
            let headroom = constraints[idx]
                .max
                .map_or(u64::MAX, |m| m.saturating_sub(slots[idx]));
            if headroom > 0 {
                slots[idx] = slots[idx].saturating_add(1);
                remaining -= 1;
            }
        }
        if remaining > 0 {
            active.retain(|&idx| constraints[idx].max.is_none_or(|m| slots[idx] < m));
        }
    }

    let mut out = Vec::with_capacity(scenes.len());
    let mut cursor = 0_u64;
    let mut prev_overlap = 0_u64;

    for (idx, scene) in scenes.iter().enumerate() {
        let slot = slots[idx];
        let next_overlap = if idx + 1 < scenes.len()
            && !scene.forbid_transition_intrusion
            && !scenes[idx + 1].forbid_transition_intrusion
        {
            overlap_frames.min(slot / 2).min(slots[idx + 1] / 2)
        } else {
            0
        };
        let duration = slot.saturating_add(next_overlap);
        let fade_in = if scene.forbid_transition_intrusion {
            0
        } else if idx == 0 {
            overlap_frames.min(slot / 3)
        } else {
            prev_overlap
        };
        let fade_out = if scene.forbid_transition_intrusion {
            0
        } else if idx + 1 == scenes.len() {
            overlap_frames.min(slot / 3)
        } else {
            next_overlap
        };

        out.push(AllocatedSceneSlot {
            scene_id: scene.scene_id.clone(),
            slot_start_frame: cursor,
            slot_end_frame: cursor.saturating_add(slot),
            slot_frames: slot,
            clip_start_frame: cursor,
            clip_duration_frames: duration,
            fade_in_frames: fade_in,
            fade_out_frames: fade_out,
        });
        cursor = cursor.saturating_add(slot);
        prev_overlap = next_overlap;
    }

    Ok(out)
}

fn fnv1a_64(input: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in input.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

fn sanitize_id_fragment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 9);
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    let suffix = fnv1a_64(raw) & 0xffff_ffff;
    if out.is_empty() {
        format!("scene_{suffix:08x}")
    } else {
        format!("{out}_{suffix:08x}")
    }
}

fn check_forbidden_asset_violation(
    brief: Option<&CreativeBrief>,
    asset_key: &str,
) -> Result<(), StoryPlanError> {
    let Some(brief) = brief else {
        return Ok(());
    };
    let candidate = asset_key.trim().to_ascii_lowercase();
    for rule in &brief.asset_constraints {
        if rule.rule != AssetRule::Forbidden {
            continue;
        }
        let needle = rule.asset_key.trim().to_ascii_lowercase();
        if !needle.is_empty() && candidate.contains(&needle) {
            return Err(StoryPlanError::ForbiddenAsset(asset_key.to_owned()));
        }
    }
    Ok(())
}

fn resolve_or_import_image_asset(
    doc: &ProjectDocument,
    raw_key: &str,
    scope: Option<&AllowedFolderScope>,
    project_dir: Option<&Path>,
    imported_cache: &mut HashMap<String, (AssetRef, u32, u32, String, String)>,
    commands: &mut Vec<EditCommand>,
) -> Result<(AssetRef, u32, u32, String, String), StoryPlanError> {
    if let Some(hit) = imported_cache.get(raw_key) {
        return Ok(hit.clone());
    }

    // 既存ドキュメントに登録済みのアセット（ID・名称・パス・相対パス）があれば優先再利用
    let needle_low = raw_key.trim().to_ascii_lowercase();
    if let Some(existing) = doc.assets.iter().find(|a| {
        a.id.as_str().eq_ignore_ascii_case(raw_key.trim())
            || a.name.to_ascii_lowercase() == needle_low
            || a.path
                .absolute
                .as_deref()
                .is_some_and(|p| p.to_ascii_lowercase() == needle_low)
            || a.path
                .relative
                .as_deref()
                .is_some_and(|p| p.to_ascii_lowercase() == needle_low)
            || resolve_existing_asset_path(&a.path, project_dir)
                .is_some_and(|p| p.display().to_string().to_ascii_lowercase() == needle_low)
    }) {
        let (w, h) = match existing.kind {
            AssetKind::Image { width, height } => (width.max(1), height.max(1)),
            _ => (1920, 1080),
        };
        let label = format!(
            "{} {} {} {}",
            existing.id,
            existing.name,
            existing.path.relative.as_deref().unwrap_or(""),
            existing.path.absolute.as_deref().unwrap_or("")
        );
        let entry = (
            AssetRef::Id(existing.id.clone()),
            w,
            h,
            existing.id.as_str().to_owned(),
            label,
        );
        imported_cache.insert(raw_key.to_owned(), entry.clone());
        return Ok(entry);
    }

    let path = Path::new(raw_key);
    let resolved_path = if let Some(guard) = scope {
        guard
            .validate_path(path)
            .map_err(|e| StoryPlanError::AssetAccessDenied(format!("{raw_key}: {e}")))?
    } else if path.is_file() {
        path.to_path_buf()
    } else {
        return Err(StoryPlanError::AssetAccessDenied(format!(
            "asset not found in document or disk: {raw_key}"
        )));
    };

    let (w, h) = image::image_dimensions(&resolved_path)
        .map_err(|e| StoryPlanError::AssetAccessDenied(format!("{raw_key}: {e}")))?;

    let base_frag = sanitize_id_fragment(raw_key);
    let mut seq = imported_cache.len();
    let asset_id_str = loop {
        let candidate = format!("a_sp_{base_frag}_{seq}");
        let exists_in_doc = doc.assets.iter().any(|a| a.id.as_str() == candidate);
        let exists_in_cache = imported_cache
            .values()
            .any(|(_, _, _, aid, _)| aid == &candidate);
        if !exists_in_doc && !exists_in_cache {
            break candidate;
        }
        seq += 1;
    };
    let asset_id = AssetId::new(asset_id_str.clone())
        .map_err(|e| StoryPlanError::CompileFailed(e.to_string()))?;
    let name = resolved_path
        .file_name()
        .map_or_else(|| raw_key.to_owned(), |s| s.to_string_lossy().into_owned());
    let abs_str = resolved_path.display().to_string();
    let label = format!("{asset_id_str} {name} {abs_str}");

    commands.push(EditCommand::AddAsset {
        temp_id: None,
        id: Some(asset_id.clone()),
        name,
        path: AssetPath::from_absolute(abs_str),
        kind: AssetKind::Image {
            width: w,
            height: h,
        },
    });

    let entry = (
        AssetRef::Id(asset_id),
        w.max(1),
        h.max(1),
        asset_id_str,
        label,
    );
    imported_cache.insert(raw_key.to_owned(), entry.clone());
    Ok(entry)
}

// 視覚変換・Ken Burns モーション・フェードイン/アウトのパラメータを一括で組み立てるため許容
#[allow(clippy::too_many_arguments)]
fn build_scene_visual(
    motion: KenBurnsMotion,
    img_w: u32,
    img_h: u32,
    canvas_w: f64,
    canvas_h: f64,
    clip_duration: u64,
    fade_in: u64,
    fade_out: u64,
) -> VisualProperties {
    let base_scale = (canvas_w / f64::from(img_w.max(1)))
        .min(canvas_h / f64::from(img_h.max(1)))
        .max(0.01);
    let mut visual = VisualProperties::default();
    let linear_ease = |start_value: f64, end_value: f64| AnimatedParameter::Easing {
        start_value,
        end_value,
        curve: EasingCurve::Linear,
        extrapolation: ExtrapolationMode::Clamp,
    };

    match motion {
        KenBurnsMotion::Static => {
            visual.scale_x = AnimatedParameter::constant(base_scale);
            visual.scale_y = AnimatedParameter::constant(base_scale);
        }
        KenBurnsMotion::ZoomIn => {
            let to = base_scale * 1.08;
            visual.scale_x = linear_ease(base_scale, to);
            visual.scale_y = linear_ease(base_scale, to);
        }
        KenBurnsMotion::ZoomOut => {
            let from = base_scale * 1.08;
            visual.scale_x = linear_ease(from, base_scale);
            visual.scale_y = linear_ease(from, base_scale);
        }
        KenBurnsMotion::PanLeft => {
            let pan = canvas_w * 0.03;
            let s = base_scale * 1.08;
            visual.scale_x = AnimatedParameter::constant(s);
            visual.scale_y = AnimatedParameter::constant(s);
            visual.x = linear_ease(pan, -pan);
        }
        KenBurnsMotion::PanRight => {
            let pan = canvas_w * 0.03;
            let s = base_scale * 1.08;
            visual.scale_x = AnimatedParameter::constant(s);
            visual.scale_y = AnimatedParameter::constant(s);
            visual.x = linear_ease(-pan, pan);
        }
    }

    if fade_in == 0 && fade_out == 0 {
        visual.opacity = AnimatedParameter::constant(1.0);
    } else if clip_duration > 2 {
        let last = i64::try_from(clip_duration.saturating_sub(1)).unwrap_or(0);
        let in_end = i64::try_from(fade_in.min(clip_duration / 2)).unwrap_or(0);
        let out_start =
            last.saturating_sub(i64::try_from(fade_out.min(clip_duration / 2)).unwrap_or(0));
        let mut kfs = Vec::new();
        if in_end > 0 {
            kfs.push(Keyframe::with_easing(0, 0.0, EasingCurve::EaseInOut));
            kfs.push(Keyframe::new(in_end, 1.0));
        } else {
            kfs.push(Keyframe::new(0, 1.0));
        }
        if out_start > in_end && fade_out > 0 {
            kfs.push(Keyframe::with_easing(
                out_start,
                1.0,
                EasingCurve::EaseInOut,
            ));
            kfs.push(Keyframe::new(last, 0.0));
        }
        visual.opacity = AnimatedParameter::Keyframes {
            keyframes: kfs,
            extrapolation: crate::core::animation::ExtrapolationMode::Clamp,
        };
    }

    visual
}

fn build_subtitle_props(text: &str, font_family: &str, canvas_h: f64) -> SubtitleProperties {
    let mut sub = SubtitleProperties::new(text.to_owned());
    font_family.clone_into(&mut sub.font_family);
    sub.alignment = TextAlignment::Center;
    sub.font_size = AnimatedParameter::constant((canvas_h * 0.046).clamp(28.0, 72.0));
    sub.text_color = RgbaColor::WHITE;
    sub.outline_color = RgbaColor::new(18, 16, 20, 220);
    sub.outline_width = 3.0;
    sub.visual.y = AnimatedParameter::constant(canvas_h * 0.34);
    sub
}

fn find_or_create_layer_ref(
    doc: &ProjectDocument,
    layer_id_str: &str,
    layer_name: &str,
    created_layers: &mut HashSet<String>,
    commands: &mut Vec<EditCommand>,
) -> Result<LayerRef, StoryPlanError> {
    let lid = LayerId::new(layer_id_str.to_owned())
        .map_err(|e| StoryPlanError::CompileFailed(e.to_string()))?;
    if !doc.layers.iter().any(|l| l.id == lid) && created_layers.insert(layer_id_str.to_owned()) {
        commands.push(EditCommand::AddLayer {
            temp_id: None,
            id: Some(lid.clone()),
            name: layer_name.to_owned(),
            insert_index: None,
        });
    }
    Ok(LayerRef::Id(lid))
}

fn find_clip_by_id<'a>(
    doc: &'a ProjectDocument,
    clip_id: &str,
) -> Option<(&'a str, &'a crate::timeline::document::Clip)> {
    for layer in &doc.layers {
        for clip in &layer.clips {
            if clip.id.as_str() == clip_id {
                return Some((layer.id.as_str(), clip));
            }
        }
    }
    None
}

/// [`StoryPlan`] を決定論的な [`EditCommand::Batch`] へコンパイルする。
///
/// `target_scene_ids` が `None` の場合は全シーンをコンパイルし、
/// `Some(ids)` の場合は指定シーンに紐付くクリップのみを再生成して他シーン・BGM への差分をゼロに保ちます。
///
/// # Errors
///
/// 尺不足・過剰、重複 ID、ロック違反、禁止素材参照、許可外パス時に [`StoryPlanError`] を返す。
// 全体コンパイル・部分再生成・アセット検証・ロック保護・決定論クリップ ID 付与を一貫実行するため許容
#[allow(clippy::too_many_lines, clippy::implicit_hasher)]
pub fn compile_story_plan_to_edit_command(
    doc: &ProjectDocument,
    plan: &StoryPlan,
    scope: Option<&AllowedFolderScope>,
    confirmed_brief: Option<&CreativeBrief>,
    existing_scene_clip_map: &HashMap<String, Vec<String>>,
    target_scene_ids: Option<&[String]>,
) -> Result<CompiledStoryPlanResult, StoryPlanError> {
    let empty_chapters = HashSet::new();
    let empty_subs = HashMap::new();
    let empty_assets = HashMap::new();
    compile_story_plan_to_edit_command_with_locks(
        doc,
        plan,
        scope,
        confirmed_brief,
        existing_scene_clip_map,
        target_scene_ids,
        &empty_chapters,
        &empty_subs,
        &empty_assets,
    )
}

/// ホスト保有のロック台帳を厳密適用して絵コンテ計画を `EditCommand::Batch` へコンパイルする。
///
/// # Errors
///
/// 入力検証エラー、ロック違反、禁止素材違反、存在しない素材または対象シーン時にエラーを返す。
#[allow(
    clippy::too_many_lines,
    clippy::too_many_arguments,
    clippy::implicit_hasher
)]
pub fn compile_story_plan_to_edit_command_with_locks(
    doc: &ProjectDocument,
    plan: &StoryPlan,
    scope: Option<&AllowedFolderScope>,
    confirmed_brief: Option<&CreativeBrief>,
    existing_scene_clip_map: &HashMap<String, Vec<String>>,
    target_scene_ids: Option<&[String]>,
    host_locked_chapters: &HashSet<String>,
    host_locked_scene_subtitles: &HashMap<String, String>,
    host_locked_scene_assets: &HashMap<String, Vec<String>>,
) -> Result<CompiledStoryPlanResult, StoryPlanError> {
    if !plan.target_duration_seconds.is_finite()
        || plan.target_duration_seconds <= 0.0
        || plan.target_duration_seconds > MAX_TARGET_DURATION_SECONDS
    {
        return Err(StoryPlanError::InvalidDuration(format!(
            "target_duration_seconds must be in (0, {MAX_TARGET_DURATION_SECONDS}] (got {})",
            plan.target_duration_seconds
        )));
    }
    if !plan.transition_overlap_seconds.is_finite() || plan.transition_overlap_seconds < 0.0 {
        return Err(StoryPlanError::InvalidDuration(format!(
            "transition_overlap_seconds must be finite and >= 0 (got {})",
            plan.transition_overlap_seconds
        )));
    }

    let flat = plan.flatten_scenes();
    if flat.is_empty() {
        return Err(StoryPlanError::EmptyPlan);
    }

    let mut seen_ids = HashSet::new();
    for (_, scene) in &flat {
        if scene.scene_id.trim().is_empty() {
            return Err(StoryPlanError::InvalidDuration(
                "scene_id must not be empty".to_owned(),
            ));
        }
        if !seen_ids.insert(scene.scene_id.clone()) {
            return Err(StoryPlanError::DuplicateSceneId(scene.scene_id.clone()));
        }
    }

    let fps_num = doc.fps.numerator();
    let fps_den = doc.fps.denominator();
    let total_frames = seconds_to_frames_rational(plan.target_duration_seconds, fps_num, fps_den)
        .map_err(StoryPlanError::InvalidDuration)?;
    let overlap_frames =
        seconds_to_frames_rational(plan.transition_overlap_seconds.min(10.0), fps_num, fps_den)
            .map_err(StoryPlanError::InvalidDuration)?;

    let scenes_only: Vec<&StoryScene> = flat.iter().map(|(_, s)| *s).collect();
    let slots = allocate_scene_durations_rational(
        &scenes_only,
        total_frames,
        fps_num,
        fps_den,
        overlap_frames,
    )?;

    let mut commands = Vec::new();
    let mut created_layers = HashSet::new();
    let mut imported_cache = HashMap::new();
    let mut scene_clip_map = existing_scene_clip_map.clone();
    let mut resolved_scenes = Vec::with_capacity(flat.len());
    let canvas_w = f64::from(doc.resolution.width.get());
    let canvas_h = f64::from(doc.resolution.height.get());
    let font_family = plan
        .font_family
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("serif");

    let target_filter: Option<HashSet<&str>> =
        target_scene_ids.map(|ids| ids.iter().map(String::as_str).collect::<HashSet<&str>>());

    if let Some(ref targets) = target_filter {
        for &tid in targets {
            if !seen_ids.contains(tid) {
                return Err(StoryPlanError::UnknownTargetScene(tid.to_owned()));
            }
            if !existing_scene_clip_map.contains_key(tid) {
                return Err(StoryPlanError::UnknownTargetScene(format!(
                    "{tid} (not present in current scene_clip_map)"
                )));
            }
        }
    } else {
        // 全体再コンパイル時にロック済み章を省略・改名・空化して削除するバイパスを防ぐ
        if !host_locked_chapters.is_empty() {
            let mut locked_ids: Vec<&str> =
                host_locked_chapters.iter().map(String::as_str).collect();
            locked_ids.sort_unstable();
            return Err(StoryPlanError::LockedSceneViolation(format!(
                "chapter `{}` is locked by host; full recompile is forbidden while chapters are locked (use target_scene_ids for unlocked scenes)",
                locked_ids[0]
            )));
        }
        commands.push(EditCommand::SetProjectMeta {
            name: plan.project_name.clone(),
            resolution: None,
            background_color: None,
        });
    }

    let mut deferred_removals: Vec<String> = Vec::new();
    for (idx, ((chapter, scene), slot)) in flat.iter().zip(slots.iter()).enumerate() {
        let should_build = target_filter
            .as_ref()
            .is_none_or(|targets| targets.contains(scene.scene_id.as_str()));
        let scene_style = scene
            .style_id
            .clone()
            .unwrap_or_else(|| plan.style_id.clone());

        if !should_build {
            let existing_ids = existing_scene_clip_map
                .get(&scene.scene_id)
                .cloned()
                .unwrap_or_default();
            resolved_scenes.push(ResolvedScenePlacement {
                scene_id: scene.scene_id.clone(),
                chapter_id: chapter.chapter_id.clone(),
                slot_start_frame: slot.slot_start_frame,
                slot_end_frame: slot.slot_end_frame,
                slot_frames: slot.slot_frames,
                clip_start_frame: slot.clip_start_frame,
                clip_duration_frames: slot.clip_duration_frames,
                fade_in_frames: slot.fade_in_frames,
                fade_out_frames: slot.fade_out_frames,
                clip_ids: existing_ids,
                asset_ids: Vec::new(),
                style_id: scene_style,
                layout_id: scene.layout_id.clone(),
            });
            continue;
        }

        if (target_filter.is_some() && chapter.locked)
            || host_locked_chapters.contains(&chapter.chapter_id)
        {
            return Err(StoryPlanError::LockedSceneViolation(format!(
                "chapter `{}` is locked",
                chapter.chapter_id
            )));
        }

        if let Some(locked_text) = host_locked_scene_subtitles.get(&scene.scene_id) {
            let next_trimmed = scene.subtitle.as_deref().map(str::trim);
            if next_trimmed != Some(locked_text.trim()) {
                return Err(StoryPlanError::LockedSceneViolation(format!(
                    "scene `{}` subtitle is locked by host and cannot be changed or cleared",
                    scene.scene_id
                )));
            }
        }

        if confirmed_brief.is_some_and(|b| b.forbid_simultaneous_photos)
            && scene.asset_paths_or_ids.len() > 1
        {
            return Err(StoryPlanError::CompileFailed(format!(
                "scene `{}` has {} simultaneous photos while forbid_simultaneous_photos is active",
                scene.scene_id,
                scene.asset_paths_or_ids.len()
            )));
        }

        // 先に全素材を解決し、生キーと解決済みメタデータ（ID/名前/パス）の両方で Forbidden 検証を行う
        let mut resolved_assets = Vec::with_capacity(scene.asset_paths_or_ids.len());
        for raw_key in &scene.asset_paths_or_ids {
            check_forbidden_asset_violation(confirmed_brief, raw_key)?;
            let resolved = resolve_or_import_image_asset(
                doc,
                raw_key,
                scope,
                None,
                &mut imported_cache,
                &mut commands,
            )?;
            check_forbidden_asset_violation(confirmed_brief, &resolved.4)?;
            resolved_assets.push(resolved);
        }
        let next_asset_ids: Vec<String> = resolved_assets.iter().map(|r| r.3.clone()).collect();

        // 全体・部分いずれの再コンパイルでも既存クリップのロック検証・差分削除を行う（手動削除済み ID は安全スキップ）
        let mut preserved_subtitle: Option<(String, SubtitleProperties)> = None;
        let mut existing_image_asset_ids: Vec<String> = Vec::new();
        let mut existing_image_bounds: Option<(u64, u64)> = None;
        let mut existing_subtitle_bounds: Option<(u64, u64)> = None;
        let mut old_clips_to_remove: Vec<String> = Vec::new();
        if let Some(old_ids) = existing_scene_clip_map.get(&scene.scene_id) {
            for old_id in old_ids {
                let Some((_, existing_clip)) = find_clip_by_id(doc, old_id) else {
                    continue;
                };
                let cs = existing_clip.timeline_start.get();
                let ce = cs.saturating_add(existing_clip.duration.get());
                let is_brief_protected_clip = confirmed_brief.is_some_and(|b| {
                    b.manual_protection
                        .protected_clip_ids
                        .iter()
                        .any(|pid| pid == old_id)
                });
                if is_brief_protected_clip {
                    return Err(StoryPlanError::LockedSceneViolation(format!(
                        "clip `{old_id}` is protected by CreativeBrief manual_protection"
                    )));
                }
                if let ClipKind::Subtitle(sub) = &existing_clip.kind {
                    existing_subtitle_bounds = Some(
                        existing_subtitle_bounds
                            .map_or((cs, ce), |(ps, pe)| (ps.min(cs), pe.max(ce))),
                    );
                    let is_brief_protected_sub = confirmed_brief.is_some_and(|b| {
                        b.manual_protection
                            .protected_subtitle_texts
                            .iter()
                            .any(|t| !t.trim().is_empty() && t.trim() == sub.text.trim())
                    });
                    if scene.subtitle_locked
                        || host_locked_scene_subtitles.contains_key(&scene.scene_id)
                        || is_brief_protected_sub
                    {
                        if scene.subtitle.as_deref().map(str::trim) != Some(sub.text.trim()) {
                            return Err(StoryPlanError::LockedSceneViolation(format!(
                                "scene `{}` subtitle is locked and cannot be changed",
                                scene.scene_id
                            )));
                        }
                        // 章入替・尺変更時に旧位置で衝突しないよう、プロパティ保持のまま再配置する
                        preserved_subtitle = Some((old_id.clone(), sub.clone()));
                        deferred_removals.push(old_id.clone());
                        continue;
                    }
                } else {
                    existing_image_bounds = Some(
                        existing_image_bounds.map_or((cs, ce), |(ps, pe)| (ps.min(cs), pe.max(ce))),
                    );
                }
                if let ClipKind::Image { asset_id, .. } = &existing_clip.kind {
                    existing_image_asset_ids.push(asset_id.as_str().to_owned());
                }
                old_clips_to_remove.push(old_id.clone());
            }
        }

        // asset_locked は実際の素材集合が変化した場合のみ拒否し、字幕のみの再生成は許容する
        if let Some(host_assets) = host_locked_scene_assets.get(&scene.scene_id)
            && !host_assets.is_empty()
            && *host_assets != next_asset_ids
        {
            return Err(StoryPlanError::LockedSceneViolation(format!(
                "scene `{}` asset is locked by host and cannot be changed",
                scene.scene_id
            )));
        }
        if scene.asset_locked
            && !existing_image_asset_ids.is_empty()
            && existing_image_asset_ids != next_asset_ids
        {
            return Err(StoryPlanError::LockedSceneViolation(format!(
                "scene `{}` asset is locked and cannot be changed",
                scene.scene_id
            )));
        }

        deferred_removals.extend(old_clips_to_remove);

        // 部分再生成時は画像クロスフェード枠と字幕枠を分離し、非最終シーンの字幕衝突を防ぐ
        let (eff_clip_start, eff_clip_dur, eff_slot_start, eff_slot_frames) = if target_filter
            .is_some()
            && let Some((img_s, img_e)) = existing_image_bounds
            && img_e > img_s
        {
            let (sub_s, sub_e) = if let Some((ss, se)) = existing_subtitle_bounds
                && se > ss
            {
                (ss, se)
            } else {
                let next_scene_start = existing_scene_clip_map
                    .iter()
                    .filter(|(sid, _)| *sid != &scene.scene_id)
                    .flat_map(|(_, ids)| ids.iter())
                    .filter_map(|id| find_clip_by_id(doc, id))
                    .map(|(_, c)| c.timeline_start.get())
                    .filter(|&st| st > img_s)
                    .min();
                let capped_end = next_scene_start.map_or(img_e, |ns| img_e.min(ns));
                (img_s, capped_end.max(img_s.saturating_add(1)))
            };
            (img_s, img_e - img_s, sub_s, sub_e - sub_s)
        } else {
            (
                slot.clip_start_frame,
                slot.clip_duration_frames,
                slot.slot_start_frame,
                slot.slot_frames,
            )
        };

        let mut clip_ids = Vec::new();
        let mut asset_ids = Vec::new();
        let sid_frag = sanitize_id_fragment(&scene.scene_id);
        let dur_fc = FrameCount::new(eff_clip_dur.max(1))
            .map_err(|e| StoryPlanError::CompileFailed(e.to_string()))?;
        let slot_fc = FrameCount::new(eff_slot_frames.max(1))
            .map_err(|e| StoryPlanError::CompileFailed(e.to_string()))?;

        // 奇数・偶数で 2 レイヤーを交互に使い、隣接クロスフェードの同一レイヤー衝突を防ぐ
        let parity = if idx % 2 == 0 { "a" } else { "b" };
        let base_layer_id = find_or_create_layer_ref(
            doc,
            &format!("l_sp_main_{parity}"),
            &format!("Story Main {}", parity.to_uppercase()),
            &mut created_layers,
            &mut commands,
        )?;

        for (asset_idx, (asset_ref, w, h, resolved_aid, _label)) in
            resolved_assets.into_iter().enumerate()
        {
            asset_ids.push(resolved_aid);
            let target_layer = if asset_idx == 0 {
                base_layer_id.clone()
            } else {
                find_or_create_layer_ref(
                    doc,
                    &format!("l_sp_extra_{asset_idx}_{parity}"),
                    &format!("Story Extra {asset_idx} {}", parity.to_uppercase()),
                    &mut created_layers,
                    &mut commands,
                )?
            };
            let cid_str = format!("c_sp_{sid_frag}_img_{asset_idx}");
            let cid = ClipId::new(cid_str.clone())
                .map_err(|e| StoryPlanError::CompileFailed(e.to_string()))?;
            let visual = build_scene_visual(
                scene.motion,
                w,
                h,
                canvas_w,
                canvas_h,
                eff_clip_dur,
                slot.fade_in_frames,
                slot.fade_out_frames,
            );
            commands.push(EditCommand::AddClip {
                temp_id: None,
                id: Some(cid),
                layer_id: target_layer,
                clip: Box::new(NewClipSpec {
                    name: format!("[{}:{}] {}", chapter.title, scene.scene_id, scene.purpose),
                    timeline_start: FrameIndex::new(eff_clip_start),
                    duration: dur_fc,
                    effect_offset_frames: 0,
                    effect_duration_frames: None,
                    midpoints: Vec::new(),
                    kind: NewClipKind::Image {
                        asset_id: asset_ref,
                        visual,
                    },
                }),
            });
            clip_ids.push(cid_str);
        }

        if let Some((keep_id, kept_props)) = preserved_subtitle {
            let sub_layer = find_or_create_layer_ref(
                doc,
                "l_sp_sub",
                "Story Subtitles",
                &mut created_layers,
                &mut commands,
            )?;
            let sub_cid = ClipId::new(keep_id.clone())
                .map_err(|e| StoryPlanError::CompileFailed(e.to_string()))?;
            commands.push(EditCommand::AddClip {
                temp_id: None,
                id: Some(sub_cid),
                layer_id: sub_layer,
                clip: Box::new(NewClipSpec {
                    name: format!("Sub: {}", scene.scene_id),
                    timeline_start: FrameIndex::new(eff_slot_start),
                    duration: slot_fc,
                    effect_offset_frames: 0,
                    effect_duration_frames: None,
                    midpoints: Vec::new(),
                    kind: NewClipKind::Subtitle(kept_props),
                }),
            });
            clip_ids.push(keep_id);
        } else if let Some(ref text) = scene.subtitle
            && !text.trim().is_empty()
        {
            let sub_layer = find_or_create_layer_ref(
                doc,
                "l_sp_sub",
                "Story Subtitles",
                &mut created_layers,
                &mut commands,
            )?;
            let sub_cid_str = format!("c_sp_{sid_frag}_sub");
            let sub_cid = ClipId::new(sub_cid_str.clone())
                .map_err(|e| StoryPlanError::CompileFailed(e.to_string()))?;
            commands.push(EditCommand::AddClip {
                temp_id: None,
                id: Some(sub_cid),
                layer_id: sub_layer,
                clip: Box::new(NewClipSpec {
                    name: format!("Sub: {}", scene.scene_id),
                    timeline_start: FrameIndex::new(eff_slot_start),
                    duration: slot_fc,
                    effect_offset_frames: 0,
                    effect_duration_frames: None,
                    midpoints: Vec::new(),
                    kind: NewClipKind::Subtitle(build_subtitle_props(text, font_family, canvas_h)),
                }),
            });
            clip_ids.push(sub_cid_str);
        }

        scene_clip_map.insert(scene.scene_id.clone(), clip_ids.clone());
        resolved_scenes.push(ResolvedScenePlacement {
            scene_id: scene.scene_id.clone(),
            chapter_id: chapter.chapter_id.clone(),
            slot_start_frame: slot.slot_start_frame,
            slot_end_frame: slot.slot_end_frame,
            slot_frames: slot.slot_frames,
            clip_start_frame: slot.clip_start_frame,
            clip_duration_frames: slot.clip_duration_frames,
            fade_in_frames: slot.fade_in_frames,
            fade_out_frames: slot.fade_out_frames,
            clip_ids,
            asset_ids,
            style_id: scene_style,
            layout_id: scene.layout_id.clone(),
        });
    }

    // 全体再コンパイル時に削除されたシーンのロック保護を確認し、未保護クリップを除去する
    if target_filter.is_none() {
        for (old_scene_id, old_ids) in existing_scene_clip_map {
            if !seen_ids.contains(old_scene_id.as_str()) {
                if host_locked_scene_subtitles.contains_key(old_scene_id)
                    || host_locked_scene_assets.contains_key(old_scene_id)
                {
                    return Err(StoryPlanError::LockedSceneViolation(format!(
                        "cannot remove locked scene `{old_scene_id}` during full recompile"
                    )));
                }
                for old_id in old_ids {
                    if let Some((_, existing_clip)) = find_clip_by_id(doc, old_id) {
                        let is_brief_protected_clip = confirmed_brief.is_some_and(|b| {
                            b.manual_protection
                                .protected_clip_ids
                                .iter()
                                .any(|pid| pid == old_id)
                        });
                        let is_brief_protected_sub = if let ClipKind::Subtitle(sub) =
                            &existing_clip.kind
                        {
                            confirmed_brief.is_some_and(|b| {
                                b.manual_protection
                                    .protected_subtitle_texts
                                    .iter()
                                    .any(|t| !t.trim().is_empty() && t.trim() == sub.text.trim())
                            })
                        } else {
                            false
                        };
                        if is_brief_protected_clip || is_brief_protected_sub {
                            return Err(StoryPlanError::LockedSceneViolation(format!(
                                "cannot remove protected clip `{old_id}` in scene `{old_scene_id}`"
                            )));
                        }
                        deferred_removals.push(old_id.clone());
                    }
                }
                scene_clip_map.remove(old_scene_id);
            }
        }

        // BGM 指定時は AudioPolicy を検証して拒否する
        if plan.bgm.is_some()
            && confirmed_brief.is_some_and(|b| {
                b.audio_priority == ConstraintPriority::Required
                    && matches!(
                        b.audio_policy,
                        AudioPolicy::NoMusic | AudioPolicy::MuteAllAudio
                    )
            })
        {
            return Err(StoryPlanError::CompileFailed(
                "BGM is forbidden by confirmed CreativeBrief audio_policy".to_owned(),
            ));
        }
    }

    // すべての削除コマンドを先頭へまとめてから追加を実行し、章入替・再配置時の衝突を防ぐ
    if !deferred_removals.is_empty() {
        let mut removed_seen = HashSet::new();
        let mut prefix_removals = Vec::with_capacity(deferred_removals.len());
        for old_id in deferred_removals {
            if removed_seen.insert(old_id.clone()) {
                let cid = ClipId::new(old_id)
                    .map_err(|e| StoryPlanError::CompileFailed(e.to_string()))?;
                prefix_removals.push(EditCommand::RemoveClip {
                    clip_id: ClipRef::Id(cid),
                });
            }
        }
        prefix_removals.extend(commands);
        commands = prefix_removals;
    }

    let summary = format!(
        "StoryPlan compiled: {} scenes, {total_frames} frames (target={target_scene_ids:?})",
        resolved_scenes.len()
    );

    Ok(CompiledStoryPlanResult {
        command: EditCommand::Batch { commands },
        total_frames,
        resolved_scenes,
        scene_clip_map,
        summary,
    })
}

/// `compile_story_plan` ツールを実行する。
///
/// # Errors
///
/// 引数不正、リビジョン不一致、冪等 ID 衝突、絵コンテ検証失敗、ドラフト適用失敗時にエラーを返す。
pub fn execute_compile_story_plan(
    args: &Value,
    ctx: &mut ToolExecutionContext<'_>,
) -> Result<Value, String> {
    let parsed: CompileStoryPlanArgs = serde_json::from_value(args.clone())
        .map_err(|e| format!("invalid compile_story_plan arguments: {e}"))?;

    let fingerprint =
        crate::ai::toolbox::DraftSandbox::operation_fingerprint("compile_story_plan", args)?;
    if let Some(replayed) = ctx.sandbox.check_or_replay_operation(
        "compile_story_plan",
        parsed.operation_id.as_deref(),
        &fingerprint,
    )? {
        return Ok(replayed);
    }
    ctx.sandbox
        .check_expected_revision(parsed.expected_draft_revision)?;

    // ホスト保有のロック状態を計画へ強制反映し、AI が false を渡して突破できないようにする
    let mut enforced_plan = parsed.plan.clone();
    for chapter in &mut enforced_plan.chapters {
        if ctx.sandbox.locked_chapters().contains(&chapter.chapter_id) {
            chapter.locked = true;
        }
        for scene in &mut chapter.scenes {
            if let Some(locked_text) = ctx.sandbox.locked_scene_subtitles().get(&scene.scene_id) {
                scene.subtitle_locked = true;
                if scene
                    .subtitle
                    .as_deref()
                    .is_some_and(|next| next.trim() != locked_text.trim())
                {
                    return Err(StoryPlanError::LockedSceneViolation(format!(
                        "scene `{}` subtitle is locked by host",
                        scene.scene_id
                    ))
                    .to_string());
                }
            }
            if ctx
                .sandbox
                .locked_scene_assets()
                .contains_key(&scene.scene_id)
            {
                scene.asset_locked = true;
            }
        }
    }

    let compiled = compile_story_plan_to_edit_command_with_locks(
        ctx.sandbox.draft_document(),
        &enforced_plan,
        Some(ctx.folder_scope),
        ctx.confirmed_brief,
        ctx.sandbox.scene_clip_map(),
        parsed.target_scene_ids.as_deref(),
        ctx.sandbox.locked_chapters(),
        ctx.sandbox.locked_scene_subtitles(),
        ctx.sandbox.locked_scene_assets(),
    )
    .map_err(|e| e.to_string())?;

    ctx.sandbox.apply_command_atomic(compiled.command)?;
    ctx.sandbox
        .set_scene_clip_map(compiled.scene_clip_map.clone());

    // 新たにロック指定された章・字幕・素材をホスト側へ永続記録する
    for chapter in &enforced_plan.chapters {
        if chapter.locked {
            ctx.sandbox.lock_chapter(chapter.chapter_id.clone());
        }
        for scene in &chapter.scenes {
            if scene.subtitle_locked
                && let Some(ref text) = scene.subtitle
            {
                ctx.sandbox
                    .lock_scene_subtitle(scene.scene_id.clone(), text.clone());
            }
            if scene.asset_locked
                && let Some(resolved) = compiled
                    .resolved_scenes
                    .iter()
                    .find(|r| r.scene_id == scene.scene_id)
                && !resolved.asset_ids.is_empty()
            {
                ctx.sandbox
                    .lock_scene_assets(scene.scene_id.clone(), resolved.asset_ids.clone());
            }
        }
    }

    let result = json!({
        "applied_to_draft": true,
        "draft_revision": ctx.sandbox.draft_revision(),
        "total_frames": compiled.total_frames,
        "summary": compiled.summary,
        "resolved_scenes": compiled.resolved_scenes,
        "scene_clip_map": compiled.scene_clip_map,
    });
    ctx.sandbox.record_operation(
        "compile_story_plan",
        parsed.operation_id.as_deref(),
        fingerprint,
        result.clone(),
    );
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::time::FrameRate;
    use crate::timeline::document::Asset;

    fn make_scene(
        id: &str,
        weight: f64,
        fixed: Option<f64>,
        min: Option<f64>,
        max: Option<f64>,
        forbid_intrusion: bool,
    ) -> StoryScene {
        StoryScene {
            scene_id: id.to_owned(),
            purpose: id.to_owned(),
            asset_paths_or_ids: vec!["a1".to_owned()],
            subtitle: Some(format!("字幕 {id}")),
            subtitle_locked: false,
            asset_locked: false,
            fixed_duration_seconds: fixed,
            min_duration_seconds: min,
            max_duration_seconds: max,
            weight,
            motion: if forbid_intrusion {
                KenBurnsMotion::Static
            } else {
                KenBurnsMotion::ZoomIn
            },
            forbid_transition_intrusion: forbid_intrusion,
            style_id: None,
            layout_id: None,
        }
    }

    #[test]
    fn rational_allocation_reserves_fixed_distributes_remainder_and_blocks_intrusion()
    -> Result<(), String> {
        let s1 = make_scene("s1", 1.0, None, Some(2.0), Some(4.0), false);
        let s2 = make_scene("s2", 1.0, None, None, None, false);
        let s3 = make_scene("s3", 1.0, None, None, None, false);
        let end = make_scene("end", 1.0, Some(10.0), None, None, true);
        let scenes = [&s1, &s2, &s3, &end];

        // 30 fps で 25 秒 = 750 フレーム。末尾 300 固定、s1 は上限 120、残り 330 を s2/s3 が均等配分 (165/165)
        let allocated = allocate_scene_durations_rational(&scenes, 750, 30, 1, 24)
            .map_err(|e| e.to_string())?;
        assert_eq!(allocated.len(), 4);
        let total: u64 = allocated.iter().map(|s| s.slot_frames).sum();
        assert_eq!(total, 750);
        assert_eq!(allocated[0].slot_frames, 120);
        assert_eq!(allocated[1].slot_frames, 165);
        assert_eq!(allocated[2].slot_frames, 165);
        assert_eq!(allocated[3].slot_frames, 300);
        // end シーンへの遷移侵入はゼロ
        assert_eq!(allocated[2].fade_out_frames, 0);
        assert_eq!(allocated[2].clip_duration_frames, allocated[2].slot_frames);
        assert_eq!(allocated[3].fade_in_frames, 0);
        assert_eq!(allocated[3].fade_out_frames, 0);

        // 30000/1001 fps でも合計が厳密一致し、端数が剰余順（同値はシーン順）で配分される
        let a = make_scene("a", 1.0, None, None, None, false);
        let b = make_scene("b", 1.0, None, None, None, false);
        let c = make_scene("c", 1.0, None, None, None, false);
        let odd = allocate_scene_durations_rational(&[&a, &b, &c], 100, 30000, 1001, 0)
            .map_err(|e| e.to_string())?;
        assert_eq!(odd[0].slot_frames, 34);
        assert_eq!(odd[1].slot_frames, 33);
        assert_eq!(odd[2].slot_frames, 33);
        Ok(())
    }

    #[test]
    fn allocation_reports_insufficient_and_excess_duration() {
        let s1 = make_scene("s1", 1.0, Some(15.0), None, None, false);
        let s2 = make_scene("s2", 1.0, Some(10.0), None, None, false);
        let err = allocate_scene_durations_rational(&[&s1, &s2], 600, 30, 1, 0);
        assert!(matches!(
            err,
            Err(StoryPlanError::InsufficientDuration {
                required_frames: 750,
                target_frames: 600,
                shortage_frames: 150,
            })
        ));

        let c1 = make_scene("c1", 1.0, None, Some(1.0), Some(2.0), false);
        let excess = allocate_scene_durations_rational(&[&c1], 120, 30, 1, 0);
        assert!(matches!(
            excess,
            Err(StoryPlanError::ExcessDuration {
                max_possible_frames: 60,
                target_frames: 120,
                excess_frames: 60,
            })
        ));
    }

    #[test]
    fn partial_recompile_rejects_locked_subtitle_mutation() -> Result<(), String> {
        let mut doc = ProjectDocument::new("lock_test");
        doc.fps = FrameRate::new(30, 1).map_err(|e| e.to_string())?;
        doc.assets.push(Asset {
            id: AssetId::new("a1").map_err(|e| e.to_string())?,
            name: "a1.jpg".to_owned(),
            path: AssetPath::from_absolute("/tmp/a1.jpg"),
            kind: AssetKind::Image {
                width: 1920,
                height: 1080,
            },
            status: crate::timeline::document::AssetStatus::Available,
        });
        let mut scene = make_scene("s1", 1.0, None, None, None, false);
        scene.subtitle_locked = true;
        scene.subtitle = Some("確定字幕".to_owned());
        let plan = StoryPlan {
            version: 1,
            project_name: None,
            target_duration_seconds: 10.0,
            transition_overlap_seconds: 0.0,
            style_id: "wedding_warm".to_owned(),
            font_family: None,
            chapters: vec![StoryChapter {
                chapter_id: "ch1".to_owned(),
                title: "第1章".to_owned(),
                purpose: "intro".to_owned(),
                locked: false,
                scenes: vec![scene],
            }],
            bgm: None,
        };
        let compiled =
            compile_story_plan_to_edit_command(&doc, &plan, None, None, &HashMap::new(), None)
                .map_err(|e| e.to_string())?;
        let mut disp = crate::timeline::dispatcher::CommandDispatcher::new();
        disp.dispatch(&mut doc, &compiled.command)
            .map_err(|e| e.to_string())?;

        let mut modified = plan;
        modified.chapters[0].scenes[0].subtitle = Some("勝手に改変".to_owned());
        let res = compile_story_plan_to_edit_command(
            &doc,
            &modified,
            None,
            None,
            &compiled.scene_clip_map,
            Some(&["s1".to_owned()]),
        );
        assert!(matches!(res, Err(StoryPlanError::LockedSceneViolation(_))));
        Ok(())
    }
}
