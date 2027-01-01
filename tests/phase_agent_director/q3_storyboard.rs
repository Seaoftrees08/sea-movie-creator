//! 019 Q3 結合テスト: `compile_story_plan`・冪等操作 ID・リビジョン検査・部分再生成。

use std::time::Instant;

use sea_movie_creator::ai::blueprint::KenBurnsMotion;
use sea_movie_creator::ai::creative_brief::{
    AssetConstraint, AssetRule, ConstraintEvidence, ConstraintPriority, CreativeBrief,
};
use sea_movie_creator::ai::media_inspector::AllowedFolderScope;
use sea_movie_creator::ai::provider::AgentRuntimeSettings;
use sea_movie_creator::ai::story_plan::{StoryChapter, StoryPlan, StoryScene};
use sea_movie_creator::ai::toolbox::{DraftSandbox, HostToolRegistry, ToolExecutionContext};
use sea_movie_creator::core::time::FrameRate;
use sea_movie_creator::timeline::document::{ClipKind, ProjectDocument};
use serde_json::json;

use super::{TempDirGuard, write_test_png};

#[test]
// Q3 絵コンテの全体コンパイル・冪等リプレイ・リビジョン検査・部分再生成・禁止素材拒否を1シナリオで通して検証するため許容
#[allow(clippy::too_many_lines)]
fn q3_compile_story_plan_supports_idempotency_revision_guard_and_partial_regen()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDirGuard::new("q3_storyboard")?;
    let p1 = dir.0.join("photo_1.png");
    let p2 = dir.0.join("photo_2.png");
    let p3 = dir.0.join("photo_ng.png");
    write_test_png(&p1, 1280, 720)?;
    write_test_png(&p2, 1280, 720)?;
    write_test_png(&p3, 1280, 720)?;

    let scope = AllowedFolderScope::from_folders(vec![dir.0.clone()]);
    let mut doc = ProjectDocument::new("q3_doc");
    doc.fps = FrameRate::new(30, 1)?;
    let mut sandbox = DraftSandbox::new(doc);
    let registry = HostToolRegistry::with_builtin_tools();
    let settings = AgentRuntimeSettings::default();
    let mut last_llm: Option<Instant> = None;
    let mut on_progress = |_s: &str| {};

    let plan = StoryPlan {
        version: 1,
        project_name: Some("Q3 Movie".to_owned()),
        target_duration_seconds: 20.0,
        transition_overlap_seconds: 0.5,
        style_id: "wedding_warm".to_owned(),
        font_family: Some("serif".to_owned()),
        chapters: vec![StoryChapter {
            chapter_id: "ch1".to_owned(),
            title: "本編".to_owned(),
            purpose: "main".to_owned(),
            locked: false,
            scenes: vec![
                StoryScene {
                    scene_id: "sc_1".to_owned(),
                    purpose: "opening".to_owned(),
                    asset_paths_or_ids: vec![p1.display().to_string()],
                    subtitle: Some("はじまりの一枚".to_owned()),
                    subtitle_locked: true,
                    asset_locked: false,
                    fixed_duration_seconds: None,
                    min_duration_seconds: Some(3.0),
                    max_duration_seconds: None,
                    weight: 1.0,
                    motion: KenBurnsMotion::ZoomIn,
                    forbid_transition_intrusion: false,
                    style_id: None,
                    layout_id: None,
                },
                StoryScene {
                    scene_id: "sc_2".to_owned(),
                    purpose: "ending".to_owned(),
                    asset_paths_or_ids: vec![p2.display().to_string()],
                    subtitle: Some("最後の集合写真".to_owned()),
                    subtitle_locked: false,
                    asset_locked: false,
                    fixed_duration_seconds: Some(10.0),
                    min_duration_seconds: None,
                    max_duration_seconds: None,
                    weight: 1.0,
                    motion: KenBurnsMotion::Static,
                    forbid_transition_intrusion: true,
                    style_id: None,
                    layout_id: None,
                },
            ],
        }],
        bgm: None,
    };

    let args = json!({
        "plan": plan,
        "expected_draft_revision": 0,
        "operation_id": "op_full_1"
    });

    let first_resp = {
        let mut ctx = ToolExecutionContext {
            folder_scope: &scope,
            sandbox: &mut sandbox,
            llm_provider: None,
            llm_model_name: None,
            vision_audit_cache: None,
            confirmed_brief: None,
            runtime_settings: &settings,
            last_llm_call_at: &mut last_llm,
            cancelled: None,
            on_progress: &mut on_progress,
            on_usage: None,
            extra_extensions: Vec::new(),
            project_dir: None,
        };
        registry.execute("compile_story_plan", &args, &mut ctx)?
    };
    assert_eq!(first_resp["total_frames"].as_u64(), Some(600));
    assert_eq!(sandbox.draft_revision(), 1);
    let rev_after_first = sandbox.draft_revision();

    // 同一 operation_id + 同一引数の再送は元の expected_draft_revision のままでも二重適用しない
    let replay_resp = {
        let mut ctx = ToolExecutionContext {
            folder_scope: &scope,
            sandbox: &mut sandbox,
            llm_provider: None,
            llm_model_name: None,
            vision_audit_cache: None,
            confirmed_brief: None,
            runtime_settings: &settings,
            last_llm_call_at: &mut last_llm,
            cancelled: None,
            on_progress: &mut on_progress,
            on_usage: None,
            extra_extensions: Vec::new(),
            project_dir: None,
        };
        let replayed = registry.execute("compile_story_plan", &args, &mut ctx)?;
        assert_eq!(replayed, first_resp);
        assert_eq!(sandbox.draft_revision(), rev_after_first);

        let mut ctx2 = ToolExecutionContext {
            folder_scope: &scope,
            sandbox: &mut sandbox,
            llm_provider: None,
            llm_model_name: None,
            vision_audit_cache: None,
            confirmed_brief: None,
            runtime_settings: &settings,
            last_llm_call_at: &mut last_llm,
            cancelled: None,
            on_progress: &mut on_progress,
            on_usage: None,
            extra_extensions: Vec::new(),
            project_dir: None,
        };
        registry.execute(
            "compile_story_plan",
            &json!({
                "plan": plan,
                "expected_draft_revision": 99
            }),
            &mut ctx2,
        )
    };
    assert!(replay_resp.is_err());

    // sc_2 の字幕のみ更新すると sc_1 には一切差分が出ない
    let sc1_sub_before = sandbox
        .draft_document()
        .layers
        .iter()
        .flat_map(|l| l.clips.iter())
        .find(|c| c.id.as_str().starts_with("c_sp_sc_1_") && c.id.as_str().ends_with("_sub"))
        .cloned()
        .ok_or("missing sc_1 subtitle")?;

    let mut updated_plan = plan.clone();
    updated_plan.chapters[0].scenes[1].subtitle = Some("ご列席ありがとうございました".to_owned());
    let partial_resp = {
        let current_rev = sandbox.draft_revision();
        let mut ctx = ToolExecutionContext {
            folder_scope: &scope,
            sandbox: &mut sandbox,
            llm_provider: None,
            llm_model_name: None,
            vision_audit_cache: None,
            confirmed_brief: None,
            runtime_settings: &settings,
            last_llm_call_at: &mut last_llm,
            cancelled: None,
            on_progress: &mut on_progress,
            on_usage: None,
            extra_extensions: Vec::new(),
            project_dir: None,
        };
        registry.execute(
            "compile_story_plan",
            &json!({
                "plan": updated_plan,
                "target_scene_ids": ["sc_2"],
                "expected_draft_revision": current_rev,
                "operation_id": "op_partial_sc2"
            }),
            &mut ctx,
        )?
    };
    assert_eq!(partial_resp["applied_to_draft"].as_bool(), Some(true));

    let sc1_sub_after = sandbox
        .draft_document()
        .layers
        .iter()
        .flat_map(|l| l.clips.iter())
        .find(|c| c.id.as_str() == sc1_sub_before.id.as_str())
        .cloned()
        .ok_or("missing sc_1 subtitle after partial regen")?;
    assert_eq!(sc1_sub_before, sc1_sub_after);

    let sc2_sub = sandbox
        .draft_document()
        .layers
        .iter()
        .flat_map(|l| l.clips.iter())
        .find(|c| c.id.as_str().starts_with("c_sp_sc_2_") && c.id.as_str().ends_with("_sub"))
        .ok_or("missing sc_2 subtitle after partial regen")?;
    let ClipKind::Subtitle(sub) = &sc2_sub.kind else {
        return Err("expected subtitle clip".into());
    };
    assert_eq!(sub.text, "ご列席ありがとうございました");

    // 禁止素材を参照した計画は confirmed_brief により拒否される
    let brief = CreativeBrief {
        asset_constraints: vec![AssetConstraint {
            asset_key: "photo_ng".to_owned(),
            rule: AssetRule::Forbidden,
            priority: ConstraintPriority::Required,
            evidence: ConstraintEvidence::default(),
        }],
        ..CreativeBrief::default()
    };
    let mut ng_plan = plan;
    ng_plan.chapters[0].scenes[0].asset_paths_or_ids = vec![p3.display().to_string()];
    let mut ctx_ng = ToolExecutionContext {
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
    let ng_res = registry.execute(
        "compile_story_plan",
        &json!({ "plan": ng_plan }),
        &mut ctx_ng,
    );
    assert!(ng_res.is_err());

    // 非最終シーン sc_1 のロック済み字幕変更は拒否され、字幕維持＋演出変更の部分再生成はクロスフェード衝突せず成功する
    let mut sc1_blocked_plan = updated_plan.clone();
    sc1_blocked_plan.chapters[0].scenes[0].subtitle = Some("ようこそ式典へ".to_owned());
    let mut sc1_regen_plan = updated_plan.clone();
    sc1_regen_plan.chapters[0].scenes[0].motion = KenBurnsMotion::Static;
    let sc1_rev = sandbox.draft_revision();
    {
        let mut ctx_sc1 = ToolExecutionContext {
            folder_scope: &scope,
            sandbox: &mut sandbox,
            llm_provider: None,
            llm_model_name: None,
            vision_audit_cache: None,
            confirmed_brief: None,
            runtime_settings: &settings,
            last_llm_call_at: &mut last_llm,
            cancelled: None,
            on_progress: &mut on_progress,
            on_usage: None,
            extra_extensions: Vec::new(),
            project_dir: None,
        };
        let blocked = registry.execute(
            "compile_story_plan",
            &json!({
                "plan": sc1_blocked_plan,
                "target_scene_ids": ["sc_1"],
                "expected_draft_revision": sc1_rev
            }),
            &mut ctx_sc1,
        );
        assert!(blocked.is_err());

        let sc1_resp = registry.execute(
            "compile_story_plan",
            &json!({
                "plan": sc1_regen_plan,
                "target_scene_ids": ["sc_1"],
                "expected_draft_revision": sc1_rev,
                "operation_id": "op_partial_sc1"
            }),
            &mut ctx_sc1,
        )?;
        assert_eq!(sc1_resp["applied_to_draft"].as_bool(), Some(true));

        // 不正型の expected_draft_revision は黙殺せず明示エラーになること
        let bad_rev = registry.execute(
            "compile_story_plan",
            &json!({
                "plan": sc1_regen_plan,
                "expected_draft_revision": -1
            }),
            &mut ctx_sc1,
        );
        assert!(bad_rev.is_err());
    }

    // フォローアップ再同期後もホスト側ロックと現存シーン対応表が保持されること
    let live_doc = sandbox.draft_document().clone();
    sandbox.rebase_to_live_preserving_locks(live_doc);
    assert!(sandbox.locked_scene_subtitles().contains_key("sc_1"));
    assert!(sandbox.scene_clip_map().contains_key("sc_1"));

    // ホスト側でロック済み章（ch_1）を省いた全体再コンパイルは LockedSceneViolation で拒否されること
    sandbox.lock_chapter("ch_1");
    let mut omitted_chapter_plan = sc1_regen_plan;
    omitted_chapter_plan.chapters[0].chapter_id = "ch_renamed".to_owned();
    let mut ctx_ch = ToolExecutionContext {
        folder_scope: &scope,
        sandbox: &mut sandbox,
        llm_provider: None,
        llm_model_name: None,
        vision_audit_cache: None,
        confirmed_brief: None,
        runtime_settings: &settings,
        last_llm_call_at: &mut last_llm,
        cancelled: None,
        on_progress: &mut on_progress,
        on_usage: None,
        extra_extensions: Vec::new(),
        project_dir: None,
    };
    let omitted_res = registry.execute(
        "compile_story_plan",
        &json!({ "plan": omitted_chapter_plan }),
        &mut ctx_ch,
    );
    assert!(omitted_res.is_err());
    Ok(())
}
