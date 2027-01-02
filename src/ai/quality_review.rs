//! 019 Q5: 合成後ドラフト品質検査・コンタクトシート描画・限定範囲自己修正ループ制御モジュール。
//!
//! GPU 非依存の CPU ソフトウェア合成フォールバック (`composite_render_scene_cpu`) と
//! 実フォント計測 (`measure_subtitle_layout`) を再利用し、
//! 字幕重なり・安全領域はみ出し・仮字幕・短尺・空白・音割れリスク・確定要件違反を定量検査します。

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::hash::{Hash, Hasher};
use std::io::{Cursor, Write as _};
use std::path::{Component, Path};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use image::{ImageFormat, RgbaImage};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ai::creative_brief::{CheckStatus, CreativeBrief, verify_document_against_brief};
use crate::ai::media_inspector::AllowedFolderScope;
use crate::ai::quality_baseline::is_placeholder_subtitle;
use crate::ai::toolbox::{DraftSandbox, ToolExecutionContext};
use crate::core::animation::AnimatedParameter;
use crate::core::ids::AssetId;
use crate::core::time::FrameIndex;
use crate::media::compositor::{build_render_scene, composite_render_scene_cpu};
use crate::media::decoder::VideoFrameBuffer;
use crate::media::image_loader::load_image_file;
use crate::media::subtitle_renderer::{effective_subtitle_wrap_width, measure_subtitle_layout};
use crate::timeline::command::EditCommand;
use crate::timeline::document::{AssetKind, Clip, ClipKind, ProjectDocument};
use crate::timeline::serialization::resolve_existing_asset_path;

/// 品質検査の指摘カテゴリ。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum QualityIssueCategory {
    /// 同時表示中の字幕同士の重なり。
    SubtitleOverlap,
    /// 字幕の安全領域はみ出し。
    SubtitleOverflow,
    /// 指定フォント欠落等による推定メトリクスフォールバック。
    SubtitleFontFallback,
    /// 字幕フォントサイズが最小推奨未満。
    SubtitleTooSmall,
    /// 字幕の読み速度が上限超過。
    SubtitleReadingSpeed,
    /// 仮字幕・空字幕の残存。
    PlaceholderSubtitle,
    /// クリップ表示尺が短すぎる。
    ClipTooShort,
    /// 映像／画像タイムラインの空白区間。
    TimelineGap,
    /// 音声ゲイン過大による音割れリスク。
    AudioClippingRisk,
    /// ホスト確定要件 (`CreativeBrief`) 違反。
    BriefRequirementViolation,
}

/// 指摘の重要度。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum QualitySeverity {
    /// 適用保留対象となる必須検査指摘。
    Required,
    /// 改善推奨の任意指摘。
    Advisory,
}

/// 1 件の品質検査指摘。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QualityIssue {
    /// 検査 ID。
    pub check_id: String,
    /// カテゴリ。
    pub category: QualityIssueCategory,
    /// 重要度。
    pub severity: QualitySeverity,
    /// 状態 (`fail` / `unknown` 等)。
    pub status: CheckStatus,
    /// 対象クリップ・制約識別子（任意）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// 発生代表フレーム（任意）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame: Option<u64>,
    /// 期待値。
    pub expected: String,
    /// 実測値。
    pub actual: String,
    /// 人間向け説明。
    pub message: String,
    /// 推奨アクション。
    pub suggested_action: String,
}

/// ドラフト品質検査レポート。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QualityReport {
    /// 検査したドラフト版番号。
    pub draft_revision: u64,
    /// 必須検査がすべて合格（fail / unknown が 0 件）か。
    pub passed_required: bool,
    /// 必須検査の fail 件数。
    pub failed_required_count: usize,
    /// 必須検査の unknown 件数。
    pub unknown_required_count: usize,
    /// 任意指摘件数。
    pub advisory_issue_count: usize,
    /// 検出された全指摘一覧。
    pub issues: Vec<QualityIssue>,
}

const fn default_min_image_sec() -> f64 {
    0.5
}

const fn default_min_subtitle_sec() -> f64 {
    0.8
}

const fn default_min_font_size() -> f64 {
    32.0
}

const fn default_max_cps() -> f64 {
    9.0
}

const fn default_safe_margin_ratio() -> f64 {
    0.06
}

/// `check_draft_quality` の検査オプション。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct QualityCheckOptions {
    /// 検査対象フレーム範囲 `[start, end)`（省略時は全体）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_range: Option<(u64, u64)>,
    /// 画像クリップの最小推奨秒数（既定 `0.5`）。
    #[serde(default = "default_min_image_sec")]
    pub min_image_duration_seconds: f64,
    /// 字幕クリップの最小推奨秒数（既定 `0.8`）。
    #[serde(default = "default_min_subtitle_sec")]
    pub min_subtitle_duration_seconds: f64,
    /// 字幕の最小推奨フォントサイズ（既定 `32.0`）。
    #[serde(default = "default_min_font_size")]
    pub min_subtitle_font_size: f64,
    /// 字幕の最大推奨読み速度（文字/秒、既定 `9.0`）。
    #[serde(default = "default_max_cps")]
    pub max_chars_per_second: f64,
    /// キャンバス四辺の安全余白比率（既定 `0.06`）。
    #[serde(default = "default_safe_margin_ratio")]
    pub safe_margin_ratio: f64,
}

impl Default for QualityCheckOptions {
    fn default() -> Self {
        Self {
            frame_range: None,
            min_image_duration_seconds: default_min_image_sec(),
            min_subtitle_duration_seconds: default_min_subtitle_sec(),
            min_subtitle_font_size: default_min_font_size(),
            max_chars_per_second: default_max_cps(),
            safe_margin_ratio: default_safe_margin_ratio(),
        }
    }
}

const fn default_max_frames() -> usize {
    12
}

const fn default_tile_width() -> u32 {
    320
}

const fn default_tile_height() -> u32 {
    180
}

const fn default_true() -> bool {
    true
}

/// `render_draft_contact_sheet` のオプション。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ContactSheetOptions {
    /// 抽出対象シーン ID 一覧（省略時は全タイムライン）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scene_ids: Option<Vec<String>>,
    /// 抽出フレーム上限（既定 `12`、`1..=24` にクランプ）。
    #[serde(default = "default_max_frames")]
    pub max_frames: usize,
    /// 1 タイルの幅（既定 `320`、`160..=640`）。
    #[serde(default = "default_tile_width")]
    pub tile_width: u32,
    /// 1 タイルの高さ（既定 `180`、`90..=360`）。
    #[serde(default = "default_tile_height")]
    pub tile_height: u32,
    /// ホスト管理の一時サブディレクトリへ PNG を保存するか（任意パス指定不可）。
    #[serde(default = "default_true")]
    pub save_to_managed_temp: bool,
    /// PNG base64 を JSON 応答へ同梱するか（LLM コンテキスト節約のため既定 `false`）。
    #[serde(default)]
    pub include_base64: bool,
}

impl Default for ContactSheetOptions {
    fn default() -> Self {
        Self {
            scene_ids: None,
            max_frames: default_max_frames(),
            tile_width: default_tile_width(),
            tile_height: default_tile_height(),
            save_to_managed_temp: true,
            include_base64: false,
        }
    }
}

/// 合成済みフレームキャッシュキー（素材版・配置・字幕・解像度・時刻を含む）。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CompositeFrameCacheKey {
    /// 対象フレーム番号。
    pub frame_index: u64,
    /// 出力タイル解像度 `(width, height)`。
    pub resolution: (u32, u32),
    /// アクティブクリップ構成・素材属性・字幕内容・変換のフィンガープリント。
    pub content_fingerprint: u64,
}

/// コンタクトシート内の 1 タイルメタ情報。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContactSheetFrameInfo {
    /// 抽出フレーム位置。
    pub frame: u64,
    /// 抽出時刻（秒）。
    pub time_seconds: f64,
    /// 対応シーン ID（任意）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scene_id: Option<String>,
    /// 抽出理由（`"midpoint"`, `"start"`, `"end"`, `"transition"`）。
    pub sample_reason: String,
    /// 描画成功したか。
    pub rendered: bool,
    /// 未描画・欠損素材の理由（任意）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unrendered_reason: Option<String>,
    /// キャッシュヒットしたか。
    pub cache_hit: bool,
}

/// `render_draft_contact_sheet` の出力。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContactSheetResult {
    /// 描画時点のドラフト版番号。
    pub draft_revision: u64,
    /// 使用レンダラ（`"cpu_software"`）。
    pub renderer: String,
    /// 列数。
    pub columns: u32,
    /// 行数。
    pub rows: u32,
    /// シート幅（px）。
    pub sheet_width: u32,
    /// シート高さ（px）。
    pub sheet_height: u32,
    /// PNG 画像の base64 表現（`include_base64: true` 時のみ格納）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub image_base64_png: String,
    /// 保存先パス（指定時）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_path: Option<String>,
    /// 各タイルの抽出メタ情報。
    pub frames: Vec<ContactSheetFrameInfo>,
}

/// AI 批評アイテム（019 §5.2）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewCritiqueItem {
    /// 対象シーン ID。
    pub scene_id: String,
    /// 対象フレーム。
    pub frame: u64,
    /// 指摘内容。
    pub issue: String,
    /// 根拠（観察事実）。
    pub evidence: String,
    /// 推奨修正操作。
    pub suggested_action: String,
}

