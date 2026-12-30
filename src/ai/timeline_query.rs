//! 018 Phase 1: Vision API 不要の軽量タイムラインクエリ＆集計ツール (`query_timeline_clips`)。

use std::collections::{BTreeSet, HashMap};

use regex::{Regex, RegexBuilder};
use serde_json::{Value, json};

use crate::ai::context_builder::build_timeline_slide_pairs;
use crate::ai::toolbox::ToolExecutionContext;
use crate::core::animation::AnimatedParameter;
use crate::core::color::RgbaColor;
use crate::timeline::document::{AssetKind, Clip, ClipKind};

const DEFAULT_QUERY_LIMIT: usize = 50;
const MAX_QUERY_LIMIT: usize = 200;
const REGEX_SIZE_LIMIT_BYTES: usize = 1 << 20;

/// `ReDoS` を防ぐためコンパイルサイズ・DFA サイズ上限付きで正規表現をコンパイルする。
///
/// # Errors
///
/// パターン構文不正またはサイズ上限超過時にエラーメッセージを返す。
pub(crate) fn compile_safe_regex(pattern: &str) -> Result<Regex, String> {
    RegexBuilder::new(pattern)
        .size_limit(REGEX_SIZE_LIMIT_BYTES)
        .dfa_size_limit(REGEX_SIZE_LIMIT_BYTES)
        .build()
        .map_err(|err| format!("invalid regex pattern `{pattern}`: {err}"))
}

/// [`AnimatedParameter`] の静的最小・最大値評価結果。
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct AnimatedStaticBounds {
    /// 静的評価における最小値（数式または空キーフレーム時は `None`）。
    pub min: Option<f64>,
    /// 静的評価における最大値（数式または空キーフレーム時は `None`）。
    pub max: Option<f64>,
    /// `Expression` バリアント（静的数値評価対象外）かどうか。
    pub is_expression: bool,
}

/// `AnimatedParameter` の区間内における最小・最大値を決定論的に評価する。
#[must_use]
pub(crate) fn evaluate_animated_static_bounds(param: &AnimatedParameter) -> AnimatedStaticBounds {
    match param {
        AnimatedParameter::Constant { value } => {
            let v = value.is_finite().then_some(*value);
            AnimatedStaticBounds {
                min: v,
                max: v,
                is_expression: false,
            }
        }
        AnimatedParameter::Easing {
            start_value,
            end_value,
            ..
        } => {
            let min = match (start_value.is_finite(), end_value.is_finite()) {
                (true, true) => Some(start_value.min(*end_value)),
                (true, false) => Some(*start_value),
                (false, true) => Some(*end_value),
                (false, false) => None,
            };
            let max = match (start_value.is_finite(), end_value.is_finite()) {
                (true, true) => Some(start_value.max(*end_value)),
                (true, false) => Some(*start_value),
                (false, true) => Some(*end_value),
                (false, false) => None,
            };
            AnimatedStaticBounds {
                min,
                max,
                is_expression: false,
            }
        }
        AnimatedParameter::Keyframes { keyframes, .. } => {
            let mut min: Option<f64> = None;
            let mut max: Option<f64> = None;
            for kf in keyframes {
                if !kf.value.is_finite() {
                    continue;
                }
                min = Some(min.map_or(kf.value, |cur| cur.min(kf.value)));
                max = Some(max.map_or(kf.value, |cur| cur.max(kf.value)));
            }
            AnimatedStaticBounds {
                min,
                max,
                is_expression: false,
            }
        }
        AnimatedParameter::Expression { .. } => AnimatedStaticBounds {
            min: None,
            max: None,
            is_expression: true,
        },
    }
}

/// 時間範囲半開区間 `[start, end)` のクエリ・フィルタ表現。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TimeRangeFilter {
    /// 開始フレーム（含む）。
    pub start: u64,
    /// 終了フレーム（含まない）。
    pub end: u64,
}

impl TimeRangeFilter {
    /// クリップ `[clip_start, clip_end)` がこの半開区間と重なるか判定する。
    #[must_use]
    pub(crate) const fn overlaps(self, clip_start: u64, clip_end: u64) -> bool {
        clip_start < self.end && self.start < clip_end
    }
}

