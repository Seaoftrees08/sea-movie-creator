//! 019 Q4 結合テスト: `get_style_preset`・`apply_scene_layout`・実フォント字幕フィット・固定文非切断。

use std::time::Instant;

use sea_movie_creator::ai::media_inspector::AllowedFolderScope;
use sea_movie_creator::ai::provider::AgentRuntimeSettings;
use sea_movie_creator::ai::toolbox::{DraftSandbox, HostToolRegistry, ToolExecutionContext};
use sea_movie_creator::core::ids::{AssetId, ClipId, LayerId};
use sea_movie_creator::core::time::{FrameCount, FrameIndex};
use sea_movie_creator::media::visual_properties::{SubtitleProperties, VisualProperties};
use sea_movie_creator::timeline::document::{
    Asset, AssetKind, AssetPath, AssetStatus, Clip, ClipKind, Layer, ProjectDocument,
};
use serde_json::json;

#[test]
// Q4 スタイル照会・複数写真グリッド配置・実フォント字幕フィット・固定文非切断を一連で検証するため許容
#[allow(clippy::too_many_lines)]
fn q4_style_preset_and_multi_grid_layout_preserve_locked_subtitle_text()
-> Result<(), Box<dyn std::error::Error>> {
    let mut doc = ProjectDocument::new("q4_doc");
    let a1 = AssetId::new("a1")?;
    let a2 = AssetId::new("a2")?;
    for id in [&a1, &a2] {
        doc.assets.push(Asset {
            id: id.clone(),
            name: format!("{id}.jpg"),
            path: AssetPath::from_absolute(format!("/tmp/{id}.jpg")),
            kind: AssetKind::Image {
                width: 1920,
                height: 1080,
            },
            status: AssetStatus::Available,
        });
    }
    let mut layer = Layer::new(LayerId::new("l_main")?, "Main");
    layer.clips.push(Clip {
        id: ClipId::new("c1")?,
        name: "Img1".to_owned(),
        timeline_start: FrameIndex::new(0),
        duration: FrameCount::new(150)?,
        effect_offset_frames: 0,
        effect_duration_frames: None,
        midpoints: Vec::new(),
        kind: ClipKind::Image {
            asset_id: a1,
            visual: VisualProperties::default(),
        },
    });
    layer.clips.push(Clip {
        id: ClipId::new("c2")?,
        name: "Img2".to_owned(),
        timeline_start: FrameIndex::new(150),
        duration: FrameCount::new(150)?,
        effect_offset_frames: 0,
        effect_duration_frames: None,
        midpoints: Vec::new(),
        kind: ClipKind::Image {
            asset_id: a2,
            visual: VisualProperties::default(),
        },
    });
    let mut sub_layer = Layer::new(LayerId::new("l_sub")?, "Subtitles");
    let locked_text = "絶対に勝手に切り詰めてはいけない長い確定字幕テキストです。".to_owned();
    sub_layer.clips.push(Clip {
        id: ClipId::new("c_sub")?,
        name: "Sub".to_owned(),
        timeline_start: FrameIndex::new(0),
        duration: FrameCount::new(300)?,
        effect_offset_frames: 0,
        effect_duration_frames: None,
        midpoints: Vec::new(),
        kind: ClipKind::Subtitle(SubtitleProperties::new(locked_text.clone())),
    });
    doc.layers.push(layer);
    doc.layers.push(sub_layer);

    let scope = AllowedFolderScope::from_folders(Vec::<std::path::PathBuf>::new());
    let mut sandbox = DraftSandbox::new(doc);
    let registry = HostToolRegistry::with_builtin_tools();
    let settings = AgentRuntimeSettings::default();
    let mut last_llm: Option<Instant> = None;
    let mut on_progress = |_s: &str| {};

    let styles_resp = {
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
        registry.execute("get_style_preset", &json!({}), &mut ctx)?
    };
    let styles = styles_resp["styles"]
        .as_array()
        .ok_or("styles should be array")?;
    assert_eq!(styles.len(), 6);

    let layout_resp = {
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
            "apply_scene_layout",
            &json!({
                "style_id": "travel_magazine",
                "layout": "multi_grid",
                "clip_ids": ["c1", "c2"],
                "subtitle_clip_id": "c_sub",
                "subtitle_locked": true,
                "operation_id": "op_layout_1"
            }),
            &mut ctx,
        )?
    };
    assert_eq!(layout_resp["applied_to_draft"].as_bool(), Some(true));
    assert!(
        layout_resp["subtitle_fit"]["line_count"]
            .as_u64()
            .unwrap_or(0)
            >= 1
    );

    // 固定字幕テキストは変更されていないこと
    let ClipKind::Subtitle(after_sub) = &sandbox.draft_document().layers[1].clips[0].kind else {
        return Err("expected subtitle clip".into());
    };
    assert_eq!(after_sub.text, locked_text);
    Ok(())
}
