# AI 動画制作ロードマップ（Agent Future Features）

- **ステータス**: Draft
- **作成日**: 2026-11-18
- **更新日**: 2026-12-30
- [全体ロードマップ](Plugin%20Loadmap.md) ／ [018 編集ツール](../completed/018-agent-harness-bulk-edit-and-selective-audit.md) ／ [019 制作・品質設計](../019-ai-movie-quality.md)

## 実装状況

基準は main の `b9e29bb`。**Done** は完了設計と実装を照合した範囲。テストは所在を確認したもので、今回の実機評価や再実行を意味しない。Draft は設計段階、Planned は今後の開発枠。

| 設計 | 状態 | 利用できる機能 | 実装・テストの確認先 |
|---|---|---|---|
| [012](../completed/012-agentic-plugin-architecture.md) | **Done** | Director の希望確認・写真解析、MovieBlueprint から尺配分、クロスフェード、縦写真の暗転背景、字幕、BGM、下書き検証・適用 | [構成変換](../../src/ai/blueprint.rs)・[3 分動画と再開テスト](../../tests/phase_agent_director/mod.rs) |
| [013](../completed/013-ai-ui-settings-and-usage.md) | **Done** | AI 設定・モデル選択・利用量表示 | [設定 UI](../../src/ui/ai_settings_modal/mod.rs)・[テスト](../../tests/phase_ai_settings_ui/mod.rs) |
| [014](../completed/014-ai-chat-reliability-status-and-copy.md) | **Done** | 追加指示時の会話継続、状態表示、コピー | [チャット](../../src/ui/ai_chat_panel.rs)・[継続テスト](../../tests/ai_chat_continuity/mod.rs) |
| [015](../completed/015-ai-activity-ui-and-early-ask.md) | **Done** | 処理状況と質問カードの表示 | [ホスト](../../src/ai/agent_host.rs)・[対話テスト](../../src/ui/ai_chat_panel.rs) |
| [016](../completed/016-ai-vision-audit-exif-and-token-compression.md) | **Done** | EXIF 補正、画像入力、元写真と字幕の対応・向きの監査 | [監査とテスト](../../src/ai/vision_audit.rs) |
| [017](../completed/017-editor-ux-timeline-follow-preview-backdrop-json-hl.md) | **Done** | 再生位置追随、プレビュー境界、設定 JSON 表示 | [追随テスト](../../src/ui/app_controller.rs)・[設定表示](../../src/ui/ai_settings_modal/json_view.rs) |
| [018](../completed/018-agent-harness-bulk-edit-and-selective-audit.md) | **Done** | 軽量クエリ、決定論バルク編集、選別＆キャッシュ監査、案 A フォルダ解除・既読保護、ステップ上限連動 | [クエリ](../../src/ai/timeline_query.rs)・[バルク](../../src/ai/bulk_edit.rs)・[結合テスト](../../tests/phase_agent_director/p018_harness.rs) |

016 の画像一覧は素材の監査用。字幕を合成した下書き映像の検査は Q5 で追加する。012 の既存 3 スタイルと 5 モーションは Q4 の互換対象。

## 次の開発順

AI は意図の解釈、物語、文案、演出の選択と批評を担う。Rust 本体が計算・変更・検査をツールとして提供し、必須検査は AI が呼び忘れても適用前に必ず実行する。詳細と受け入れ条件は [019](../019-ai-movie-quality.md) を正本とする。

> 残課題（`In Progress`）: Q3〜Q9 の Rust 機能モジュール・ツール実装と Q5 ホスト必須品質ゲート接続（`agent_host.rs` / `ai_chat_panel.rs`）は完了。`session_store.rs` での `StoryPlan` / `AssetFacts` / `QualityReport` / `PreferenceStore` 永続化拡張、`capabilities.rs` 能力情報公開、`plugins_src/sea-agent-director/src/director.rs` の Q3〜Q9 ツール連携は後続 PR で対応する。

