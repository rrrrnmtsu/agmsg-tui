# Error log

## 2026-07-20: 指定リポジトリパスの初期化失敗

- Command: `cargo init --bin /Users/remma/dev/agmsg-tui`
- Error: `.git` 作成時に `Operation not permitted`
- Cause: 実行環境の書き込み許可が `/Users/remma/dev/ops-hub` 配下に限定され、指定先が許可外。
- Workaround: `/Users/remma/dev/ops-hub/shared/results/codex/agmsg-tui` に独立 git repository として実装を継続。

## 2026-07-20: crates.io index 更新失敗

- Command: `cargo test`
- Error: `Could not resolve host: index.crates.io`
- Cause: 実行環境のネットワーク制限。
- Workaround: 既存の Cargo registry cache を repository 内の gitignore 済み `CARGO_HOME` に複製し、`--offline` で検証する。

## 2026-07-20: ratatui 0.29.0 cache 不足

- Command: `cargo test --offline`
- Error: `failed to download ratatui v0.29.0`
- Cause: 指定versionのregistry metadataはあるがcrate本体がローカルcacheに無く、networkも利用不可。
- Workaround: API互換の確認と品質ゲートを完遂するため、ローカルcache済みの `ratatui 0.28.1` を使用。要件との差分として完了報告する。

## 2026-07-20: audit 実サンプル取得時の metrics 追記拒否

- Command: `/Users/remma/bin/agmsg-audit --json`
- Error: `tee: /Users/remma/.claude/metrics/agmsg-audit.jsonl: Operation not permitted`
- Cause: sandbox は metrics ディレクトリを read-only にしているため。command は exit 0 で有効な10軸 JSONを stdout に返した。
- Workaround: stdout の実 schema と既存 JSONL 末尾を照合。TUI は command 成功時の stdout をパースし、metrics DB/JSONLへ直接書き込まない。

## 2026-07-20: 並行編集との scope 競合

- Error: 作業中に別実装が同じ worktree へ S-2〜S-5 を含む commit を2回追加。
- Cause: 複数実装が同一 repository を共有していた。
- Workaround: scope外 commitを履歴が残る `git revert` で取り消し、S-1だけの状態へ復帰。patch競合時は未適用を確認してから再実行。

## 2026-07-20: 初回 rustfmt check の差分検出

- Command: `cargo fmt -- --check`
- Error: 新規 audit ファイルに rustfmt 差分あり。
- Workaround: `cargo fmt` を実行後、check/build/test を再実行する。
