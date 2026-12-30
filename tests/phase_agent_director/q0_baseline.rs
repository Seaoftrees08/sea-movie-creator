//! 019 Q0 ベースライン測定・回帰ケース結合テスト。

use std::path::Path;

use sea_movie_creator::ai::blueprint::{
    BgmBlueprintSpec, KenBurnsMotion, MovieBlueprint, MovieStylePreset, SlideBlueprintSpec,
    compile_blueprint_to_edit_command,
};
use sea_movie_creator::ai::media_inspector::AllowedFolderScope;
use sea_movie_creator::ai::quality_baseline::{
    BaselineTargetThresholds, evaluate_baseline_scenario, measure_document_metrics,
};
use sea_movie_creator::timeline::dispatcher::CommandDispatcher;
use sea_movie_creator::timeline::document::ProjectDocument;

use super::{TempDirGuard, write_test_png, write_wav_silence_48k_stereo};

fn build_fixed_blueprint(dir: &Path, include_bgm: bool) -> MovieBlueprint {
    let bgm = include_bgm.then(|| BgmBlueprintSpec {
        audio_path: dir.join("bgm.wav").display().to_string(),
        gain_db: -6.0,
        fade_in_seconds: 0.5,
        fade_out_seconds: 1.0,
        loop_if_shorter: true,
    });
    MovieBlueprint {
        project_name: Some("Q0 固定シナリオ".to_owned()),
        target_duration_seconds: 20.0,
        transition_overlap_seconds: 0.5,
        style: MovieStylePreset::WeddingWarm,
        font_family: None,
        title_card: None,
        slides: vec![
            SlideBlueprintSpec {
                image_path: dir.join("photo_01.png").display().to_string(),
                chapter: Some("導入".to_owned()),
                subtitle: Some("かけがえのない始まり".to_owned()),
                motion: KenBurnsMotion::ZoomIn,
                weight: 1.0,
                portrait_backdrop: false,
            },
            SlideBlueprintSpec {
                image_path: dir.join("photo_forbidden.png").display().to_string(),
                chapter: Some("中盤".to_owned()),
                subtitle: Some("仮字幕のまま残ったスライド".to_owned()),
                motion: KenBurnsMotion::PanRight,
                weight: 1.0,
                portrait_backdrop: false,
            },
        ],
        ending_card: None,
        bgm,
    }
}

fn compile_to_doc(
    dir: &Path,
    blueprint: &MovieBlueprint,
) -> Result<ProjectDocument, Box<dyn std::error::Error>> {
    let base = ProjectDocument::new("q0_test");
    let scope = AllowedFolderScope::from_folders(vec![dir.to_path_buf()]);
    let compiled = compile_blueprint_to_edit_command(&base, blueprint, Some(&scope))?;
    let mut doc = base;
    let mut dispatcher = CommandDispatcher::new();
    dispatcher.dispatch(&mut doc, &compiled.command)?;
    Ok(doc)
}

#[test]
fn q0_baseline_metrics_are_reproducible_across_runs() -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDirGuard::new("q0_repro")?;
    write_test_png(&dir.0.join("photo_01.png"), 640, 360)?;
    write_test_png(&dir.0.join("photo_forbidden.png"), 640, 360)?;
    write_wav_silence_48k_stereo(&dir.0.join("bgm.wav"), 6)?;

    let bp = build_fixed_blueprint(&dir.0, true);
    let doc_a = compile_to_doc(&dir.0, &bp)?;
    let doc_b = compile_to_doc(&dir.0, &bp)?;

    let metrics_a = measure_document_metrics(&doc_a, 2, 3, 50);
    let metrics_b = measure_document_metrics(&doc_b, 2, 3, 50);
    assert_eq!(metrics_a, metrics_b);
    assert_eq!(metrics_a.unique_image_asset_count, 2);
    assert!(metrics_a.audio_clip_count >= 1);
    assert_eq!(metrics_a.placeholder_subtitle_count, 1);
    assert_eq!(metrics_a.llm_call_count, 2);
    Ok(())
}

