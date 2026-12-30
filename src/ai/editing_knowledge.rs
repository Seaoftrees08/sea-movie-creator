//! 019 Q2: オフライン同梱の制作知識カタログと用途別検索 (`search_editing_knowledge`)。
//!
//! 出典 URL・確認日・対象ジャンル・適用例外・版を保持し、ホスト確定の [`CreativeBrief`]
//! が存在する場合は必須条件と競合する推奨候補を自動的に除外します。

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ai::creative_brief::{
    AudioPolicy, ConstraintPriority, CreativeBrief, CreativeDiscretion,
};
use crate::ai::toolbox::ToolExecutionContext;

/// 同梱制作知識カタログのバージョン識別子。
pub const KNOWLEDGE_PACK_VERSION: &str = "2026-12-30.1";

const DEFAULT_SEARCH_LIMIT: usize = 10;
const MAX_SEARCH_LIMIT: usize = 50;

/// 制作知識の来歴区分。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KnowledgeOrigin {
    /// リポジトリ同梱のレビュー済み知識。
    Bundled,
    /// 外部調査から取得した未レビュー参考候補。
    ExternalReferenceUnreviewed,
}

/// 必須制作要件と競合し得る推奨ドメイン。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KnowledgeConflictDomain {
    /// BGM / 音楽利用。
    MusicBgm,
    /// あらゆる音声利用。
    AllAudio,
    /// カメラ動き・Ken Burns 等。
    CameraMotion,
    /// 16:9 横長画面比率。
    AspectRatio16x9,
    /// 9:16 縦型画面比率。
    AspectRatio9x16,
    /// 1 枚あたり長めの表示秒数。
    LongPerSlideDuration,
}

/// 制作知識エントリ内の個別推奨項目。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnowledgeRecommendation {
    /// 推奨項目キー。
    pub key: String,
    /// 推奨内容の要約。
    pub summary: String,
    /// 初期候補値。
    pub recommended_value: String,
    /// 必須条件と競合し得るドメイン（該当時）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conflict_domain: Option<KnowledgeConflictDomain>,
}

/// 版・出典・例外付きの制作知識エントリ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnowledgeEntry {
    /// 一意なルール ID。
    pub id: String,
    /// エントリ版番号。
    pub version: String,
    /// 出典 URL。
    pub source_url: String,
    /// 確認日（ISO 8601 日付）。
    pub verified_date: String,
    /// 対象ジャンル一覧。
    pub genres: Vec<String>,
    /// 対象配信・上映媒体一覧。
    pub platforms: Vec<String>,
    /// 検索タグ一覧。
    pub tags: Vec<String>,
    /// エントリ見出し。
    pub title: String,
    /// 推奨事項一覧。
    pub recommendations: Vec<KnowledgeRecommendation>,
    /// 適用時の例外・限界一覧。
    pub exceptions: Vec<String>,
    /// 来歴区分。
    pub origin: KnowledgeOrigin,
}

/// `search_editing_knowledge` の検索クエリ。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnowledgeQuery {
    /// ジャンル絞り込み（例: `"wedding"`, `"vertical_ad"`, `"youtube"`, `"subtitle"`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub genre: Option<String>,
    /// 媒体絞り込み（例: `"hall_screen"`, `"tiktok"`, `"youtube"`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    /// 任意タグ（いずれかに一致）。
    #[serde(default)]
    pub tags: Vec<String>,
    /// 返却件数上限。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

/// 検索結果と競合除外レポート。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnowledgeSearchResult {
    /// 同梱カタログ版番号。
    pub knowledge_pack_version: String,
    /// 検索条件に一致したエントリ件数。
    pub matched_count: usize,
    /// 確定要件との競合により除外された推奨項目件数。
    pub excluded_conflict_count: usize,
    /// フィルタ後の知識エントリ一覧。
    pub entries: Vec<KnowledgeEntry>,
    /// 競合除外の理由メモ一覧。
    pub excluded_notes: Vec<String>,
}