/// JSON 引数から `time_range_frames: { start, end }` を検証付きでパースする。
pub(crate) fn parse_time_range_filter(
    val: Option<&Value>,
    tool_name: &str,
) -> Result<Option<TimeRangeFilter>, String> {
    let Some(raw) = val else {
        return Ok(None);
    };
    if raw.is_null() {
        return Ok(None);
    }
    let start = raw.get("start").and_then(Value::as_u64).ok_or_else(|| {
        format!("{tool_name}: `time_range_frames.start` must be a non-negative integer")
    })?;
    let end = raw.get("end").and_then(Value::as_u64).ok_or_else(|| {
        format!("{tool_name}: `time_range_frames.end` must be a non-negative integer")
    })?;
    if start >= end {
        return Err(format!(
            "{tool_name}: `time_range_frames` must satisfy start < end (got start={start}, end={end})"
        ));
    }
    Ok(Some(TimeRangeFilter { start, end }))
}

/// JSON 文字列配列フィルタを抽出する。
pub(crate) fn parse_string_list(
    val: Option<&Value>,
    field: &str,
) -> Result<Option<Vec<String>>, String> {
    match val {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(arr)) => {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                let s = item
                    .as_str()
                    .ok_or_else(|| format!("`{field}` items must be strings"))?;
                out.push(s.to_owned());
            }
            Ok(Some(out))
        }
        Some(_) => Err(format!("`{field}` must be an array of strings")),
    }
}

/// `RgbaColor` を `#RRGGBBAA`（完全不透明なら `#RRGGBB`）文字列へ整形する。
#[must_use]
pub(crate) fn format_rgba_hex(color: RgbaColor) -> String {
    if color.alpha == 255 {
        format!("#{:02X}{:02X}{:02X}", color.red, color.green, color.blue)
    } else {
        format!(
            "#{:02X}{:02X}{:02X}{:02X}",
            color.red, color.green, color.blue, color.alpha
        )
    }
}

fn clip_kind_label(clip: &Clip) -> &'static str {
    match clip.kind {
        ClipKind::Image { .. } => "image",
        ClipKind::Video { .. } => "video",
        ClipKind::Audio { .. } => "audio",
        ClipKind::Subtitle(_) => "subtitle",
    }
}

struct ParsedQueryArgs {
    kind: String,
    layer_ids: Option<Vec<String>>,
    layer_names: Option<Vec<String>>,
    clip_ids: Option<Vec<String>>,
    name_contains: Option<String>,
    text_contains: Option<String>,
    text_regex: Option<Regex>,
    font_size_lt: Option<f64>,
    outline_width_lt: Option<f64>,
    time_range: Option<TimeRangeFilter>,
    limit: usize,
}

fn parse_query_args(args: &Value) -> Result<ParsedQueryArgs, String> {
    let kind = args
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("all")
        .trim()
        .to_ascii_lowercase();
    if !matches!(
        kind.as_str(),
        "all" | "subtitle" | "image" | "video" | "audio"
    ) {
        return Err(format!(
            "query_timeline_clips: unsupported `kind` `{kind}` (expected all|subtitle|image|video|audio)"
        ));
    }
    let layer_ids = parse_string_list(args.get("layer_ids"), "layer_ids")?;
    let layer_names = parse_string_list(args.get("layer_names"), "layer_names")?;
    let clip_ids = parse_string_list(args.get("clip_ids"), "clip_ids")?;
    let name_contains = args
        .get("name_contains")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let text_contains = args
        .get("text_contains")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let text_regex = match args.get("text_regex").and_then(Value::as_str) {
        Some(pat) => Some(compile_safe_regex(pat)?),
        None => None,
    };
    let font_size_lt = match args.get("font_size_lt") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let n = v.as_f64().filter(|n| n.is_finite()).ok_or_else(|| {
                "query_timeline_clips: `font_size_lt` must be a finite number".to_owned()
            })?;
            Some(n)
        }
    };
    let outline_width_lt = match args.get("outline_width_lt") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let n = v.as_f64().filter(|n| n.is_finite()).ok_or_else(|| {
                "query_timeline_clips: `outline_width_lt` must be a finite number".to_owned()
            })?;
            Some(n)
        }
    };
    let time_range =
        parse_time_range_filter(args.get("time_range_frames"), "query_timeline_clips")?;
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .map_or(DEFAULT_QUERY_LIMIT, |n| n.clamp(1, MAX_QUERY_LIMIT));

    Ok(ParsedQueryArgs {
        kind,
        layer_ids,
        layer_names,
        clip_ids,
        name_contains,
        text_contains,
        text_regex,
        font_size_lt,
        outline_width_lt,
        time_range,
        limit,
    })
}

