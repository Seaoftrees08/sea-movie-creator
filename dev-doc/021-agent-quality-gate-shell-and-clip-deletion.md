# 021 AI 品質ゲート UX・一括クリップ削除・シェル実行＆フォント導入ツール設計書

- **ステータス**: Draft
- **作成日**: 2027-01-02
- **更新日**: 2027-01-02
- **関連ドキュメント**: [`README.md`](README.md), [`019-ai-movie-quality.md`](019-ai-movie-quality.md), [`completed/018-agent-harness-bulk-edit-and-selective-audit.md`](completed/018-agent-harness-bulk-edit-and-selective-audit.md), [`completed/020-export-stability-and-debug-logging.md`](completed/020-export-stability-and-debug-logging.md)

## 1. 概要・目的

実運用（`v0.1.2`）で `Agent:Director` および単発モード双方で以下の 3 つの課題が顕在化した。

1. **字幕品質ゲートの過剰ブロックと UX 悪化（Part A）**
   - 構成コンパイラ（`src/ai/blueprint.rs`）が字幕を `y = canvas_h * 0.36`・`max_width_px: None`（既定全幅折り返し）で生成する一方、品質検査（`src/ai/quality_review.rs`）が上下左右 6% 安全マージンで一括 `Required` ブロックするため、フォントを `+10px` しただけで 49 件が一斉に適用保留になった。
   - しかも品質ゲート違反時に 318k tok 消費した提案が破棄され、同一エラー文が「チャット履歴・赤いエラーカード・下部ステータスバー」の 3 箇所に重複表示されていた。
2. **不要・競合クリップ削除とフォント導入の自律手段不足（Part B）**
   - `subtitle_overlap` 解消等で既存オブジェクトを削除しながら再編集する際、一括削除ホストツールがなく、また `sea-agent-director` のシステムプロンプトにも `check_draft_quality` 事前実行や削除修復の誘導が不足していた。
   - Web フォント（Google Fonts）導入用の内部関数 `install_google_font_for_subtitles` は既に存在するが、AI から呼び出せるツールとして公開されていなかった。
3. **ローカルファイル参照・外部操作のためのシェル実行手段不足（Part C）**
   - 添付フォルダ内のメモ参照・テキスト解析・Web からのフォント取得や確認等を柔軟に行うため、`AllowedFolderScope` 限定の安全な読み取りツールに加え、危険度分類と 3 段階承認モード（自動 / 安全時に聞く / 毎回聞く）を備えた PowerShell / コマンドプロンプト実行ツールが必要である。

## 2. スコープ

### 対象（In Scope）
- **Part A（字幕安全領域・品質ゲート UX 改善）**:
  - `src/ai/blueprint.rs`（`build_title_subtitle_props` / `build_slide_subtitle_props`）の初期字幕 `max_width_px` 明示設定・スライド Y 位置調整（`effective_subtitle_wrap_width` の `None` 既定幅は後方互換のため変更しない）
  - `src/ai/quality_review.rs` の `SubtitleOverflow` 2 段階判定（中心原点画面矩形逸脱=`Required`、安全マージン 6% 内軽微超過=`Advisory`）
  - `src/ui/ai_chat_panel.rs` の検証エラー種別分離（構造エラー / `CreativeBrief` 違反 / 品質ゲート違反）、品質ゲート違反時 `pending_proposal` 保持（「警告を確認して強制適用」＋「再修正指示」導線）、および 3 重エラー表示の解消
- **Part B（一括削除・フォント導入・Agent 自律修復）**:
  - ホストツール `batch_delete_clips`（既存 `bulk_edit.rs` 統一 `filter` 構造・空フィルタ拒否・保護クリップ尊重・`dry_run` 対応）
  - ホストツール `install_google_font`（既存 `install_google_font_for_subtitles` をラップし `saved_paths` 配列を返却）および手動導入フォント向けの `GLOBAL_SUBTITLE_RENDERER` 再読込ヘルパ
  - `plugins_src/sea-agent-director`（プラグイン）のシステムプロンプト強化（`check_draft_quality` 事前実行と競合削除／再配置修復）