/// 自己修正ループの停止理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepairStopReason {
    /// 必須違反・改善対象なし。
    Clean,
    /// 最大周回数（初期案 2 周）に到達。
    MaxRoundsReached,
    /// 改善が見られないため停止。
    NoImprovement,
    /// 同一指摘が再発したため停止。
    RecurringIssue,
    /// 必須違反件数が増えたため候補を破棄して停止。
    RequiredViolationRegressed,
    /// 許可された対象シーン／クリップ範囲外の変更を拒否。
    OutOfScopeMutation,
    /// 期待ドラフト版と不一致。
    StaleDraftRevision,
    /// 予算切れ。
    BudgetExhausted,
    /// キャンセル要求。
    Cancelled,
}

/// 1 ラウンドの自己修正試行結果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepairRoundOutcome {
    /// 試行ラウンド番号（1 始まり）。
    pub round: usize,
    /// 候補パッチが採用・適用されたか。
    pub accepted: bool,
    /// ループ停止理由（継続可能なら `None`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<RepairStopReason>,
    /// 検証後の品質レポート。
    pub report: QualityReport,
}

/// 019 §5.2 に沿った最大 2 周・対象限定・後退破棄ガード付き自己修正コントローラ。
#[derive(Debug, Clone)]
pub struct RepairLoopController {
    max_rounds: usize,
    current_round: usize,
    last_required_failures: usize,
    last_total_issues: usize,
    seen_issue_fingerprints: HashSet<String>,
}

impl RepairLoopController {
    /// 初期品質レポートから自己修正コントローラを生成する（`max_rounds` は最大 `2` に制限）。
    #[must_use]
    pub fn new(initial_report: &QualityReport, max_rounds: usize) -> Self {
        let fps: HashSet<String> = initial_report
            .issues
            .iter()
            .map(issue_fingerprint)
            .collect();
        Self {
            max_rounds: max_rounds.min(2),
            current_round: 0,
            last_required_failures: initial_report.failed_required_count
                + initial_report.unknown_required_count,
            last_total_issues: initial_report.issues.len(),
            seen_issue_fingerprints: fps,
        }
    }

    /// 修正候補パッチを対象範囲・許可操作・版・必須違反非増加・改善有無で検証し、合格時のみ適用する。
    // キャンセル/予算/版/範囲/許可操作/必須違反後退/再発/改善有無の全停止ガードを1関数で直列評価するため許容
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    pub fn try_apply_round(
        &mut self,
        sandbox: &mut DraftSandbox,
        expected_revision: u64,
        permitted_clip_ids: &HashSet<String>,
        candidate_command: EditCommand,
        confirmed_brief: Option<&CreativeBrief>,
        options: &QualityCheckOptions,
        budget_exhausted: bool,
        cancelled: bool,
    ) -> RepairRoundOutcome {
        let current_report = check_draft_quality(
            sandbox.draft_document(),
            Some(sandbox.base_document()),
            confirmed_brief,
            sandbox.draft_revision(),
            options,
        );
        if cancelled {
            return RepairRoundOutcome {
                round: self.current_round,
                accepted: false,
                stop_reason: Some(RepairStopReason::Cancelled),
                report: current_report,
            };
        }
        if budget_exhausted {
            return RepairRoundOutcome {
                round: self.current_round,
                accepted: false,
                stop_reason: Some(RepairStopReason::BudgetExhausted),
                report: current_report,
            };
        }
        if self.current_round >= self.max_rounds {
            return RepairRoundOutcome {
                round: self.current_round,
                accepted: false,
                stop_reason: Some(RepairStopReason::MaxRoundsReached),
                report: current_report,
            };
        }
        if sandbox.draft_revision() != expected_revision {
            return RepairRoundOutcome {
                round: self.current_round,
                accepted: false,
                stop_reason: Some(RepairStopReason::StaleDraftRevision),
                report: current_report,
            };
        }

        // fail-closed: 空の許可集合または破壊的コマンド（削除・レイヤー変更等）は即拒否する
        if permitted_clip_ids.is_empty() || !is_command_allowed_in_repair(&candidate_command) {
            return RepairRoundOutcome {
                round: self.current_round,
                accepted: false,
                stop_reason: Some(RepairStopReason::OutOfScopeMutation),
                report: current_report,
            };
        }

        self.current_round += 1;
        let current_req =
            current_report.failed_required_count + current_report.unknown_required_count;
        let current_total = current_report.issues.len();

        let mut simulated = sandbox.clone();
        if simulated.apply_command_atomic(candidate_command).is_err() {
            return RepairRoundOutcome {
                round: self.current_round,
                accepted: false,
                stop_reason: Some(RepairStopReason::NoImprovement),
                report: current_report,
            };
        }

        // 許可対象クリップ・メタ・レイヤー属性・アセットのスコープ外差分を拒否する
        if has_out_of_scope_diff(
            sandbox.draft_document(),
            simulated.draft_document(),
            permitted_clip_ids,
        ) {
            return RepairRoundOutcome {
                round: self.current_round,
                accepted: false,
                stop_reason: Some(RepairStopReason::OutOfScopeMutation),
                report: current_report,
            };
        }

        let after_report = check_draft_quality(
            simulated.draft_document(),
            Some(simulated.base_document()),
            confirmed_brief,
            simulated.draft_revision(),
            options,
        );
        let after_req = after_report.failed_required_count + after_report.unknown_required_count;
        if after_req > current_req {
            return RepairRoundOutcome {
                round: self.current_round,
                accepted: false,
                stop_reason: Some(RepairStopReason::RequiredViolationRegressed),
                report: after_report,
            };
        }

        let after_total = after_report.issues.len();
        let after_fps: HashSet<String> =
            after_report.issues.iter().map(issue_fingerprint).collect();
        let improved = after_req < current_req || after_total < current_total;
        if !improved {
            let recurring = after_req > 0
                && after_fps
                    .iter()
                    .all(|fp| self.seen_issue_fingerprints.contains(fp));
            return RepairRoundOutcome {
                round: self.current_round,
                accepted: false,
                stop_reason: Some(if recurring {
                    RepairStopReason::RecurringIssue
                } else {
                    RepairStopReason::NoImprovement
                }),
                report: after_report,
            };
        }

        // シミュレーション済みサンドボックスをそのまま採用し二重適用を避ける
        *sandbox = simulated;
        self.last_required_failures = after_req;
        self.last_total_issues = after_total;
        self.seen_issue_fingerprints.extend(after_fps);

        let stop_reason = if after_report.passed_required && after_total == 0 {
            Some(RepairStopReason::Clean)
        } else if self.current_round >= self.max_rounds {
            Some(RepairStopReason::MaxRoundsReached)
        } else {
            None
        };

        RepairRoundOutcome {
            round: self.current_round,
            accepted: true,
            stop_reason,
            report: after_report,
        }
    }
}

fn issue_fingerprint(issue: &QualityIssue) -> String {
    format!(
        "{}:{}",
        issue.check_id,
        issue.target.as_deref().unwrap_or("")
    )
}

fn is_command_allowed_in_repair(cmd: &EditCommand) -> bool {
    match cmd {
        EditCommand::SetParameter { .. }
        | EditCommand::MoveClip { .. }
        | EditCommand::TrimLeft { .. }
        | EditCommand::TrimRight { .. } => true,
        EditCommand::Batch { commands } => commands.iter().all(is_command_allowed_in_repair),
        _ => false,
    }
}

fn collect_clip_map(doc: &ProjectDocument) -> HashMap<String, (&str, &Clip)> {
    let mut map = HashMap::new();
    for layer in &doc.layers {
        for clip in &layer.clips {
            map.insert(clip.id.as_str().to_owned(), (layer.id.as_str(), clip));
        }
    }
    map
}

fn has_out_of_scope_diff(
    before: &ProjectDocument,
    after: &ProjectDocument,
    permitted_clip_ids: &HashSet<String>,
) -> bool {
    if before.name != after.name
        || before.resolution != after.resolution
        || before.background_color != after.background_color
        || before.fps != after.fps
        || before.timeline_length != after.timeline_length
        || before.assets != after.assets
        || before.layers.len() != after.layers.len()
    {
        return true;
    }
    for (bl, al) in before.layers.iter().zip(after.layers.iter()) {
        if bl.id != al.id
            || bl.visible != al.visible
            || bl.muted != al.muted
            || bl.locked != al.locked
        {
            return true;
        }
    }
    let b = collect_clip_map(before);
    let a = collect_clip_map(after);
    for (id, (bl, bc)) in &b {
        if permitted_clip_ids.contains(id) {
            // 違反クリップを非表示レイヤーへ移動して検査から隠蔽する変更を拒否する
            if let Some((al, _)) = a.get(id)
                && al != bl
            {
                let before_vis = before
                    .layers
                    .iter()
                    .find(|l| l.id.as_str() == *bl)
                    .is_some_and(|l| l.visible);
                let after_vis = after
                    .layers
                    .iter()
                    .find(|l| l.id.as_str() == *al)
                    .is_some_and(|l| l.visible);
                if before_vis && !after_vis {
                    return true;
                }
            }
            continue;
        }
        match a.get(id) {
            Some((al, ac)) if al == bl && ac == bc => {}
            _ => return true,
        }
    }
    for id in a.keys() {
        if !permitted_clip_ids.contains(id) && !b.contains_key(id) {
            return true;
        }
    }
    false
}

