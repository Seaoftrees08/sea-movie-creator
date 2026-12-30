//! 019 Q2 結合テスト: オフライン制作知識検索・用途分離・確定要件との競合除外。

use std::path::PathBuf;

use sea_movie_creator::ai::creative_brief::{AudioPolicy, ConstraintPriority, CreativeBrief};
use sea_movie_creator::ai::editing_knowledge::KNOWLEDGE_PACK_VERSION;
use sea_movie_creator::ai::media_inspector::AllowedFolderScope;
use sea_movie_creator::ai::provider::AgentRuntimeSettings;
use sea_movie_creator::ai::toolbox::{DraftSandbox, HostToolRegistry, ToolExecutionContext};
use sea_movie_creator::timeline::document::ProjectDocument;
use serde_json::json;

#[test]
fn q2_host_tool_searches_offline_knowledge_and_filters_conflicts()
-> Result<(), Box<dyn std::error::Error>> {
    let registry = HostToolRegistry::with_builtin_tools();
    assert!(
        registry
            .find_descriptor("search_editing_knowledge")
            .is_some()
    );

    let doc = ProjectDocument::new("q2_test");
    let scope = AllowedFolderScope::from_folders(Vec::<PathBuf>::new());
    let mut sandbox = DraftSandbox::new(doc);
    let settings = AgentRuntimeSettings::default();
    let brief = CreativeBrief {
        audio_policy: AudioPolicy::NoMusic,
        audio_priority: ConstraintPriority::Required,
        aspect_ratio: Some("16:9".to_owned()),
        ..CreativeBrief::default()
    };
    let mut last_at = None;
    let mut progress = |_: &str| {};
    let mut ctx = ToolExecutionContext {
        folder_scope: &scope,
        sandbox: &mut sandbox,
        llm_provider: None,
        llm_model_name: None,
        vision_audit_cache: None,
        confirmed_brief: Some(&brief),
        runtime_settings: &settings,
        last_llm_call_at: &mut last_at,
        cancelled: None,
        on_progress: &mut progress,
        on_usage: None,
        extra_extensions: Vec::new(),
        project_dir: None,
    };

    let wedding = registry.execute(
        "search_editing_knowledge",
        &json!({ "genre": "wedding", "platform": "hall_screen" }),
        &mut ctx,
    )?;
    assert_eq!(wedding["knowledge_pack_version"], KNOWLEDGE_PACK_VERSION);
    assert_eq!(wedding["matched_count"], 2);
    assert_eq!(wedding["excluded_conflict_count"], 1);
    assert!(
        wedding["entries"][0]["source_url"]
            .as_str()
            .is_some_and(|u| u.starts_with("https://"))
    );

    let ad = registry.execute(
        "search_editing_knowledge",
        &json!({ "genre": "vertical_ad" }),
        &mut ctx,
    )?;
    assert_eq!(ad["matched_count"], 1);
    assert_eq!(ad["entries"][0]["id"], "vertical_ad_creative_codes_v1");
    assert_eq!(ad["excluded_conflict_count"], 1);
    Ok(())
}