- **Part C（許可フォルダ限定読み取りツール＆3 段階承認モード付きシェル実行ツール）**:
  - `AllowedFolderScope` 限定の専用読み取りホストツール `list_folder_files` / `read_text_file`（UTF-8・サイズ上限付き、シェル不要で安全・高速にフォルダ内テキストを参照）
  - ホストツール `run_shell_command`（PowerShell / cmd、Fail-Closed 静的危険度分類 `classify_shell_command`、3 段階承認モード `ShellExecutionApprovalMode`）
  - `src/ai/agent_host.rs` のツール固有動的承認ゲート統合（`AiApprovalMode::Autopilot` より `ShellExecutionApprovalMode` を優先）および `src/ui/ai_agent_widgets.rs` の承認カード全文表示・危険度バッジ拡張
  - `AgentRuntimeSettings` 拡張・AI 設定モーダル UI 設定・`lang/ja.json` / `lang/en.json` 更新

### 対象外（Out of Scope）
- 管理者権限昇格（UAC / `sudo`）を伴う操作
- 常駐バックグラウンドデーモン・サービス起動
- OS レジストリ変更やシステム領域の破壊的操作

## 3. 要件・制約

### 機能要件
- **FR-A1**: 構成コンパイラ生成の初期字幕（タイトル・スライド双方）が安全領域内に余裕を持って収まり、通常の `+10px` 拡大指示で全件ブロックされないこと。
- **FR-A2**: 検証エラーを構造エラー・`CreativeBrief` 必須要件違反・品質ゲート違反へ明確に分離し、必須品質ゲート違反時は Manual / Autopilot 双方で提案を破棄せず `pending_proposal` として保持し、ユーザーが「警告を確認して強制適用（1-click Undo 可）」・「修正を指示」・「破棄」を選択できること（構造エラーおよび `CreativeBrief` 違反は強制適用不可とする）。
- **FR-A3**: 同一エラー本文の 3 重重複表示を解消し、下部ステータスバーは 1 行の要約に統一すること。
- **FR-B1**: `batch_delete_clips` が既存 `batch_update_*` と同一の `filter` 構造で不要・重複クリップを `DraftSandbox` 上から安全に一括削除でき、空フィルタはエラー拒否し、`ManualEditProtection` の保護クリップやロック済みレイヤーを誤削除しないこと。
- **FR-B2**: `install_google_font` により Google Fonts ファミリを取得・登録し、即座に字幕レンダラ・品質計測で利用できること。また、任意配布サイトから `run_shell_command` の明示承認経由で `user_downloaded_fonts_dir()` へ配置した `.ttf` / `.otf` も再読込ヘルパ（または再起動案内）で反映できること。
- **FR-B3**: `sea-agent-director` がフォローアップ編集完了前に `check_draft_quality` を呼び出し、必須違反があれば削除・移動・縮小等で自律修復してから提案を返すこと。
- **FR-C1**: 添付フォルダ内のメモ・台本テキスト確認には原則として `list_folder_files` / `read_text_file` を優先使用し、シェル起動・承認負荷・コマンドインジェクション攻撃面を最小化すること。
- **FR-C2**: `run_shell_command` は設定画面で以下 3 モードを切り替え可能とし、既定値は **`ask_on_risky`（安全時に聞く）** とする。
  1. **自動モード（`auto_safe`）**: 危険操作以外は自動実行し、高リスク操作は承認カードで確認（`Blocked` は常に拒否）。
  2. **安全時に聞くモード（`ask_on_risky`・既定）**: 厳格なホワイトリストに一致する読み取り専用の安全コマンドのみ自動実行し、書き込み・ネットワーク・変更系は承認カードで確認。
  3. **毎回聞くモード（`always_ask`）**: すべてのコマンド実行前に承認カードでコマンド全文・シェル種別・作業フォルダ・危険度・推定影響を表示して確認。

### 非機能要件・セキュリティ制約
- **環境変数隔離**: 子シェル起動時に `SECRET_ENV_VARS`（`GEMINI_API_KEY`, `OPENAI_API_KEY`, `OPENROUTER_API_KEY`, `ANTHROPIC_API_KEY`, `HF_TOKEN`）に加えて `SEA_SETTINGS_DIR`（`src/core/mod.rs::ENV_SETTINGS_DIR`）も `env_remove` し、API キーおよび設定ディレクトリ位置の漏洩を防止する。
- **シェル起動オプション**: Windows PowerShell / `pwsh` 起動時は **`-NoProfile -NonInteractive`** を必須付与し、ユーザー環境プロファイルの意図しない自動実行および確認プロンプトによるタイムアウト待機ハングを防止する。
- **出力機密マスク（多層防御）**: 監査ログ（`src/core/logging.rs`）だけでなく、LLM のツール結果 JSON へ返却する前の `stdout` / `stderr` にも `redact_sensitive_text` を必ず適用し、意図せず出力へ混入した認証トークン・API キーの外部 LLM 送信を防止する。
- **実行制限**: 既定タイムアウト `30` 秒（上限 `120` 秒）、`stdout` / `stderr` 各 `64 KiB`（UTF-8 境界安全切り詰め）、Windows は `CREATE_NO_WINDOW` でコンソール点滅を防ぐ。
- **文字コード**: Windows PowerShell では `[Console]::OutputEncoding = [System.Text.Encoding]::UTF8;`、cmd では `chcp 65001 >nul &` 等で日本語文字化けを抑制する（必要に応じて CP932 フォールバック）。
- **監査ログ**: 実行したコマンド・承認モード・判定危険度・終了コード・経過時間を `src/core/logging.rs`（`redact_sensitive_text` 経由）へ記録する。
- **安全境界**: `Cargo.toml` の `unsafe_code = "deny"` を維持する。