/// 現在の `DraftSandbox` ドキュメントに対して Vision 非依存の軽量クエリと統計集計を実行する。
///
/// # Errors
///
/// 不正な `kind`、不正／過大な正規表現、または不正な `time_range_frames` 指定時にエラーを返す。
pub fn execute_query_timeline_clips(
    args: &Value,
    ctx: &ToolExecutionContext<'_>,
) -> Result<Value, String> {
    let query = parse_query_args(args)?;
    let doc = ctx.sandbox.draft_document();
    let slide_pairs = build_timeline_slide_pairs(doc, ctx.project_dir);
    let total_image_slides = slide_pairs.len();
    let slide_index_by_clip: HashMap<String, usize> = slide_pairs
        .into_iter()
        .map(|p| (p.image_clip_id, p.slide_index))
        .collect();

    let mut total_clips_in_timeline = 0_usize;
    let mut matched_count = 0_usize;
    let mut returned: Vec<Value> = Vec::new();

    let mut sub_matched_count = 0_usize;
    let mut sub_min_font: Option<f64> = None;
    let mut sub_max_font: Option<f64> = None;
    let mut sub_outline_zero_count = 0_usize;
    let mut sub_expr_font_count = 0_usize;
    let mut sub_outline_widths: BTreeSet<String> = BTreeSet::new();

    for layer in &doc.layers {
        let layer_id_str = layer.id.to_string();
        if query
            .layer_ids
            .as_ref()
            .is_some_and(|list| !list.iter().any(|id| id == &layer_id_str))
        {
            total_clips_in_timeline += layer.clips.len();
            continue;
        }
        if query
            .layer_names
            .as_ref()
            .is_some_and(|list| !list.iter().any(|n| n == &layer.name))
        {
            total_clips_in_timeline += layer.clips.len();
            continue;
        }
        for clip in &layer.clips {
            total_clips_in_timeline += 1;
            if !matches_query_filters(clip, &query) {
                continue;
            }
            matched_count += 1;
            if let ClipKind::Subtitle(sub) = &clip.kind {
                sub_matched_count += 1;
                let bounds = evaluate_animated_static_bounds(&sub.font_size);
                if bounds.is_expression {
                    sub_expr_font_count += 1;
                } else {
                    if let Some(lo) = bounds.min {
                        sub_min_font = Some(sub_min_font.map_or(lo, |c| c.min(lo)));
                    }
                    if let Some(hi) = bounds.max {
                        sub_max_font = Some(sub_max_font.map_or(hi, |c| c.max(hi)));
                    }
                }
                let outline_w = f64::from(sub.outline_width);
                if outline_w <= 1e-6 {
                    sub_outline_zero_count += 1;
                }
                sub_outline_widths.insert(format!("{outline_w:.2}"));
            }

            if returned.len() < query.limit {
                returned.push(serialize_clip_row(
                    doc,
                    &layer_id_str,
                    &layer.name,
                    clip,
                    slide_index_by_clip.get(&clip.id.to_string()).copied(),
                ));
            }
        }
    }

    let mut summary = json!({
        "total_clips_in_timeline": total_clips_in_timeline,
        "matched_count": matched_count,
        "returned_count": returned.len(),
        "total_image_slides": total_image_slides,
    });
    if sub_matched_count > 0 {
        let distinct_widths: Vec<f64> = sub_outline_widths
            .iter()
            .filter_map(|s| s.parse::<f64>().ok())
            .collect();
        summary["subtitle_stats"] = json!({
            "matched_subtitles": sub_matched_count,
            "min_font_size": sub_min_font,
            "max_font_size": sub_max_font,
            "outline_widths_distinct": distinct_widths,
            "outline_zero_count": sub_outline_zero_count,
            "expression_font_size_count": sub_expr_font_count,
        });
    }

    Ok(json!({
        "summary": summary,
        "clips": returned,
    }))
}

