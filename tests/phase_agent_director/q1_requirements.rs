//! 019 Q1 結合テスト: 制作要件確定・有理数 fps 検証・ホスト必須検査強制ゲート。

use std::sync::Arc;
use std::time::Duration;

use sea_movie_creator::ai::agent_host::{
    AgentHostEvent, AgentPluginRegistry, AgentSessionRunner, AgentSessionStartConfig,
};
use sea_movie_creator::ai::creative_brief::{
    AssetConstraint, AssetRule, AudioPolicy, ConstraintEvidence, ConstraintPriority, CreativeBrief,
    CreativeDiscretion, EvidenceSource, FixedSegmentConstraint, SegmentPosition,
    verify_document_against_brief,
};
use sea_movie_creator::ai::provider::{
    AgentRuntimeSettings, AiAgentTurnResponse, AiApprovalMode, AiProviderKind, AiThinkingLevel,
    AiToolCall,
};
use sea_movie_creator::ai::providers::mock::MockAiProvider;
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

use super::recv_runner_until;

fn build_wedding_brief() -> CreativeBrief {
    CreativeBrief {
        version: 2,
        purpose: "wedding_profile".to_owned(),
        audience: "guests".to_owned(),
        platform: "hall_screen".to_owned(),
        aspect_ratio: Some("16:9".to_owned()),
        discretion: CreativeDiscretion::Balanced,
        target_duration_seconds: Some(180.0),
        duration_priority: ConstraintPriority::Required,
        audio_policy: AudioPolicy::NoMusic,
        audio_priority: ConstraintPriority::Required,
        fixed_segments: vec![FixedSegmentConstraint {
            id: "ending_group".to_owned(),
            label: "最後の集合写真".to_owned(),
            position: SegmentPosition::End,
            duration_seconds: 10.0,
            asset_name_or_id: Some("group_photo".to_owned()),
            forbid_motion: true,
            forbid_transition_intrusion: true,
            priority: ConstraintPriority::Required,
            evidence: ConstraintEvidence {
                source: EvidenceSource::UserMessage,
                quote: "最後の10秒は集合写真を静止".to_owned(),
            },
        }],
        asset_constraints: vec![AssetConstraint {
            asset_key: "forbidden_photo".to_owned(),
            rule: AssetRule::Forbidden,
            priority: ConstraintPriority::Required,
            evidence: ConstraintEvidence::default(),
        }],
        ..CreativeBrief::default()
    }
}