## 4. アーキテクチャ / 設計詳細

### 用語・責務区分
- **機能モジュール（`src/*` 本体組込）**:
  - `src/ai/blueprint.rs`, `src/ai/quality_review.rs`, `src/ai/bulk_edit.rs`（`batch_delete_clips`）, `src/ai/shell_tool.rs`（新規: 危険度分類・承認連携・子プロセス実行・`list_folder_files` / `read_text_file`）, `src/ai/toolbox.rs`, `src/ai/agent_host.rs`（承認ゲート動的判定・`ToolApprovalRequired` 拡張）, `src/ai/provider.rs`（`AgentRuntimeSettings`）, `src/media/subtitle_renderer.rs`, `src/ui/ai_chat_panel.rs`, `src/ui/ai_agent_widgets.rs`（承認カード全文表示・危険度バッジ）, `src/ui/ai_settings_modal/`
- **プラグイン（別プロセス）**:
  - `plugins_src/sea-agent-director/src/director.rs`: システムプロンプト更新による事前品質検査・競合削除・修復ループ誘導。

### Part A: 品質ゲート判定と保留・強制適用フロー
- **`blueprint.rs` の変更対象**:
  - `build_title_subtitle_props`（L1046）と `build_slide_subtitle_props`（L1070）の**両方**に `canvas_w: u32` 引数を追加し、`max_width_px: Some((f64::from(canvas_w) * 0.86).round() as u32)` を明示設定する。
  - タイトル字幕の Y 座標は中央（`0.0`）を維持し、スライド字幕の Y 座標のみ `canvas_h * 0.34` 前後へ調整して下端余白を確保する。
  - `src/media/subtitle_renderer.rs::effective_subtitle_wrap_width` の `max_width_px: None` 時既定幅は変更しない（`compositor` / `surface_bridge` / `canvas_ops` / `quality_review` の 4 箇所で共有されており、既存プロジェクト・手動作成字幕の後方互換を守るため）。
- **`quality_review.rs` の座標系境界と 2 段階判定**:
  - `quality_review.rs` の座標系は**中心原点 `[-canvas_w/2 .. +canvas_w/2]` × `[-canvas_h/2 .. +canvas_h/2]`** である。
  - `QualityIssueCategory::SubtitleOverflow` および `check_id`（`subtitle_overflow:{clip_id}`）は共通とし、`severity` のみを以下で分離する（`find_new_required_quality_issues` は `QualitySeverity::Required` のみをブロック対象とするため整合する）。
    - **画面外逸脱（中心原点矩形 `[-canvas_w/2 .. +canvas_w/2]` × `[-canvas_h/2 .. +canvas_h/2]` の外へはみ出し）**: `QualitySeverity::Required`（必須ブロック対象）
    - **安全マージン（6%）内での軽微超過（画面内には収まっている）**: `QualitySeverity::Advisory`（警告のみ・適用可）