fn eval_static_value(param: &AnimatedParameter) -> Option<f64> {
    match param {
        AnimatedParameter::Constant { value } if value.is_finite() => Some(*value),
        AnimatedParameter::Easing { start_value, .. } if start_value.is_finite() => {
            Some(*start_value)
        }
        AnimatedParameter::Keyframes { keyframes, .. } => keyframes
            .first()
            .map(|kf| kf.value)
            .filter(|v| v.is_finite()),
        _ => None,
    }
}

fn clip_overlaps_range(clip: &Clip, range: Option<(u64, u64)>) -> bool {
    let Some((rs, re)) = range else {
        return true;
    };
    let cs = clip.timeline_start.get();
    let ce = cs.saturating_add(clip.duration.get());
    cs < re && rs < ce
}

struct MeasuredSubtitleBox {
    clip_id: String,
    start: u64,
    end: u64,
    left: f64,
    top: f64,
    right: f64,
    bottom: f64,
}

fn boxes_intersect(a: &MeasuredSubtitleBox, b: &MeasuredSubtitleBox) -> bool {
    a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom
}

/// タイムライン下書きに対して Q5 の定量品質検査を実行する。
#[must_use]
// 字幕重なり・はみ出し・フォント・読み速度・仮字幕・短尺・空白・音割れ・確定要件を1パス検査するため許容
#[allow(clippy::too_many_lines)]
pub fn check_draft_quality(
    doc: &ProjectDocument,
    base_doc: Option<&ProjectDocument>,
    confirmed_brief: Option<&CreativeBrief>,
    draft_revision: u64,
    options: &QualityCheckOptions,
) -> QualityReport {
    let mut issues = Vec::new();
    let fps = doc.fps.as_f64().max(1.0);
    let canvas_w = f64::from(doc.resolution.width.get().max(1));
    let canvas_h = f64::from(doc.resolution.height.get().max(1));
    let margin = if options.safe_margin_ratio.is_finite() {
        options.safe_margin_ratio.clamp(0.0, 0.30)
    } else {
        default_safe_margin_ratio()
    };
    let min_image_sec = if options.min_image_duration_seconds.is_finite() {
        options.min_image_duration_seconds.max(0.0)
    } else {
        default_min_image_sec()
    };
    let min_sub_sec = if options.min_subtitle_duration_seconds.is_finite() {
        options.min_subtitle_duration_seconds.max(0.0)
    } else {
        default_min_subtitle_sec()
    };
    let min_font_size = if options.min_subtitle_font_size.is_finite() {
        options.min_subtitle_font_size.max(0.0)
    } else {
        default_min_font_size()
    };
    let max_cps = if options.max_chars_per_second.is_finite() {
        options.max_chars_per_second.max(0.1)
    } else {
        default_max_cps()
    };
    let canvas_left = -canvas_w * 0.5;
    let canvas_right = canvas_w * 0.5;
    let canvas_top = -canvas_h * 0.5;
    let canvas_bottom = canvas_h * 0.5;
    let safe_left = canvas_left + canvas_w * margin;
    let safe_right = canvas_right - canvas_w * margin;
    let safe_top = canvas_top + canvas_h * margin;
    let safe_bottom = canvas_bottom - canvas_h * margin;
    let max_wrap_px = doc.resolution.width.get().max(64);

    let mut visual_spans: Vec<(u64, u64)> = Vec::new();
    let mut subtitle_boxes: Vec<MeasuredSubtitleBox> = Vec::new();

    for layer in &doc.layers {
        let layer_visible = layer.visible;
        for clip in &layer.clips {
            if !clip_overlaps_range(clip, options.frame_range) {
                continue;
            }
            let start = clip.timeline_start.get();
            let dur_f = clip.duration.get();
            let end = start.saturating_add(dur_f);
            // u64 フレーム数は通常タイムライン範囲内で f64 変換安全
            #[allow(clippy::cast_precision_loss)]
            let dur_sec = dur_f as f64 / fps;

            match &clip.kind {
                ClipKind::Image { .. } | ClipKind::Video { .. } => {
                    // 非表示・非ミュートレイヤーの動画音声は AudioMixer で再生されるため先に検査する
                    if let ClipKind::Video { audio: Some(a), .. } = &clip.kind
                        && !a.muted
                        && !layer.muted
                        && let Some(gain) = eval_static_value(&a.gain_db)
                        && gain > 0.5
                    {
                        issues.push(QualityIssue {
                            check_id: format!("audio_clipping_risk:{}", clip.id),
                            category: QualityIssueCategory::AudioClippingRisk,
                            severity: QualitySeverity::Advisory,
                            status: CheckStatus::Fail,
                            target: Some(clip.id.as_str().to_owned()),
                            frame: Some(start),
                            expected: "<= 0.5 dB".to_owned(),
                            actual: format!("{gain:.1} dB"),
                            message: "動画音声のゲインが高めで音割れの可能性があります".to_owned(),
                            suggested_action: "gain_db を 0.0 dB 以下へ調整してください".to_owned(),
                        });
                    }
                    if !layer_visible {
                        continue;
                    }
                    visual_spans.push((start, end));
                    if dur_sec + 1e-6 < min_image_sec {
                        issues.push(QualityIssue {
                            check_id: format!("clip_too_short:{}", clip.id),
                            category: QualityIssueCategory::ClipTooShort,
                            severity: QualitySeverity::Advisory,
                            status: CheckStatus::Fail,
                            target: Some(clip.id.as_str().to_owned()),
                            frame: Some(start),
                            expected: format!(">= {min_image_sec:.2}s"),
                            actual: format!("{dur_sec:.2}s"),
                            message: "画像・動画クリップの表示時間が短すぎます".to_owned(),
                            suggested_action: "尺を延長するか隣接クリップと統合してください"
                                .to_owned(),
                        });
                    }
                }
                ClipKind::Audio { audio, .. } => {
                    if !audio.muted
                        && !layer.muted
                        && let Some(gain) = eval_static_value(&audio.gain_db)
                        && gain > 0.5
                    {
                        issues.push(QualityIssue {
                            check_id: format!("audio_clipping_risk:{}", clip.id),
                            category: QualityIssueCategory::AudioClippingRisk,
                            severity: QualitySeverity::Advisory,
                            status: CheckStatus::Fail,
                            target: Some(clip.id.as_str().to_owned()),
                            frame: Some(start),
                            expected: "<= 0.5 dB".to_owned(),
                            actual: format!("{gain:.1} dB"),
                            message: "音声クリップのゲインが高めで音割れの可能性があります"
                                .to_owned(),
                            suggested_action: "gain_db を 0.0 dB 以下へ調整してください".to_owned(),
                        });
                    }
                }
                ClipKind::Subtitle(sub) => {
                    if !layer_visible {
                        continue;
                    }
                    if is_placeholder_subtitle(&sub.text) {
                        issues.push(QualityIssue {
                            check_id: format!("placeholder_subtitle:{}", clip.id),
                            category: QualityIssueCategory::PlaceholderSubtitle,
                            severity: QualitySeverity::Required,
                            status: CheckStatus::Fail,
                            target: Some(clip.id.as_str().to_owned()),
                            frame: Some(start),
                            expected: "実本文字幕".to_owned(),
                            actual: sub.text.clone(),
                            message: "仮字幕または空字幕が残っています".to_owned(),
                            suggested_action: "確定字幕本文へ置き換えてください".to_owned(),
                        });
                    }
                    if dur_sec + 1e-6 < min_sub_sec {
                        issues.push(QualityIssue {
                            check_id: format!("subtitle_too_short:{}", clip.id),
                            category: QualityIssueCategory::ClipTooShort,
                            severity: QualitySeverity::Advisory,
                            status: CheckStatus::Fail,
                            target: Some(clip.id.as_str().to_owned()),
                            frame: Some(start),
                            expected: format!(">= {min_sub_sec:.2}s"),
                            actual: format!("{dur_sec:.2}s"),
                            message: "字幕の表示時間が短すぎます".to_owned(),
                            suggested_action: "表示時間を延長してください".to_owned(),
                        });
                    }
                    let char_count = sub.text.chars().count();
                    if dur_sec > 0.05 && char_count > 0 {
                        // 文字数は通常字幕サイズで f64 変換安全
                        #[allow(clippy::cast_precision_loss)]
                        let cps = char_count as f64 / dur_sec;
                        if cps > max_cps {
                            issues.push(QualityIssue {
                                check_id: format!("subtitle_reading_speed:{}", clip.id),
                                category: QualityIssueCategory::SubtitleReadingSpeed,
                                severity: QualitySeverity::Advisory,
                                status: CheckStatus::Fail,
                                target: Some(clip.id.as_str().to_owned()),
                                frame: Some(start),
                                expected: format!("<= {max_cps:.1} chars/s"),
                                actual: format!("{cps:.1} chars/s"),
                                message: "字幕の読み速度が上限を超えています".to_owned(),
                                suggested_action: "文面を簡潔にするか表示尺を延長してください"
                                    .to_owned(),
                            });
                        }
                    }

                    let font_size = eval_static_value(&sub.font_size).unwrap_or(48.0);
                    if font_size + 1e-3 < min_font_size {
                        issues.push(QualityIssue {
                            check_id: format!("subtitle_too_small:{}", clip.id),
                            category: QualityIssueCategory::SubtitleTooSmall,
                            severity: QualitySeverity::Advisory,
                            status: CheckStatus::Fail,
                            target: Some(clip.id.as_str().to_owned()),
                            frame: Some(start),
                            expected: format!(">= {min_font_size:.0}px"),
                            actual: format!("{font_size:.1}px"),
                            message: "字幕フォントサイズが推奨下限より小さいです".to_owned(),
                            suggested_action:
                                "batch_update_subtitles で最小フォントサイズを引き上げてください"
                                    .to_owned(),
                        });
                    }

                    if sub.text.trim().is_empty() {
                        continue;
                    }

                    let sub_wrap_px = effective_subtitle_wrap_width(sub, max_wrap_px);
                    // f64 フォントサイズを cosmic-text 用 f32 へ変換
                    #[allow(clippy::cast_possible_truncation)]
                    let metrics = measure_subtitle_layout(sub, font_size as f32, sub_wrap_px);
                    if metrics.fallback_used {
                        issues.push(QualityIssue {
                            check_id: format!("subtitle_font_fallback:{}", clip.id),
                            category: QualityIssueCategory::SubtitleFontFallback,
                            severity: QualitySeverity::Advisory,
                            status: CheckStatus::Unknown,
                            target: Some(clip.id.as_str().to_owned()),
                            frame: Some(start),
                            expected: format!("font `{}` resolved", metrics.requested_font_family),
                            actual: "fallback metrics used".to_owned(),
                            message: "字幕フォントが未解決のため推定メトリクスで計測しました"
                                .to_owned(),
                            suggested_action:
                                "利用可能なローカルフォントを指定するかフォント配置を確認してください"
                                    .to_owned(),
                        });
                    }
                    let half_w = f64::from(metrics.measured_width_px) * 0.5;
                    let half_h = f64::from(metrics.measured_height_px) * 0.5;
                    let sample_local = [0_u64, dur_f / 2, dur_f.saturating_sub(1)];
                    let mut left = f64::INFINITY;
                    let mut top = f64::INFINITY;
                    let mut right = f64::NEG_INFINITY;
                    let mut bottom = f64::NEG_INFINITY;
                    for lf in sample_local {
                        let ectx = crate::core::animation::EvaluationContext::new(
                            lf,
                            clip.effect_offset_frames,
                            clip.effect_duration_frames.unwrap_or(clip.duration),
                            doc.fps,
                        );
                        if let Ok(eval) = sub.visual.evaluate(ectx) {
                            for (lx, ly) in [
                                (-half_w, -half_h),
                                (half_w, -half_h),
                                (half_w, half_h),
                                (-half_w, half_h),
                            ] {
                                let (px, py) = eval.matrix.transform_point(lx, ly);
                                left = left.min(px);
                                top = top.min(py);
                                right = right.max(px);
                                bottom = bottom.max(py);
                            }
                        }
                    }
                    if !left.is_finite() {
                        let cx = eval_static_value(&sub.visual.x).unwrap_or(0.0);
                        let cy = eval_static_value(&sub.visual.y).unwrap_or(0.0);
                        left = cx - half_w;
                        top = cy - half_h;
                        right = cx + half_w;
                        bottom = cy + half_h;
                    }
                    let box_rect = MeasuredSubtitleBox {
                        clip_id: clip.id.as_str().to_owned(),
                        start,
                        end,
                        left,
                        top,
                        right,
                        bottom,
                    };

                    let outside_canvas = box_rect.left < canvas_left
                        || box_rect.right > canvas_right
                        || box_rect.top < canvas_top
                        || box_rect.bottom > canvas_bottom;
                    let outside_safe = box_rect.left < safe_left
                        || box_rect.right > safe_right
                        || box_rect.top < safe_top
                        || box_rect.bottom > safe_bottom;
                    if outside_canvas {
                        issues.push(QualityIssue {
                            check_id: format!("subtitle_overflow:{}", clip.id),
                            category: QualityIssueCategory::SubtitleOverflow,
                            severity: QualitySeverity::Required,
                            status: CheckStatus::Fail,
                            target: Some(clip.id.as_str().to_owned()),
                            frame: Some(start),
                            expected: format!(
                                "canvas [{canvas_left:.0}..{canvas_right:.0}] x [{canvas_top:.0}..{canvas_bottom:.0}]"
                            ),
                            actual: format!(
                                "[{:.0}..{:.0}] x [{:.0}..{:.0}]",
                                box_rect.left, box_rect.right, box_rect.top, box_rect.bottom
                            ),
                            message: "字幕が画面外にはみ出しています".to_owned(),
                            suggested_action: "apply_scene_layout で位置・改行・サイズを調整してください".to_owned(),
                        });
                    } else if outside_safe {
                        issues.push(QualityIssue {
                            check_id: format!("subtitle_overflow:{}", clip.id),
                            category: QualityIssueCategory::SubtitleOverflow,
                            severity: QualitySeverity::Advisory,
                            status: CheckStatus::Fail,
                            target: Some(clip.id.as_str().to_owned()),
                            frame: Some(start),
                            expected: format!(
                                "safe [{safe_left:.0}..{safe_right:.0}] x [{safe_top:.0}..{safe_bottom:.0}]"
                            ),
                            actual: format!(
                                "[{:.0}..{:.0}] x [{:.0}..{:.0}]",
                                box_rect.left, box_rect.right, box_rect.top, box_rect.bottom
                            ),
                            message: format!(
                                "字幕が安全マージン（{:.0}%）をわずかに超過しています（画面内）",
                                margin * 100.0
                            ),
                            suggested_action: "必要に応じて apply_scene_layout や max_width_px で余白を広げてください".to_owned(),
                        });
                    }
                    subtitle_boxes.push(box_rect);
                }
            }
        }
    }

    // 同時表示中の字幕同士の矩形重なりを検出
    for i in 0..subtitle_boxes.len() {
        for j in (i + 1)..subtitle_boxes.len() {
            let a = &subtitle_boxes[i];
            let b = &subtitle_boxes[j];
            let time_overlap = a.start < b.end && b.start < a.end;
            if time_overlap && boxes_intersect(a, b) {
                let (first_id, second_id) = if a.clip_id <= b.clip_id {
                    (&a.clip_id, &b.clip_id)
                } else {
                    (&b.clip_id, &a.clip_id)
                };
                issues.push(QualityIssue {
                    check_id: format!("subtitle_overlap:{first_id}:{second_id}"),
                    category: QualityIssueCategory::SubtitleOverlap,
                    severity: QualitySeverity::Required,
                    status: CheckStatus::Fail,
                    target: Some(format!("{first_id},{second_id}")),
                    frame: Some(a.start.max(b.start)),
                    expected: "重なりなし".to_owned(),
                    actual: format!("{first_id} と {second_id} が同時刻に重なっています"),
                    message: "字幕クリップ同士が画面上で重なっています".to_owned(),
                    suggested_action: "字幕の Y 座標を分離するか表示時間をずらしてください"
                        .to_owned(),
                });
            }
        }
    }

    // 映像／画像タイムラインの空白区間を検査範囲内で検出（視覚クリップ 0 件も検出）
    let total = doc.total_duration_frames();
    let (scan_start, scan_end) = options.frame_range.unwrap_or((0, total));
    if scan_end > scan_start {
        visual_spans.sort_unstable();
        let mut covered_until = scan_start;
        for (s, e) in visual_spans {
            if e <= scan_start || s >= scan_end {
                continue;
            }
            let cs = s.max(scan_start);
            let ce = e.min(scan_end);
            if cs > covered_until {
                issues.push(QualityIssue {
                    check_id: format!("timeline_gap:{covered_until}_{cs}"),
                    category: QualityIssueCategory::TimelineGap,
                    severity: QualitySeverity::Advisory,
                    status: CheckStatus::Fail,
                    target: None,
                    frame: Some(covered_until),
                    expected: "連続した画像／動画配置".to_owned(),
                    actual: format!("[{covered_until}, {cs}) が空白"),
                    message: "タイムラインに画像／動画の空白区間があります".to_owned(),
                    suggested_action: "前後のクリップを延長または隙間を埋めてください".to_owned(),
                });
            }
            covered_until = covered_until.max(ce);
        }
        if scan_end > covered_until {
            issues.push(QualityIssue {
                check_id: format!("timeline_gap:{covered_until}_{scan_end}"),
                category: QualityIssueCategory::TimelineGap,
                severity: QualitySeverity::Advisory,
                status: CheckStatus::Fail,
                target: None,
                frame: Some(covered_until),
                expected: format!("end >= {scan_end} frames"),
                actual: format!("last visual ends at {covered_until} frames"),
                message: "タイムライン末尾に空白区間があります".to_owned(),
                suggested_action: "末尾クリップを延長するか総尺を調整してください".to_owned(),
            });
        }
    }

    // ホスト確定要件が設定されていれば常に全件再検査して統合する
    if let Some(brief) = confirmed_brief {
        let brief_report = verify_document_against_brief(doc, base_doc, brief);
        for check in brief_report.checks {
            if matches!(check.status, CheckStatus::Fail | CheckStatus::Unknown) {
                issues.push(QualityIssue {
                    check_id: check.check_id,
                    category: QualityIssueCategory::BriefRequirementViolation,
                    severity: if check.required {
                        QualitySeverity::Required
                    } else {
                        QualitySeverity::Advisory
                    },
                    status: check.status,
                    target: check.target,
                    frame: None,
                    expected: check.expected,
                    actual: check.actual,
                    message: check.message,
                    suggested_action: "確定要件に適合するよう該当箇所を修正してください".to_owned(),
                });
            }
        }
    }

    let failed_required_count = issues
        .iter()
        .filter(|i| i.severity == QualitySeverity::Required && i.status == CheckStatus::Fail)
        .count();
    let unknown_required_count = issues
        .iter()
        .filter(|i| i.severity == QualitySeverity::Required && i.status == CheckStatus::Unknown)
        .count();
    let advisory_issue_count = issues
        .iter()
        .filter(|i| i.severity == QualitySeverity::Advisory)
        .count();

    QualityReport {
        draft_revision,
        passed_required: failed_required_count == 0 && unknown_required_count == 0,
        failed_required_count,
        unknown_required_count,
        advisory_issue_count,
        issues,
    }
}

