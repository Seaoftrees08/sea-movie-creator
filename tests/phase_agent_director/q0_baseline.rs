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