- **検証エラー種別の分離と保留・強制適用フロー（`src/ui/ai_chat_panel.rs`）**:
  - `validate_ai_plan_before_apply` の戻り値を構造化（`PlanValidationError`）し、3 種別を明確に区別する。
    1. `DispatchFailed(String)`: `CommandDispatcher::dispatch` 失敗（タイムライン構造エラー）。そもそも適用不能のため**強制適用不可**。
    2. `BriefViolation(String)`: `verify_document_against_brief` 失敗（`CreativeBrief` 必須要件違反：禁止素材再追加・手動編集保護クリップ破損等）。誤操作による保護破壊を防ぐため**強制適用不可**とし、要件変更または再修正指示を促す。
    3. `QualityGateViolation { summary, issues }`: `find_new_required_quality_issues` 失敗（必須品質ゲート違反：`SubtitleOverflow` / `SubtitleOverlap` 等）。**`pending_proposal` に警告詳細を保持**し、「警告を確認して強制適用（1-click Undo 可）」／「再修正指示」／「破棄」を提供する。
  - **Manual / Autopilot 両経路の状態遷移**:
    - **Manual 承認失敗時（`approve_pending_ai_proposal`）**: 検証前に `self.ai_chat.pending_proposal.take()` で消費せず参照検証（`&proposal.plan`）する。`QualityGateViolation` の場合は `pending_proposal` を保持したまま `quality_gate_warnings` と `allow_force_apply = true` を設定して警告カードへ切り替える。`DispatchFailed` / `BriefViolation` は `allow_force_apply = false` としてエラー詳細を表示する。
    - **Autopilot 自動適用失敗時（`apply_ai_plan_with_summary_and_activity`）**: `QualityGateViolation` 時は `pending_proposal = None` で破棄せず、提案を `pending_proposal`（`allow_force_apply = true`）へフォールバック保存し、警告カードからユーザーが強制適用または再修正を選べるようにする。

```mermaid
flowchart LR
    A["AI 編集提案生成"] --> B["validate_ai_plan_before_apply"]
    B -->|Ok| C["適用 (Manual承認 / Autopilot自動)"]
    B -->|DispatchFailed / BriefViolation| X["エラー表示 (強制適用不可)"]
    B -->|QualityGateViolation| D["pending_proposal へ警告付き保留保存"]
    D --> E["警告カード表示 (破棄しない)"]
    E --> F["警告を確認して強制適用 (1-click Undo可)"]
    E --> G["修正を続けて指示"]
    E --> H["提案を破棄"]
```

### Part B: 一括削除・Google Fonts 導入・Director 誘導
- **`batch_delete_clips`**: 既存 `batch_update_subtitles` / `batch_update_clips`（`src/ai/bulk_edit.rs`）と完全に同一の `filter` ネスト構造と共通パーサ（`parse_time_range_filter` / `parse_string_list`）を採用し、`dry_run: bool` を備える。`DraftSandbox` から削除予定クリップ数・保護によりスキップされた件数を返し、すべてのフィルタ条件が空の場合は全削除事故防止のためエラーで拒否する。
- **`install_google_font`**: 既存の `src/media/subtitle_renderer.rs::install_google_font_for_subtitles(family)` を呼び出し、`DownloadedGoogleFont`（`src/media/google_fonts.rs`）に合わせて登録完了後の `family`・`saved_paths`（配列）・`status` を返す。
- **任意サイト導入フォントの再読込**: 任意配布サイトからのフォント取得は `install_google_font` を最優先としたうえで、`run_shell_command` のユーザー明示承認（`ModerateMutation` 以上）経由のみ許可する。取得済み `.ttf` / `.otf` を `user_downloaded_fonts_dir()` へ配置した直後は実行中 `GLOBAL_SUBTITLE_RENDERER` へ即座に反映されないため、`reload_user_downloaded_fonts()` ヘルパ（必要に応じてホストツール／設定 UI からも呼出可能、あるいは再起動案内）を併せて整備する。
- **`sea-agent-director`**: `build_followup_system_prompt` に以下を明記する。
  - 編集完了前に `check_draft_quality` を呼び出し、`subtitle_overlap` / `subtitle_overflow` が出た場合は `batch_delete_clips`・`batch_update_subtitles`・`apply_scene_layout` で自律修正してから `validate_draft_plan` を通す。
  - 字幕拡大や再構成で不要になった古い重複クリップは明示的に削除する。
  - 添付フォルダ内のメモ・テキスト参照は `run_shell_command` より先に `list_folder_files` / `read_text_file` を、Web フォント導入は `install_google_font` を優先使用する。

### Part C: 許可フォルダ読み取りツール＆シェル実行ツール (`run_shell_command`) と 3 段階承認マトリクス

#### 許可フォルダ限定読み取りツール（`list_folder_files` / `read_text_file`）
- 添付フォルダ内のメモ・台本・README 等の参照という最頻ユースケースを、シェル起動コスト・文字コード揺れ・コマンドインジェクション攻撃面を踏まずに安全かつ高速に処理するため、Part C の中核ツールとして併設する。
- `AllowedFolderScope` でパス境界を検証し、バイナリ除外・UTF-8 変換（CP932 フォールバック対応）・上限サイズ（例: `64 KiB`）付きで返す。`ReadOnly` 分類のため `AlwaysAsk` 運用時でも不要なシェル承認を減らせる。