fn select_contact_sheet_samples(
    doc: &ProjectDocument,
    scene_clip_map: &HashMap<String, Vec<String>>,
    options: &ContactSheetOptions,
) -> Vec<(u64, Option<String>, String)> {
    let max_frames = options.max_frames.clamp(1, 24);
    let mut samples: Vec<(u64, Option<String>, String)> = Vec::new();
    let mut seen_frames = HashSet::new();
    let mut scene_bounds: Vec<(String, u64, u64)> = Vec::new();

    if !scene_clip_map.is_empty() {
        let mut scene_entries: Vec<(&String, &Vec<String>)> = scene_clip_map.iter().collect();
        scene_entries.sort_by(|a, b| a.0.cmp(b.0));
        for (scene_id, clip_ids) in scene_entries {
            if let Some(ref filter) = options.scene_ids
                && !filter.iter().any(|s| s == scene_id)
            {
                continue;
            }
            let bounds = doc
                .layers
                .iter()
                .flat_map(|l| l.clips.iter())
                .filter(|c| clip_ids.iter().any(|id| id == c.id.as_str()))
                .map(|c| {
                    let s = c.timeline_start.get();
                    (s, s.saturating_add(c.duration.get()))
                })
                .reduce(|acc, cur| (acc.0.min(cur.0), acc.1.max(cur.1)));
            if let Some((s, e)) = bounds {
                let mid = s + e.saturating_sub(s) / 2;
                if seen_frames.insert(mid) {
                    samples.push((mid, Some(scene_id.clone()), "midpoint".to_owned()));
                }
                scene_bounds.push((scene_id.clone(), s, e));
                if samples.len() >= max_frames {
                    return samples;
                }
            }
        }

        // 余剰枠がある場合はシーン開始・終了・遷移直前フレームも追加抽出する
        for (scene_id, s, e) in scene_bounds {
            for (frame, reason) in [
                (s, "start"),
                (e.saturating_sub(1), "end"),
                (s.saturating_sub(1), "transition"),
            ] {
                if samples.len() >= max_frames {
                    return samples;
                }
                if s == 0 && reason == "transition" {
                    continue;
                }
                if seen_frames.insert(frame) {
                    samples.push((frame, Some(scene_id.clone()), reason.to_owned()));
                }
            }
        }
    }

    if samples.is_empty() {
        let total = doc.total_duration_frames().max(1);
        let step_count = max_frames
            .min(usize::try_from(total).unwrap_or(max_frames))
            .max(1);
        for i in 0..step_count {
            let frame = if step_count == 1 {
                total / 2
            } else {
                let i_u64 = u64::try_from(i).unwrap_or(0);
                let den = u64::try_from(step_count - 1).unwrap_or(1);
                (total.saturating_sub(1)).saturating_mul(i_u64) / den
            };
            if seen_frames.insert(frame) {
                samples.push((frame, None, "timeline_sample".to_owned()));
            }
        }
    }

    samples.truncate(max_frames);
    samples
}

