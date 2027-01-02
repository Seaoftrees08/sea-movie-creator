//! 018 Phase 1: 決定論バルク編集ツール（`batch_update_subtitles` / `batch_update_clips`）。
//!
//! LLM が数十〜数百件の `EditCommand::SetParameter` JSON を手書きする代わりに、
//! フィルタ条件と変更パッチを 1 回受け取り、単一 Undo 単位の `EditCommand::Batch` へ展開して
//! `DraftSandbox` へ適用し、定量検証サマリ（`post_check`）を返します。

use serde_json::{Value, json};

use crate::ai::timeline_query::{
    TimeRangeFilter, compile_safe_regex, evaluate_animated_static_bounds, parse_string_list,
    parse_time_range_filter,
};
use crate::ai::toolbox::ToolExecutionContext;
use crate::ai::vision_audit::normalize_signed_deg;
use crate::core::animation::{AnimatedParameter, Keyframe};
use crate::core::color::RgbaColor;
use crate::core::ids::ClipRef;
use crate::media::visual_properties::TextAlignment;
use crate::timeline::command::{EditCommand, ParameterPath, ParameterTarget, ParameterValue};
use crate::timeline::document::{Clip, ClipKind};

const MAX_TEXT_TRANSFORMS: usize = 16;
const MAX_SAMPLE_CHANGES: usize = 10;
const MAX_OUTLINE_WIDTH: f64 = 32.0;

/// LLM の表記揺れを吸収して [`RgbaColor`] (8bit) へ変換する柔軟カラーパーサ。
///
/// 受理形式:
/// 1. 配列 `[r, g, b]` / `[r, g, b, a]`（全要素 `<= 1.0` なら `0.0..=1.0`、それ以外は `0..=255`）
/// 2. CSS Hex 文字列 `"#RRGGBB"` / `"#RRGGBBAA"`
/// 3. オブジェクト `{"r"|"red": ..., "g"|"green": ..., "b"|"blue": ..., "a"|"alpha"?: ...}`
/// 4. 代表色名エイリアス（`"white"`, `"black"`, `"blue"`, `"red"`, `"yellow"`, `"green"`, `"transparent"`）
///
/// # Errors
///
/// 非対応の型・範囲外数値・不正な Hex 文字列・未知の色名の場合にエラーメッセージを返す。
pub fn parse_flexible_color(val: &Value) -> Result<RgbaColor, String> {
    match val {
        Value::String(s) => parse_color_string(s),
        Value::Array(arr) => parse_color_array(arr),
        Value::Object(map) => parse_color_object(map),
        _ => Err(format!("unsupported color value: {val}")),
    }
}

fn parse_color_string(raw: &str) -> Result<RgbaColor, String> {
    let trimmed = raw.trim();
    match trimmed.to_ascii_lowercase().as_str() {
        "white" => return Ok(RgbaColor::WHITE),
        "black" => return Ok(RgbaColor::BLACK),
        "blue" => return Ok(RgbaColor::new(0, 102, 255, 255)),
        "red" => return Ok(RgbaColor::new(255, 51, 51, 255)),
        "yellow" => return Ok(RgbaColor::new(255, 224, 51, 255)),
        "green" => return Ok(RgbaColor::new(46, 204, 113, 255)),
        "transparent" => return Ok(RgbaColor::TRANSPARENT),
        _ => {}
    }
    let hex = trimmed.strip_prefix('#').ok_or_else(|| {
        format!("invalid color string `{raw}` (expected #RRGGBB/#RRGGBBAA or alias)")
    })?;
    match hex.len() {
        6 => {
            let r = parse_hex_byte(&hex[0..2], raw)?;
            let g = parse_hex_byte(&hex[2..4], raw)?;
            let b = parse_hex_byte(&hex[4..6], raw)?;
            Ok(RgbaColor::new(r, g, b, 255))
        }
        8 => {
            let r = parse_hex_byte(&hex[0..2], raw)?;
            let g = parse_hex_byte(&hex[2..4], raw)?;
            let b = parse_hex_byte(&hex[4..6], raw)?;
            let a = parse_hex_byte(&hex[6..8], raw)?;
            Ok(RgbaColor::new(r, g, b, a))
        }
        _ => Err(format!(
            "invalid hex color length in `{raw}` (expected 6 or 8 hex digits)"
        )),
    }
}

fn parse_hex_byte(pair: &str, full: &str) -> Result<u8, String> {
    u8::from_str_radix(pair, 16).map_err(|_| format!("invalid hex byte `{pair}` in color `{full}`"))
}

fn parse_color_array(arr: &[Value]) -> Result<RgbaColor, String> {
    if arr.len() != 3 && arr.len() != 4 {
        return Err(format!(
            "color array must have 3 or 4 elements (got {})",
            arr.len()
        ));
    }
    let mut vals = Vec::with_capacity(arr.len());
    for item in arr {
        let n = item
            .as_f64()
            .filter(|n| n.is_finite() && *n >= 0.0 && *n <= 255.0)
            .ok_or_else(|| {
                format!("color array channel must be finite within 0..=255 (got {item})")
            })?;
        vals.push(n);
    }
    let unit_scale = vals.iter().all(|&v| v <= 1.0);
    let to_u8 = |v: f64| -> u8 {
        let scaled = if unit_scale { v * 255.0 } else { v };
        // scaled は [0.0, 255.0] の有限値
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let byte = scaled.round().clamp(0.0, 255.0) as u8;
        byte
    };
    let a = if vals.len() == 4 { to_u8(vals[3]) } else { 255 };
    Ok(RgbaColor::new(
        to_u8(vals[0]),
        to_u8(vals[1]),
        to_u8(vals[2]),
        a,
    ))
}

fn parse_color_object(map: &serde_json::Map<String, Value>) -> Result<RgbaColor, String> {
    let r = map
        .get("r")
        .or_else(|| map.get("red"))
        .ok_or_else(|| "color object missing `r` / `red`".to_owned())?;
    let g = map
        .get("g")
        .or_else(|| map.get("green"))
        .ok_or_else(|| "color object missing `g` / `green`".to_owned())?;
    let b = map
        .get("b")
        .or_else(|| map.get("blue"))
        .ok_or_else(|| "color object missing `b` / `blue`".to_owned())?;
    let mut arr = vec![r.clone(), g.clone(), b.clone()];
    if let Some(a) = map.get("a").or_else(|| map.get("alpha")) {
        arr.push(a.clone());
    }
    parse_color_array(&arr)
}

enum TextTransform {
    LiteralReplace {
        find: String,
        replace: String,
    },
    RegexReplace {
        pattern: regex::Regex,
        replace: String,
    },
    Trim,
}

impl TextTransform {
    fn apply(&self, input: &str) -> String {
        match self {
            Self::LiteralReplace { find, replace } => {
                input.replace(find.as_str(), replace.as_str())
            }
            Self::RegexReplace { pattern, replace } => {
                pattern.replace_all(input, replace.as_str()).into_owned()
            }
            Self::Trim => input.trim().to_owned(),
        }
    }
}

struct SubtitleFilter {
    layer_ids: Option<Vec<String>>,
    layer_names: Option<Vec<String>>,
    clip_ids: Option<Vec<String>>,
    include_prefixes: Option<Vec<String>>,
    exclude_prefixes: Option<Vec<String>>,
    text_contains: Option<String>,
    text_regex: Option<regex::Regex>,
    time_range: Option<TimeRangeFilter>,
}

struct SubtitleStylePatch {
    font_size: Option<f64>,
    min_font_size: Option<f64>,
    max_font_size: Option<f64>,
    font_family: Option<String>,
    text_color: Option<RgbaColor>,
    outline_color: Option<RgbaColor>,
    outline_width: Option<f64>,
    alignment: Option<TextAlignment>,
    x: Option<f64>,
    y: Option<f64>,
    opacity: Option<f64>,
}

fn parse_optional_finite(val: Option<&Value>, label: &str) -> Result<Option<f64>, String> {
    match val {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_f64()
            .filter(|n| n.is_finite())
            .map(Some)
            .ok_or_else(|| format!("{label} must be a finite number")),
    }
}