fn matches_query_filters(clip: &Clip, query: &ParsedQueryArgs) -> bool {
    let kind_str = clip_kind_label(clip);
    if query.kind != "all" && query.kind != kind_str {
        return false;
    }
    let clip_id_str = clip.id.to_string();
    if query
        .clip_ids
        .as_ref()
        .is_some_and(|list| !list.iter().any(|id| id == &clip_id_str))
    {
        return false;
    }
    if query
        .name_contains
        .as_deref()
        .is_some_and(|needle| !clip.name.contains(needle))
    {
        return false;
    }
    let start = clip.timeline_start.get();
    let end = start.saturating_add(clip.duration.get());
    if query
        .time_range
        .is_some_and(|range| !range.overlaps(start, end))
    {
        return false;
    }
    let has_subtitle_filter = query.text_contains.is_some()
        || query.text_regex.is_some()
        || query.font_size_lt.is_some()
        || query.outline_width_lt.is_some();
    match &clip.kind {
        ClipKind::Subtitle(sub) => {
            if query
                .text_contains
                .as_deref()
                .is_some_and(|needle| !sub.text.contains(needle))
            {
                return false;
            }
            if query
                .text_regex
                .as_ref()
                .is_some_and(|re| !re.is_match(&sub.text))
            {
                return false;
            }
            if let Some(threshold) = query.font_size_lt {
                let bounds = evaluate_animated_static_bounds(&sub.font_size);
                if bounds.is_expression || bounds.min.is_none_or(|m| m >= threshold) {
                    return false;
                }
            }
            if let Some(threshold) = query.outline_width_lt
                && f64::from(sub.outline_width) >= threshold
            {
                return false;
            }
            true
        }
        _ => !has_subtitle_filter,
    }
}

