# 020 動画書き出し安定化・デバッグログ出力＆診断機能設計書

- **ステータス**: Implemented
- **作成日**: 2027-01-02
- **更新日**: 2027-01-02
- **関連ドキュメント**: [`../README.md`](../README.md), [`012-agentic-plugin-architecture.md`](012-agentic-plugin-architecture.md), [`014-ai-chat-reliability-status-and-copy.md`](014-ai-chat-reliability-status-and-copy.md), [`../../docs/troubleshooting.md`](../../docs/troubleshooting.md)

## 1. 概要・目的

本設計書は、以下の 2 つの課題を一体で解決するための設計・実装記録である。

1. **動画書き出しの予期しない終了（Part A）**
   - `WgpuCompositor::try_new()` が `wgpu::Limits::downlevel_defaults()` により `max_texture_dimension_2d` を `2048` に固定していたため、書き出し時に原寸の高解像度静止画を読み込んだ際に `wgpu` 検証エラーでバックグラウンドスレッドが panic し、「書き出しスレッドが予期せず終了しました」だけが表示されて停止していた。
2. **デバッグログ出力・診断導線の欠如（Part B）**
   - Windows の GUI 起動時は標準エラー出力が見えず、書き出し失敗・GPU エラー・プラグイン `stderr`・AI API エラー・panic の原因を追跡する永続ログや UI 導線が存在しなかった。

## 2. スコープ

### 対象（In Scope）
- **Part A（動画書き出し安定化）**:
  - `WgpuCompositor` のテクスチャ上限引き上げと未捕捉 GPU エラーハンドリング
  - `GpuTexturePool` のアップロード前サイズ自動縮小ガード
  - `ExportMediaSources` の書き出し用静止画長辺上限設定およびキャッシュ追い出し後の再ロード
  - `ExportCompositor` の GPU→CPU フォールバック
  - `spawn_export_job` の `catch_unwind` による panic 詳細・発生ステージ伝播
- **Part B（デバッグログ出力・診断機能）**:
  - 本体**機能モジュール** `src/core/logging.rs` の新設（初期化・レベル制御・機密マスキング・ローテーション・リングバッファ・グローバル panic フック）
  - 起動時（`src/main.rs`）・GPU・書き出し・プラグイン `stderr`・AI エラー経路へのログ記録組み込み
  - UI 導線（書き出しエラー欄の「診断ログをコピー」「ログフォルダを開く」、メニュー「設定 → デバッグログフォルダを開く...」）
  - 利用者向けトラブルシューティング追記（[`../../docs/troubleshooting.md`](../../docs/troubleshooting.md)）

### 対象外（Out of Scope）
- 外部テレメトリ・クラッシュレポートの自動送信
- 外部ログ基盤（OpenTelemetry / Sentry 等）との連携
- 書き出し 1 フレームごとの高頻度トレース常時出力

## 3. 要件・制約

- **機能要件**:
  - 高解像度静止画を含む長尺書き出しでも `max_texture_dimension_2d` 超過で panic しないこと。
  - GPU 合成エラー時は CPU 合成へフォールバックして書き出し完遂を優先すること。
  - `settings/` とは分離した `logs/sea-movie-creator.log` へ 5 MiB × 5 世代（現行 + `.1.log`〜`.4.log`）でローテーション出力すること。
  - API キー・認証ヘッダ・URL クエリキー・既知キープレフィックスを必ず `***REDACTED***` へマスクすること。
  - メイン／バックグラウンドスレッドの panic を `std::panic::set_hook` で記録し、既存フックへチェーンすること。
  - 直近 200 行をメモリ内リングバッファに保持し、UI からワンクリックでコピー・フォルダオープンできること。
- **非機能要件**:
  - 外部クレート追加ゼロ（標準ライブラリのみ）、`unsafe_code = "deny"` 維持。
  - ログ書き込み失敗・ディスク満杯・権限不足でもアプリ本体を落とさないこと。
  - UTF-8 文字境界を壊さず 1 行上限（8 KiB）で切り詰めること。
- **用語区分**:
  - `src/core/logging.rs` は本体が依存する**機能モジュール**であり、別プロセスで動作する**プラグイン**（`sea-export-*` 等）が `stderr` へ出した診断行を本体ホスト側がマスク・集約記録する。

## 4. アーキテクチャ / 設計詳細

### Part A: 動画書き出し安定化
- `src/media/compositor/mod.rs`:
  - `required_limits: wgpu::Limits::downlevel_defaults().using_resolution(adapter.limits())` に変更し、アダプタ実上限までテクスチャ寸法を引き上げる。
  - `device.on_uncaptured_error` で GPU エラーを `last_gpu_error` に捕捉して `CompositorError` として返す。
  - `render_scene_to_bgra8` 冒頭でレンダーターゲット寸法が `max_texture_dimension_2d` を超える場合も安全にエラー返却する。
- `src/media/compositor/texture_pool.rs`:
  - `clamp_buffer_for_gpu_texture` により、上限超過フレームを `downscale_bgra8_if_needed`（失敗時は最近傍縮小）で縮小して GPU へアップロードする。レイアウト座標は元アセット論理解像度で計算されるため構図は維持される。