/// 019 §4.4 に基づくオフライン同梱の制作知識カタログを返す。
#[must_use]
// 4出典の静的カタログ定義を1箇所で一覧管理するため許容
#[allow(clippy::too_many_lines)]
pub fn bundled_editing_knowledge() -> Vec<KnowledgeEntry> {
    vec![
        KnowledgeEntry {
            id: "wedding_hall_screening_v1".to_owned(),
            version: KNOWLEDGE_PACK_VERSION.to_owned(),
            source_url: "https://7716wedding.com/faqs/preparation".to_owned(),
            verified_date: "2026-12-30".to_owned(),
            genres: vec!["wedding".to_owned(), "wedding_profile".to_owned()],
            platforms: vec!["hall_screen".to_owned(), "16:9".to_owned()],
            tags: vec![
                "wedding".to_owned(),
                "slide_duration".to_owned(),
                "safe_margin".to_owned(),
                "black_padding".to_owned(),
            ],
            title: "式場上映プロフィールムービーの基本構成".to_owned(),
            recommendations: vec![
                KnowledgeRecommendation {
                    key: "photo_duration_seconds".to_owned(),
                    summary: "写真 1 枚あたり 4〜5 秒を初期候補にする".to_owned(),
                    recommended_value: "4-5s per photo".to_owned(),
                    conflict_domain: Some(KnowledgeConflictDomain::LongPerSlideDuration),
                },
                KnowledgeRecommendation {
                    key: "hall_aspect_ratio".to_owned(),
                    summary: "会場指定がない場合の標準比率は 16:9 を候補とし余白を確保する".to_owned(),
                    recommended_value: "16:9 with safe margin".to_owned(),
                    conflict_domain: Some(KnowledgeConflictDomain::AspectRatio16x9),
                },
                KnowledgeRecommendation {
                    key: "gentle_bgm".to_owned(),
                    summary: "音楽あり設定時は穏やかな BGM とフェードアウトを用いる".to_owned(),
                    recommended_value: "fade_out 3s".to_owned(),
                    conflict_domain: Some(KnowledgeConflictDomain::MusicBgm),
                },
            ],
            exceptions: vec![
                "式場・会場ごとの画面比率や黒画面・余白指定がある場合は会場指定を最優先する".to_owned(),
                "高速モンタージュ構成では 4〜5 秒の初期候補を強制しない".to_owned(),
            ],
            origin: KnowledgeOrigin::Bundled,
        },
        KnowledgeEntry {
            id: "vertical_ad_creative_codes_v1".to_owned(),
            version: KNOWLEDGE_PACK_VERSION.to_owned(),
            source_url: "https://ads.tiktok.com/business/en/creative-codes".to_owned(),
            verified_date: "2026-12-30".to_owned(),
            genres: vec!["vertical_ad".to_owned(), "short_video".to_owned()],
            platforms: vec!["tiktok".to_owned(), "shorts".to_owned(), "9:16".to_owned()],
            tags: vec![
                "vertical".to_owned(),
                "hook".to_owned(),
                "ui_safe_zone".to_owned(),
                "short_ad".to_owned(),
            ],
            title: "縦型短尺広告の構成と UI 回避領域".to_owned(),
            recommendations: vec![
                KnowledgeRecommendation {
                    key: "structure_hook_body_cta".to_owned(),
                    summary: "導入（フック）・本編・締めの 3 段構成で冒頭の離脱を抑える".to_owned(),
                    recommended_value: "hook -> body -> closing".to_owned(),
                    conflict_domain: None,
                },
                KnowledgeRecommendation {
                    key: "vertical_safe_zone".to_owned(),
                    summary: "縦型 9:16 の上下・右端 UI 領域を避けて字幕を配置する".to_owned(),
                    recommended_value: "9:16 avoiding platform UI overlay".to_owned(),
                    conflict_domain: Some(KnowledgeConflictDomain::AspectRatio9x16),
                },
                KnowledgeRecommendation {
                    key: "dynamic_pacing".to_owned(),
                    summary: "動きを許可する場合は短いテンポと適度なモーションで視線を維持する".to_owned(),
                    recommended_value: "subtle motion / quick cuts".to_owned(),
                    conflict_domain: Some(KnowledgeConflictDomain::CameraMotion),
                },
            ],
            exceptions: vec![
                "結婚式やドキュメンタリー等、他のジャンルへ広告構成を強制しない".to_owned(),
            ],
            origin: KnowledgeOrigin::Bundled,
        },
        KnowledgeEntry {
            id: "youtube_retention_guidance_v1".to_owned(),
            version: KNOWLEDGE_PACK_VERSION.to_owned(),
            source_url: "https://support.google.com/youtube/answer/9314415?hl=ja".to_owned(),
            verified_date: "2026-12-30".to_owned(),
            genres: vec!["youtube".to_owned(), "vlog".to_owned(), "commentary".to_owned()],
            platforms: vec!["youtube".to_owned(), "16:9".to_owned()],
            tags: vec![
                "retention".to_owned(),
                "intro".to_owned(),
                "chapter".to_owned(),
            ],
            title: "YouTube 冒頭の期待一致と構成振り返り".to_owned(),
            recommendations: vec![
                KnowledgeRecommendation {
                    key: "intro_expectation_match".to_owned(),
                    summary: "冒頭でタイトル・依頼内容と一致する見通しを示し、冗長な前置きを抑える".to_owned(),
                    recommended_value: "clear opening promise".to_owned(),
                    conflict_domain: None,
                },
            ],
            exceptions: vec![
                "公開前に視聴維持率を実測値として扱わない".to_owned(),
            ],
            origin: KnowledgeOrigin::Bundled,
        },
        KnowledgeEntry {
            id: "japanese_subtitle_timed_text_v1".to_owned(),
            version: KNOWLEDGE_PACK_VERSION.to_owned(),
            source_url: "https://partnerhelp.netflixstudios.com/hc/en-us/articles/215767517-Japanese-Timed-Text-Style-Guide".to_owned(),
            verified_date: "2026-12-30".to_owned(),
            genres: vec!["subtitle".to_owned(), "narration".to_owned(), "wedding".to_owned()],
            platforms: vec!["general".to_owned(), "youtube".to_owned(), "hall_screen".to_owned()],
            tags: vec![
                "subtitle".to_owned(),
                "reading_speed".to_owned(),
                "line_break".to_owned(),
                "japanese".to_owned(),
            ],
            title: "日本語字幕の読み速度・行数ガイド".to_owned(),
            recommendations: vec![
                KnowledgeRecommendation {
                    key: "japanese_reading_speed_and_lines".to_owned(),
                    summary: "1 画面あたりの行数を抑え、意味の切れ目で自然に改行する".to_owned(),
                    recommended_value: "up to 2 lines, ~4 cps baseline for translation".to_owned(),
                    conflict_domain: None,
                },
            ],
            exceptions: vec![
                "翻訳字幕の基準値を見出しテロップや実況字幕へ一律適用しない".to_owned(),
            ],
            origin: KnowledgeOrigin::Bundled,
        },
    ]
}