fn compute_frame_fingerprint(
    doc: &ProjectDocument,
    frame: u64,
    tile_w: u32,
    tile_h: u32,
    scope: Option<&AllowedFolderScope>,
    project_dir: Option<&Path>,
) -> u64 {
    let mut hasher = DefaultHasher::new();
    doc.resolution.width.get().hash(&mut hasher);
    doc.resolution.height.get().hash(&mut hasher);
    doc.background_color.red.hash(&mut hasher);
    doc.background_color.green.hash(&mut hasher);
    doc.background_color.blue.hash(&mut hasher);
    doc.background_color.alpha.hash(&mut hasher);
    doc.fps.numerator().hash(&mut hasher);
    doc.fps.denominator().hash(&mut hasher);
    tile_w.hash(&mut hasher);
    tile_h.hash(&mut hasher);
    frame.hash(&mut hasher);
    for layer in &doc.layers {
        layer.visible.hash(&mut hasher);
        for clip in &layer.clips {
            let cs = clip.timeline_start.get();
            let ce = cs.saturating_add(clip.duration.get());
            if cs <= frame && frame < ce {
                clip.id.as_str().hash(&mut hasher);
                cs.hash(&mut hasher);
                ce.hash(&mut hasher);
                clip.effect_offset_frames.hash(&mut hasher);
                clip.effect_duration_frames
                    .map(crate::core::time::FrameCount::get)
                    .hash(&mut hasher);
                if let Ok(json_str) = serde_json::to_string(&clip.kind) {
                    json_str.hash(&mut hasher);
                }
                let asset_id = match &clip.kind {
                    ClipKind::Image { asset_id, .. } | ClipKind::Video { asset_id, .. } => {
                        Some(asset_id)
                    }
                    _ => None,
                };
                if let Some(aid) = asset_id
                    && let Some(asset) = doc.assets.iter().find(|a| a.id == *aid)
                {
                    format!("{:?}", asset.status).hash(&mut hasher);
                    if let Some(resolved) = resolve_existing_asset_path(&asset.path, project_dir)
                        && scope.is_none_or(|s| s.validate_path(&resolved).is_ok())
                    {
                        resolved.hash(&mut hasher);
                        if let Ok(meta) = fs::metadata(&resolved) {
                            meta.len().hash(&mut hasher);
                            if let Ok(modified) = meta.modified()
                                && let Ok(dur) = modified.duration_since(std::time::UNIX_EPOCH)
                            {
                                dur.as_secs().hash(&mut hasher);
                                dur.subsec_nanos().hash(&mut hasher);
                            }
                        }
                    }
                }
            }
        }
    }
    hasher.finish()
}

fn load_asset_image_cached(
    doc: &ProjectDocument,
    asset_id: &AssetId,
    scope: Option<&AllowedFolderScope>,
    project_dir: Option<&Path>,
    loaded: &mut HashMap<AssetId, Result<Arc<VideoFrameBuffer>, String>>,
    errors: &mut Vec<String>,
) -> Option<Arc<VideoFrameBuffer>> {
    if let Some(hit) = loaded.get(asset_id) {
        return match hit {
            Ok(arc) => Some(Arc::clone(arc)),
            Err(err) => {
                errors.push(err.clone());
                None
            }
        };
    }
    let Some(asset) = doc.assets.iter().find(|a| a.id == *asset_id) else {
        let msg = format!("asset `{asset_id}` missing from document");
        errors.push(msg.clone());
        loaded.insert(asset_id.clone(), Err(msg));
        return None;
    };
    if matches!(asset.kind, AssetKind::Video { .. }) {
        let msg = format!("video asset `{asset_id}` preview skipped in CPU contact sheet");
        errors.push(msg.clone());
        loaded.insert(asset_id.clone(), Err(msg));
        return None;
    }
    let Some(candidate) = resolve_existing_asset_path(&asset.path, project_dir) else {
        let msg = format!("asset `{asset_id}` file not found");
        errors.push(msg.clone());
        loaded.insert(asset_id.clone(), Err(msg));
        return None;
    };
    let safe_path = if let Some(guard) = scope {
        match guard.validate_path(&candidate) {
            Ok(p) => p,
            Err(err) => {
                let msg = format!("asset `{asset_id}` blocked: {err}");
                errors.push(msg.clone());
                loaded.insert(asset_id.clone(), Err(msg));
                return None;
            }
        }
    } else {
        candidate
    };

    match load_image_file(&safe_path, Some(1280)) {
        Ok(buf) => {
            let arc = Arc::new(buf);
            loaded.insert(asset_id.clone(), Ok(Arc::clone(&arc)));
            Some(arc)
        }
        Err(err) => {
            let msg = format!("asset `{asset_id}` decode failed: {err}");
            errors.push(msg.clone());
            loaded.insert(asset_id.clone(), Err(msg));
            None
        }
    }
}

static CONTACT_SHEET_SEQ: AtomicU64 = AtomicU64::new(0);