- `src/export/runner.rs`:
  - 書き出し開始時に未指定であれば `max_image_edge = (max(w, h) * 2).clamp(2048, 4096)` を設定する。
  - `ensure_frames_for_playhead` で LRU 追い出し後の `ClipKind::Image` を再ロードする。
  - `ExportCompositor::render_scene` で GPU 失敗時に `WARN` ログを残して `Self::Cpu` へ切り替える。
  - `spawn_export_job` で `catch_unwind` を用い、最終進捗メッセージと panic ペイロードを結合して UI・ログ双方へ通知する。

### Part B: デバッグログ出力・診断機能
```mermaid
flowchart LR
    A["起動 / GPU / 書き出し / AI / panic hook"] --> B["src/core/logging.rs"]
    P["外部プラグイン stderr"] --> B
    B --> C["機密マスキング & UTF-8 境界切り詰め"]
    C --> D["メモリ内リングバッファ (直近200行)"]
    C --> E["logs/sea-movie-creator.log (5MiB x 5世代)"]
    D --> F["UI: 診断ログをコピー"]
    E --> G["UI: ログフォルダを開く"]
```

## 5. インターフェース / API 仕様

### `src/core/logging.rs`
- `ENV_LOG_DIR = "SEA_LOG_DIR"`（既定優先順位: `SEA_LOG_DIR` → `<exe_dir>/logs` → `<cwd>/logs`）
- `ENV_LOG_LEVEL = "SEA_LOG"`（`error` / `warn` / `info` / `debug` / `trace`、既定 `INFO`）
- `LOG_FILE_NAME = "sea-movie-creator.log"`
- 主な公開 API: `LogLevel`, `DiagnosticLogger`, `init_logging`, `log_event`, `log_error`, `log_warn`, `log_info`, `log_debug`, `recent_logs_text`, `active_log_dir`, `active_log_file_path`, `open_directory_in_os`, `open_log_dir_in_os`, `redact_sensitive_text`

### UI・ローカライズ
- `src/ui/export_dialog.rs`: エラー表示欄に `Clipboard`（診断ログ＋直近ログコピー）と「ログフォルダを開く」ボタンを追加。
- `src/ui/menu_bar.rs` / `src/ui/window.rs`: `OpenLogFolderAction` を「設定」メニューへ追加。
- `src/ui/ai_settings_modal/mod.rs`: 重複していた OS フォルダ起動処理を `crate::core::logging::open_directory_in_os` へ委譲して共通化。
- `lang/ja.json` / `lang/en.json`: `menu.settings.open_log_folder`, `export.open_log_folder`, `export.copy_diagnostic_log` を追加。

## 6. エラーハンドリング・エッジケース

- **ログ I/O 失敗**: ファイル作成・追記失敗時は `file_disabled = true` にして以後ファイル出力のみ無効化し、`eprintln!` を 1 回だけ出してアプリ継続する。
- **Windows ファイルロック**: ローテーションのリネーム失敗時はエラーを無視して継続する。
- **panic 時デッドロック回避**: `record_panic` では `try_lock()` を使用し、ログロック保持中の二重 panic でもハングしないようにする。
- **未初期化状態（単体テスト等）**: `LOGGER.get()` が `None` の場合は `log_event` を no-op にし、テスト実行時にディスクへ副作用を残さない。

## 7. テスト計画・受け入れ基準

- `src/media/compositor/texture_pool.rs`: `clamp_buffer_for_gpu_texture_scales_oversized_and_skips_within_limit`
- `src/export/runner.rs`: `extract_panic_message_handles_str_string_and_unknown_payloads`, `export_media_sources_reloads_missing_still_image_at_playhead`
- `src/core/logging.rs`: `resolve_log_dir_respects_env_exe_and_cwd_priority`, `redact_sensitive_text_masks_headers_queries_and_key_prefixes`, `sanitize_and_truncate_line_preserves_utf8_boundaries`, `format_utc_timestamp_formats_epoch_and_known_date`, `diagnostic_logger_rotates_files_filters_level_and_caps_ring_buffer`
- `scripts/pre-pr.ps1`（`fmt` / `clippy -D warnings` / `doc -D warnings` / `build` / `test`、ローカライズ整合テスト含む）全通過。

## 8. 決定事項（ADR）

- **軽量自前ロガーを採用**: 依存クレート追加なしで機密マスクを 1 箇所で確実に強制でき、Windows でのビルド時間・ライセンス監査負荷も最小化できるため、`tracing` 導入ではなく `src/core/logging.rs` を選択した。
- **既定ログレベル `INFO`**: 通常運用のディスク消費を抑えつつ、起動情報・書き出しマイルストーン・GPU フォールバック・プラグイン `stderr`・AI/panic エラーを過不足なく捕捉できる。詳細追跡時は `SEA_LOG=debug` を指定する。
- **ポータブル `<exe_dir>/logs` 優先**: 既存の `settings/` 解決規則（`src/core/mod.rs`）と一貫させつつ、`settings/`（機密情報）と分離して配布物混入も防ぐ。
- **ローテーション上限 `5 MiB × 5 世代`**: 最大約 25 MiB でディスクを圧迫せずに複数回の書き出し・再現ログを保持できる。