fn parse_subtitle_filter(raw: Option<&Value>) -> Result<SubtitleFilter, String> {
    let empty = json!({});
    let f = raw.unwrap_or(&empty);
    let text_regex = match f.get("text_regex").and_then(Value::as_str) {
        Some(pat) => Some(compile_safe_regex(pat)?),
        None => None,
    };
    Ok(SubtitleFilter {
        layer_ids: parse_string_list(f.get("layer_ids"), "filter.layer_ids")?,
        layer_names: parse_string_list(f.get("layer_names"), "filter.layer_names")?,
        clip_ids: parse_string_list(f.get("clip_ids"), "filter.clip_ids")?,
        include_prefixes: parse_string_list(
            f.get("include_name_prefixes"),
            "filter.include_name_prefixes",
        )?,
        exclude_prefixes: parse_string_list(
            f.get("exclude_name_prefixes"),
            "filter.exclude_name_prefixes",
        )?,
        text_contains: f
            .get("text_contains")
            .and_then(Value::as_str)
            .map(str::to_owned),
        text_regex,
        time_range: parse_time_range_filter(f.get("time_range_frames"), "batch_update_subtitles")?,
    })
}

fn parse_subtitle_style_patch(raw: Option<&Value>) -> Result<SubtitleStylePatch, String> {
    let empty = json!({});
    let s = raw.unwrap_or(&empty);
    let font_size = parse_optional_finite(s.get("font_size"), "style.font_size")?;
    let min_font_size = parse_optional_finite(s.get("min_font_size"), "style.min_font_size")?;
    let max_font_size = parse_optional_finite(s.get("max_font_size"), "style.max_font_size")?;
    let outline_width = parse_optional_finite(s.get("outline_width"), "style.outline_width")?;
    let x = parse_optional_finite(s.get("x"), "style.x")?;
    let y = parse_optional_finite(s.get("y"), "style.y")?;
    let opacity = parse_optional_finite(s.get("opacity"), "style.opacity")?;

    if font_size.is_some() && (min_font_size.is_some() || max_font_size.is_some()) {
        return Err(
            "style.font_size cannot be combined with style.min_font_size or style.max_font_size"
                .to_owned(),
        );
    }
    if let (Some(lo), Some(hi)) = (min_font_size, max_font_size)
        && lo > hi
    {
        return Err("style.min_font_size must be <= style.max_font_size".to_owned());
    }
    if font_size.is_some_and(|v| v <= 0.0) {
        return Err("style.font_size must be > 0".to_owned());
    }
    if min_font_size.is_some_and(|v| v <= 0.0) {
        return Err("style.min_font_size must be > 0".to_owned());
    }
    if max_font_size.is_some_and(|v| v <= 0.0) {
        return Err("style.max_font_size must be > 0".to_owned());
    }
    if outline_width.is_some_and(|v| !(0.0..=MAX_OUTLINE_WIDTH).contains(&v)) {
        return Err(format!(
            "style.outline_width must be within 0.0..={MAX_OUTLINE_WIDTH}"
        ));
    }
    if opacity.is_some_and(|v| !(0.0..=1.0).contains(&v)) {
        return Err("style.opacity must be within 0.0..=1.0".to_owned());
    }

    let text_color = match s.get("text_color") {
        None | Some(Value::Null) => None,
        Some(v) => Some(parse_flexible_color(v)?),
    };
    let outline_color = match s.get("outline_color") {
        None | Some(Value::Null) => None,
        Some(v) => Some(parse_flexible_color(v)?),
    };
    let alignment = match s.get("alignment") {
        None | Some(Value::Null) => None,
        Some(Value::String(a)) => match a.trim().to_ascii_lowercase().as_str() {
            "left" => Some(TextAlignment::Left),
            "center" => Some(TextAlignment::Center),
            "right" => Some(TextAlignment::Right),
            other => {
                return Err(format!(
                    "invalid style.alignment `{other}` (expected left|center|right)"
                ));
            }
        },
        Some(_) => return Err("style.alignment must be a string".to_owned()),
    };
    let font_family = s
        .get("font_family")
        .and_then(Value::as_str)
        .map(str::to_owned);

    Ok(SubtitleStylePatch {
        font_size,
        min_font_size,
        max_font_size,
        font_family,
        text_color,
        outline_color,
        outline_width,
        alignment,
        x,
        y,
        opacity,
    })
}

fn parse_text_transforms(raw: Option<&Value>) -> Result<Vec<TextTransform>, String> {
    let Some(val) = raw else {
        return Ok(Vec::new());
    };
    if val.is_null() {
        return Ok(Vec::new());
    }
    let arr = val
        .as_array()
        .ok_or_else(|| "`text_transforms` must be an array".to_owned())?;
    if arr.len() > MAX_TEXT_TRANSFORMS {
        return Err(format!(
            "`text_transforms` exceeds maximum length ({}; max {MAX_TEXT_TRANSFORMS})",
            arr.len()
        ));
    }
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let kind = item
            .get("type")
            .and_then(Value::as_str)
            .ok_or_else(|| "text_transform item requires `type`".to_owned())?;
        match kind {
            "literal_replace" => {
                let find = item
                    .get("find")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "literal_replace requires `find` string".to_owned())?;
                if find.is_empty() {
                    return Err("literal_replace `find` must not be empty".to_owned());
                }
                let replace = item
                    .get("replace")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                out.push(TextTransform::LiteralReplace {
                    find: find.to_owned(),
                    replace,
                });
            }
            "regex_replace" => {
                let pattern_str = item
                    .get("pattern")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "regex_replace requires `pattern` string".to_owned())?;
                let pattern = compile_safe_regex(pattern_str)?;
                let replace = item
                    .get("replace")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                out.push(TextTransform::RegexReplace { pattern, replace });
            }
            "trim" => out.push(TextTransform::Trim),
            other => {
                return Err(format!(
                    "unsupported text_transform type `{other}` (expected literal_replace|regex_replace|trim)"
                ));
            }
        }
    }
    Ok(out)
}

fn clamp_animated_param(
    param: &AnimatedParameter,
    min_val: Option<f64>,
    max_val: Option<f64>,
) -> Option<AnimatedParameter> {
    let clamp_one = |v: f64| -> f64 {
        let mut next = v;
        if let Some(lo) = min_val {
            next = next.max(lo);
        }
        if let Some(hi) = max_val {
            next = next.min(hi);
        }
        next
    };
    match param {
        AnimatedParameter::Constant { value } => Some(AnimatedParameter::Constant {
            value: clamp_one(*value),
        }),
        AnimatedParameter::Easing {
            start_value,
            end_value,
            curve,
            extrapolation,
        } => Some(AnimatedParameter::Easing {
            start_value: clamp_one(*start_value),
            end_value: clamp_one(*end_value),
            curve: *curve,
            extrapolation: *extrapolation,
        }),
        AnimatedParameter::Keyframes {
            keyframes,
            extrapolation,
        } => Some(AnimatedParameter::Keyframes {
            keyframes: keyframes
                .iter()
                .map(|kf| Keyframe {
                    frame: kf.frame,
                    value: clamp_one(kf.value),
                    easing: kf.easing,
                })
                .collect(),
            extrapolation: *extrapolation,
        }),
        AnimatedParameter::Expression { .. } => None,
    }
}

fn add_rotation_delta(param: &AnimatedParameter, delta: f64) -> Option<AnimatedParameter> {
    match param {
        AnimatedParameter::Constant { value } => Some(AnimatedParameter::Constant {
            value: normalize_signed_deg(value + delta),
        }),
        AnimatedParameter::Easing {
            start_value,
            end_value,
            curve,
            extrapolation,
        } => Some(AnimatedParameter::Easing {
            start_value: normalize_signed_deg(start_value + delta),
            end_value: normalize_signed_deg(end_value + delta),
            curve: *curve,
            extrapolation: *extrapolation,
        }),
        AnimatedParameter::Keyframes {
            keyframes,
            extrapolation,
        } => Some(AnimatedParameter::Keyframes {
            keyframes: keyframes
                .iter()
                .map(|kf| Keyframe {
                    frame: kf.frame,
                    value: normalize_signed_deg(kf.value + delta),
                    easing: kf.easing,
                })
                .collect(),
            extrapolation: *extrapolation,
        }),
        AnimatedParameter::Expression { .. } => None,
    }
}

fn set_param_cmd(clip: &Clip, path: ParameterPath, value: ParameterValue) -> EditCommand {
    EditCommand::SetParameter {
        target: ParameterTarget::Clip {
            clip_id: ClipRef::Id(clip.id.clone()),
        },
        path,
        value,
    }
}