#### 危険度分類 (`ShellCommandRisk`) — Fail-Closed 原則
- **Fail-Closed 原則**: 「危険語が無ければ `ReadOnlySafe`」ではなく、**厳格な単一コマンドまたは安全パイプのホワイトリスト構文に完全一致した場合のみ `ReadOnlySafe` とする**。
- 以下の構文要素を 1 つでも含む場合は `ReadOnlySafe` を不許可とし、自動的に `ModerateMutation` または `HighRisk` へ倒す。
  - コマンド連結（`;`, `&`, `&&`, `||`）、リダイレクト（`>`, `>>`, `2>`, `*>`）、サブ式・コマンド置換（`$()`, `` ` `` バッククォートエスケープ、`%...%` 展開）、スクリプトブロック実行（`% { ... }` / `ForEach-Object` / `& { ... }`）
  - 実行・ネットワーク系エイリアス（`iex`, `saps`, `sal`, `curl`, `wget`, `irm`, `iwr`, `start`, `cmd`, `powershell`, `pwsh` 等）
  - 解釈不能・未登録コマンドレット／実行ファイル

| 分類 | 代表例 | 判定基準（Fail-Closed 静的解析） |
| --- | --- | --- |
| `ReadOnlySafe` | `Get-ChildItem`, `Get-Content`, `Select-String`, `dir`, `type`, `findstr`, `Test-Path`, `Get-Item` | ホワイトリスト登録済みの読み取り専用コマンド（および `Select-Object` / `Measure-Object` 等への安全パイプ）に完全一致し、連結・リダイレクト・サブ式・難読化・許可外 `working_dir`・保護パスを含まない |
| `ModerateMutation` | 許可フォルダ内のファイル作成/コピー/移動、`Invoke-WebRequest`（フォント ZIP 取得等）、`Expand-Archive`、パッケージ/フォント展開 | ファイル変更・ネットワーク通信・アーカイブ展開・未分類コマンドを伴うが破壊的／高リスク要素を含まない |
| `HighRisk` | `Remove-Item -Recurse`, `del /s`, `rmdir /s`, `Invoke-Expression` (`iex`), `-EncodedCommand`, `AllowedFolderScope` 外の `working_dir` 指定または許可フォルダ外への書き込み、レジストリ操作、システムフォルダ操作 | 削除・難読化・動的評価・許可範囲外アクセス・外部任意バイナリ実行を含む |
| `Blocked` | `format`, `diskpart`, `shutdown`, `Restart-Computer`, `vssadmin`, フォークボム、OS 資格情報・**解決済み実設定ディレクトリ／`ai_settings.json`／`$env:SEA_SETTINGS_DIR`・`%APPDATA%` 経由の設定参照** | いかなる承認モードでも承認カードを出さず無条件即拒否 |

- **実設定パス保護の詳細**: `src/core/mod.rs`（L34-70）の解決順（`SEA_SETTINGS_DIR` → `<exe_dir>/settings` → `<cwd>/settings` および旧レガシーパス）で解決・正規化した実設定ディレクトリパス、静的文字列 `settings/`、`ai_settings.json` ファイル名、および `$env:SEA_SETTINGS_DIR` / `%SEA_SETTINGS_DIR%` / `%APPDATA%` 等の環境変数経由参照をすべて `Blocked` 対象とする。
- **`working_dir` の既定値と境界判定**:
  - 省略時の既定ディレクトリは、`ctx.project_dir` → `AllowedFolderScope` の先頭許可フォルダ → カレントディレクトリ（`std::env::current_dir()`）の順で解決する。
  - 指定された `working_dir` が解決済み設定ディレクトリ配下の場合は `Blocked` で即拒否する。
  - `AllowedFolderScope` 外のディレクトリが明示指定された場合は、コマンド種別に関わらず **`HighRisk` へ強制昇格** してユーザー承認を必須化する。

#### 承認モード × 危険度マトリクス
| モード (`ShellExecutionApprovalMode`) | `ReadOnlySafe` | `ModerateMutation` | `HighRisk` | `Blocked` |
| --- | --- | --- | --- | --- |
| `auto_safe`（自動モード） | 自動実行 | 自動実行 | **ユーザー承認** | 拒否 |
| `ask_on_risky`（安全時に聞く・既定） | 自動実行 | **ユーザー承認** | **ユーザー承認** | 拒否 |
| `always_ask`（毎回聞くモード） | **ユーザー承認** | **ユーザー承認** | **ユーザー承認** | 拒否 |

#### 既存承認ゲート（`agent_host.rs`）と承認カード UI（`ai_agent_widgets.rs`）の統合
1. **`AiApprovalMode`（`Manual` / `Autopilot`）との優先順位**:
   - 現行 `src/ai/agent_host.rs`（`handle_call_tool`）は `desc.safety_class == ToolSafetyClass::ExternalSideEffect && state.approval_mode == AiApprovalMode::Manual` のみで `ToolApprovalRequired` を発行しており、`Autopilot` では `ExternalSideEffect` が無確認実行される。
   - `agent_host.rs` へツール固有の事前承認判定（`evaluate_tool_approval_gate`）を導入し、`run_shell_command` に対しては **`ShellExecutionApprovalMode` の判定を `AiApprovalMode::Autopilot` より優先する**。
     - `Blocked`: 承認カードを出さず即座にエラー返却。
     - 上記マトリクスで「ユーザー承認」となる場合: `AiApprovalMode::Autopilot` であっても必ず `AgentHostEvent::ToolApprovalRequired` を発行してユーザー承認を待つ。
     - 上記マトリクスで「自動実行」となる場合: `Manual` モードでも承認カードを出さずそのまま実行する（`ReadOnlySafe` かつ `AskOnRisky` / `AutoSafe` 等）。
2. **承認カードの 240 文字切り捨て廃止（パディング攻撃対策）**:
   - 現行 `src/ui/ai_agent_widgets.rs::render_tool_approval_card` は `args_preview.chars().take(240)` で引数を切り捨てており、先頭に空白やコメントを詰めて悪意あるコマンドを隠すパディング攻撃を許す恐れがある。
   - `AgentHostEvent::ToolApprovalRequired` および `PendingAgentToolApproval` に構造化メタデータ（`shell_preview: Option<ShellApprovalPreview>`：`command_full`, `shell`, `working_dir`, `risk_level`, `estimated_impact`）を追加し、`render_tool_approval_card` では `shell_preview` 存在時に切り捨てを無効化して、スクロール可能な等幅枠で**コマンド全文**・シェル種別・作業フォルダ・危険度バッジ・推定影響を必ず全量表示する（`untrusted_folder_notes` 由来のプロンプトインジェクション対策）。

## 5. インターフェース / API 仕様

### `AgentRuntimeSettings` 拡張案（`src/ai/provider.rs`・後方互換 `#[serde(default)]`）
```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShellExecutionApprovalMode {
    /// 危険操作以外は自動実行する。
    AutoSafe,
    /// 安全な読み取り専用操作のみ自動実行し、変更・ネットワーク・高リスク操作で確認する。
    #[default]
    AskOnRisky,
    /// すべてのコマンド実行前に毎回確認する。
    AlwaysAsk,
}
```
追加フィールド案:
- `pub shell_approval_mode: ShellExecutionApprovalMode`（既定: `AskOnRisky`）
- `pub shell_timeout_secs: u64`（既定 `30`、範囲 `5..=120`）

