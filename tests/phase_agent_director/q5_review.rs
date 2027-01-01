//! 019 Q5 結合テスト: `check_draft_quality`・`render_draft_contact_sheet`・新ツールスキーマ検証。

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use sea_movie_creator::ai::creative_brief::{
    AssetConstraint, AssetRule, ConstraintEvidence, ConstraintPriority, CreativeBrief,
};
use sea_movie_creator::ai::media_inspector::AllowedFolderScope;
use sea_movie_creator::ai::provider::AgentRuntimeSettings;
use sea_movie_creator::ai::quality_review::{
    CompositeFrameCacheKey, ContactSheetOptions, QualityCheckOptions, RepairLoopController,
    RepairStopReason, check_draft_quality, render_draft_contact_sheet,
};
use sea_movie_creator::ai::toolbox::{DraftSandbox, HostToolRegistry, ToolExecutionContext};
use sea_movie_creator::core::animation::AnimatedParameter;
use sea_movie_creator::core::ids::{AssetId, ClipId, ClipRef, LayerId};
use sea_movie_creator::core::time::{FrameCount, FrameIndex};
use sea_movie_creator::media::decoder::VideoFrameBuffer;
use sea_movie_creator::media::visual_properties::{SubtitleProperties, VisualProperties};
use sea_movie_creator::timeline::command::{
    EditCommand, ParameterPath, ParameterTarget, ParameterValue,
};
use sea_movie_creator::timeline::dispatcher::CommandDispatcher;
use sea_movie_creator::timeline::document::{
    Asset, AssetKind, AssetPath, AssetStatus, Clip, ClipKind, Layer, ProjectDocument,
};
use serde_json::json;

use super::{TempDirGuard, write_test_png};

