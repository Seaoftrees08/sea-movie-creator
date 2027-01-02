//! 設計書 021（品質ゲート UX・一括クリップ削除・シェル実行＆フォント導入ツール）結合テスト。

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use sea_movie_creator::ai::agent_host::{
    AgentHostEvent, AgentPluginRegistry, AgentSessionRunner, AgentSessionStartConfig,
};
use sea_movie_creator::ai::media_inspector::AllowedFolderScope;
use sea_movie_creator::ai::provider::{
    AgentRuntimeSettings, AiAgentTurnResponse, AiApprovalMode, AiProviderKind, AiThinkingLevel,
    AiToolCall, ShellExecutionApprovalMode,
};
use sea_movie_creator::ai::providers::mock::MockAiProvider;
use sea_movie_creator::ai::quality_review::{
    QualityCheckOptions, QualityIssueCategory, check_draft_quality,
};
use sea_movie_creator::ai::toolbox::{DraftSandbox, HostToolRegistry, ToolExecutionContext};
use sea_movie_creator::core::ids::{ClipId, LayerId};
use sea_movie_creator::core::time::{FrameCount, FrameIndex};
use sea_movie_creator::media::visual_properties::SubtitleProperties;
use sea_movie_creator::timeline::document::{Clip, ClipKind, Layer, ProjectDocument};
use serde_json::json;

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> Result<Self, Box<dyn std::error::Error>> {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("sea_phase_021_{label}_{}_{id}", std::process::id()));
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn batch_delete_clips_resolves_subtitle_overlap_and_folder_tools_work()
-> Result<(), Box<dyn std::error::Error>> {
    let guard = TempDirGuard::new("batch_delete")?;
    let note_path = guard.0.join("script_note.txt");
    fs::write(&note_path, "冒頭は春の思い出から始める")?;

    let mut doc = ProjectDocument::new("OverlapRepair");
    let mut sub_layer_a = Layer::new(LayerId::new("l_sub_a")?, "Subtitles A");
    let mut sub_layer_b = Layer::new(LayerId::new("l_sub_b")?, "Subtitles B");
    sub_layer_a.clips.push(Clip {
        id: ClipId::new("c_keep_sub")?,
        name: "Sub #1".to_owned(),
        timeline_start: FrameIndex::new(0),
        duration: FrameCount::new(90)?,
        effect_offset_frames: 0,
        effect_duration_frames: None,
        midpoints: Vec::new(),
        kind: ClipKind::Subtitle(SubtitleProperties::new("残す字幕")),
    });
    sub_layer_b.clips.push(Clip {
        id: ClipId::new("c_dup_sub")?,
        name: "OldSub #1".to_owned(),
        timeline_start: FrameIndex::new(0),
        duration: FrameCount::new(90)?,
        effect_offset_frames: 0,
        effect_duration_frames: None,
        midpoints: Vec::new(),
        kind: ClipKind::Subtitle(SubtitleProperties::new("重複する古い字幕")),
    });
    doc.layers.push(sub_layer_a);
    doc.layers.push(sub_layer_b);

    let before = check_draft_quality(&doc, None, None, 0, &QualityCheckOptions::default());
    assert!(!before.passed_required);
    assert!(
        before
            .issues
            .iter()
            .any(|i| i.category == QualityIssueCategory::SubtitleOverlap)
    );

    let registry = HostToolRegistry::with_builtin_tools();
    let scope = AllowedFolderScope::from_folders(vec![guard.0.clone()]);
    let mut sandbox = DraftSandbox::new(doc);
    let settings = AgentRuntimeSettings::default();
    let mut last_call = None;
    let mut progress = |_: &str| {};
    let mut ctx = ToolExecutionContext {
        folder_scope: &scope,
        sandbox: &mut sandbox,
        llm_provider: None,
        llm_model_name: None,
        vision_audit_cache: None,
        confirmed_brief: None,
        runtime_settings: &settings,
        last_llm_call_at: &mut last_call,
        cancelled: None,
        on_progress: &mut progress,
        on_usage: None,
        extra_extensions: Vec::new(),
        project_dir: Some(&guard.0),
    };

    // 1) 重複字幕を batch_delete_clips で削除し、SubtitleOverlap が解消されること
    let del_res = registry.execute(
        "batch_delete_clips",
        &json!({
            "filter": {
                "kinds": ["subtitle"],
                "include_name_prefixes": ["OldSub "]
            }
        }),
        &mut ctx,
    )?;
    assert_eq!(del_res["deleted_count"], 1);
    let after = check_draft_quality(
        ctx.sandbox.draft_document(),
        None,
        None,
        ctx.sandbox.draft_revision(),
        &QualityCheckOptions::default(),
    );
    assert!(after.passed_required);

    // 2) list_folder_files / read_text_file がレジストリ経由で安全に動作すること
    let listed = registry.execute("list_folder_files", &json!({ "glob": "*.txt" }), &mut ctx)?;
    assert_eq!(listed["entries"].as_array().map(Vec::len), Some(1));
    let read = registry.execute(
        "read_text_file",
        &json!({ "path": note_path.display().to_string() }),
        &mut ctx,
    )?;
    assert!(
        read["content"]
            .as_str()
            .is_some_and(|s| s.contains("春の思い出"))
    );

    // 3) install_google_font が空ファミリを拒否し、reload_user_downloaded_fonts が正常応答すること
    assert!(
        registry
            .execute("install_google_font", &json!({ "family": "   " }), &mut ctx)
            .is_err()
    );
    let reload_res = registry.execute("reload_user_downloaded_fonts", &json!({}), &mut ctx)?;
    assert_eq!(reload_res["status"], "reloaded");
    Ok(())
}

