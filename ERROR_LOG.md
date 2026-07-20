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
