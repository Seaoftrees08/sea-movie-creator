//! 018 結合テスト: 既読フォルダ再走査スキップ・一括字幕編集＆単一 Undo・`max_steps_per_turn` 連動。

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use sea_movie_creator::ai::agent_host::{
    AgentHostEvent, AgentPluginRegistry, AgentSessionRunner, AgentSessionStartConfig,
};
use sea_movie_creator::ai::provider::{
    AgentRuntimeSettings, AiAgentTurnResponse, AiApprovalMode, AiProviderKind, AiThinkingLevel,
    AiToolCall,
};
use sea_movie_creator::ai::providers::mock::MockAiProvider;
use sea_movie_creator::ai::toolbox::{
    AgentTool, AgentToolDescriptor, HostToolRegistry, ToolExecutionContext, ToolSafetyClass,
};
use sea_movie_creator::core::animation::AnimatedParameter;
use sea_movie_creator::core::ids::{ClipId, LayerId};
use sea_movie_creator::core::time::{FrameCount, FrameIndex};
use sea_movie_creator::media::visual_properties::SubtitleProperties;
use sea_movie_creator::timeline::dispatcher::CommandDispatcher;
use sea_movie_creator::timeline::document::{Clip, ClipKind, Layer, ProjectDocument};
use serde_json::{Value, json};

use super::{TempDirGuard, recv_runner_until, write_test_png};

fn build_multi_subtitle_doc(count: usize) -> Result<ProjectDocument, String> {
    let mut doc = ProjectDocument::new("p018_test");
    let mut layer = Layer::new(
        LayerId::new("l_sub").map_err(|e| e.to_string())?,
        "Subtitles",
    );
    for i in 0..count {
        let mut sub = SubtitleProperties::new(format!("2025年、思い出 #{i}"));
        sub.font_size = AnimatedParameter::Constant { value: 40.0 };
        sub.outline_width = 0.0;
        layer.clips.push(Clip {
            id: ClipId::new(format!("c_sub_{i}")).map_err(|e| e.to_string())?,
            name: if i == 0 {
                "Year #0".to_owned()
            } else {
                format!("Sub #{i}")
            },
            timeline_start: FrameIndex::new(u64::try_from(i * 100).unwrap_or(0)),
            duration: FrameCount::new(90).map_err(|e| e.to_string())?,
            effect_offset_frames: 0,
            effect_duration_frames: None,
            midpoints: Vec::new(),
            kind: ClipKind::Subtitle(sub),
        });
    }
    doc.layers.push(layer);
    Ok(doc)
}

struct CountingInspectTool {
    calls: Arc<AtomicUsize>,
}

impl AgentTool for CountingInspectTool {
    fn descriptor(&self) -> AgentToolDescriptor {
        AgentToolDescriptor {
            name: "inspect_media_folder".to_owned(),
            category: "inspection".to_owned(),
            description: "counting stub".to_owned(),
            safety_class: ToolSafetyClass::ReadOnly,
            supports_progress: false,
            input_schema: json!({ "type": "object" }),
        }
    }

    fn execute(&self, _args: &Value, _ctx: &mut ToolExecutionContext<'_>) -> Result<Value, String> {
        self.calls.fetch_add(1, Ordering::AcqRel);
        Ok(json!({ "images": [], "audios": [], "notes": [] }))
    }
}