### Part A 検証・保留型拡張案（`src/ui/ai_chat_panel.rs`）
```rust
pub enum PlanValidationError {
    /// タイムライン構造エラー（強制適用不可）
    DispatchFailed(String),
    /// CreativeBrief 必須要件違反（強制適用不可）
    BriefViolation(String),
    /// 必須品質ゲート違反（警告確認のうえ強制適用可能）
    QualityGateViolation {
        summary: String,
        issues: Vec<QualityIssue>,
    },
}
```
`PendingAiProposal` 追加フィールド案:
- `pub quality_gate_warnings: Vec<QualityIssue>`（空なら通常提案、非空なら警告付き保留提案）
- `pub quality_gate_summary: Option<String>`
- `pub allow_force_apply: bool`（`QualityGateViolation` のみ `true`）

### Part C 承認カード構造化メタデータ案（`src/ai/agent_host.rs` / `src/ui/ai_chat_panel.rs`）
```rust
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShellApprovalPreview {
    pub command_full: String,
    pub shell: String,
    pub working_dir: String,
    pub risk_level: String,
    pub estimated_impact: String,
}
```
- `AgentHostEvent::ToolApprovalRequired` および `PendingAgentToolApproval` へ `shell_preview: Option<ShellApprovalPreview>` を追加する。