fn is_recommendation_conflicting(
    rec: &KnowledgeRecommendation,
    brief: &CreativeBrief,
) -> Option<&'static str> {
    let domain = rec.conflict_domain?;
    let trimmed_ratio = brief
        .aspect_ratio
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let whole_timeline_static = brief.discretion == CreativeDiscretion::Faithful
        || brief.target_duration_seconds.is_some_and(|total| {
            total > 0.0 && {
                let static_sec: f64 = brief
                    .fixed_segments
                    .iter()
                    .filter(|s| {
                        s.forbid_motion
                            && s.priority == ConstraintPriority::Required
                            && s.duration_seconds.is_finite()
                            && s.duration_seconds > 0.0
                    })
                    .map(|s| s.duration_seconds)
                    .sum();
                static_sec >= total * 0.95
            }
        });

    match domain {
        KnowledgeConflictDomain::MusicBgm
            if brief.audio_priority == ConstraintPriority::Required
                && matches!(
                    brief.audio_policy,
                    AudioPolicy::NoMusic | AudioPolicy::MuteAllAudio
                ) =>
        {
            Some("確定要件で音楽・音声なしが指定されているため除外")
        }
        KnowledgeConflictDomain::AllAudio
            if brief.audio_priority == ConstraintPriority::Required
                && brief.audio_policy == AudioPolicy::MuteAllAudio =>
        {
            Some("確定要件で全音声なしが指定されているため除外")
        }
        KnowledgeConflictDomain::AspectRatio16x9 if trimmed_ratio.is_some_and(|r| r != "16:9") => {
            Some("確定要件の画面比率と 16:9 推奨が競合するため除外")
        }
        KnowledgeConflictDomain::AspectRatio9x16 if trimmed_ratio.is_some_and(|r| r != "9:16") => {
            Some("確定要件の画面比率と 9:16 推奨が競合するため除外")
        }
        KnowledgeConflictDomain::CameraMotion if whole_timeline_static => {
            Some("確定要件で作品全体の静止または忠実指定が設定されているため動き推奨を除外")
        }
        KnowledgeConflictDomain::LongPerSlideDuration
            if brief.min_seconds_per_photo.is_some_and(|s| s < 3.0)
                || brief.target_duration_seconds.is_some_and(|s| s <= 60.0) =>
        {
            Some("短尺または短い表示秒数指定と長めのスライド推奨が競合するため除外")
        }
        _ => None,
    }
}