#[test]
// agent_host 経由の run_shell_command 承認・Blocked 即拒否・拒否応答を一連で検証するため許容
#[allow(clippy::too_many_lines)]
fn agent_host_run_shell_command_approval_blocked_and_deny_flow()
-> Result<(), Box<dyn std::error::Error>> {
    let guard = TempDirGuard::new("shell_host_gate")?;
    let note_path = guard.0.join("hello.txt");
    fs::write(&note_path, "shell_integration_ok")?;

    let reg = AgentPluginRegistry::discover_default();
    let director = reg
        .find_by_id("sea.agent.director")
        .cloned()
        .ok_or("sea.agent.director plugin manifest missing")?;

    // 240 文字を超えるコマンド（パディング攻撃対策の全文保持を検証）
    let long_padding = " ".repeat(240);
    let long_cmd = if cfg!(target_os = "windows") {
        format!("Get-Content{long_padding} hello.txt")
    } else {
        format!("cat{long_padding} hello.txt")
    };
    let long_cmd_for_mock = long_cmd.clone();
    let long_cmd_expected = long_cmd.clone();

    let llm_calls = Arc::new(AtomicUsize::new(0));
    let llm_calls_ref = Arc::clone(&llm_calls);
    let provider = Arc::new(MockAiProvider::with_agent_handler(move |req| {
        let idx = llm_calls_ref.fetch_add(1, Ordering::SeqCst);
        assert!(req.tools.iter().any(|t| t.name == "run_shell_command"));
        assert!(req.tools.iter().any(|t| t.name == "list_folder_files"));
        assert!(req.tools.iter().any(|t| t.name == "read_text_file"));
        assert!(req.tools.iter().any(|t| t.name == "batch_delete_clips"));
        assert!(req.tools.iter().any(|t| t.name == "install_google_font"));
        assert!(
            req.tools
                .iter()
                .any(|t| t.name == "reload_user_downloaded_fonts")
        );
        match idx {
            0 => Ok(AiAgentTurnResponse {
                text: None,
                thinking_blocks: Vec::new(),
                tool_calls: vec![AiToolCall {
                    id: "sh_1".to_owned(),
                    name: "run_shell_command".to_owned(),
                    arguments: json!({
                        "command": long_cmd_for_mock,
                        "shell": "powershell"
                    }),
                    thought_signature: None,
                }],
                model: "mock-v1".to_owned(),
                finish_reason: Some("tool_calls".to_owned()),
                usage: None,
            }),
            1 => Ok(AiAgentTurnResponse {
                text: None,
                thinking_blocks: Vec::new(),
                tool_calls: vec![AiToolCall {
                    id: "sh_2".to_owned(),
                    name: "run_shell_command".to_owned(),
                    arguments: json!({
                        "command": "Get-Content settings/ai_settings.json",
                        "shell": "powershell"
                    }),
                    thought_signature: None,
                }],
                model: "mock-v1".to_owned(),
                finish_reason: Some("tool_calls".to_owned()),
                usage: None,
            }),
            2 => Ok(AiAgentTurnResponse {
                text: None,
                thinking_blocks: Vec::new(),
                tool_calls: vec![AiToolCall {
                    id: "sh_3".to_owned(),
                    name: "run_shell_command".to_owned(),
                    arguments: json!({
                        "command": "Get-ChildItem",
                        "shell": "powershell"
                    }),
                    thought_signature: None,
                }],
                model: "mock-v1".to_owned(),
                finish_reason: Some("tool_calls".to_owned()),
                usage: None,
            }),
            _ => Ok(AiAgentTurnResponse {
                text: Some("シェル確認フローを完了しました。".to_owned()),
                thinking_blocks: Vec::new(),
                tool_calls: Vec::new(),
                model: "mock-v1".to_owned(),
                finish_reason: Some("stop".to_owned()),
                usage: None,
            }),
        }
    }));

    // Autopilot モードでも ShellExecutionApprovalMode::AlwaysAsk が優先され承認カードが必須になること
    let runner = AgentSessionRunner::start(AgentSessionStartConfig {
        plugin: director,
        session_id: "sess_shell_gate_021".to_owned(),
        goal: "プロジェクトフォルダの内容を確認して".to_owned(),
        resume: false,
        attached_folders: Vec::new(),
        attached_clips: Vec::new(),
        base_document: ProjectDocument::new("ShellGateTest"),
        timeline_summary: "{}".to_owned(),
        agent_memory: json!({}),
        provider,
        provider_kind: AiProviderKind::Mock,
        model_name: "mock-v1".to_owned(),
        thinking_level: AiThinkingLevel::Auto,
        approval_mode: AiApprovalMode::Autopilot,
        runtime_settings: AgentRuntimeSettings {
            max_steps_per_turn: 20,
            shell_approval_mode: ShellExecutionApprovalMode::AlwaysAsk,
            ..AgentRuntimeSettings::default()
        },
        tool_registry: Some(HostToolRegistry::with_builtin_tools()),
        extra_extensions: Vec::new(),
        project_dir: Some(guard.0.clone()),
        confirmed_brief: None,
    })?;

    let wait_start = Instant::now();
    let mut approved_first = false;
    let mut saw_blocked_immediate = false;
    let mut denied_third = false;
    let mut got_proposal = false;

    while wait_start.elapsed() < Duration::from_secs(20) {
        let Ok(evt) = runner.recv_event_timeout(Duration::from_millis(100)) else {
            continue;
        };
        match evt {
            AgentHostEvent::ToolApprovalRequired {
                request_id,
                tool_name,
                shell_preview,
                ..
            } => {
                assert_eq!(tool_name, "run_shell_command");
                let preview = shell_preview.ok_or("expected shell_preview metadata")?;
                if !approved_first {
                    // 240 文字超コマンドが切り捨てられず全文保持されていること
                    assert_eq!(preview.command_full, long_cmd_expected);
                    assert!(preview.command_full.chars().count() > 240);
                    runner.send_tool_approval(request_id, true, None)?;
                    approved_first = true;
                } else if !denied_third {
                    assert_eq!(preview.command_full, "Get-ChildItem");
                    runner.send_tool_approval(
                        request_id,
                        false,
                        Some("テストにより拒否".to_owned()),
                    )?;
                    denied_third = true;
                } else {
                    return Err("unexpected extra ToolApprovalRequired".into());
                }
            }
            AgentHostEvent::ToolActivity {
                tool_name,
                verb,
                ok,
                ..
            } if tool_name == "run_shell_command" && verb == "Blocked" && !ok => {
                saw_blocked_immediate = true;
            }
            AgentHostEvent::Proposal { .. } => {
                got_proposal = true;
                break;
            }
            _ => {}
        }
    }

    assert!(approved_first, "expected approval for 1st shell command");
    assert!(
        saw_blocked_immediate,
        "expected Blocked command to be rejected immediately without approval"
    );
    assert!(
        denied_third,
        "expected approval prompt and denial for 3rd shell command"
    );
    assert!(got_proposal, "expected session to finish with Proposal");
    Ok(())
}