fn serialize_clip_row(
    doc: &crate::timeline::document::ProjectDocument,
    layer_id: &str,
    layer_name: &str,
    clip: &Clip,
    slide_index: Option<usize>,
) -> Value {
    let start_frame = clip.timeline_start.get();
    let end_frame = start_frame.saturating_add(clip.duration.get());
    let mut row = json!({
        "clip_id": clip.id.to_string(),
        "name": clip.name,
        "kind": clip_kind_label(clip),
        "layer_id": layer_id,
        "layer_name": layer_name,
        "start_frame": start_frame,
        "end_frame": end_frame,
        "slide_index": slide_index,
    });
    match &clip.kind {
        ClipKind::Subtitle(sub) => {
            let bounds = evaluate_animated_static_bounds(&sub.font_size);
            let y_bounds = evaluate_animated_static_bounds(&sub.visual.y);
            row["text"] = Value::String(sub.text.clone());
            row["font_family"] = Value::String(sub.font_family.clone());
            row["font_size"] = if bounds.is_expression {
                Value::Null
            } else {
                bounds.min.map_or(Value::Null, |v| json!(v))
            };
            row["font_size_min"] = bounds.min.map_or(Value::Null, |v| json!(v));
            row["font_size_max"] = bounds.max.map_or(Value::Null, |v| json!(v));
            row["font_size_is_expression"] = Value::Bool(bounds.is_expression);
            row["outline_width"] = json!(f64::from(sub.outline_width));
            row["outline_color_hex"] = Value::String(format_rgba_hex(sub.outline_color));
            row["text_color_hex"] = Value::String(format_rgba_hex(sub.text_color));
            row["y"] = y_bounds.min.map_or(Value::Null, |v| json!(v));
        }
        ClipKind::Image { asset_id, visual }
        | ClipKind::Video {
            asset_id, visual, ..
        } => {
            let asset = doc.assets.iter().find(|a| a.id == *asset_id);
            let (asset_name, asset_w, asset_h) = match asset {
                Some(a) => {
                    let (w, h) = match a.kind {
                        AssetKind::Image { width, height } => (Some(width), Some(height)),
                        AssetKind::Video { width, height, .. } => (width, height),
                        AssetKind::Audio { .. } => (None, None),
                    };
                    (Some(a.name.clone()), w, h)
                }
                None => (None, None, None),
            };
            let rot = evaluate_animated_static_bounds(&visual.rotation_deg);
            let sx = evaluate_animated_static_bounds(&visual.scale_x);
            let sy = evaluate_animated_static_bounds(&visual.scale_y);
            row["asset_name"] = asset_name.map_or(Value::Null, Value::String);
            row["asset_width"] = asset_w.map_or(Value::Null, |v| json!(v));
            row["asset_height"] = asset_h.map_or(Value::Null, |v| json!(v));
            row["rotation_deg"] = rot.min.map_or(Value::Null, |v| json!(v));
            row["scale_x"] = sx.min.map_or(Value::Null, |v| json!(v));
            row["scale_y"] = sy.min.map_or(Value::Null, |v| json!(v));
        }
        ClipKind::Audio { asset_id, .. } => {
            let asset_name = doc
                .assets
                .iter()
                .find(|a| a.id == *asset_id)
                .map(|a| a.name.clone());
            row["asset_name"] = asset_name.map_or(Value::Null, Value::String);
        }
    }
    row
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::media_inspector::AllowedFolderScope;
    use crate::ai::provider::AgentRuntimeSettings;
    use crate::ai::toolbox::DraftSandbox;
    use crate::core::ids::{ClipId, LayerId};
    use crate::core::time::{FrameCount, FrameIndex};
    use crate::media::visual_properties::SubtitleProperties;
    use crate::timeline::document::{Layer, ProjectDocument};

    fn make_doc() -> Result<ProjectDocument, String> {
        let mut doc = ProjectDocument::new("query_test");
        let mut layer = Layer::new(
            LayerId::new("l_sub").map_err(|e| e.to_string())?,
            "Subtitles",
        );
        for (idx, (text, size, outline)) in [
            ("2020年、出会い", 40.0, 0.0_f32),
            ("2021年、旅行", 58.0, 4.0_f32),
            ("エンディング", 50.0, 2.0_f32),
        ]
        .into_iter()
        .enumerate()
        {
            let mut sub = SubtitleProperties::new(text);
            sub.font_size = AnimatedParameter::Constant { value: size };
            sub.outline_width = outline;
            layer.clips.push(Clip {
                id: ClipId::new(format!("c_sub_{idx}")).map_err(|e| e.to_string())?,
                name: format!("Sub #{idx}"),
                timeline_start: FrameIndex::new(u64::try_from(idx * 100).unwrap_or(0)),
                duration: FrameCount::new(90).map_err(|e| e.to_string())?,
                effect_offset_frames: 0,
                effect_duration_frames: None,
                midpoints: Vec::new(),
                kind: ClipKind::Subtitle(sub),
            });
        }
        doc.layers.push(layer);
        Ok(doc)
    }

    #[test]
    fn query_filters_subtitles_and_reports_summary() -> Result<(), String> {
        let doc = make_doc()?;
        let scope = AllowedFolderScope::from_folders(Vec::<std::path::PathBuf>::new());
        let mut sandbox = DraftSandbox::new(doc);
        let settings = AgentRuntimeSettings::default();
        let mut last_call = None;
        let mut progress = |_: &str| {};
        let ctx = ToolExecutionContext {
            folder_scope: &scope,
            sandbox: &mut sandbox,
            llm_provider: None,
            llm_model_name: None,
            vision_audit_cache: None,
            confirmed_brief: None,
            runtime_settings: &settings,
            last_llm_call_at: &mut last_call,
            cancelled: None,
            on_progress: &mut progress,
            on_usage: None,
            extra_extensions: Vec::new(),
            project_dir: None,
        };

        let res = execute_query_timeline_clips(
            &json!({ "kind": "subtitle", "font_size_lt": 54.0, "text_regex": "^20\\d{2}年" }),
            &ctx,
        )?;
        assert_eq!(res["summary"]["matched_count"], 1);
        assert_eq!(res["summary"]["subtitle_stats"]["min_font_size"], 40.0);
        assert_eq!(res["summary"]["subtitle_stats"]["outline_zero_count"], 1);
        assert_eq!(res["clips"][0]["clip_id"], "c_sub_0");

        let err = execute_query_timeline_clips(
            &json!({ "time_range_frames": { "start": 200, "end": 100 } }),
            &ctx,
        );
        assert!(err.is_err());
        Ok(())
    }
}