### 新規ホストツール一覧
1. **`batch_delete_clips`**（`DraftMutation`）
   - 入力（既存 `batch_update_subtitles` / `batch_update_clips` と同一の `filter` ネスト規約）:
     ```json
     {
       "filter": {
         "clip_ids": ["..."],
         "layer_ids": ["..."],
         "layer_names": ["..."],
         "include_name_prefixes": ["..."],
         "exclude_name_prefixes": ["..."],
         "time_range_frames": { "start": 0, "end": 300 },
         "kinds": ["image", "video", "subtitle", "audio"]
       },
       "dry_run": false
     }
     ```
   - 出力: `{ deleted_count, deleted_clip_ids, skipped_protected_ids, skipped_locked_ids }`
2. **`install_google_font`**（`ExternalSideEffect`）
   - 入力: `{ family: string }`
   - 出力: `{ family, saved_paths, status }`（`DownloadedGoogleFont.saved_paths: Vec<PathBuf>` に整合）
3. **`list_folder_files`**（`ReadOnly`・`AllowedFolderScope` 限定）
   - 入力: `{ dir?: string, glob?: string, max_entries?: number }`
   - 出力: `{ dir, entries: [{ path, is_dir, size_bytes }], truncated }`
4. **`read_text_file`**（`ReadOnly`・`AllowedFolderScope` 限定）
   - 入力: `{ path: string, max_bytes?: number }`（上限 `64 KiB`）
   - 出力: `{ path, content, truncated, encoding }`
5. **`run_shell_command`**（`ExternalSideEffect`・`agent_host` 動的承認ゲート連携）
   - 入力: `{ command: string, shell?: "powershell" | "cmd", working_dir?: string, timeout_secs?: number }`
   - 出力: `{ exit_code, timed_out, stdout, stderr, truncated, shell, working_dir, risk_level, approval_mode }`（`stdout` / `stderr` は `redact_sensitive_text` 適用済み）

## 6. エラーハンドリング・エッジケース

- **空フィルタによる全削除事故の防止（`batch_delete_clips`）**: `filter` 未指定、または `filter` 内の**肯定的な絞り込み条件**（`clip_ids` / `layer_ids` / `layer_names` / `include_name_prefixes` / `time_range_frames` / `kinds`）が 1 つも指定されていない場合（`exclude_name_prefixes` のみの指定を含む）は、タイムライン全体の誤削除を防ぐためエラーで拒否する。
- **シェル未導入 / 起動失敗**: Windows では `pwsh` → `powershell.exe`（いずれも `-NoProfile -NonInteractive` 必須）、cmd は `cmd.exe`。非 Windows 環境では利用可能なシェル判定を行い明確なエラーメッセージを返す。
- **タイムアウト**: 指定秒数超過時は子プロセスを強制終了（`kill` + `wait`）し、`timed_out: true` とそこまでの出力（`redact_sensitive_text` 済み）を返す。
- **大量出力**: `stdout` / `stderr` を各 `64 KiB` で打ち切り、UTF-8 境界を維持して `truncated: true` を立て、機密マスク後に返却する。
- **許可外 `working_dir` / 設定ディレクトリ参照**: `working_dir` が解決済み設定ディレクトリ配下またはコマンドが設定ディレクトリ／`ai_settings.json`／`$env:SEA_SETTINGS_DIR` を参照する場合は `Blocked` で即拒否する。`AllowedFolderScope` 外の通常ディレクトリは `HighRisk` へ昇格して必ず承認カードを出す。
- **強制適用の安全性**: 強制適用ボタンは `QualityGateViolation` のみに限定し（`DispatchFailed` / `BriefViolation` では出さない）、適用した場合でも通常の `CommandDispatcher` コマンドとして履歴に積むため、既存の 1-click Undo で即座に元へ戻せる。
- **保護クリップ削除**: `ManualEditProtection.protected_clip_ids` やロック済みレイヤー内のクリップは削除せず `skipped_protected_ids` / `skipped_locked_ids` へ報告する。
- **重複エラー表示**: チャット履歴・エラーバナー・ステータスバーの役割を分離し、詳細本文は 1 箇所のみに表示する。

## 7. テスト計画・受け入れ基準

### 単体テスト（各 `.rs` ファイル末尾の `#[cfg(test)] mod tests`）
- `src/ai/blueprint.rs` / `src/ai/quality_review.rs`:
  - `build_title_subtitle_props`（Y=`0.0` 維持）および `build_slide_subtitle_props` 双方の初期字幕が `max_width_px` を持ち、`+10px` 拡大でも `Required` ブロックされないこと。
  - 中心原点画面矩形外の逸脱のみ `QualitySeverity::Required`、安全マージン 6% 内超過は `QualitySeverity::Advisory` になること。