/// ホスト管理外へのパストラバーサル・シンボリックリンク・既存ファイル上書きを拒否して PNG を保存する。
///
/// # Errors
///
/// 不正パス、許可ルート外、既存ファイル衝突、I/O 失敗時にエラーを返す。
pub fn write_contact_sheet_safe(
    target_path: &Path,
    png_bytes: &[u8],
    allowed_root: &Path,
) -> Result<(), String> {
    if target_path
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(format!(
            "contact sheet path must not contain parent traversal: {}",
            target_path.display()
        ));
    }
    if fs::symlink_metadata(target_path).is_ok() {
        return Err(format!(
            "refusing to overwrite existing file: {}",
            target_path.display()
        ));
    }
    let parent = target_path
        .parent()
        .ok_or_else(|| "contact sheet path has no parent directory".to_owned())?;
    let canon_root = fs::canonicalize(allowed_root)
        .map_err(|e| format!("failed to resolve allowed root: {e}"))?;
    let canon_parent =
        fs::canonicalize(parent).map_err(|e| format!("failed to resolve parent dir: {e}"))?;
    if !canon_parent.starts_with(&canon_root) {
        return Err(format!(
            "contact sheet output dir is outside allowed root: {}",
            target_path.display()
        ));
    }
    let seq = CONTACT_SHEET_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let file_name = target_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("sheet.png");
    let tmp_path = target_path.with_file_name(format!("{file_name}.tmp.{pid}.{seq}"));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp_path)
        .map_err(|e| format!("failed to create contact sheet temp PNG: {e}"))?;
    if let Err(err) = file.write_all(png_bytes) {
        drop(file);
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("failed to write contact sheet PNG: {err}"));
    }
    drop(file);
    // hard_link で既存ファイルを絶対に上書きせず原子公開する（未対応環境のみ rename へフォールバック）
    match fs::hard_link(&tmp_path, target_path) {
        Ok(()) => {
            let _ = fs::remove_file(&tmp_path);
            Ok(())
        }
        Err(err)
            if matches!(
                err.kind(),
                std::io::ErrorKind::Unsupported | std::io::ErrorKind::PermissionDenied
            ) =>
        {
            if let Err(ren_err) = fs::rename(&tmp_path, target_path) {
                let _ = fs::remove_file(&tmp_path);
                if fs::symlink_metadata(target_path)
                    .is_ok_and(|m| !m.file_type().is_symlink() && m.is_file() && m.len() > 0)
                {
                    return Ok(());
                }
                return Err(format!("failed to finalize contact sheet PNG: {ren_err}"));
            }
            Ok(())
        }
        Err(err) => {
            let _ = fs::remove_file(&tmp_path);
            if fs::symlink_metadata(target_path)
                .is_ok_and(|m| !m.file_type().is_symlink() && m.is_file() && m.len() > 0)
            {
                return Ok(());
            }
            Err(format!("failed to finalize contact sheet PNG: {err}"))
        }
    }
}

/// CPU ソフトウェア合成を用いて下書き代表フレームのコンタクトシート PNG を生成する。
///
/// # Errors
///
/// PNG エンコード失敗または一時ファイル保存エラー時にエラーを返す。
#[allow(clippy::implicit_hasher)]
pub fn render_draft_contact_sheet(
    doc: &ProjectDocument,
    scene_clip_map: &HashMap<String, Vec<String>>,
    scope: Option<&AllowedFolderScope>,
    draft_revision: u64,
    options: &ContactSheetOptions,
    cache: Option<&mut HashMap<CompositeFrameCacheKey, Arc<VideoFrameBuffer>>>,
) -> Result<ContactSheetResult, String> {
    render_draft_contact_sheet_in_project(
        doc,
        scene_clip_map,
        scope,
        None,
        draft_revision,
        options,
        cache,
    )
}

/// プロジェクトルートを考慮して相対パス素材も解決しつつコンタクトシート PNG を生成する。
///
/// # Errors
///
/// PNG エンコード失敗または一時ファイル保存エラー時にエラーを返す。
// 代表フレーム抽出・キャッシュ参照・CPU 合成・タイル配置・PNG 出力を一貫処理するため許容
#[allow(
    clippy::too_many_lines,
    clippy::too_many_arguments,
    clippy::implicit_hasher
)]
pub fn render_draft_contact_sheet_in_project(
    doc: &ProjectDocument,
    scene_clip_map: &HashMap<String, Vec<String>>,
    scope: Option<&AllowedFolderScope>,
    project_dir: Option<&Path>,
    draft_revision: u64,
    options: &ContactSheetOptions,
    mut cache: Option<&mut HashMap<CompositeFrameCacheKey, Arc<VideoFrameBuffer>>>,
) -> Result<ContactSheetResult, String> {
    let tile_w = options.tile_width.clamp(160, 640);
    let tile_h = options.tile_height.clamp(90, 360);
    let samples = select_contact_sheet_samples(doc, scene_clip_map, options);
    let cols = if samples.len() <= 2 {
        u32::try_from(samples.len().max(1)).unwrap_or(1)
    } else if samples.len() <= 4 {
        2
    } else {
        3
    };
    let rows = u32::try_from(samples.len().max(1))
        .unwrap_or(1)
        .div_ceil(cols);
    let sheet_w = cols.saturating_mul(tile_w);
    let sheet_h = rows.saturating_mul(tile_h);
    let mut sheet_img = RgbaImage::new(sheet_w, sheet_h);
    let mut loaded_assets: HashMap<AssetId, Result<Arc<VideoFrameBuffer>, String>> = HashMap::new();
    let fps = doc.fps.as_f64().max(1.0);
    let mut frame_infos = Vec::with_capacity(samples.len());
    let mut sheet_hasher = DefaultHasher::new();

    for (idx, (frame_idx, scene_id, reason)) in samples.into_iter().enumerate() {
        let fingerprint =
            compute_frame_fingerprint(doc, frame_idx, tile_w, tile_h, scope, project_dir);
        fingerprint.hash(&mut sheet_hasher);
        let key = CompositeFrameCacheKey {
            frame_index: frame_idx,
            resolution: (tile_w, tile_h),
            content_fingerprint: fingerprint,
        };
        let mut frame_errors = Vec::new();
        let (tile_buf, cache_hit) = if let Some(ref mut c) = cache
            && let Some(hit) = c.get(&key)
        {
            (Arc::clone(hit), true)
        } else {
            let mut lookup = |id: &AssetId, _src_frame: u64| {
                load_asset_image_cached(
                    doc,
                    id,
                    scope,
                    project_dir,
                    &mut loaded_assets,
                    &mut frame_errors,
                )
            };
            let scene = build_render_scene(doc, FrameIndex::new(frame_idx), &mut lookup);
            if scene.has_missing_media {
                frame_errors.push("missing media placeholder rendered".to_owned());
            }
            let rendered = Arc::new(composite_render_scene_cpu(&scene, tile_w, tile_h));
            // 失敗したフレームはキャッシュ汚染を防ぐため保存しない
            if frame_errors.is_empty()
                && let Some(ref mut c) = cache
            {
                c.insert(key, Arc::clone(&rendered));
            }
            (rendered, false)
        };

        let col = u32::try_from(idx).unwrap_or(0) % cols;
        let row = u32::try_from(idx).unwrap_or(0) / cols;
        let ox = col.saturating_mul(tile_w);
        let oy = row.saturating_mul(tile_h);
        for y in 0..tile_h.min(tile_buf.height) {
            for x in 0..tile_w.min(tile_buf.width) {
                let sidx = ((y * tile_buf.width + x) * 4) as usize;
                if sidx + 3 < tile_buf.data.len() {
                    let b = tile_buf.data[sidx];
                    let g = tile_buf.data[sidx + 1];
                    let r = tile_buf.data[sidx + 2];
                    let a = tile_buf.data[sidx + 3];
                    sheet_img.put_pixel(ox + x, oy + y, image::Rgba([r, g, b, a]));
                }
            }
        }

        // u64 フレーム数を秒表記へ変換
        #[allow(clippy::cast_precision_loss)]
        let time_seconds = frame_idx as f64 / fps;
        let rendered_ok = frame_errors.is_empty();
        frame_infos.push(ContactSheetFrameInfo {
            frame: frame_idx,
            time_seconds,
            scene_id,
            sample_reason: reason,
            rendered: rendered_ok,
            unrendered_reason: (!rendered_ok).then(|| frame_errors.join("; ")),
            cache_hit,
        });
    }

    let mut png_bytes = Vec::new();
    image::DynamicImage::ImageRgba8(sheet_img)
        .write_to(&mut Cursor::new(&mut png_bytes), ImageFormat::Png)
        .map_err(|e| format!("failed to encode contact sheet PNG: {e}"))?;
    let image_base64_png = if options.include_base64 {
        encode_base64_standard(&png_bytes)
    } else {
        String::new()
    };

    let saved_path = if options.save_to_managed_temp {
        let managed_dir = std::env::temp_dir()
            .join("sea-movie-creator")
            .join("contact-sheets");
        fs::create_dir_all(&managed_dir)
            .map_err(|e| format!("failed to create contact sheet temp dir: {e}"))?;
        let filename = format!("sheet_r{draft_revision}_{:016x}.png", sheet_hasher.finish());
        let out_path = managed_dir.join(filename);
        let is_valid_png_file = |p: &Path| {
            fs::symlink_metadata(p)
                .is_ok_and(|m| !m.file_type().is_symlink() && m.is_file() && m.len() > 0)
        };
        if !is_valid_png_file(&out_path) {
            // クラッシュ等による 0 バイト残留ファイル（非シンボリックリンク）を掃除してから原子作成
            if fs::symlink_metadata(&out_path)
                .is_ok_and(|m| !m.file_type().is_symlink() && m.is_file() && m.len() == 0)
            {
                let _ = fs::remove_file(&out_path);
            }
            if let Err(err) = write_contact_sheet_safe(&out_path, &png_bytes, &managed_dir)
                && !is_valid_png_file(&out_path)
            {
                return Err(err);
            }
        }
        Some(out_path.display().to_string())
    } else {
        None
    };

    Ok(ContactSheetResult {
        draft_revision,
        renderer: "cpu_software".to_owned(),
        columns: cols,
        rows,
        sheet_width: sheet_w,
        sheet_height: sheet_h,
        image_base64_png,
        saved_path,
        frames: frame_infos,
    })
}