#[test]
fn q0_regression_cases_capture_instruction_deviations() -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDirGuard::new("q0_regress")?;
    write_test_png(&dir.0.join("photo_01.png"), 640, 360)?;
    write_test_png(&dir.0.join("photo_forbidden.png"), 640, 360)?;
    write_wav_silence_48k_stereo(&dir.0.join("bgm.wav"), 6)?;

    let bp = build_fixed_blueprint(&dir.0, true);
    let doc = compile_to_doc(&dir.0, &bp)?;

    // 「3分 (5400 frames)、BGM なし、photo_forbidden 禁止、仮字幕なし」という要件で評価
    let targets = BaselineTargetThresholds {
        expected_duration_frames: Some(5400),
        duration_tolerance_frames: 1,
        forbidden_asset_names: vec!["photo_forbidden".to_owned()],
        required_asset_names: vec!["photo_01".to_owned()],
        forbid_audio: true,
        forbid_placeholder_subtitles: true,
        max_llm_calls: Some(5),
        min_subtitle_font_size: None,
    };

    let report = evaluate_baseline_scenario("wedding_q0_baseline", &doc, targets, 2, 3, 40);
    assert!(!report.passed_required);
    let codes: Vec<&str> = report.violations.iter().map(|v| v.code.as_str()).collect();
    assert!(codes.contains(&"duration_mismatch"));
    assert!(codes.contains(&"forbidden_audio_present"));
    assert!(codes.contains(&"forbidden_asset_used"));
    assert!(codes.contains(&"placeholder_subtitle_remaining"));
    assert!(!codes.contains(&"required_asset_missing"));
    Ok(())
}

#[test]
fn q0_measures_actual_mock_llm_call_count_deterministically()
-> Result<(), Box<dyn std::error::Error>> {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::Duration;

    use sea_movie_creator::ai::agent_host::{
        AgentHostEvent, AgentPluginRegistry, AgentSessionRunner, AgentSessionStartConfig,
    };
    use sea_movie_creator::ai::provider::{
        AgentRuntimeSettings, AiAgentTurnResponse, AiApprovalMode, AiProviderKind, AiThinkingLevel,
    };
    use sea_movie_creator::ai::providers::mock::MockAiProvider;

    let dir = TempDirGuard::new("q0_llm_count")?;
    write_test_png(&dir.0.join("photo_01.png"), 640, 360)?;
    write_test_png(&dir.0.join("photo_forbidden.png"), 640, 360)?;
    write_wav_silence_48k_stereo(&dir.0.join("bgm.wav"), 6)?;
    let doc = compile_to_doc(&dir.0, &build_fixed_blueprint(&dir.0, true))?;

    let director = AgentPluginRegistry::discover_default()
        .find_by_id("sea.agent.director")
        .cloned()
        .ok_or("sea.agent.director plugin not found")?;

    let mut run_metrics = Vec::new();
    for run_idx in 0..2_u32 {
        let llm_calls = Arc::new(AtomicU32::new(0));
        let counter = Arc::clone(&llm_calls);
        let provider = Arc::new(MockAiProvider::with_agent_handler(move |_req| {
            counter.fetch_add(1, Ordering::AcqRel);
            Ok(AiAgentTurnResponse {
                text: Some("確認しました".to_owned()),
                thinking_blocks: Vec::new(),
                tool_calls: Vec::new(),
                model: "mock-v1".to_owned(),
                finish_reason: Some("stop".to_owned()),
                usage: None,
            })
        }));
        let runner = AgentSessionRunner::start(AgentSessionStartConfig {
            plugin: director.clone(),
            session_id: format!("sess_q0_llm_{run_idx}"),
            goal: "構成を確認して".to_owned(),
            resume: false,
            attached_folders: Vec::new(),
            attached_clips: Vec::new(),
            base_document: doc.clone(),
            timeline_summary: "slides=2".to_owned(),
            agent_memory: serde_json::json!({}),
            provider,
            provider_kind: AiProviderKind::Mock,
            model_name: "mock-v1".to_owned(),
            thinking_level: AiThinkingLevel::Auto,
            approval_mode: AiApprovalMode::Manual,
            runtime_settings: AgentRuntimeSettings::default(),
            tool_registry: None,
            extra_extensions: Vec::new(),
            project_dir: None,
            confirmed_brief: None,
        })?;
        super::recv_runner_until(&runner, Duration::from_secs(15), |ev| {
            matches!(ev, AgentHostEvent::Proposal { .. }).then_some(())
        })?;
        runner.shutdown();
        let actual_calls = llm_calls.load(Ordering::Acquire);
        assert!(actual_calls > 0);
        run_metrics.push(measure_document_metrics(&doc, actual_calls, 0, 0));
    }

    assert_eq!(run_metrics[0], run_metrics[1]);
    Ok(())
}