fn matches_name_prefixes(
    name: &str,
    include_prefixes: Option<&Vec<String>>,
    exclude_prefixes: Option<&Vec<String>>,
) -> bool {
    if let Some(inc) = include_prefixes
        && !inc.iter().any(|p| name.starts_with(p.as_str()))
    {
        return false;
    }
    if let Some(exc) = exclude_prefixes
        && exc.iter().any(|p| name.starts_with(p.as_str()))
    {
        return false;
    }
    true
}

/// 複数の字幕クリップに対するスタイル統一・テキスト置換を 1 回の決定論バッチで実行する。
///
/// # Errors
///
/// バリデーションエラー（不正な色・数値範囲・正規表現・併用不可オプション）やコマンド適用失敗時にエラーを返す。
// フィルタ走査・スタイル差分生成・テキスト置換・post_check 計算を1バッチ処理で見通すため許容
#[allow(clippy::too_many_lines)]
pub fn execute_batch_update_subtitles(
    args: &Value,
    ctx: &mut ToolExecutionContext<'_>,
) -> Result<Value, String> {
    let filter = parse_subtitle_filter(args.get("filter"))?;
    let style = parse_subtitle_style_patch(args.get("style"))?;
    let transforms = parse_text_transforms(args.get("text_transforms"))?;
    let allow_empty_text = args["allow_empty_text"].as_bool().unwrap_or(false);
    let dry_run = args["dry_run"].as_bool().unwrap_or(false);

    let doc = ctx.sandbox.draft_document().clone();
    let mut commands = Vec::new();
    let mut skipped = Vec::new();
    let mut sample_changes = Vec::new();
    let mut matched_count = 0_usize;
    let mut updated_count = 0_usize;
    let mut matched_clip_ids = Vec::new();

    for layer in &doc.layers {
        let layer_id_str = layer.id.to_string();
        if filter
            .layer_ids
            .as_ref()
            .is_some_and(|list| !list.iter().any(|id| id == &layer_id_str))
        {
            continue;
        }
        if filter
            .layer_names
            .as_ref()
            .is_some_and(|list| !list.iter().any(|n| n == &layer.name))
        {
            continue;
        }
        for clip in &layer.clips {
            let ClipKind::Subtitle(sub) = &clip.kind else {
                continue;
            };
            let clip_id_str = clip.id.to_string();
            if filter
                .clip_ids
                .as_ref()
                .is_some_and(|list| !list.iter().any(|id| id == &clip_id_str))
            {
                continue;
            }
            if !matches_name_prefixes(
                &clip.name,
                filter.include_prefixes.as_ref(),
                filter.exclude_prefixes.as_ref(),
            ) {
                continue;
            }
            let start = clip.timeline_start.get();
            let end = start.saturating_add(clip.duration.get());
            if filter.time_range.is_some_and(|r| !r.overlaps(start, end)) {
                continue;
            }
            if filter
                .text_contains
                .as_deref()
                .is_some_and(|needle| !sub.text.contains(needle))
            {
                continue;
            }
            if filter
                .text_regex
                .as_ref()
                .is_some_and(|re| !re.is_match(&sub.text))
            {
                continue;
            }

            matched_count += 1;
            matched_clip_ids.push(clip_id_str.clone());
            if layer.locked {
                skipped.push(json!({ "clip_id": clip_id_str, "reason": "locked_layer" }));
                continue;
            }

            let mut clip_cmds = Vec::new();
            let mut after_text = sub.text.clone();
            if !transforms.is_empty() {
                let mut candidate = sub.text.clone();
                for tf in &transforms {
                    candidate = tf.apply(&candidate);
                }
                if candidate != sub.text {
                    if !allow_empty_text && candidate.trim().is_empty() {
                        skipped.push(json!({
                            "clip_id": clip_id_str,
                            "reason": "empty_subtitle_text_blocked"
                        }));
                    } else {
                        after_text.clone_from(&candidate);
                        clip_cmds.push(set_param_cmd(
                            clip,
                            ParameterPath::SubtitleText,
                            ParameterValue::Text { value: candidate },
                        ));
                    }
                }
            }

            if let Some(new_font) = &style.font_family
                && *new_font != sub.font_family
            {
                clip_cmds.push(set_param_cmd(
                    clip,
                    ParameterPath::SubtitleFontFamily,
                    ParameterValue::Text {
                        value: new_font.clone(),
                    },
                ));
            }
            if let Some(abs_size) = style.font_size {
                let next = AnimatedParameter::Constant { value: abs_size };
                if next != sub.font_size {
                    clip_cmds.push(set_param_cmd(
                        clip,
                        ParameterPath::SubtitleFontSize,
                        ParameterValue::Animated { param: next },
                    ));
                }
            } else if style.min_font_size.is_some() || style.max_font_size.is_some() {
                match clamp_animated_param(&sub.font_size, style.min_font_size, style.max_font_size)
                {
                    Some(clamped) if clamped != sub.font_size => {
                        clip_cmds.push(set_param_cmd(
                            clip,
                            ParameterPath::SubtitleFontSize,
                            ParameterValue::Animated { param: clamped },
                        ));
                    }
                    Some(_) => {}
                    None => skipped.push(json!({
                        "clip_id": clip_id_str,
                        "reason": "animated_expression_preserved"
                    })),
                }
            }
            if let Some(tc) = style.text_color
                && tc != sub.text_color
            {
                clip_cmds.push(set_param_cmd(
                    clip,
                    ParameterPath::SubtitleTextColor,
                    ParameterValue::Color { value: tc },
                ));
            }
            if let Some(oc) = style.outline_color
                && oc != sub.outline_color
            {
                clip_cmds.push(set_param_cmd(
                    clip,
                    ParameterPath::SubtitleOutlineColor,
                    ParameterValue::Color { value: oc },
                ));
            }
            if let Some(ow) = style.outline_width
                && (f64::from(sub.outline_width) - ow).abs() > 1e-6
            {
                clip_cmds.push(set_param_cmd(
                    clip,
                    ParameterPath::SubtitleOutlineWidth,
                    ParameterValue::Number { value: ow },
                ));
            }
            if let Some(al) = style.alignment
                && al != sub.alignment
            {
                clip_cmds.push(set_param_cmd(
                    clip,
                    ParameterPath::SubtitleAlignment,
                    ParameterValue::TextAlignment { value: al },
                ));
            }
            push_anim_if_changed(
                clip,
                &sub.visual.x,
                style.x,
                ParameterPath::X,
                &mut clip_cmds,
            );
            push_anim_if_changed(
                clip,
                &sub.visual.y,
                style.y,
                ParameterPath::Y,
                &mut clip_cmds,
            );
            push_anim_if_changed(
                clip,
                &sub.visual.opacity,
                style.opacity,
                ParameterPath::Opacity,
                &mut clip_cmds,
            );

            if !clip_cmds.is_empty() {
                updated_count += 1;
                if sample_changes.len() < MAX_SAMPLE_CHANGES {
                    sample_changes.push(json!({
                        "clip_id": clip_id_str,
                        "name": clip.name,
                        "before_text": sub.text,
                        "after_text": after_text,
                        "changed_field_count": clip_cmds.len(),
                    }));
                }
                commands.extend(clip_cmds);
            }
        }
    }

    let command_count = commands.len();
    let post_check = if dry_run {
        if commands.is_empty() {
            compute_subtitle_post_check(&doc, &matched_clip_ids, style.min_font_size)
        } else {
            let mut sim_doc = doc.clone();
            let mut sim_dispatcher = crate::timeline::dispatcher::CommandDispatcher::new();
            sim_dispatcher
                .dispatch(&mut sim_doc, &EditCommand::Batch { commands })
                .map_err(|e| e.to_string())?;
            compute_subtitle_post_check(&sim_doc, &matched_clip_ids, style.min_font_size)
        }
    } else {
        if !commands.is_empty() {
            ctx.sandbox.apply_command(EditCommand::Batch { commands })?;
        }
        let check_doc = ctx.sandbox.draft_document();
        compute_subtitle_post_check(check_doc, &matched_clip_ids, style.min_font_size)
    };

    Ok(json!({
        "dry_run": dry_run,
        "matched_count": matched_count,
        "updated_count": updated_count,
        "unchanged_count": matched_count.saturating_sub(updated_count),
        "command_count": command_count,
        "skipped": skipped,
        "sample_changes": sample_changes,
        "post_check": post_check,
    }))
}