- `src/ai/bulk_edit.rs`:
  - `batch_delete_clips` の空フィルタおよび `exclude_name_prefixes` 単体指定拒否（`kinds` 等との併用時は許可）、`exclude_name_prefixes` 除外、`time_range_frames` 範囲一致、`dry_run: true` で `DraftSandbox` 無変更、保護クリップ・ロックレイヤーのスキップ検証。
- `src/ai/toolbox.rs`:
  - `install_google_font` 出力 JSON の `saved_paths` 配列スキーマ検証。
  - `list_folder_files` / `read_text_file` の `AllowedFolderScope` 外拒否・サイズ上限切り詰め検証。
- `src/ai/shell_tool.rs`:
  - `classify_shell_command` の Fail-Closed 分類検証（単一読み取り・安全パイプ、`ReadOnlySafe` / `ModerateMutation` / `HighRisk` / `Blocked`、連結演算子・リダイレクト・サブ式 `$()`・バッククォート難読化・大文字小文字揺れ・エイリアス・`-EncodedCommand`・`iex`・`Remove-Item -Recurse`・解決済み設定ディレクトリ／`ai_settings.json`／`$env:SEA_SETTINGS_DIR`・許可外 `working_dir` 昇格）。
  - `AiApprovalMode::{Manual, Autopilot}` × `ShellExecutionApprovalMode::{AutoSafe, AskOnRisky, AlwaysAsk}` × `ShellCommandRisk` の全組み合わせ判定検証。
  - `SECRET_ENV_VARS` + `SEA_SETTINGS_DIR` 非継承、PowerShell の `-NoProfile -NonInteractive` 付与、および `stdout` / `stderr` にダミーキー文字列を出した場合の `redact_sensitive_text` 自動マスク検証。
  - タイムアウト強制終了と 64 KiB UTF-8 境界切り詰め検証。
- `src/ui/ai_chat_panel.rs`:
  - Manual / Autopilot 両モードで `QualityGateViolation` 時に `pending_proposal` が保持され、強制適用→1-click Undo が成功すること、および `DispatchFailed` / `BriefViolation` では `allow_force_apply == false` となること。

### 結合テスト（`tests/<実装名>.rs` + `tests/<実装名>/mod.rs`）
- `agent_host` 経由で `run_shell_command` を呼び出した際の `ToolApprovalRequired`（`shell_preview` 付き）発行 → `send_tool_approval` 承認／拒否 → 実行結果返却、および `Blocked` 即時拒否の一連フロー（`Autopilot` 時の `HighRisk` / `AlwaysAsk` 承認必須を含む）。
- `batch_delete_clips` で重複字幕を削除した後に `check_draft_quality` の `SubtitleOverlap` が解消されるフロー。

### 手動確認項目（画面を使う確認・人間の操作で逐次実施）
- 240 文字超コマンドが承認カードで切り捨てられず全文スクロール確認できること。
- 必須品質ゲート違反時に 3 重エラーが出ず、提案カードから「警告を確認して強制適用」→ 1-click Undo が機能すること。
- AI 設定モーダルで 3 段階承認モード（日本語 / 英語）を切替・永続化・再起動復元できること。

### 完了条件（Definition of Done）
- `scripts/pre-pr.ps1` 全項目パス（警告・エラー 0）
- 手動確認チェックリスト完了
- 実装完了後、本設計書を `Implemented` に更新して `dev-doc/completed/` へ移動し、`dev-doc/README.md` と相対リンクを更新

## 8. 未決事項・検討メモ（Open Questions — レビュー合意済み）

- [x] `ShellExecutionApprovalMode` の初期デフォルト値 → **`AskOnRisky`（安全時に聞く）** に確定（Fail-Closed な `ReadOnlySafe` ホワイトリストを前提に安全性と UX の両立を図る）。
- [x] Web からのフォント導入経路 → **専用ツール `install_google_font` を最優先とし、任意配布サイトからの取得は `run_shell_command` のユーザー明示承認（`ModerateMutation` 以上）経由のみ許可**。配置後の即時反映のため `GLOBAL_SUBTITLE_RENDERER` 再読込ヘルパも併せて設計する。
- [x] `effective_subtitle_wrap_width` の `max_width_px: None` 時既定幅 → **変更しない（後方互換厳守）**。`blueprint.rs` 生成時（タイトル・スライド双方）のみ `max_width_px` を明示設定する。
- [x] `AllowedFolderScope` 限定の専用読み取りツール（`list_folder_files` / `read_text_file`） → **Part C の中核として併設採用**。最頻のフォルダ内テキスト閲覧を安全・高速に処理し、`AlwaysAsk` 運用時の不要なシェル承認を削減する。