/// `check_draft_quality` ツールを実行する。
///
/// # Errors
///
/// 引数 JSON のデシリアライズ失敗時にエラーを返す。
pub fn execute_check_draft_quality(
    args: &Value,
    ctx: &mut ToolExecutionContext<'_>,
) -> Result<Value, String> {
    let options: QualityCheckOptions =
        if args.is_null() || args.as_object().is_some_and(serde_json::Map::is_empty) {
            QualityCheckOptions::default()
        } else {
            serde_json::from_value(args.clone())
                .map_err(|e| format!("invalid check_draft_quality arguments: {e}"))?
        };
    let report = check_draft_quality(
        ctx.sandbox.draft_document(),
        Some(ctx.sandbox.base_document()),
        ctx.confirmed_brief,
        ctx.sandbox.draft_revision(),
        &options,
    );
    serde_json::to_value(report).map_err(|e| e.to_string())
}

/// `render_draft_contact_sheet` ツールを実行する。
///
/// # Errors
///
/// 引数不正またはレンダリング・保存エラー時にエラーを返す。
pub fn execute_render_draft_contact_sheet(
    args: &Value,
    ctx: &mut ToolExecutionContext<'_>,
) -> Result<Value, String> {
    let options: ContactSheetOptions =
        if args.is_null() || args.as_object().is_some_and(serde_json::Map::is_empty) {
            ContactSheetOptions::default()
        } else {
            serde_json::from_value(args.clone())
                .map_err(|e| format!("invalid render_draft_contact_sheet arguments: {e}"))?
        };
    let doc_snap = ctx.sandbox.draft_document().clone();
    let scene_map_snap = ctx.sandbox.scene_clip_map().clone();
    let rev = ctx.sandbox.draft_revision();
    let project_dir = ctx.project_dir;
    let sheet = render_draft_contact_sheet_in_project(
        &doc_snap,
        &scene_map_snap,
        Some(ctx.folder_scope),
        project_dir,
        rev,
        &options,
        Some(ctx.sandbox.composite_frame_cache_mut()),
    )?;
    serde_json::to_value(sheet).map_err(|e| e.to_string())
}

/// 外部依存を増やさずに RFC 4648 標準 Base64 をエンコードする。
fn encode_base64_standard(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let (chunks, remainder) = input.as_chunks::<3>();
    for chunk in chunks {
        let n = (u32::from(chunk[0]) << 16) | (u32::from(chunk[1]) << 8) | u32::from(chunk[2]);
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
        out.push(TABLE[(n & 0x3F) as usize] as char);
    }
    match remainder {
        [a] => {
            let n = u32::from(*a) << 16;
            out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
            out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
            out.push('=');
            out.push('=');
        }
        [a, b] => {
            let n = (u32::from(*a) << 16) | (u32::from(*b) << 8);
            out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
            out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
            out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
            out.push('=');
        }
        _ => {}
    }
    out
}

/// 提案適用によって**新たに導入された**必須品質違反（`SubtitleOverlap` / `SubtitleOverflow` /
/// `PlaceholderSubtitle` 等）を抽出するホストゲート向けヘルパー。
///
/// 既存の `base_doc` に同じ `(category, target)` の必須違反がすでにある場合は、無関係な修正を
/// ブロックしないよう対象外とする。`BriefRequirementViolation` は `verify_document_against_brief`
/// 側で検証するため重複報告を避ける。
#[must_use]
pub fn find_new_required_quality_issues(
    base_doc: &ProjectDocument,
    preview_doc: &ProjectDocument,
    confirmed_brief: Option<&CreativeBrief>,
) -> Vec<QualityIssue> {
    let options = QualityCheckOptions::default();
    let before = check_draft_quality(base_doc, None, confirmed_brief, 0, &options);
    let after = check_draft_quality(preview_doc, Some(base_doc), confirmed_brief, 0, &options);
    let existing: std::collections::HashSet<(QualityIssueCategory, Option<&str>)> = before
        .issues
        .iter()
        .filter(|i| {
            i.severity == QualitySeverity::Required
                && i.category != QualityIssueCategory::BriefRequirementViolation
        })
        .map(|i| (i.category, i.target.as_deref()))
        .collect();
    let base_clips = collect_clip_map(base_doc);
    let preview_clips = collect_clip_map(preview_doc);
    after
        .issues
        .into_iter()
        .filter(|i| {
            if i.severity != QualitySeverity::Required
                || i.category == QualityIssueCategory::BriefRequirementViolation
            {
                return false;
            }
            if !existing.contains(&(i.category, i.target.as_deref())) {
                return true;
            }
            // 既存違反でも対象クリップが提案によって変更された場合は悪化・残存として検出する
            let Some(ref target) = i.target else {
                return false;
            };
            target
                .split(',')
                .any(|cid| match (base_clips.get(cid), preview_clips.get(cid)) {
                    (Some((bl, bc)), Some((pl, pc))) => bl != pl || bc != pc,
                    _ => true,
                })
        })
        .collect()
}