fn build_doc_for_fps(
    fps_num: u32,
    fps_den: u32,
    main_frames: u64,
    group_frames: u64,
    with_bgm: bool,
    use_forbidden: bool,
) -> Result<ProjectDocument, String> {
    let mut doc = ProjectDocument::new("q1_doc");
    doc.fps = FrameRate::new(fps_num, fps_den).map_err(|e| e.to_string())?;
    let main_id = AssetId::new("a_main").map_err(|e| e.to_string())?;
    let group_id = AssetId::new("a_group").map_err(|e| e.to_string())?;
    doc.assets.push(Asset {
        id: main_id.clone(),
        name: if use_forbidden {
            "forbidden_photo.jpg".to_owned()
        } else {
            "main.jpg".to_owned()
        },
        path: AssetPath::from_absolute("/tmp/main.jpg"),
        kind: AssetKind::Image {
            width: 1920,
            height: 1080,
        },
        status: AssetStatus::Available,
    });
    doc.assets.push(Asset {
        id: group_id.clone(),
        name: "group_photo.jpg".to_owned(),
        path: AssetPath::from_absolute("/tmp/group_photo.jpg"),
        kind: AssetKind::Image {
            width: 1920,
            height: 1080,
        },
        status: AssetStatus::Available,
    });
    let mut main_layer = Layer::new(LayerId::new("l_main").map_err(|e| e.to_string())?, "Main");
    main_layer.clips.push(Clip {
        id: ClipId::new("c_main").map_err(|e| e.to_string())?,
        name: "Main".to_owned(),
        timeline_start: FrameIndex::new(0),
        duration: FrameCount::new(main_frames).map_err(|e| e.to_string())?,
        effect_offset_frames: 0,
        effect_duration_frames: None,
        midpoints: Vec::new(),
        kind: ClipKind::Image {
            asset_id: main_id,
            visual: VisualProperties::default(),
        },
    });
    main_layer.clips.push(Clip {
        id: ClipId::new("c_group").map_err(|e| e.to_string())?,
        name: "Group".to_owned(),
        timeline_start: FrameIndex::new(main_frames),
        duration: FrameCount::new(group_frames).map_err(|e| e.to_string())?,
        effect_offset_frames: 0,
        effect_duration_frames: None,
        midpoints: Vec::new(),
        kind: ClipKind::Image {
            asset_id: group_id,
            visual: VisualProperties::default(),
        },
    });
    doc.layers.push(main_layer);

    if with_bgm {
        let bgm_id = AssetId::new("a_bgm").map_err(|e| e.to_string())?;
        doc.assets.push(Asset {
            id: bgm_id.clone(),
            name: "bgm.wav".to_owned(),
            path: AssetPath::from_absolute("/tmp/bgm.wav"),
            kind: AssetKind::Audio {
                sample_rate_hz: 48_000,
                channels: 2,
                source_duration: RationalDuration::new(10, 1).map_err(|e| e.to_string())?,
            },
            status: AssetStatus::Available,
        });
        let mut aud_layer =
            Layer::new(LayerId::new("l_audio").map_err(|e| e.to_string())?, "Audio");
        aud_layer.clips.push(Clip {
            id: ClipId::new("c_bgm").map_err(|e| e.to_string())?,
            name: "BGM".to_owned(),
            timeline_start: FrameIndex::new(0),
            duration: FrameCount::new(300).map_err(|e| e.to_string())?,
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
    }
    Ok(doc)
}

#[test]
fn q1_3min_plus_ending_still_passes_for_30_and_ntsc_fps() -> Result<(), Box<dyn std::error::Error>>
{
    let brief = build_wedding_brief();
    let doc_30 = build_doc_for_fps(30, 1, 5100, 300, false, false)?;
    assert!(verify_document_against_brief(&doc_30, None, &brief).passed_required);

    let doc_ntsc = build_doc_for_fps(30_000, 1001, 5095, 300, false, false)?;
    assert!(verify_document_against_brief(&doc_ntsc, None, &brief).passed_required);
    Ok(())
}

#[test]
fn q1_host_gate_blocks_violating_proposal_even_when_ai_skips_verify()
-> Result<(), Box<dyn std::error::Error>> {
    let director = AgentPluginRegistry::discover_default()
        .find_by_id("sea.agent.director")
        .cloned()
        .ok_or("sea.agent.director plugin not found")?;

    // すでに禁止素材と BGM が含まれ、総尺も短い違反ドキュメントをそのまま Proposal として返させる
    let violating_doc = build_doc_for_fps(30, 1, 600, 300, true, true)?;
    let brief = build_wedding_brief();

    let provider = Arc::new(MockAiProvider::with_agent_turns([
        AiAgentTurnResponse {
            text: None,
            thinking_blocks: Vec::new(),
            tool_calls: vec![AiToolCall {
                id: "call_mut".to_owned(),
                name: "batch_update_clips".to_owned(),
                arguments: json!({
                    "filter": { "clip_ids": ["c_main"] },
                    "patch": { "opacity": 0.9 }
                }),
                thought_signature: None,
            }],
            model: "mock-v1".to_owned(),
            finish_reason: Some("tool_calls".to_owned()),
            usage: None,
        },
        AiAgentTurnResponse {
            text: Some("verify_user_requirements を呼ばずに完了します".to_owned()),
            thinking_blocks: Vec::new(),
            tool_calls: Vec::new(),
            model: "mock-v1".to_owned(),
            finish_reason: Some("stop".to_owned()),
            usage: None,
        },
    ]));

    let runner = AgentSessionRunner::start(AgentSessionStartConfig {
        plugin: director,
        session_id: "sess_q1_gate".to_owned(),
        goal: "少し暗くして".to_owned(),
        resume: false,
        attached_folders: Vec::new(),
        attached_clips: Vec::new(),
        base_document: violating_doc,
        timeline_summary: "violating".to_owned(),
        agent_memory: json!({}),
        provider,
        provider_kind: AiProviderKind::Mock,
        model_name: "mock-v1".to_owned(),
        thinking_level: AiThinkingLevel::Auto,
        approval_mode: AiApprovalMode::Autopilot,
        runtime_settings: AgentRuntimeSettings::default(),
        tool_registry: None,
        extra_extensions: Vec::new(),
        project_dir: None,
        confirmed_brief: Some(brief),
    })?;

    let err_code = recv_runner_until(&runner, Duration::from_secs(15), |ev| match ev {
        AgentHostEvent::AgentError { code, .. } => Some(code.clone()),
        AgentHostEvent::Proposal { .. } => Some("UNEXPECTED_PROPOSAL".to_owned()),
        _ => None,
    })?;
    runner.shutdown();
    assert_eq!(err_code, "user_requirements_violated");
    Ok(())
}

#[test]
fn q1_verify_user_requirements_errors_when_brief_unset() {
    let registry = sea_movie_creator::ai::toolbox::HostToolRegistry::with_builtin_tools();
    let doc = ProjectDocument::new("q1_unset");
    let scope = sea_movie_creator::ai::media_inspector::AllowedFolderScope::from_folders(Vec::<
        std::path::PathBuf,
    >::new(
    ));
    let mut sandbox = sea_movie_creator::ai::toolbox::DraftSandbox::new(doc);
    let settings = AgentRuntimeSettings::default();
    let mut last_at = None;
    let mut progress = |_: &str| {};
    let mut ctx = sea_movie_creator::ai::toolbox::ToolExecutionContext {
        folder_scope: &scope,
        sandbox: &mut sandbox,
        llm_provider: None,
        llm_model_name: None,
        vision_audit_cache: None,
        confirmed_brief: None,
        runtime_settings: &settings,
        last_llm_call_at: &mut last_at,
        cancelled: None,
        on_progress: &mut progress,
        on_usage: None,
        extra_extensions: Vec::new(),
        project_dir: None,
    };
    let res = registry.execute("verify_user_requirements", &json!({}), &mut ctx);
    assert!(res.is_err());
}
