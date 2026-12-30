//! 019 Q6 結合テスト: 類似画像グルーピング（必須素材保護）・個別未解析検出・構図解析ツール。

use std::time::Instant;

use sea_movie_creator::ai::creative_brief::{
    AssetConstraint, AssetRule, ConstraintEvidence, ConstraintPriority, CreativeBrief,
};
use sea_movie_creator::ai::media_inspector::AllowedFolderScope;
use sea_movie_creator::ai::provider::AgentRuntimeSettings;
use sea_movie_creator::ai::toolbox::{DraftSandbox, HostToolRegistry, ToolExecutionContext};
use sea_movie_creator::core::ids::AssetId;
use sea_movie_creator::timeline::document::{
    Asset, AssetKind, AssetPath, AssetStatus, ProjectDocument,
};
use serde_json::json;

use super::{TempDirGuard, write_test_png};

#[test]
fn q6_similar_assets_protects_required_and_reports_unanalyzed_individually()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDirGuard::new("q6_assets")?;
    let p1 = dir.0.join("dup_1.png");
    let p2 = dir.0.join("dup_2.png");
    let p_missing = dir.0.join("missing.png");
    write_test_png(&p1, 160, 90)?;
    std::fs::copy(&p1, &p2)?;

    let mut doc = ProjectDocument::new("q6_doc");
    for (id, name, path) in [
        ("a_dup1", "dup_1.png", &p1),
        ("a_dup2", "dup_2.png", &p2),
        ("a_missing", "missing.png", &p_missing),
    ] {
        doc.assets.push(Asset {
            id: AssetId::new(id)?,
            name: name.to_owned(),
            path: AssetPath::from_absolute(path.display().to_string()),
            kind: AssetKind::Image {
                width: 160,
                height: 90,
            },
            status: AssetStatus::Available,
        });
    }

    let brief = CreativeBrief {
        asset_constraints: vec![AssetConstraint {
            asset_key: "dup_2.png".to_owned(),
            rule: AssetRule::MustInclude,
            priority: ConstraintPriority::Required,
            evidence: ConstraintEvidence::default(),
        }],
        ..CreativeBrief::default()
    };

    let scope = AllowedFolderScope::from_folders(vec![dir.0.clone()]);
    let mut sandbox = DraftSandbox::new(doc);
    let registry = HostToolRegistry::with_builtin_tools();
    let settings = AgentRuntimeSettings::default();
    let mut last_llm: Option<Instant> = None;
    let mut on_progress = |_s: &str| {};

    let sim_resp = {
        let mut ctx = ToolExecutionContext {
            folder_scope: &scope,
            sandbox: &mut sandbox,
            llm_provider: None,
            llm_model_name: None,
            vision_audit_cache: None,
            confirmed_brief: Some(&brief),
            runtime_settings: &settings,
            last_llm_call_at: &mut last_llm,
            cancelled: None,
            on_progress: &mut on_progress,
            on_usage: None,
            extra_extensions: Vec::new(),
            project_dir: None,
        };
        registry.execute("find_similar_assets", &json!({}), &mut ctx)?
    };
    let groups = sim_resp["groups"]
        .as_array()
        .ok_or("groups must be array")?;
    assert_eq!(groups.len(), 1);
    assert_eq!(
        groups[0]["representative_asset_id"].as_str(),
        Some("a_dup2")
    );
    let removable = groups[0]["removable_candidate_ids"]
        .as_array()
        .ok_or("removable must be array")?;
    assert_eq!(removable.len(), 1);
    assert_eq!(removable[0].as_str(), Some("a_dup1"));

    let unanalyzed = sim_resp["unanalyzed_assets"]
        .as_array()
        .ok_or("unanalyzed_assets must be array")?;
    assert_eq!(unanalyzed.len(), 1);
    assert_eq!(unanalyzed[0]["asset_id"].as_str(), Some("a_missing"));

    let comp_resp = {
        let mut ctx = ToolExecutionContext {
            folder_scope: &scope,
            sandbox: &mut sandbox,
            llm_provider: None,
            llm_model_name: None,
            vision_audit_cache: None,
            confirmed_brief: Some(&brief),
            runtime_settings: &settings,
            last_llm_call_at: &mut last_llm,
            cancelled: None,
            on_progress: &mut on_progress,
            on_usage: None,
            extra_extensions: Vec::new(),
            project_dir: None,
        };
        registry.execute("analyze_image_composition", &json!({}), &mut ctx)?
    };
    let facts = comp_resp["facts"].as_array().ok_or("facts must be array")?;
    assert_eq!(facts.len(), 3);
    Ok(())
}