fn push_anim_if_changed(
    clip: &Clip,
    current: &AnimatedParameter,
    target: Option<f64>,
    path: ParameterPath,
    out: &mut Vec<EditCommand>,
) {
    if let Some(val) = target {
        let next = AnimatedParameter::Constant { value: val };
        if next != *current {
            out.push(set_param_cmd(
                clip,
                path,
                ParameterValue::Animated { param: next },
            ));
        }
    }
}

fn compute_subtitle_post_check(
    doc: &crate::timeline::document::ProjectDocument,
    matched_clip_ids: &[String],
    requested_min_font_size: Option<f64>,
) -> Value {
    let mut min_font: Option<f64> = None;
    let mut max_font: Option<f64> = None;
    let mut below_requested_count = 0_usize;
    let mut min_outline: Option<f64> = None;
    let mut zero_outline_count = 0_usize;
    let mut expr_font_count = 0_usize;

    for layer in &doc.layers {
        for clip in &layer.clips {
            let ClipKind::Subtitle(sub) = &clip.kind else {
                continue;
            };
            if !matched_clip_ids.iter().any(|id| id == &clip.id.to_string()) {
                continue;
            }
            let bounds = evaluate_animated_static_bounds(&sub.font_size);
            if bounds.is_expression {
                expr_font_count += 1;
            } else {
                if let Some(lo) = bounds.min {
                    min_font = Some(min_font.map_or(lo, |c| c.min(lo)));
                    if requested_min_font_size.is_some_and(|req| lo + 1e-6 < req) {
                        below_requested_count += 1;
                    }
                }
                if let Some(hi) = bounds.max {
                    max_font = Some(max_font.map_or(hi, |c| c.max(hi)));
                }
            }
            let ow = f64::from(sub.outline_width);
            min_outline = Some(min_outline.map_or(ow, |c| c.min(ow)));
            if ow <= 1e-6 {
                zero_outline_count += 1;
            }
        }
    }

    json!({
        "total_matched_subtitles": matched_clip_ids.len(),
        "min_font_size_after": min_font,
        "max_font_size_after": max_font,
        "below_requested_min_font_size_count": below_requested_count,
        "min_outline_width_after": min_outline,
        "zero_outline_width_count": zero_outline_count,
        "expression_font_size_count": expr_font_count,
    })
}

/// 複数の画像・動画・音声・字幕クリップの共通プロパティを 1 回の決定論バッチで更新する。
///
/// # Errors
///
/// 不正な `kind`、非有限値、`rotation_deg` と `rotation_delta_deg` の併用、または適用失敗時にエラーを返す。
// 異種クリップ混在時の映像・音声共通パラメータを一括で安全適用・隔離記録するため許容
#[allow(clippy::too_many_lines)]
pub fn execute_batch_update_clips(
    args: &Value,
    ctx: &mut ToolExecutionContext<'_>,
) -> Result<Value, String> {
    let empty = json!({});
    let f = args.get("filter").unwrap_or(&empty);
    let p = args.get("patch").unwrap_or(&empty);
    let dry_run = args["dry_run"].as_bool().unwrap_or(false);

    let kind = f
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
            "batch_update_clips: unsupported `filter.kind` `{kind}`"
        ));
    }
    let clip_ids = parse_string_list(f.get("clip_ids"), "filter.clip_ids")?;
    let layer_ids = parse_string_list(f.get("layer_ids"), "filter.layer_ids")?;
    let name_contains = f
        .get("name_contains")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let inc_prefixes = parse_string_list(
        f.get("include_name_prefixes"),
        "filter.include_name_prefixes",
    )?;
    let exc_prefixes = parse_string_list(
        f.get("exclude_name_prefixes"),
        "filter.exclude_name_prefixes",
    )?;
    let time_range = parse_time_range_filter(f.get("time_range_frames"), "batch_update_clips")?;

    let x = parse_optional_finite(p.get("x"), "patch.x")?;
    let y = parse_optional_finite(p.get("y"), "patch.y")?;
    let scale_x = parse_optional_finite(p.get("scale_x"), "patch.scale_x")?;
    let scale_y = parse_optional_finite(p.get("scale_y"), "patch.scale_y")?;
    let rotation_deg = parse_optional_finite(p.get("rotation_deg"), "patch.rotation_deg")?;
    let rotation_delta_deg =
        parse_optional_finite(p.get("rotation_delta_deg"), "patch.rotation_delta_deg")?;
    if rotation_deg.is_some() && rotation_delta_deg.is_some() {
        return Err(
            "patch.rotation_deg cannot be combined with patch.rotation_delta_deg".to_owned(),
        );
    }
    let opacity = parse_optional_finite(p.get("opacity"), "patch.opacity")?;
    if opacity.is_some_and(|v| !(0.0..=1.0).contains(&v)) {
        return Err("patch.opacity must be within 0.0..=1.0".to_owned());
    }
    let brightness = parse_optional_finite(p.get("brightness"), "patch.brightness")?;
    let contrast = parse_optional_finite(p.get("contrast"), "patch.contrast")?;
    let saturation = parse_optional_finite(p.get("saturation"), "patch.saturation")?;
    let hue_deg = parse_optional_finite(p.get("hue_deg"), "patch.hue_deg")?;
    let gamma = parse_optional_finite(p.get("gamma"), "patch.gamma")?;
    let gain_db = parse_optional_finite(p.get("gain_db"), "patch.gain_db")?;
    let pan = parse_optional_finite(p.get("pan"), "patch.pan")?;
    let audio_muted = p.get("audio_muted").and_then(Value::as_bool);

    let has_visual_patch = x.is_some()
        || y.is_some()
        || scale_x.is_some()
        || scale_y.is_some()
        || rotation_deg.is_some()
        || rotation_delta_deg.is_some()
        || opacity.is_some()
        || brightness.is_some()
        || contrast.is_some()
        || saturation.is_some()
        || hue_deg.is_some()
        || gamma.is_some();
    let has_audio_patch = gain_db.is_some() || pan.is_some() || audio_muted.is_some();

    let doc = ctx.sandbox.draft_document().clone();
    let mut commands = Vec::new();
    let mut skipped = Vec::new();
    let mut matched_count = 0_usize;
    let mut updated_count = 0_usize;

    for layer in &doc.layers {
        let layer_id_str = layer.id.to_string();
        if layer_ids
            .as_ref()
            .is_some_and(|list| !list.iter().any(|id| id == &layer_id_str))
        {
            continue;
        }
        for clip in &layer.clips {
            let clip_kind_str = match clip.kind {
                ClipKind::Image { .. } => "image",
                ClipKind::Video { .. } => "video",
                ClipKind::Audio { .. } => "audio",
                ClipKind::Subtitle(_) => "subtitle",
            };
            if kind != "all" && kind != clip_kind_str {
                continue;
            }
            let clip_id_str = clip.id.to_string();
            if clip_ids
                .as_ref()
                .is_some_and(|list| !list.iter().any(|id| id == &clip_id_str))
            {
                continue;
            }
            if name_contains
                .as_deref()
                .is_some_and(|needle| !clip.name.contains(needle))
            {
                continue;
            }
            if !matches_name_prefixes(&clip.name, inc_prefixes.as_ref(), exc_prefixes.as_ref()) {
                continue;
            }
            let start = clip.timeline_start.get();
            let end = start.saturating_add(clip.duration.get());
            if time_range.is_some_and(|r| !r.overlaps(start, end)) {
                continue;
            }

            matched_count += 1;
            if layer.locked {
                skipped.push(json!({ "clip_id": clip_id_str, "reason": "locked_layer" }));
                continue;
            }

            let mut clip_cmds = Vec::new();
            let visual_ref = match &clip.kind {
                ClipKind::Image { visual, .. } | ClipKind::Video { visual, .. } => Some(visual),
                ClipKind::Subtitle(sub) => Some(&sub.visual),
                ClipKind::Audio { .. } => None,
            };
            let audio_ref = match &clip.kind {
                ClipKind::Audio { audio, .. } => Some(audio),
                ClipKind::Video { audio, .. } => audio.as_ref(),
                ClipKind::Image { .. } | ClipKind::Subtitle(_) => None,
            };

            if has_visual_patch {
                if let Some(vis) = visual_ref {
                    push_anim_if_changed(clip, &vis.x, x, ParameterPath::X, &mut clip_cmds);
                    push_anim_if_changed(clip, &vis.y, y, ParameterPath::Y, &mut clip_cmds);
                    push_anim_if_changed(
                        clip,
                        &vis.scale_x,
                        scale_x,
                        ParameterPath::ScaleX,
                        &mut clip_cmds,
                    );
                    push_anim_if_changed(
                        clip,
                        &vis.scale_y,
                        scale_y,
                        ParameterPath::ScaleY,
                        &mut clip_cmds,
                    );
                    if let Some(rot) = rotation_deg {
                        push_anim_if_changed(
                            clip,
                            &vis.rotation_deg,
                            Some(normalize_signed_deg(rot)),
                            ParameterPath::RotationDeg,
                            &mut clip_cmds,
                        );
                    } else if let Some(delta) = rotation_delta_deg {
                        match add_rotation_delta(&vis.rotation_deg, delta) {
                            Some(next) if next != vis.rotation_deg => {
                                clip_cmds.push(set_param_cmd(
                                    clip,
                                    ParameterPath::RotationDeg,
                                    ParameterValue::Animated { param: next },
                                ));
                            }
                            Some(_) => {}
                            None => skipped.push(json!({
                                "clip_id": clip_id_str,
                                "reason": "animated_expression_preserved"
                            })),
                        }
                    }
                    push_anim_if_changed(
                        clip,
                        &vis.opacity,
                        opacity,
                        ParameterPath::Opacity,
                        &mut clip_cmds,
                    );
                    push_anim_if_changed(
                        clip,
                        &vis.brightness,
                        brightness,
                        ParameterPath::Brightness,
                        &mut clip_cmds,
                    );
                    push_anim_if_changed(
                        clip,
                        &vis.contrast,
                        contrast,
                        ParameterPath::Contrast,
                        &mut clip_cmds,
                    );
                    push_anim_if_changed(
                        clip,
                        &vis.saturation,
                        saturation,
                        ParameterPath::Saturation,
                        &mut clip_cmds,
                    );
                    push_anim_if_changed(
                        clip,
                        &vis.hue_deg,
                        hue_deg,
                        ParameterPath::HueDeg,
                        &mut clip_cmds,
                    );
                    push_anim_if_changed(
                        clip,
                        &vis.gamma,
                        gamma,
                        ParameterPath::Gamma,
                        &mut clip_cmds,
                    );
                } else {
                    skipped.push(json!({
                        "clip_id": clip_id_str,
                        "reason": "unsupported_parameter_for_clip_kind"
                    }));
                }
            }

            if has_audio_patch {
                if let Some(aud) = audio_ref {
                    push_anim_if_changed(
                        clip,
                        &aud.gain_db,
                        gain_db,
                        ParameterPath::GainDb,
                        &mut clip_cmds,
                    );
                    push_anim_if_changed(clip, &aud.pan, pan, ParameterPath::Pan, &mut clip_cmds);
                    if let Some(m) = audio_muted
                        && m != aud.muted
                    {
                        clip_cmds.push(set_param_cmd(
                            clip,
                            ParameterPath::AudioMuted,
                            ParameterValue::Bool { value: m },
                        ));
                    }
                } else {
                    skipped.push(json!({
                        "clip_id": clip_id_str,
                        "reason": "unsupported_parameter_for_clip_kind"
                    }));
                }
            }

            if !clip_cmds.is_empty() {
                updated_count += 1;
                commands.extend(clip_cmds);
            }
        }
    }

    let command_count = commands.len();
    if !dry_run && !commands.is_empty() {
        ctx.sandbox.apply_command(EditCommand::Batch { commands })?;
    }

    Ok(json!({
        "dry_run": dry_run,
        "matched_count": matched_count,
        "updated_count": updated_count,
        "unchanged_count": matched_count.saturating_sub(updated_count),
        "command_count": command_count,
        "skipped": skipped,
    }))
}