#[test]
// E2E 結合テストとして実バイナリ起動・FollowUp・Undo まで一連で検証するため許容
#[allow(clippy::too_many_lines)]
fn p018_director_skips_rescan_for_ingested_folder_and_runs_bulk_subtitle_edit()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDirGuard::new("p018_harness")?;
    write_test_png(&dir.0.join("sample.png"), 320, 180)?;
    let canon = dir.0.canonicalize()?.display().to_string();
    let ingested_key = if cfg!(windows) {
        canon.to_ascii_lowercase()
    } else {
        canon.clone()
    };

    let director = AgentPluginRegistry::discover_default()
        .find_by_id("sea.agent.director")
        .cloned()
        .ok_or("sea.agent.director plugin not found")?;

    let inspect_calls = Arc::new(AtomicUsize::new(0));
    let mut registry = HostToolRegistry::with_builtin_tools();
    registry.register(Box::new(CountingInspectTool {
        calls: Arc::clone(&inspect_calls),
    }));

    let base_doc = build_multi_subtitle_doc(10)?;
    let provider = Arc::new(MockAiProvider::with_agent_turns([
        AiAgentTurnResponse {
            text: None,
            thinking_blocks: Vec::new(),
            tool_calls: vec![AiToolCall {
                id: "call_bulk".to_owned(),
                name: "batch_update_subtitles".to_owned(),
                arguments: json!({
                    "filter": { "exclude_name_prefixes": ["Year "] },
                    "style": { "min_font_size": 54.0, "outline_width": 4.0, "outline_color": "#0066FF" }
                }),
                thought_signature: None,
            }],
            model: "mock-v1".to_owned(),
            finish_reason: Some("tool_calls".to_owned()),
            usage: None,
        },
        AiAgentTurnResponse {
            text: Some("Year を除く 9 件の字幕を一括更新しました。".to_owned()),
            thinking_blocks: Vec::new(),
            tool_calls: Vec::new(),
            model: "mock-v1".to_owned(),
            finish_reason: Some("stop".to_owned()),
            usage: None,
        },
    ]));

    let runner = AgentSessionRunner::start(AgentSessionStartConfig {
        plugin: director,
        session_id: "sess_p018_harness".to_owned(),
        goal: "準備".to_owned(),
        resume: true,
        attached_folders: vec![dir.0.clone()],
        attached_clips: Vec::new(),
        base_document: base_doc.clone(),
        timeline_summary: "subtitles=10".to_owned(),
        agent_memory: json!({ "ingested_folders": [ingested_key] }),
        provider,
        provider_kind: AiProviderKind::Mock,
        model_name: "mock-v1".to_owned(),
        thinking_level: AiThinkingLevel::Auto,
        approval_mode: AiApprovalMode::Autopilot,
        runtime_settings: AgentRuntimeSettings {
            max_steps_per_turn: 15,
            ..AgentRuntimeSettings::default()
        },
        tool_registry: Some(registry),
        extra_extensions: Vec::new(),
        project_dir: None,
        confirmed_brief: None,
    })?;

    // 既読フォルダ付き FollowUp でも再走査がスキップされ、1 発のバルク編集で 9 件更新されること
    runner.send_follow_up(
        "すべての字幕に青縁4pxと文字サイズ54px以上を適用して".to_owned(),
        vec![dir.0.clone()],
        Vec::new(),
        base_doc.clone(),
        "subtitles=10".to_owned(),
    )?;

    let command = recv_runner_until(&runner, Duration::from_secs(15), |ev| {
        if let AgentHostEvent::Proposal { command, .. } = ev {
            Some((**command).clone())
        } else {
            None
        }
    })?;
    runner.shutdown();

    assert_eq!(inspect_calls.load(Ordering::Acquire), 0);
    let mut live = base_doc.clone();
    let mut disp = CommandDispatcher::new();
    disp.dispatch(&mut live, &command)?;

    // c_sub_0 (Year #0) は未変更、c_sub_1..9 は 54px / outline 4px
    let ClipKind::Subtitle(year_sub) = &live.layers[0].clips[0].kind else {
        return Err("expected subtitle".into());
    };
    assert_eq!(
        year_sub.font_size,
        AnimatedParameter::Constant { value: 40.0 }
    );
    let ClipKind::Subtitle(body_sub) = &live.layers[0].clips[1].kind else {
        return Err("expected subtitle".into());
    };
    assert_eq!(
        body_sub.font_size,
        AnimatedParameter::Constant { value: 54.0 }
    );
    assert!((body_sub.outline_width - 4.0).abs() < 1e-4);

    // 単一 Undo で全 9 件が元に戻ること
    assert!(disp.undo(&mut live)?.is_some());
    assert_eq!(live, base_doc);
    Ok(())
}

