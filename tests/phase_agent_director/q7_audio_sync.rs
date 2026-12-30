//! 019 Q7 結合テスト: 拍位置吸着（許容範囲外移動ゼロ・固定尺不変）と発話区間 BGM ダッキング。

use std::time::Instant;

use sea_movie_creator::ai::creative_brief::{
    ConstraintEvidence, ConstraintPriority, CreativeBrief, FixedSegmentConstraint, SegmentPosition,
};
use sea_movie_creator::ai::media_inspector::AllowedFolderScope;
use sea_movie_creator::ai::provider::AgentRuntimeSettings;
use sea_movie_creator::ai::toolbox::{DraftSandbox, HostToolRegistry, ToolExecutionContext};
use sea_movie_creator::core::animation::AnimatedParameter;
use sea_movie_creator::core::ids::{AssetId, ClipId, LayerId};
use sea_movie_creator::core::time::{
    FrameCount, FrameIndex, FrameRate, PlaybackRate, RationalDuration,
};
use sea_movie_creator::media::visual_properties::VisualProperties;
use sea_movie_creator::timeline::document::{
    Asset, AssetKind, AssetPath, AssetStatus, AudioProperties, Clip, ClipKind, Layer,
    ProjectDocument,
};
use serde_json::json;

#[test]
// Q7 カット吸着（許容範囲内・固定区間保護・総尺不変）と発話区間ダッキングを一連で検証するため許容
#[allow(clippy::too_many_lines)]
fn q7_align_cuts_respects_tolerance_and_fixed_segments_and_ducks_bgm()
-> Result<(), Box<dyn std::error::Error>> {
    let mut doc = ProjectDocument::new("q7_doc");
    doc.fps = FrameRate::new(30, 1)?;
    let img_id = AssetId::new("a_img")?;
    let bgm_id = AssetId::new("a_bgm")?;
    doc.assets.push(Asset {
        id: img_id.clone(),
        name: "img.png".to_owned(),
        path: AssetPath::from_absolute("/tmp/img.png"),
        kind: AssetKind::Image {
            width: 1920,
            height: 1080,
        },
        status: AssetStatus::Available,
    });
    doc.assets.push(Asset {
        id: bgm_id.clone(),
        name: "bgm.wav".to_owned(),
        path: AssetPath::from_absolute("/tmp/bgm.wav"),
        kind: AssetKind::Audio {
            sample_rate_hz: 48_000,
            channels: 2,
            source_duration: RationalDuration::new(20, 1)?,
        },
        status: AssetStatus::Available,
    });

    let mut vis_layer = Layer::new(LayerId::new("l_vis")?, "Visual");
    for (id, start, dur) in [
        ("c1", 0_u64, 90_u64),
        ("c2", 90, 90),
        ("c3", 180, 90),
        ("c_fixed", 270, 300),
    ] {
        vis_layer.clips.push(Clip {
            id: ClipId::new(id)?,
            name: id.to_owned(),
            timeline_start: FrameIndex::new(start),
            duration: FrameCount::new(dur)?,
            effect_offset_frames: 0,
            effect_duration_frames: None,
            midpoints: Vec::new(),
            kind: ClipKind::Image {
                asset_id: img_id.clone(),
                visual: VisualProperties::default(),
            },
        });
    }
    let mut aud_layer = Layer::new(LayerId::new("l_aud")?, "Audio");
    aud_layer.clips.push(Clip {
        id: ClipId::new("c_bgm")?,
        name: "BGM".to_owned(),
        timeline_start: FrameIndex::new(0),
        duration: FrameCount::new(570)?,
        effect_offset_frames: 0,
        effect_duration_frames: None,
        midpoints: Vec::new(),
        kind: ClipKind::Audio {
            asset_id: bgm_id,
            source_in: RationalDuration::ZERO,
            playback_rate: PlaybackRate::default(),
            preserve_pitch: true,
            audio: AudioProperties::default(),
        },
    });
    doc.layers.push(vis_layer);
    doc.layers.push(aud_layer);

    let brief = CreativeBrief {
        fixed_segments: vec![FixedSegmentConstraint {
            id: "end_fixed".to_owned(),
            label: "末尾固定".to_owned(),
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

    let scope = AllowedFolderScope::from_folders(Vec::<std::path::PathBuf>::new());
    let mut sandbox = DraftSandbox::new(doc);
    let registry = HostToolRegistry::with_builtin_tools();
    let settings = AgentRuntimeSettings::default();
    let mut last_llm: Option<Instant> = None;
    let mut on_progress = |_s: &str| {};

    let align_resp = {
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
        registry.execute(
            "align_cuts_to_beats",
            &json!({
                "beats": [
                    { "time_seconds": 3.1, "frame_index": 93, "strength": 1.0 },
                    { "time_seconds": 6.8, "frame_index": 204, "strength": 1.0 },
                    { "time_seconds": 9.1, "frame_index": 273, "strength": 1.0 }
                ],
                "max_shift_seconds": 0.25,
                "min_clip_seconds": 1.0,
                "operation_id": "op_align_1"
            }),
            &mut ctx,
        )?
    };

    // 90 -> 93 は許容内 (+3f)、180 -> 204 は許容外 (+24f)、270 -> 273 は固定区間保護でスキップ
    let adj = align_resp["adjustments"]
        .as_array()
        .ok_or("adjustments must be array")?;
    assert_eq!(adj.len(), 1);
    assert_eq!(adj[0]["aligned_cut_frame"].as_u64(), Some(93));
    assert_eq!(sandbox.draft_document().total_duration_frames(), 570);
    let skipped = align_resp["skipped_protected"]
        .as_array()
        .ok_or("skipped_protected must be array")?;
    assert_ne!(skipped.len(), 0);

    // ダッキングが発話区間 [100, 180) にのみ減衰キーフレームを生成すること
    let duck_resp = {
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
        registry.execute(
            "apply_audio_ducking",
            &json!({
                "bgm_clip_id": "c_bgm",
                "speech_intervals": [{ "start_frame": 100, "end_frame": 180 }],
                "base_gain_db": -2.0,
                "duck_attenuation_db": 8.0,
                "fade_in_frames": 10,
                "fade_out_frames": 15,
                "operation_id": "op_duck_1"
            }),
            &mut ctx,
        )?
    };
    assert_eq!(duck_resp["merged_interval_count"].as_u64(), Some(1));
    assert_eq!(duck_resp["ducked_gain_db"].as_f64(), Some(-10.0));
    let ClipKind::Audio { audio, .. } = &sandbox.draft_document().layers[1].clips[0].kind else {
        return Err("expected audio clip".into());
    };
    assert!(matches!(audio.gain_db, AnimatedParameter::Keyframes { .. }));
    Ok(())
}