struct ParsedDeleteFilter {
    clip_ids: Option<Vec<String>>,
    layer_ids: Option<Vec<String>>,
    layer_names: Option<Vec<String>>,
    inc_prefixes: Option<Vec<String>>,
    exc_prefixes: Option<Vec<String>>,
    time_range: Option<TimeRangeFilter>,
    kinds: Option<Vec<String>>,
}

fn parse_delete_filter(args: &Value) -> Result<ParsedDeleteFilter, String> {
    let Some(f) = args.get("filter").and_then(Value::as_object) else {
        return Err(
            "batch_delete_clips: `filter` object with at least one positive selector is required"
                .to_owned(),
        );
    };
    let filter_val = Value::Object(f.clone());
    let clip_ids = parse_string_list(filter_val.get("clip_ids"), "filter.clip_ids")?;
    let layer_ids = parse_string_list(filter_val.get("layer_ids"), "filter.layer_ids")?;
    let layer_names = parse_string_list(filter_val.get("layer_names"), "filter.layer_names")?;
    let inc_prefixes = parse_string_list(
        filter_val.get("include_name_prefixes"),
        "filter.include_name_prefixes",
    )?;
    let exc_prefixes = parse_string_list(
        filter_val.get("exclude_name_prefixes"),
        "filter.exclude_name_prefixes",
    )?;
    let time_range =
        parse_time_range_filter(filter_val.get("time_range_frames"), "batch_delete_clips")?;
    let kinds = parse_string_list(filter_val.get("kinds"), "filter.kinds")?;
    if let Some(ref kind_list) = kinds {
        for raw_kind in kind_list {
            let norm = raw_kind.trim().to_ascii_lowercase();
            if !matches!(norm.as_str(), "image" | "video" | "subtitle" | "audio") {
                return Err(format!(
                    "batch_delete_clips: unsupported kind `{raw_kind}` in `filter.kinds`"
                ));
            }
        }
    }

    // 肯定的な絞り込み条件が 1 つも無い場合（exclude_name_prefixes 単体指定含む）は全削除防止のため拒否
    let has_positive_selector = clip_ids.as_ref().is_some_and(|v| !v.is_empty())
        || layer_ids.as_ref().is_some_and(|v| !v.is_empty())
        || layer_names.as_ref().is_some_and(|v| !v.is_empty())
        || inc_prefixes.as_ref().is_some_and(|v| !v.is_empty())
        || time_range.is_some()
        || kinds.as_ref().is_some_and(|v| !v.is_empty());
    if !has_positive_selector {
        return Err(
            "batch_delete_clips: at least one positive filter selector (clip_ids, layer_ids, layer_names, include_name_prefixes, time_range_frames, or kinds) is required; empty filter or exclude_name_prefixes-only is rejected"
                .to_owned(),
        );
    }

    Ok(ParsedDeleteFilter {
        clip_ids,
        layer_ids,
        layer_names,
        inc_prefixes,
        exc_prefixes,
        time_range,
        kinds,
    })
}

fn collect_host_locked_clip_sets(
    sandbox: &crate::ai::toolbox::DraftSandbox,
) -> (
    std::collections::HashSet<String>,
    std::collections::HashSet<String>,
) {
    // 字幕ロック（locked_scene_subtitles）とアセットロック（locked_scene_assets）を分離管理し、
    // アセットロック中シーンの重複字幕削除などを無関係に阻害しないようにする。
    let mut locked_subtitle_clip_ids = std::collections::HashSet::new();
    let mut locked_asset_clip_ids = std::collections::HashSet::new();
    for (scene_id, mapped_clips) in sandbox.scene_clip_map() {
        if sandbox.locked_scene_subtitles().contains_key(scene_id) {
            for cid in mapped_clips {
                locked_subtitle_clip_ids.insert(cid.clone());
            }
        }
        if sandbox.locked_scene_assets().contains_key(scene_id) {
            for cid in mapped_clips {
                locked_asset_clip_ids.insert(cid.clone());
            }
        }
    }
    (locked_subtitle_clip_ids, locked_asset_clip_ids)
}

fn parse_expected_draft_revision(args: &Value) -> Result<Option<u64>, String> {
    match args.get("expected_draft_revision") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_u64().map(Some).ok_or_else(|| {
            "batch_delete_clips: invalid expected_draft_revision (must be a non-negative integer)"
                .to_owned()
        }),
    }
}

struct BatchDeletePlan {
    commands: Vec<EditCommand>,
    deleted_clip_ids: Vec<String>,
    skipped_protected_ids: Vec<String>,
    skipped_locked_ids: Vec<String>,
}

