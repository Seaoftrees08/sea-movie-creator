//! 019 Q8 結合テスト: 参考動画特徴 vs 明示条件優先・作品外非漏出・嗜好削除。

use sea_movie_creator::ai::creative_brief::{
    ConstraintEvidence, ConstraintPriority, CreativeBrief, FixedSegmentConstraint, SegmentPosition,
};
use sea_movie_creator::ai::reference_style::{
    PreferenceScope, PreferenceStore, StylePreferenceEntry, analyze_reference_frames,
    resolve_effective_style_preferences,
};
use sea_movie_creator::core::color::RgbaColor;
use sea_movie_creator::media::decoder::VideoFrameBuffer;

use super::TempDirGuard;

#[test]
fn q8_brief_overrides_reference_and_unsaved_prefs_do_not_leak()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDirGuard::new("q8_prefs")?;
    let store_path = dir.0.join("prefs.json");

    let a = VideoFrameBuffer::solid_bgra8(64, 36, RgbaColor::new(255, 80, 40, 255));
    let b = VideoFrameBuffer::solid_bgra8(64, 36, RgbaColor::new(20, 60, 200, 255));
    let ref_summary = analyze_reference_frames(
        "ref_fast",
        &[(0.0, &a), (1.0, &b), (2.0, &a), (3.0, &b)],
        0.18,
    );
    assert_eq!(ref_summary.pacing_label, "fast");

    let mut store = PreferenceStore::new();
    // 作品外保存しないエントリ
    store.save_entry(StylePreferenceEntry {
        id: "ephemeral_proj".to_owned(),
        scope: PreferenceScope::Project {
            project_id: "p1".to_owned(),
        },
        preferred_style_id: Some("travel_magazine".to_owned()),
        preferred_seconds_per_slide: None,
        preferred_color_mood: None,
        preferred_pacing: None,
        save_outside_project: false,
        origin_project_id: Some("p1".to_owned()),
    });
    // 明示保存許可したジャンルエントリ
    store.save_entry(StylePreferenceEntry {
        id: "saved_genre".to_owned(),
        scope: PreferenceScope::Genre {
            genre: "wedding_profile".to_owned(),
        },
        preferred_style_id: Some("wedding_bright_margin".to_owned()),
        preferred_seconds_per_slide: Some(4.5),
        preferred_color_mood: None,
        preferred_pacing: None,
        save_outside_project: true,
        origin_project_id: None,
    });
    store.save_to_file(&store_path)?;

    // 再読込すると save_outside_project: false の項目は次の作品へ漏れない
    let mut reloaded = PreferenceStore::load_from_file(&store_path)?;
    assert_eq!(reloaded.entries().len(), 1);
    assert_eq!(reloaded.entries()[0].id, "saved_genre");

    let brief = CreativeBrief {
        min_seconds_per_photo: Some(5.0),
        fixed_segments: vec![FixedSegmentConstraint {
            id: "s_end".to_owned(),
            label: "末尾静止".to_owned(),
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

    let eff = resolve_effective_style_preferences(
        Some(&brief),
        Some(&ref_summary),
        &reloaded,
        "p2",
        "wedding_profile",
        None,
    );
    assert_eq!(eff.style_id.as_deref(), Some("wedding_bright_margin"));
    assert_eq!(eff.seconds_per_slide, Some(5.0));
    assert_eq!(eff.pacing.as_deref(), Some("moderate"));
    assert_ne!(eff.overridden_by_brief.len(), 0);

    // 削除すれば無効化される
    assert!(reloaded.delete_entry("saved_genre"));
    let eff_after =
        resolve_effective_style_preferences(None, None, &reloaded, "p2", "wedding_profile", None);
    assert!(eff_after.style_id.is_none());
    Ok(())
}