| 順序 | 状態 | 成果 | 前提 |
|---|---|---|---|
| Q0 | **Done** | 既存結果の記録、指示逸脱と仮字幕の回帰ケース | [基準測定](../../src/ai/quality_baseline.rs)・[テスト](../../tests/phase_agent_director/q0_baseline.rs) |
| Q1 | **Done** | 制作要件の確定、固定尺・禁止素材・無音・手動編集の保護・ホスト強制ゲート・セッション永続化（入力専用 UI カード編集は Q3 絵コンテ UI と合わせて拡張） | [制作要件](../../src/ai/creative_brief.rs)・[テスト](../../tests/phase_agent_director/q1_requirements.rs) |
| Q2 | **Done** | 出典・例外付き制作知識、用途別のオフライン検索・競合除外 | [制作知識](../../src/ai/editing_knowledge.rs)・[テスト](../../tests/phase_agent_director/q2_knowledge.rs) |
| Q3 | **Done** | 章構成、絵コンテ、シーン単位の再生成（対話型絵コンテ UI カード編集は後続拡張） | [絵コンテ](../../src/ai/story_plan.rs)・[テスト](../../tests/phase_agent_director/q3_storyboard.rs) |
| Q4 | **Done** | スタイルパック（既存 3＋新規 3）、複数写真レイアウト、字幕の実フォント計測フィット配置 | [スタイルパック](../../src/ai/style_pack.rs)・[テスト](../../tests/phase_agent_director/q4_design.rs) |
| Q5 | **Done** | CPU 合成フォールバック、合成後定量検査、コンタクトシート描画、最大 2 周限定範囲自己修正ループ | [品質レビュー](../../src/ai/quality_review.rs)・[テスト](../../tests/phase_agent_director/q5_review.rs) |
| Q6 | **Done** | 重複候補（必須素材保護）、主被写体・余白・画質に基づく構図調整・見切れ検査 | [素材解析](../../src/ai/asset_analysis.rs)・[テスト](../../tests/phase_agent_director/q6_assets.rs) |
| Q7 | **Done** | ビート・BPM 解析、固定区間保護の許容幅内カット吸着、会話区間 BGM 自動ダッキング | [音声同期](../../src/ai/audio_sync.rs)・[テスト](../../tests/phase_agent_director/q7_audio_sync.rs) |
| Q8 | **Done** | 参考動画の集計特徴抽出、スコープ付き嗜好管理（明示条件優先・作品外非漏出・削除） | [参考・嗜好](../../src/ai/reference_style.rs)・[テスト](../../tests/phase_agent_director/q8_reference_style.rs) |
| Q9 | **Done** | 動画シーン境界検出、再生速度考慮の元尺検証・重複防止・固定区間保持の補足映像配置 | [動画区間](../../src/ai/video_scenes.rs)・[テスト](../../tests/phase_agent_director/q9_video_scenes.rs) |

最初の到達点は Q5。写真・字幕・BGM の同じ課題で、指示違反数と人手の修正時間を従来版と比較する。下記の候補は既存の着想を保持したもの。Q4 に全シェーダの実装を要求しない。演出は 012 の能力公開・ツール登録・編集スキーマ・AI 向け説明を揃えて段階的に公開する。

## 1. Q4 関連の映像演出・WGSL シェーダ拡張候補（`EditCommand` / `VisualProperties` 拡張）

1. **高品質ガウスぼかし（Gaussian Blur）エフェクト**
   - 用途：スマホ縦長写真（9:16）を 16:9 キャンバスへ配置する際、MVP では「背面へ暗転・拡大コピー」で額縁表現を行うが、専用ぼかしパラメータを追加することで結婚式・Vlog で定番の「ふんわりぼかし背景」を美しく再現できる。
2. **装飾フレーム・ビネット・フィルムグレイン・ライトリークオーバーレイ**
   - 用途：レトロ感・フィルム風・ウェディング向けの柔らかい周辺減光や温かみのある質感調整を `EditCommand` パラメータまたはプロシージャルオーバーレイクリップとして選択可能にする。
3. **高度なトランジション（ワイプ・スライド・ホワイトアウト・ズームトランジション）**
   - 用途：MVP のクロスフェードに加えて、章の切り替わり（例：「新郎生い立ち」→「お二人の出会い」）でメリハリをつけるトランジションプリセットを提供する。
4. **3D/立体テキスト演出・縦書き字幕・背景帯（座布団）付きテロップ**
   - 用途：結婚式プロフィールムービーのタイトルや年代見出しをよりリッチに見せるための字幕背景ボックスや縦書きオプション。

---

## 2. Q7 関連の音楽・テンポ解析・音声連動機能候補

1. **BGM ビート・サビ（盛り上がり区間）検出ツール（`analyze_audio_beats`）**
   - 用途：音声波形エネルギーやテンポ（BPM）を純粋 Rust で解析し、曲の盛り上がりに合わせて章の切り替えや写真トランジションのタイミングを自動スナップさせる。
2. **Phase P1（音声作成 TTS）との連携ツール化**
   - 用途：ナレーション付きプロフィールムービーや解説動画を作る際、エージェントが台本生成→`HostToolRegistry` 経由で `yukkuri_batch_tts` を呼び出し、ナレーション音声の尺に合わせて写真表示時間を自動調整する。
3. **BGM 自動ダッキング（音声がある区間だけ BGM を自動で下げる）**
   - 用途：動画クリップやナレーション音声が重なる区間で、BGM の `gain_db` キーフレームを自動調整するツール。

---

## 3. Q3〜Q6 関連のエージェント拡張・UX 向上候補

1. **プレビュー視覚検査ツール（`render_draft_contact_sheet`）**
   - 用途：生成したタイムラインの代表フレームを `WgpuCompositor` / ソフト合成器でレンダリングし、Vision モデルに「文字が顔に被っていないか」「余白が不自然でないか」を自己レビューさせる視覚フィードバックループ。
2. **顔位置・主要被写体検出に基づく自動トリミング/ズーム中心（`anchor_x`, `anchor_y`）調整**
   - 用途：Ken Burns ズーム時に人物の顔が画面外へ切れないよう、注目座標に合わせて移動・拡大の中心を自動補正する。
3. **ジャンル別エージェントプラグイン・テンプレートの拡充**
   - 例：旅行 Vlog 構成エージェント、商品紹介ショート動画（9:16 縦型）エージェント、ゲームハイライトまとめエージェント等。
4. **チャプター分割・一括スタイル変更のプリセットカタログ**
   - 例：「クラシック（明朝・セピア寄り）」「ナチュラル（柔らかフェード・白文字）」「ポップ（明るめ・軽快テンポ）」など、対話ステップで提示しやすいスタイルプリセットの拡充。