fn collect_batch_delete_plan(
    doc: &crate::timeline::document::ProjectDocument,
    filter: &ParsedDeleteFilter,
    ctx: &ToolExecutionContext<'_>,
) -> BatchDeletePlan {
    let (locked_subtitle_clip_ids, locked_asset_clip_ids) =
        collect_host_locked_clip_sets(ctx.sandbox);
    let mut plan = BatchDeletePlan {
        commands: Vec::new(),
        deleted_clip_ids: Vec::new(),
        skipped_protected_ids: Vec::new(),
        skipped_locked_ids: Vec::new(),
    };

    for layer in &doc.layers {
        let layer_id_str = layer.id.to_string();
        if filter
            .layer_ids
            .as_ref()
            .is_some_and(|list| !list.iter().any(|id| id == &layer_id_str))
        {
            continue;
        }
        if filter
            .layer_names
            .as_ref()
            .is_some_and(|list| !list.iter().any(|n| n.eq_ignore_ascii_case(&layer.name)))
        {
            continue;
        }

        for clip in &layer.clips {
            if !clip_matches_delete_filter(clip, filter) {
                continue;
            }
            let clip_id_str = clip.id.to_string();
            if layer.locked {
                plan.skipped_locked_ids.push(clip_id_str);
                continue;
            }
            let is_brief_protected = ctx.confirmed_brief.is_some_and(|brief| {
                let by_id = brief
                    .manual_protection
                    .protected_clip_ids
                    .iter()
                    .any(|id| id == &clip_id_str);
                let by_text = matches!(&clip.kind, ClipKind::Subtitle(sub) if brief
                    .manual_protection
                    .protected_subtitle_texts
                    .iter()
                    .any(|t| t.trim() == sub.text.trim()));
                by_id || by_text
            });
            let is_host_protected = match clip.kind {
                ClipKind::Subtitle(_) => locked_subtitle_clip_ids.contains(&clip_id_str),
                ClipKind::Image { .. } | ClipKind::Video { .. } | ClipKind::Audio { .. } => {
                    locked_asset_clip_ids.contains(&clip_id_str)
                }
            };
            if is_brief_protected || is_host_protected {
                plan.skipped_protected_ids.push(clip_id_str);
                continue;
            }

            plan.commands.push(EditCommand::RemoveClip {
                clip_id: ClipRef::Id(clip.id.clone()),
            });
            plan.deleted_clip_ids.push(clip_id_str);
        }
    }
    plan
}

fn clip_matches_delete_filter(
    clip: &crate::timeline::document::Clip,
    filter: &ParsedDeleteFilter,
) -> bool {
    let clip_id_str = clip.id.to_string();
    if filter
        .clip_ids
        .as_ref()
        .is_some_and(|list| !list.iter().any(|id| id == &clip_id_str))
    {
        return false;
    }
    let clip_kind_str = match clip.kind {
        ClipKind::Image { .. } => "image",
        ClipKind::Video { .. } => "video",
        ClipKind::Audio { .. } => "audio",
        ClipKind::Subtitle(_) => "subtitle",
    };
    if filter.kinds.as_ref().is_some_and(|list| {
        !list
            .iter()
            .any(|k| k.trim().eq_ignore_ascii_case(clip_kind_str))
    }) {
        return false;
    }
    if filter
        .inc_prefixes
        .as_ref()
        .is_some_and(|list| !list.iter().any(|p| clip.name.starts_with(p)))
    {
        return false;
    }
    if filter
        .exc_prefixes
        .as_ref()
        .is_some_and(|list| list.iter().any(|p| clip.name.starts_with(p)))
    {
        return false;
    }
    if let Some(tr) = filter.time_range {
        let start = clip.timeline_start.get();
        let end = start.saturating_add(clip.duration.get());
        if !tr.overlaps(start, end) {
            return false;
        }
    }
    true
}

