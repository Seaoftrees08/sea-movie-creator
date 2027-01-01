//! 019 Q9 結合テスト: 補足映像配置・元尺外/重複/固定区間侵入拒否・Q6〜Q9 全 7 ツールスキーマ検証。

use sea_movie_creator::ai::creative_brief::{
    ConstraintEvidence, ConstraintPriority, CreativeBrief, FixedSegmentConstraint, SegmentPosition,
};
use sea_movie_creator::ai::toolbox::HostToolRegistry;
use sea_movie_creator::ai::video_scenes::{
    VideoSegmentValidationError, check_duplicate_video_segment, plan_supplemental_video_insertion,
};
use sea_movie_creator::core::ids::ClipId;
use sea_movie_creator::core::ids::{AssetId, LayerId};
use sea_movie_creator::core::time::{
    FrameCount, FrameIndex, FrameRate, PlaybackRate, RationalDuration,
};
use sea_movie_creator::timeline::dispatcher::CommandDispatcher;
use sea_movie_creator::timeline::document::AudioProperties;
use sea_movie_creator::timeline::document::{
    Asset, AssetKind, AssetPath, AssetStatus, Clip, ClipKind, Layer, ProjectDocument,
};

#[test]
// Q9 固定区間保護・倍速元尺超過・重複検出・BGM 位置保持・Q6〜Q9 全 7 ツールスキーマを1シナリオで網羅検証するため許容
#[allow(clippy::too_many_lines)]
fn q9_supplemental_video_preserves_fixed_scene_and_rejects_duplicates_and_overflow()
-> Result<(), Box<dyn std::error::Error>> {
    let mut doc = ProjectDocument::new("q9_doc");
    doc.fps = FrameRate::new(30, 1)?;
    let vid_id = AssetId::new("a_vid")?;
    let bgm_id = AssetId::new("a_bgm")?;
    doc.assets.push(Asset {
        id: vid_id.clone(),
        name: "broll.mp4".to_owned(),
        path: AssetPath::from_absolute("/tmp/broll.mp4"),
        kind: AssetKind::Video {
            has_audio: true,
            default_fps: None,
            duration_frames: None,
            width: Some(1920),
            height: Some(1080),
            source_duration: RationalDuration::new(10, 1)?,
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

    let broll_layer_id = LayerId::new("l_broll")?;
    doc.layers
        .push(Layer::new(broll_layer_id.clone(), "B-Roll"));
    let mut aud_layer = Layer::new(LayerId::new("l_aud")?, "Audio");
    aud_layer.clips.push(Clip {
        id: ClipId::new("c_bgm")?,
        name: "BGM".to_owned(),
        timeline_start: FrameIndex::new(0),
        duration: FrameCount::new(600)?,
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

    // 固定区間 [300, 600) へ侵入する挿入は拒否
    let intrude = plan_supplemental_video_insertion(
        &doc,
        &vid_id,
        0.0,
        280,
        90,
        PlaybackRate::default(),
        &broll_layer_id,
        Some(&brief),
    );
    assert!(intrude.is_err());

    // 2 倍速で元尺 10 秒を超える要求は拒否
    let too_long = plan_supplemental_video_insertion(
        &doc,
        &vid_id,
        6.0,
        0,
        90,
        PlaybackRate::new(2, 1)?,
        &broll_layer_id,
        Some(&brief),
    );
    assert!(too_long.is_err());

    // 正常挿入は BGM 位置を保持して成功する
    let cmd = plan_supplemental_video_insertion(
        &doc,
        &vid_id,
        1.0,
        60,
        90,
        PlaybackRate::default(),
        &broll_layer_id,
        Some(&brief),
    )?;
    let mut disp = CommandDispatcher::new();
    disp.dispatch(&mut doc, &cmd)?;
    assert_eq!(doc.layers[1].clips[0].timeline_start.get(), 0);
    assert_eq!(doc.layers[1].clips[0].duration.get(), 600);

    // 同一ソース区間 [1.0, 4.0) との重複を検出
    let dup = check_duplicate_video_segment(&doc, &vid_id, 2.5, 5.0);
    assert!(matches!(
        dup,
        Err(VideoSegmentValidationError::DuplicateSegmentOverlap { .. })
    ));

    // Q6〜Q9 新設 7 ツールすべてが properties を持つ JSON Schema を公開
    let registry = HostToolRegistry::with_builtin_tools();
    for tool_name in [
        "analyze_image_composition",
        "find_similar_assets",
        "analyze_audio_beats",
        "align_cuts_to_beats",
        "apply_audio_ducking",
        "analyze_reference_video",
        "detect_video_scenes",
    ] {
        let desc = registry
            .find_descriptor(tool_name)
            .ok_or_else(|| format!("missing tool `{tool_name}`"))?;
        assert!(
            desc.input_schema["properties"].is_object(),
            "{tool_name} input_schema must expose properties"
        );
    }
    Ok(())
}