/// 同梱の制作知識を用途・媒体・タグで検索し、必須要件と競合する候補を除外する。
#[must_use]
pub fn search_editing_knowledge(
    query: &KnowledgeQuery,
    brief: Option<&CreativeBrief>,
) -> KnowledgeSearchResult {
    let genre_filter = query
        .genre
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let platform_filter = query
        .platform
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let tag_filters: Vec<String> = query
        .tags
        .iter()
        .map(|t| t.trim().to_ascii_lowercase())
        .filter(|t| !t.is_empty())
        .collect();
    let limit = query
        .limit
        .map_or(DEFAULT_SEARCH_LIMIT, |n| n.clamp(1, MAX_SEARCH_LIMIT));

    let mut entries = Vec::new();
    let mut excluded_conflict_count = 0_usize;
    let mut excluded_notes = Vec::new();

    for mut entry in bundled_editing_knowledge() {
        if let Some(ref g) = genre_filter
            && !entry
                .genres
                .iter()
                .any(|eg| eg.to_ascii_lowercase().contains(g))
        {
            continue;
        }
        if let Some(ref p) = platform_filter
            && !entry
                .platforms
                .iter()
                .any(|ep| ep.to_ascii_lowercase().contains(p))
        {
            continue;
        }
        if !tag_filters.is_empty()
            && !tag_filters.iter().any(|tf| {
                entry
                    .tags
                    .iter()
                    .any(|et| et.to_ascii_lowercase().contains(tf))
            })
        {
            continue;
        }

        if let Some(active_brief) = brief {
            let mut kept_recs = Vec::with_capacity(entry.recommendations.len());
            for rec in entry.recommendations {
                if let Some(reason) = is_recommendation_conflicting(&rec, active_brief) {
                    excluded_conflict_count += 1;
                    excluded_notes.push(format!("{}:{}: {reason}", entry.id, rec.key));
                } else {
                    kept_recs.push(rec);
                }
            }
            entry.recommendations = kept_recs;
        }

        entries.push(entry);
        if entries.len() >= limit {
            break;
        }
    }

    KnowledgeSearchResult {
        knowledge_pack_version: KNOWLEDGE_PACK_VERSION.to_owned(),
        matched_count: entries.len(),
        excluded_conflict_count,
        entries,
        excluded_notes,
    }
}