/// 既存 `bulk_edit` 共通 `filter` 構造で対象クリップを安全に一括削除する（`batch_delete_clips`）。
///
/// 全削除事故を防ぐため、肯定的な絞り込み条件（`clip_ids` / `layer_ids` / `layer_names` /
/// `include_name_prefixes` / `time_range_frames` / `kinds`）を 1 つ以上必須とし、
/// 空フィルタおよび `exclude_name_prefixes` 単体指定はエラーで拒否する。
/// ロック済みレイヤーおよび `ManualEditProtection`・ホスト側ロック保護対象は削除せずスキップ報告する。
///
/// # Errors
///
/// フィルタ未指定・肯定条件なし・不正な `kinds`・リビジョン不一致・コマンド適用失敗時にエラーを返す。
pub fn execute_batch_delete_clips(
    args: &Value,
    ctx: &mut ToolExecutionContext<'_>,
) -> Result<Value, String> {
    let filter = parse_delete_filter(args)?;
    let dry_run = args["dry_run"].as_bool().unwrap_or(false);
    let expected_rev = parse_expected_draft_revision(args)?;
    let op_id = args.get("operation_id").and_then(Value::as_str);

    let fingerprint = if dry_run {
        None
    } else {
        let fp =
            crate::ai::toolbox::DraftSandbox::operation_fingerprint("batch_delete_clips", args)?;
        if let Some(replayed) =
            ctx.sandbox
                .check_or_replay_operation("batch_delete_clips", op_id, &fp)?
        {
            return Ok(replayed);
        }
        Some(fp)
    };
    ctx.sandbox.check_expected_revision(expected_rev)?;

    let doc = ctx.sandbox.draft_document().clone();
    let plan = collect_batch_delete_plan(&doc, &filter, ctx);

    if !dry_run && !plan.commands.is_empty() {
        ctx.sandbox.apply_command_atomic(EditCommand::Batch {
            commands: plan.commands,
        })?;
    }

    let result = json!({
        "dry_run": dry_run,
        "deleted_count": plan.deleted_clip_ids.len(),
        "deleted_clip_ids": plan.deleted_clip_ids,
        "skipped_protected_ids": plan.skipped_protected_ids,
        "skipped_locked_ids": plan.skipped_locked_ids,
    });
    if let Some(fp) = fingerprint {
        ctx.sandbox
            .record_operation("batch_delete_clips", op_id, fp, result.clone());
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::media_inspector::AllowedFolderScope;
    use crate::ai::provider::AgentRuntimeSettings;
    use crate::ai::toolbox::DraftSandbox;
    use crate::core::ids::{AssetId, ClipId, LayerId};
    use crate::core::time::{FrameCount, FrameIndex, PlaybackRate, RationalDuration};
    use crate::media::visual_properties::{SubtitleProperties, VisualProperties};
    use crate::timeline::dispatcher::CommandDispatcher;
    use crate::timeline::document::{
        Asset, AssetKind, AssetPath, AssetStatus, AudioProperties, Layer, ProjectDocument,
    };

    fn build_40_subtitles_doc() -> Result<ProjectDocument, String> {
        let mut doc = ProjectDocument::new("bulk_test");
        let mut layer = Layer::new(
            LayerId::new("l_sub").map_err(|e| e.to_string())?,
            "Subtitles",
        );
        for i in 0..40_usize {
            let is_year = i < 2;
            let text = if is_year {
                format!("200{i}年")
            } else {
                format!("202{d}年、思い出 #{i}", d = i % 10)
            };
            let name = if is_year {
                format!("Year #{i}")
            } else {
                format!("Sub #{i}")
            };
            let mut sub = SubtitleProperties::new(text);
            sub.font_size = AnimatedParameter::Constant { value: 42.0 };
            sub.outline_width = 0.0;
            layer.clips.push(Clip {
                id: ClipId::new(format!("c_sub_{i}")).map_err(|e| e.to_string())?,
                name,
                timeline_start: FrameIndex::new(u64::try_from(i * 100).unwrap_or(0)),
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
    fn flexible_color_parses_all_four_formats() -> Result<(), String> {
        assert_eq!(
            parse_flexible_color(&json!([1.0, 0.5, 0.0]))?,
            RgbaColor::new(255, 128, 0, 255)
        );
        assert_eq!(
            parse_flexible_color(&json!([0, 120, 255, 200]))?,
            RgbaColor::new(0, 120, 255, 200)
        );
        assert_eq!(
            parse_flexible_color(&json!("#112233"))?,
            RgbaColor::new(0x11, 0x22, 0x33, 255)
        );
        assert_eq!(
            parse_flexible_color(&json!("#11223344"))?,
            RgbaColor::new(0x11, 0x22, 0x33, 0x44)
        );
        assert_eq!(
            parse_flexible_color(&json!({"r": 255, "g": 0, "b": 128}))?,
            RgbaColor::new(255, 0, 128, 255)
        );
        assert_eq!(parse_flexible_color(&json!("white"))?, RgbaColor::WHITE);
        assert!(parse_flexible_color(&json!("unknown_color")).is_err());
        Ok(())
    }

    #[test]
    fn batch_update_subtitles_updates_38_of_40_and_supports_single_undo() -> Result<(), String> {
        let base_doc = build_40_subtitles_doc()?;
        let scope = AllowedFolderScope::from_folders(Vec::<std::path::PathBuf>::new());
        let mut sandbox = DraftSandbox::new(base_doc.clone());
        let settings = AgentRuntimeSettings::default();
        let mut last_call = None;
        let mut progress = |_: &str| {};
        let mut ctx = ToolExecutionContext {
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

        let args = json!({
            "filter": { "exclude_name_prefixes": ["Year "] },
            "style": { "min_font_size": 54.0, "outline_width": 4.0, "outline_color": "#0066FF" },
            "text_transforms": [{ "type": "regex_replace", "pattern": "^20\\d{2}年[、,\\s]*", "replace": "" }]
        });
        let dry = execute_batch_update_subtitles(
            &json!({
                "dry_run": true,
                "filter": args["filter"],
                "style": args["style"],
                "text_transforms": args["text_transforms"]
            }),
            &mut ctx,
        )?;
        assert_eq!(dry["updated_count"], 38);
        assert_eq!(dry["post_check"]["min_font_size_after"], 54.0);
        assert_eq!(dry["post_check"]["below_requested_min_font_size_count"], 0);
        assert_eq!(ctx.sandbox.pending_command_count(), 0);

        let applied = execute_batch_update_subtitles(&args, &mut ctx)?;
        assert_eq!(applied["matched_count"], 38);
        assert_eq!(applied["updated_count"], 38);
        assert_eq!(
            applied["post_check"]["below_requested_min_font_size_count"],
            0
        );
        assert_eq!(applied["post_check"]["zero_outline_width_count"], 0);

        let batch = ctx.sandbox.to_batch_command();
        let mut live = base_doc.clone();
        let mut disp = CommandDispatcher::new();
        disp.dispatch(&mut live, &batch)
            .map_err(|e| e.to_string())?;
        assert!(disp.undo(&mut live).map_err(|e| e.to_string())?.is_some());
        assert_eq!(live, base_doc);
        Ok(())
    }

    #[test]
    fn batch_update_subtitles_blocks_empty_text_and_validates_inputs() -> Result<(), String> {
        let base_doc = build_40_subtitles_doc()?;
        let scope = AllowedFolderScope::from_folders(Vec::<std::path::PathBuf>::new());
        let mut sandbox = DraftSandbox::new(base_doc);
        let settings = AgentRuntimeSettings::default();
        let mut last_call = None;
        let mut progress = |_: &str| {};
        let mut ctx = ToolExecutionContext {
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

        let res = execute_batch_update_subtitles(
            &json!({
                "filter": { "clip_ids": ["c_sub_0"] },
                "text_transforms": [{ "type": "regex_replace", "pattern": ".*", "replace": "" }]
            }),
            &mut ctx,
        )?;
        assert_eq!(res["updated_count"], 0);
        assert_eq!(res["skipped"][0]["reason"], "empty_subtitle_text_blocked");

        assert!(
            execute_batch_update_subtitles(
                &json!({ "style": { "font_size": 40.0, "min_font_size": 50.0 } }),
                &mut ctx
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn batch_update_clips_handles_mixed_kinds_and_rotation_delta() -> Result<(), String> {
        let mut doc = ProjectDocument::new("mixed");
        let img_id = AssetId::new("a_img").map_err(|e| e.to_string())?;
        let aud_id = AssetId::new("a_aud").map_err(|e| e.to_string())?;
        doc.assets.push(Asset {
            id: img_id.clone(),
            name: "p.png".to_owned(),
            path: AssetPath::from_absolute("/tmp/p.png"),
            kind: AssetKind::Image {
                width: 100,
                height: 100,
            },
            status: AssetStatus::Available,
        });
        doc.assets.push(Asset {
            id: aud_id.clone(),
            name: "a.wav".to_owned(),
            path: AssetPath::from_absolute("/tmp/a.wav"),
            kind: AssetKind::Audio {
                sample_rate_hz: 48_000,
                channels: 2,
                source_duration: RationalDuration::new(5, 1).map_err(|e| e.to_string())?,
            },
            status: AssetStatus::Available,
        });
        let mut layer = Layer::new(LayerId::new("l1").map_err(|e| e.to_string())?, "Main");
        let vis = VisualProperties {
            rotation_deg: AnimatedParameter::Constant { value: 150.0 },
            ..VisualProperties::default()
        };
        layer.clips.push(Clip {
            id: ClipId::new("c_img").map_err(|e| e.to_string())?,
            name: "Photo".to_owned(),
            timeline_start: FrameIndex::new(0),
            duration: FrameCount::new(60).map_err(|e| e.to_string())?,
            effect_offset_frames: 0,
            effect_duration_frames: None,
            midpoints: Vec::new(),
            kind: ClipKind::Image {
                asset_id: img_id,
                visual: vis,
            },
        });
        let mut audio_layer = Layer::new(LayerId::new("l2").map_err(|e| e.to_string())?, "Audio");
        audio_layer.clips.push(Clip {
            id: ClipId::new("c_aud").map_err(|e| e.to_string())?,
            name: "BGM".to_owned(),
            timeline_start: FrameIndex::new(0),
            duration: FrameCount::new(60).map_err(|e| e.to_string())?,
            effect_offset_frames: 0,
            effect_duration_frames: None,
            midpoints: Vec::new(),
            kind: ClipKind::Audio {
                asset_id: aud_id,
                source_in: RationalDuration::ZERO,
                playback_rate: PlaybackRate::default(),
                preserve_pitch: true,
                audio: AudioProperties::default(),
            },
        });
        doc.layers.push(layer);
        doc.layers.push(audio_layer);

        let scope = AllowedFolderScope::from_folders(Vec::<std::path::PathBuf>::new());
        let mut sandbox = DraftSandbox::new(doc);
        let settings = AgentRuntimeSettings::default();
        let mut last_call = None;
        let mut progress = |_: &str| {};
        let mut ctx = ToolExecutionContext {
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

        let res = execute_batch_update_clips(
            &json!({ "filter": { "kind": "all" }, "patch": { "rotation_delta_deg": 90.0 } }),
            &mut ctx,
        )?;
        assert_eq!(res["updated_count"], 1);
        assert_eq!(
            res["skipped"][0]["reason"],
            "unsupported_parameter_for_clip_kind"
        );
        let ClipKind::Image { visual, .. } = &ctx.sandbox.draft_document().layers[0].clips[0].kind
        else {
            return Err("expected image clip".to_owned());
        };
        assert_eq!(
            visual.rotation_deg,
            AnimatedParameter::Constant { value: -120.0 }
        );
        Ok(())
    }

    #[test]
    fn batch_delete_clips_enforces_positive_filter_dry_run_and_protections() -> Result<(), String> {
        let mut doc = build_40_subtitles_doc()?;
        let mut locked_layer = Layer::new(
            LayerId::new("l_locked").map_err(|e| e.to_string())?,
            "Locked Subs",
        );
        locked_layer.locked = true;
        locked_layer.clips.push(Clip {
            id: ClipId::new("c_locked_0").map_err(|e| e.to_string())?,
            name: "Sub #locked".to_owned(),
            timeline_start: FrameIndex::new(0),
            duration: FrameCount::new(90).map_err(|e| e.to_string())?,
            effect_offset_frames: 0,
            effect_duration_frames: None,
            midpoints: Vec::new(),
            kind: ClipKind::Subtitle(SubtitleProperties::new("ロック済み字幕")),
        });
        doc.layers.push(locked_layer);

        let scope = AllowedFolderScope::from_folders(Vec::<std::path::PathBuf>::new());
        let mut sandbox = DraftSandbox::new(doc);
        let settings = AgentRuntimeSettings::default();
        let brief = crate::ai::creative_brief::CreativeBrief {
            manual_protection: crate::ai::creative_brief::ManualEditProtection {
                protected_clip_ids: vec!["c_sub_2".to_owned()],
                ..crate::ai::creative_brief::ManualEditProtection::default()
            },
            ..crate::ai::creative_brief::CreativeBrief::default()
        };
        let mut last_call = None;
        let mut progress = |_: &str| {};
        let mut ctx = ToolExecutionContext {
            folder_scope: &scope,
            sandbox: &mut sandbox,
            llm_provider: None,
            llm_model_name: None,
            vision_audit_cache: None,
            confirmed_brief: Some(&brief),
            runtime_settings: &settings,
            last_llm_call_at: &mut last_call,
            cancelled: None,
            on_progress: &mut progress,
            on_usage: None,
            extra_extensions: Vec::new(),
            project_dir: None,
        };

        // 1) 空フィルタおよび exclude_name_prefixes 単体指定は全削除防止のため拒否
        assert!(execute_batch_delete_clips(&json!({}), &mut ctx).is_err());
        assert!(execute_batch_delete_clips(&json!({ "filter": {} }), &mut ctx).is_err());
        assert!(
            execute_batch_delete_clips(
                &json!({ "filter": { "exclude_name_prefixes": ["Year "] } }),
                &mut ctx
            )
            .is_err()
        );

        // 2) dry_run: true では DraftSandbox が無変更のままで削除予定とスキップを返す
        let dry = execute_batch_delete_clips(
            &json!({
                "filter": {
                    "kinds": ["subtitle"],
                    "exclude_name_prefixes": ["Year "],
                    "time_range_frames": { "start": 0, "end": 450 }
                },
                "dry_run": true
            }),
            &mut ctx,
        )?;
        assert_eq!(dry["dry_run"], true);
        // 0..450 に含まれる Sub は c_sub_2 (protected), c_sub_3, c_sub_4 + c_locked_0 (locked)
        assert_eq!(dry["deleted_count"], 2);
        assert_eq!(dry["skipped_protected_ids"], json!(["c_sub_2"]));
        assert_eq!(dry["skipped_locked_ids"], json!(["c_locked_0"]));
        assert_eq!(ctx.sandbox.draft_document().layers[0].clips.len(), 40);

        // 3) 実実行で対象 2 件のみ削除され、Year・保護・ロック済みクリップは残る
        let applied = execute_batch_delete_clips(
            &json!({
                "filter": {
                    "kinds": ["subtitle"],
                    "exclude_name_prefixes": ["Year "],
                    "time_range_frames": { "start": 0, "end": 450 }
                },
                "dry_run": false
            }),
            &mut ctx,
        )?;
        assert_eq!(applied["deleted_count"], 2);
        assert_eq!(ctx.sandbox.draft_document().layers[0].clips.len(), 38);
        assert!(
            ctx.sandbox.draft_document().layers[0]
                .clips
                .iter()
                .any(|c| c.id.as_str() == "c_sub_2")
        );
        assert_eq!(ctx.sandbox.draft_document().layers[1].clips.len(), 1);
        Ok(())
    }

    fn build_scene_locked_delete_sandbox()
    -> Result<crate::ai::toolbox::DraftSandbox, Box<dyn std::error::Error>> {
        use std::collections::HashMap;

        use crate::ai::toolbox::DraftSandbox;
        use crate::core::ids::{AssetId, ClipId, LayerId};
        use crate::core::time::{FrameCount, FrameIndex};
        use crate::media::visual_properties::{SubtitleProperties, VisualProperties};
        use crate::timeline::document::{
            Asset, AssetKind, AssetPath, AssetStatus, Clip, ClipKind, Layer, ProjectDocument,
        };

        let mut doc = ProjectDocument::new("delete_locks_and_idempotency");
        doc.assets.push(Asset {
            id: AssetId::new("a_img")?,
            name: "photo.jpg".to_owned(),
            kind: AssetKind::Image {
                width: 1280,
                height: 720,
            },
            path: AssetPath::new(Some("photo.jpg".to_owned()), None),
            status: AssetStatus::Available,
        });

        let mut layer = Layer::new(LayerId::new("L_SCENE")?, "SceneLayer");
        let make_clip =
            |id: &str, name: &str, start: u64, kind: ClipKind| -> Result<Clip, String> {
                Ok(Clip {
                    id: ClipId::new(id).map_err(|e| e.to_string())?,
                    name: name.to_owned(),
                    timeline_start: FrameIndex::new(start),
                    duration: FrameCount::new(120).map_err(|e| e.to_string())?,
                    effect_offset_frames: 0,
                    effect_duration_frames: None,
                    midpoints: Vec::new(),
                    kind,
                })
            };
        layer.clips.push(make_clip(
            "c_img_s1",
            "Scene1 Photo",
            0,
            ClipKind::Image {
                asset_id: AssetId::new("a_img")?,
                visual: VisualProperties::default(),
            },
        )?);
        layer.clips.push(make_clip(
            "c_sub_s1",
            "Scene1 Dup Sub",
            0,
            ClipKind::Subtitle(SubtitleProperties::new("重複字幕")),
        )?);
        layer.clips.push(make_clip(
            "c_sub_s2",
            "Scene2 Locked Sub",
            120,
            ClipKind::Subtitle(SubtitleProperties::new("確定字幕")),
        )?);
        layer.clips.push(make_clip(
            "c_img_s2",
            "Scene2 Photo",
            120,
            ClipKind::Image {
                asset_id: AssetId::new("a_img")?,
                visual: VisualProperties::default(),
            },
        )?);
        doc.layers.push(layer);

        let mut sandbox = DraftSandbox::new(doc);
        let mut scene_map = HashMap::new();
        scene_map.insert(
            "scene_1".to_owned(),
            vec!["c_img_s1".to_owned(), "c_sub_s1".to_owned()],
        );
        scene_map.insert(
            "scene_2".to_owned(),
            vec!["c_sub_s2".to_owned(), "c_img_s2".to_owned()],
        );
        sandbox.set_scene_clip_map(scene_map);
        // scene_1 はアセットのみロック、scene_2 は字幕のみロック
        sandbox.lock_scene_assets("scene_1", vec!["a_img".to_owned()]);
        sandbox.lock_scene_subtitle("scene_2", "確定字幕");
        Ok(sandbox)
    }

    #[test]
    fn batch_delete_clips_enforces_revision_idempotency_and_separates_scene_lock_kinds()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::ai::media_inspector::AllowedFolderScope;
        use crate::ai::provider::AgentRuntimeSettings;

        let mut sandbox = build_scene_locked_delete_sandbox()?;
        let scope = AllowedFolderScope::default();
        let settings = AgentRuntimeSettings::default();
        let mut last_call = None;
        let mut progress = |_: &str| {};
        let mut ctx = ToolExecutionContext {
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

        // 1) expected_draft_revision 不一致はエラーになり削除されない
        let wrong_rev = execute_batch_delete_clips(
            &json!({
                "filter": { "clip_ids": ["c_sub_s1"] },
                "expected_draft_revision": 99
            }),
            &mut ctx,
        );
        assert!(wrong_rev.is_err());
        assert_eq!(ctx.sandbox.draft_document().layers[0].clips.len(), 4);

        // 2) scene_1 はアセットロック中だが同シーンの不要字幕は削除でき、画像は skipped_protected_ids に入る
        let delete_payload = json!({
            "filter": { "clip_ids": ["c_img_s1", "c_sub_s1", "c_sub_s2", "c_img_s2"] },
            "expected_draft_revision": 0,
            "operation_id": "op_del_1"
        });
        let first_response = execute_batch_delete_clips(&delete_payload, &mut ctx)?;
        assert_eq!(first_response["deleted_count"], 2);
        assert_eq!(
            first_response["deleted_clip_ids"],
            json!(["c_sub_s1", "c_img_s2"])
        );
        assert_eq!(
            first_response["skipped_protected_ids"],
            json!(["c_img_s1", "c_sub_s2"])
        );
        assert_eq!(ctx.sandbox.draft_document().layers[0].clips.len(), 2);

        // 3) 同一 operation_id 再送時はリビジョンが進んでいても二重削除せず初回結果をリプレイする
        let replay_response = execute_batch_delete_clips(&delete_payload, &mut ctx)?;
        assert_eq!(replay_response, first_response);
        assert_eq!(ctx.sandbox.draft_document().layers[0].clips.len(), 2);
        Ok(())
    }
}