/// ホストゲートでブロックされた必須品質違反一覧を人間向け要約文字列へ整形する。
#[must_use]
pub fn format_required_quality_gate_error(issues: &[QualityIssue]) -> String {
    let mut lines = Vec::with_capacity(issues.len() + 1);
    lines.push(format!(
        "必須品質検査に違反したため適用を保留しました（新規違反 {} 件）:",
        issues.len()
    ));
    for issue in issues.iter().take(5) {
        lines.push(format!("- [{}] {}", issue.check_id, issue.message));
    }
    if issues.len() > 5 {
        lines.push(format!("- 他 {} 件", issues.len() - 5));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ids::{ClipId, LayerId};
    use crate::core::time::{FrameCount, FrameIndex};
    use crate::media::visual_properties::SubtitleProperties;
    use crate::timeline::command::{ParameterPath, ParameterTarget, ParameterValue};
    use crate::timeline::document::Layer;

    fn make_overlapping_subtitle_doc() -> Result<ProjectDocument, String> {
        let mut doc = ProjectDocument::new("q5_overlap");
        let mut l1 = Layer::new(LayerId::new("l1").map_err(|e| e.to_string())?, "Sub 1");
        let mut s1 = SubtitleProperties::new("上の字幕テキスト");
        s1.visual.y = AnimatedParameter::constant(200.0);
        s1.font_size = AnimatedParameter::constant(48.0);
        l1.clips.push(Clip {
            id: ClipId::new("c_s1").map_err(|e| e.to_string())?,
            name: "S1".to_owned(),
            timeline_start: FrameIndex::new(0),
            duration: FrameCount::new(150).map_err(|e| e.to_string())?,
            effect_offset_frames: 0,
            effect_duration_frames: None,
            midpoints: Vec::new(),
            kind: ClipKind::Subtitle(s1),
        });
        let mut l2 = Layer::new(LayerId::new("l2").map_err(|e| e.to_string())?, "Sub 2");
        let mut s2 = SubtitleProperties::new("重なる字幕テキスト");
        s2.visual.y = AnimatedParameter::constant(205.0);
        s2.font_size = AnimatedParameter::constant(48.0);
        l2.clips.push(Clip {
            id: ClipId::new("c_s2").map_err(|e| e.to_string())?,
            name: "S2".to_owned(),
            timeline_start: FrameIndex::new(0),
            duration: FrameCount::new(150).map_err(|e| e.to_string())?,
            effect_offset_frames: 0,
            effect_duration_frames: None,
            midpoints: Vec::new(),
            kind: ClipKind::Subtitle(s2),
        });
        doc.layers.push(l1);
        doc.layers.push(l2);
        Ok(doc)
    }

    #[test]
    fn check_draft_quality_detects_overlapping_subtitles_and_repair_loop_fixes_it()
    -> Result<(), String> {
        let doc = make_overlapping_subtitle_doc()?;
        let mut sandbox = DraftSandbox::new(doc);
        let options = QualityCheckOptions::default();
        let initial = check_draft_quality(
            sandbox.draft_document(),
            Some(sandbox.base_document()),
            None,
            sandbox.draft_revision(),
            &options,
        );
        assert!(!initial.passed_required);
        assert!(
            initial
                .issues
                .iter()
                .any(|i| i.category == QualityIssueCategory::SubtitleOverlap)
        );

        let mut controller = RepairLoopController::new(&initial, 2);
        let permitted: HashSet<String> = ["c_s2".to_owned()].into_iter().collect();

        // 範囲外クリップ c_s1 の変更は拒否される
        let out_of_scope_cmd = EditCommand::SetParameter {
            target: ParameterTarget::Clip {
                clip_id: crate::core::ids::ClipRef::Id(
                    ClipId::new("c_s1").map_err(|e| e.to_string())?,
                ),
            },
            path: ParameterPath::Y,
            value: ParameterValue::Animated {
                param: AnimatedParameter::constant(-100.0),
            },
        };
        let rejected = controller.try_apply_round(
            &mut sandbox,
            0,
            &permitted,
            out_of_scope_cmd,
            None,
            &options,
            false,
            false,
        );
        assert!(!rejected.accepted);
        assert_eq!(
            rejected.stop_reason,
            Some(RepairStopReason::OutOfScopeMutation)
        );

        // 許可クリップ c_s2 の Y 座標を分離すれば採用・合格・Clean 停止
        let fix_cmd = EditCommand::SetParameter {
            target: ParameterTarget::Clip {
                clip_id: crate::core::ids::ClipRef::Id(
                    ClipId::new("c_s2").map_err(|e| e.to_string())?,
                ),
            },
            path: ParameterPath::Y,
            value: ParameterValue::Animated {
                param: AnimatedParameter::constant(-100.0),
            },
        };
        let accepted = controller.try_apply_round(
            &mut sandbox,
            0,
            &permitted,
            fix_cmd,
            None,
            &options,
            false,
            false,
        );
        assert!(accepted.accepted);
        assert!(accepted.report.passed_required);
        // 映像クリップ 0 本のテスト文書では TimelineGap（Advisory）が残るため MaxRoundsReached
        assert_eq!(
            accepted.stop_reason,
            Some(RepairStopReason::MaxRoundsReached)
        );
        Ok(())
    }

    #[test]
    fn repair_controller_zero_rounds_and_empty_scope_fail_closed() -> Result<(), String> {
        let doc = make_overlapping_subtitle_doc()?;
        let mut sandbox = DraftSandbox::new(doc);
        let options = QualityCheckOptions::default();
        let initial = check_draft_quality(sandbox.draft_document(), None, None, 0, &options);
        assert!(!initial.passed_required);

        // max_rounds == 0 は 1 へ丸められず即時打ち切り
        let mut zero_ctrl = RepairLoopController::new(&initial, 0);
        let empty_scope = HashSet::new();
        let noop_cmd = EditCommand::Batch { commands: vec![] };
        let res_zero = zero_ctrl.try_apply_round(
            &mut sandbox,
            0,
            &empty_scope,
            noop_cmd.clone(),
            None,
            &options,
            false,
            false,
        );
        assert!(!res_zero.accepted);
        assert_eq!(
            res_zero.stop_reason,
            Some(RepairStopReason::MaxRoundsReached)
        );

        // 許可対象が空集合でも fail-closed で拒否される
        let mut ctrl = RepairLoopController::new(&initial, 1);
        let fix_cmd = EditCommand::SetParameter {
            target: ParameterTarget::Clip {
                clip_id: crate::core::ids::ClipRef::Id(
                    ClipId::new("c_s2").map_err(|e| e.to_string())?,
                ),
            },
            path: ParameterPath::Y,
            value: ParameterValue::Animated {
                param: AnimatedParameter::constant(-100.0),
            },
        };
        let res_empty = ctrl.try_apply_round(
            &mut sandbox,
            0,
            &empty_scope,
            fix_cmd,
            None,
            &options,
            false,
            false,
        );
        assert!(!res_empty.accepted);
        assert_eq!(
            res_empty.stop_reason,
            Some(RepairStopReason::OutOfScopeMutation)
        );
        Ok(())
    }

    #[test]
    fn host_gate_reports_only_newly_introduced_required_issues() -> Result<(), String> {
        let doc = make_overlapping_subtitle_doc()?;
        // 同じ既存違反を持つままなら新規違反 0 件
        assert_eq!(find_new_required_quality_issues(&doc, &doc, None).len(), 0);

        // 仮字幕を新規追加した preview_doc では PlaceholderSubtitle が検出される
        let mut preview = doc.clone();
        let sub = SubtitleProperties::new("TODO: 後で差し替え");
        let new_clip = Clip {
            id: ClipId::new("c_todo_sub").map_err(|e| e.to_string())?,
            name: "TODO Sub".to_owned(),
            timeline_start: FrameIndex::new(200),
            duration: FrameCount::new(60).map_err(|e| e.to_string())?,
            effect_offset_frames: 0,
            effect_duration_frames: None,
            midpoints: Vec::new(),
            kind: ClipKind::Subtitle(sub),
        };
        preview.layers[0].clips.push(new_clip);
        let issues = find_new_required_quality_issues(&doc, &preview, None);
        assert!(
            issues
                .iter()
                .any(|i| i.category == QualityIssueCategory::PlaceholderSubtitle)
        );
        Ok(())
    }

    #[test]
    fn hidden_subtitle_layer_is_excluded_until_shown_and_zero_byte_sheet_recovers()
    -> Result<(), String> {
        let mut doc = ProjectDocument::new("hidden_sub");
        doc.layers.push(crate::timeline::document::Layer {
            id: LayerId::new("l_hidden").map_err(|e| e.to_string())?,
            name: "Hidden Subs".to_owned(),
            visible: false,
            muted: false,
            locked: false,
            clips: vec![Clip {
                id: ClipId::new("c_hidden_todo").map_err(|e| e.to_string())?,
                name: "Hidden TODO".to_owned(),
                timeline_start: FrameIndex::new(0),
                duration: FrameCount::new(60).map_err(|e| e.to_string())?,
                effect_offset_frames: 0,
                effect_duration_frames: None,
                midpoints: Vec::new(),
                kind: ClipKind::Subtitle(SubtitleProperties::new("TODO: hidden")),
            }],
        });
        let options = QualityCheckOptions::default();
        let hidden_report = check_draft_quality(&doc, None, None, 0, &options);
        assert!(hidden_report.passed_required);

        // 非表示レイヤーを表示化する提案では新規 PlaceholderSubtitle としてブロックされる
        let mut shown = doc.clone();
        shown.layers[0].visible = true;
        let new_issues = find_new_required_quality_issues(&doc, &shown, None);
        assert!(
            new_issues
                .iter()
                .any(|i| i.category == QualityIssueCategory::PlaceholderSubtitle)
        );

        // 0 バイト残留ファイルがあってもコンタクトシート保存が正常復旧する
        let sheet_opts = ContactSheetOptions {
            max_frames: 1,
            tile_width: 160,
            tile_height: 90,
            scene_ids: None,
            save_to_managed_temp: true,
            include_base64: false,
        };
        let scene_map = HashMap::new();
        let first = render_draft_contact_sheet(&doc, &scene_map, None, 99, &sheet_opts, None)?;
        let saved = first
            .saved_path
            .ok_or_else(|| "expected saved_path".to_owned())?;
        let saved_path = std::path::PathBuf::from(&saved);
        fs::write(&saved_path, []).map_err(|e| e.to_string())?;
        assert_eq!(
            fs::metadata(&saved_path).map_err(|e| e.to_string())?.len(),
            0
        );
        let recovered = render_draft_contact_sheet(&doc, &scene_map, None, 99, &sheet_opts, None)?;
        assert_eq!(recovered.saved_path.as_deref(), Some(saved.as_str()));
        assert!(fs::metadata(&saved_path).map_err(|e| e.to_string())?.len() > 0);
        let _ = fs::remove_file(&saved_path);
        Ok(())
    }

    #[test]
    fn subtitle_overflow_distinguishes_safe_margin_advisory_from_canvas_required()
    -> Result<(), String> {
        use crate::media::visual_properties::VisualProperties;

        let mut doc_margin = ProjectDocument::new("margin_only");
        // 1920x1080: canvas_bottom = 540, safe_bottom = 475.2 (6% margin)
        // y = 470, font 40px -> bottom ~ 505 (安全マージン超過だが画面内 => Advisory)
        let mut margin_sub = SubtitleProperties::new("安全マージン内テスト");
        margin_sub.font_size = AnimatedParameter::constant(40.0);
        margin_sub.visual = VisualProperties {
            y: AnimatedParameter::constant(470.0),
            ..VisualProperties::default()
        };
        doc_margin.layers.push(crate::timeline::document::Layer {
            id: LayerId::new("l_sub").map_err(|e| e.to_string())?,
            name: "Subs".to_owned(),
            visible: true,
            muted: false,
            locked: false,
            clips: vec![Clip {
                id: ClipId::new("c_margin").map_err(|e| e.to_string())?,
                name: "MarginSub".to_owned(),
                timeline_start: FrameIndex::new(0),
                duration: FrameCount::new(90).map_err(|e| e.to_string())?,
                effect_offset_frames: 0,
                effect_duration_frames: None,
                midpoints: Vec::new(),
                kind: ClipKind::Subtitle(margin_sub),
            }],
        });
        let options = QualityCheckOptions::default();
        let margin_report = check_draft_quality(&doc_margin, None, None, 0, &options);
        assert!(
            margin_report.passed_required,
            "margin-only overflow must be Advisory, got: {:?}",
            margin_report.issues
        );
        assert!(margin_report.issues.iter().any(|i| {
            i.category == QualityIssueCategory::SubtitleOverflow
                && i.severity == QualitySeverity::Advisory
                && i.check_id == "subtitle_overflow:c_margin"
        }));

        // y = 560 -> 画面外完全逸脱 => Required
        let mut doc_outside = doc_margin.clone();
        if let ClipKind::Subtitle(sub) = &mut doc_outside.layers[0].clips[0].kind {
            sub.visual.y = AnimatedParameter::constant(560.0);
        }
        let outside_report = check_draft_quality(&doc_outside, None, None, 0, &options);
        assert!(!outside_report.passed_required);
        assert!(outside_report.issues.iter().any(|i| {
            i.category == QualityIssueCategory::SubtitleOverflow
                && i.severity == QualitySeverity::Required
                && i.check_id == "subtitle_overflow:c_margin"
        }));
        Ok(())
    }
}