/// ホストツール `search_editing_knowledge` の実行本体。
///
/// # Errors
///
/// クエリデシリアライズまたは結果シリアライズ失敗時にエラーを返す。
pub fn execute_search_editing_knowledge(
    args: &Value,
    ctx: &ToolExecutionContext<'_>,
) -> Result<Value, String> {
    let query: KnowledgeQuery = if args.is_null() {
        KnowledgeQuery::default()
    } else {
        serde_json::from_value(args.clone()).map_err(|e| format!("invalid knowledge query: {e}"))?
    };
    let result = search_editing_knowledge(&query, ctx.confirmed_brief);
    serde_json::to_value(&result).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::creative_brief::AudioPolicy;

    #[test]
    fn offline_search_separates_wedding_and_vertical_ad_guidance() {
        let wedding = search_editing_knowledge(
            &KnowledgeQuery {
                genre: Some("wedding".to_owned()),
                platform: None,
                tags: Vec::new(),
                limit: None,
            },
            None,
        );
        assert!(
            wedding
                .entries
                .iter()
                .any(|e| e.id == "wedding_hall_screening_v1")
        );
        assert!(
            !wedding
                .entries
                .iter()
                .any(|e| e.id == "vertical_ad_creative_codes_v1")
        );

        let ad = search_editing_knowledge(
            &KnowledgeQuery {
                genre: Some("vertical_ad".to_owned()),
                platform: Some("tiktok".to_owned()),
                tags: Vec::new(),
                limit: None,
            },
            None,
        );
        assert_eq!(ad.entries.len(), 1);
        assert_eq!(ad.entries[0].id, "vertical_ad_creative_codes_v1");
        assert_ne!(ad.entries[0].source_url, "");
        assert_ne!(ad.entries[0].exceptions.len(), 0);
    }

    #[test]
    fn brief_excludes_conflicting_bgm_and_aspect_recommendations() {
        let brief = CreativeBrief {
            audio_policy: AudioPolicy::NoMusic,
            audio_priority: ConstraintPriority::Required,
            aspect_ratio: Some("16:9".to_owned()),
            ..CreativeBrief::default()
        };
        let res = search_editing_knowledge(&KnowledgeQuery::default(), Some(&brief));
        assert!(res.excluded_conflict_count >= 2);
        assert!(res.excluded_notes.iter().any(|n| n.contains("gentle_bgm")));
        assert!(
            res.excluded_notes
                .iter()
                .any(|n| n.contains("vertical_safe_zone"))
        );
    }

    #[test]
    fn partial_still_segment_keeps_motion_while_short_duration_and_square_ratio_exclude() {
        use crate::ai::creative_brief::{
            ConstraintEvidence, FixedSegmentConstraint, SegmentPosition,
        };
        let brief = CreativeBrief {
            target_duration_seconds: Some(180.0),
            aspect_ratio: Some(" 1:1 ".to_owned()),
            fixed_segments: vec![FixedSegmentConstraint {
                id: "end_still".to_owned(),
                label: "末尾静止".to_owned(),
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
        let res = search_editing_knowledge(&KnowledgeQuery::default(), Some(&brief));
        assert!(
            res.excluded_notes
                .iter()
                .any(|n| n.contains("hall_aspect_ratio"))
        );
        assert!(
            res.excluded_notes
                .iter()
                .any(|n| n.contains("vertical_safe_zone"))
        );
        assert!(
            !res.excluded_notes
                .iter()
                .any(|n| n.contains("dynamic_pacing"))
        );

        let short_brief = CreativeBrief {
            target_duration_seconds: Some(45.0),
            min_seconds_per_photo: Some(2.0),
            ..CreativeBrief::default()
        };
        let short_res = search_editing_knowledge(&KnowledgeQuery::default(), Some(&short_brief));
        assert!(
            short_res
                .excluded_notes
                .iter()
                .any(|n| n.contains("photo_duration_seconds"))
        );
    }
}