#[test]
// Q5 ツールスキーマ・仮字幕検出・CPU コンタクトシート＆キャッシュ・自己修正ガード・単一 Undo を一連で検証するため許容
#[allow(clippy::too_many_lines)]
fn q5_tools_render_contact_sheet_with_cache_and_expose_schemas()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDirGuard::new("q5_review")?;
    let p1 = dir.0.join("slide.png");
    write_test_png(&p1, 320, 180)?;

    let mut doc = ProjectDocument::new("q5_doc");
    let a1 = AssetId::new("a1")?;
    doc.assets.push(Asset {
        id: a1.clone(),
        name: "slide.png".to_owned(),
        path: AssetPath::from_absolute(p1.display().to_string()),
        kind: AssetKind::Image {
            width: 320,
            height: 180,
        },
        status: AssetStatus::Available,
    });
    let mut main_layer = Layer::new(LayerId::new("l_main")?, "Main");
    main_layer.clips.push(Clip {
        id: ClipId::new("c_img")?,
        name: "Img".to_owned(),
        timeline_start: FrameIndex::new(0),
        duration: FrameCount::new(90)?,
        effect_offset_frames: 0,
        effect_duration_frames: None,
        midpoints: Vec::new(),
        kind: ClipKind::Image {
            asset_id: a1,
            visual: VisualProperties::default(),
        },
    });
    let mut sub_layer = Layer::new(LayerId::new("l_sub")?, "Sub");
    let mut sub = SubtitleProperties::new("TODO: 仮字幕");
    sub.font_size = AnimatedParameter::constant(42.0);
    sub.visual.y = AnimatedParameter::constant(240.0);
    sub_layer.clips.push(Clip {
        id: ClipId::new("c_sub")?,
        name: "Sub".to_owned(),
        timeline_start: FrameIndex::new(0),
        duration: FrameCount::new(90)?,
        effect_offset_frames: 0,
        effect_duration_frames: None,
        midpoints: Vec::new(),
        kind: ClipKind::Subtitle(sub),
    });
    doc.layers.push(main_layer);
    doc.layers.push(sub_layer);

    let scope = AllowedFolderScope::from_folders(vec![dir.0.clone()]);
    let mut sandbox = DraftSandbox::new(doc.clone());
    let registry = HostToolRegistry::with_builtin_tools();

    // Q3〜Q5 新設 5 ツールが properties を含む JSON Schema を公開していること
    for tool_name in [
        "compile_story_plan",
        "get_style_preset",
        "apply_scene_layout",
        "check_draft_quality",
        "render_draft_contact_sheet",
    ] {
        let desc = registry
            .find_descriptor(tool_name)
            .ok_or_else(|| format!("missing tool descriptor `{tool_name}`"))?;
        assert!(
            desc.input_schema["properties"].is_object(),
            "{tool_name} input_schema must expose properties"
        );
    }

    let settings = AgentRuntimeSettings::default();
    let mut last_llm: Option<Instant> = None;
    let mut on_progress = |_s: &str| {};

    // check_draft_quality が仮字幕を必須違反として検出すること
    let check_resp = {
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
        registry.execute("check_draft_quality", &json!({}), &mut ctx)?
    };
    assert_eq!(check_resp["passed_required"].as_bool(), Some(false));

    // render_draft_contact_sheet が CPU 合成で PNG を返し、2 回目でキャッシュヒットすること
    let mut scene_map = HashMap::new();
    scene_map.insert(
        "sc_1".to_owned(),
        vec!["c_img".to_owned(), "c_sub".to_owned()],
    );
    let mut cache: HashMap<CompositeFrameCacheKey, std::sync::Arc<VideoFrameBuffer>> =
        HashMap::new();
    let sheet_opts = ContactSheetOptions {
        max_frames: 4,
        tile_width: 320,
        tile_height: 180,
        include_base64: true,
        ..ContactSheetOptions::default()
    };
    let s1 = render_draft_contact_sheet(
        &doc,
        &scene_map,
        Some(&scope),
        0,
        &sheet_opts,
        Some(&mut cache),
    )?;
    assert_eq!(s1.renderer, "cpu_software");
    assert_ne!(s1.image_base64_png.len(), 0);
    assert!(!s1.frames[0].cache_hit);

    let s2 = render_draft_contact_sheet(
        &doc,
        &scene_map,
        Some(&scope),
        0,
        &sheet_opts,
        Some(&mut cache),
    )?;
    assert!(s2.frames[0].cache_hit);

    // RepairLoopController: 古いリビジョン拒否・必須違反後退破棄・単一 Undo 復元
    let base_doc = doc.clone();
    let mut repair_sandbox = DraftSandbox::new(base_doc.clone());
    let options = QualityCheckOptions::default();
    let init_report = check_draft_quality(
        repair_sandbox.draft_document(),
        Some(repair_sandbox.base_document()),
        None,
        repair_sandbox.draft_revision(),
        &options,
    );
    assert!(!init_report.passed_required);

    let mut controller = RepairLoopController::new(&init_report, 2);
    let permitted: HashSet<String> = ["c_sub".to_owned(), "c_img".to_owned()]
        .into_iter()
        .collect();

    // 古い版番号は拒否
    let fix_sub_cmd = EditCommand::SetParameter {
        target: ParameterTarget::Clip {
            clip_id: ClipRef::Id(ClipId::new("c_sub")?),
        },
        path: ParameterPath::SubtitleText,
        value: ParameterValue::Text {
            value: "確定字幕テキスト".to_owned(),
        },
    };
    let stale = controller.try_apply_round(
        &mut repair_sandbox,
        99,
        &permitted,
        fix_sub_cmd.clone(),
        None,
        &options,
        false,
        false,
    );
    assert!(!stale.accepted);
    assert_eq!(
        stale.stop_reason,
        Some(RepairStopReason::StaleDraftRevision)
    );

    // 必須違反を増やす候補パッチ（禁止素材スライド違反を追加）は破棄
    let brief = CreativeBrief {
        asset_constraints: vec![AssetConstraint {
            asset_key: "slide.png".to_owned(),
            rule: AssetRule::Forbidden,
            priority: ConstraintPriority::Required,
            evidence: ConstraintEvidence::default(),
        }],
        ..CreativeBrief::default()
    };
    let brief_init = check_draft_quality(
        repair_sandbox.draft_document(),
        Some(repair_sandbox.base_document()),
        None,
        repair_sandbox.draft_revision(),
        &options,
    );
    let mut reg_ctrl = RepairLoopController::new(&brief_init, 2);
    let move_only_cmd = EditCommand::SetParameter {
        target: ParameterTarget::Clip {
            clip_id: ClipRef::Id(ClipId::new("c_sub")?),
        },
        path: ParameterPath::Y,
        value: ParameterValue::Animated {
            param: AnimatedParameter::constant(999.0),
        },
    };
    let regressed = reg_ctrl.try_apply_round(
        &mut repair_sandbox,
        0,
        &permitted,
        move_only_cmd,
        Some(&brief),
        &options,
        false,
        false,
    );
    assert!(!regressed.accepted);
    assert_eq!(
        regressed.stop_reason,
        Some(RepairStopReason::RequiredViolationRegressed)
    );

    // 正常な修正は採用され、単一 Undo で元ドキュメントへ完全復元できる
    let accepted = controller.try_apply_round(
        &mut repair_sandbox,
        0,
        &permitted,
        fix_sub_cmd,
        None,
        &options,
        false,
        false,
    );
    assert!(accepted.accepted);
    assert!(accepted.report.passed_required);

    let mut live = base_doc.clone();
    let mut disp = CommandDispatcher::new();
    disp.dispatch(&mut live, &repair_sandbox.to_batch_command())?;
    assert_ne!(live, base_doc);
    assert!(disp.undo(&mut live)?.is_some());
    assert_eq!(live, base_doc);
    Ok(())
}