// inspect_images_vision だけ失敗させるダミーツール
struct FailingVisionTool;
impl AgentTool for FailingVisionTool {
    fn descriptor(&self) -> AgentToolDescriptor {
        AgentToolDescriptor {
            name: "inspect_images_vision".to_owned(),
            category: "vision".to_owned(),
            description: "failing stub".to_owned(),
            safety_class: ToolSafetyClass::ReadOnly,
            supports_progress: false,
            input_schema: json!({ "type": "object" }),
        }
    }
    fn execute(&self, _args: &Value, _ctx: &mut ToolExecutionContext<'_>) -> Result<Value, String> {
        Err("429 rate limited".to_owned())
    }
}

struct ReturningOneImageInspectTool {
    calls: Arc<AtomicUsize>,
    image_path: String,
}
impl AgentTool for ReturningOneImageInspectTool {
    fn descriptor(&self) -> AgentToolDescriptor {
        AgentToolDescriptor {
            name: "inspect_media_folder".to_owned(),
            category: "inspection".to_owned(),
            description: "returns one image".to_owned(),
            safety_class: ToolSafetyClass::ReadOnly,
            supports_progress: false,
            input_schema: json!({ "type": "object" }),
        }
    }
    fn execute(&self, _args: &Value, _ctx: &mut ToolExecutionContext<'_>) -> Result<Value, String> {
        self.calls.fetch_add(1, Ordering::AcqRel);
        Ok(json!({
            "images": [{
                "path": self.image_path,
                "relative_path": "photo.png",
                "file_name": "photo.png",
                "width": 320,
                "height": 180
            }],
            "audios": [],
            "notes": []
        }))
    }
}

#[test]
fn p018_m1_vision_failure_does_not_mark_folder_as_ingested()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDirGuard::new("p018_m1_retry")?;
    write_test_png(&dir.0.join("photo.png"), 320, 180)?;

    let director = AgentPluginRegistry::discover_default()
        .find_by_id("sea.agent.director")
        .cloned()
        .ok_or("sea.agent.director plugin not found")?;

    let inspect_calls = Arc::new(AtomicUsize::new(0));
    let mut registry = HostToolRegistry::with_builtin_tools();
    registry.register(Box::new(CountingInspectTool {
        calls: Arc::clone(&inspect_calls),
    }));

    registry.register(Box::new(ReturningOneImageInspectTool {
        calls: Arc::clone(&inspect_calls),
        image_path: dir.0.join("photo.png").display().to_string(),
    }));
    registry.register(Box::new(FailingVisionTool));

    let runner = AgentSessionRunner::start(AgentSessionStartConfig {
        plugin: director,
        session_id: "sess_p018_m1".to_owned(),
        goal: "準備".to_owned(),
        resume: true,
        attached_folders: vec![dir.0.clone()],
        attached_clips: Vec::new(),
        base_document: ProjectDocument::new("m1_doc"),
        timeline_summary: "empty".to_owned(),
        agent_memory: json!({}),
        provider: Arc::new(MockAiProvider::with_agent_turns([])),
        provider_kind: AiProviderKind::Mock,
        model_name: "mock-v1".to_owned(),
        thinking_level: AiThinkingLevel::Auto,
        approval_mode: AiApprovalMode::Autopilot,
        runtime_settings: AgentRuntimeSettings::default(),
        tool_registry: Some(registry),
        extra_extensions: Vec::new(),
        project_dir: None,
        confirmed_brief: None,
    })?;

    runner.send_follow_up(
        "フォルダを読み込んで".to_owned(),
        vec![dir.0.clone()],
        Vec::new(),
        ProjectDocument::new("m1_doc"),
        "empty".to_owned(),
    )?;
    recv_runner_until(&runner, Duration::from_secs(15), |ev| {
        matches!(ev, AgentHostEvent::AgentError { .. }).then_some(())
    })?;

    // 再試行 FollowUp で ingested_folders 未記録のため再走査が走ること (2 回目)
    runner.send_follow_up(
        "リトライして".to_owned(),
        vec![dir.0.clone()],
        Vec::new(),
        ProjectDocument::new("m1_doc"),
        "empty".to_owned(),
    )?;
    recv_runner_until(&runner, Duration::from_secs(15), |ev| {
        matches!(ev, AgentHostEvent::AgentError { .. }).then_some(())
    })?;
    runner.shutdown();

    assert_eq!(inspect_calls.load(Ordering::Acquire), 2);
    Ok(())
}
