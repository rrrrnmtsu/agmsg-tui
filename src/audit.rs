use std::collections::BTreeMap;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use tokio::process::Command;
use tokio::time::timeout;

/// agmsg-audit --json の実行タイムアウト。要件書 §4.2 S-1。
const AUDIT_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, Deserialize)]
pub struct AxisScore {
    pub score: u32,
    pub note: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct AuditReport {
    pub ts: String,
    pub window_days: u32,
    pub score: u32,
    pub total_msg: u64,
    pub total_teams: u32,
    pub total_agents: u32,
    pub unread: u64,
    pub unread_stale: u64,
    pub body_p95: u64,
    pub burst_days: u32,
    pub asymmetric_pairs: u32,
    pub zombie_identities: u32,
    pub stale_run_files: u32,
    pub max_team_pct: u32,
    /// axis名 → スコア。BTreeMapで描画順を安定させる (JSON中のkey順に依存しない)。
    pub axes: BTreeMap<String, AxisScore>,
}

/// `~/bin/agmsg-audit --json` を subprocess 実行し JSON をパースする。
///
/// Why not DB直接集計: 10軸の採点ロジックは agmsg-audit (bash) 側に一元化されている。
/// TUI 側で再実装すると agmsg-conventions.md の閾値変更のたびに二重メンテが必要になる。
pub struct AuditRunner {
    binary: String,
    timeout: Duration,
}

impl AuditRunner {
    pub fn new() -> Self {
        Self {
            binary: "agmsg-audit".to_owned(),
            timeout: AUDIT_TIMEOUT,
        }
    }

    /// テスト専用: 実バイナリの代わりに任意のコマンドを指す AuditRunner を作る。
    pub fn with_binary(binary: impl Into<String>) -> Self {
        Self {
            binary: binary.into(),
            timeout: AUDIT_TIMEOUT,
        }
    }

    /// テスト専用: timeout境路を実5秒待たずに検証するため、timeoutを短縮できる。
    pub fn with_binary_and_timeout(binary: impl Into<String>, timeout: Duration) -> Self {
        Self {
            binary: binary.into(),
            timeout,
        }
    }

    pub async fn run(&self) -> Result<AuditReport> {
        let child = Command::new(&self.binary)
            .arg("--json")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("{} を起動できません", self.binary))?;

        let output = timeout(self.timeout, child.wait_with_output())
            .await
            .with_context(|| {
                format!(
                    "{} が{}秒以内に終了しませんでした",
                    self.binary,
                    self.timeout.as_secs()
                )
            })??;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!(
                "{} failed (exit {:?}): {}",
                self.binary,
                output.status.code(),
                stderr.trim()
            );
        }

        let stdout = String::from_utf8_lossy(&output.stdout);
        // agmsg-audit --json は1行JSONをstdoutへ流す (metrics/agmsg-audit.jsonl 追記と同時)。
        let line = stdout
            .lines()
            .next_back()
            .with_context(|| format!("{} の出力が空です", self.binary))?;
        parse_report(line)
    }
}

impl Default for AuditRunner {
    fn default() -> Self {
        Self::new()
    }
}

pub fn parse_report(json: &str) -> Result<AuditReport> {
    serde_json::from_str(json).with_context(|| "agmsg-audit JSON のパースに失敗しました".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = r#"{"ts":"2026-07-20T11:37:00Z","window_days":30,"score":83,"total_msg":739,"total_teams":5,"total_agents":26,"unread":23,"unread_stale":13,"body_p95":2396,"burst_days":0,"asymmetric_pairs":0,"zombie_identities":0,"stale_run_files":0,"max_team_pct":46,"axes":{"team_naming":{"score":10,"note":"OK"},"agent_naming":{"score":4,"note":"3 anonymous/numeric agents"},"body_size":{"score":7,"note":"p95=2396B soft-over"},"burst_control":{"score":10,"note":"0 burst days"},"loop_prevention":{"score":10,"note":"OK"},"unread_hygiene":{"score":2,"note":"13 stale unread — dead identity?"},"zombie_cleanup":{"score":10,"note":"OK"},"state_hygiene":{"score":10,"note":"0 stale run/ files"},"traffic_spread":{"score":10,"note":"max 46%"},"activity":{"score":10,"note":"739 msgs"}}}"#;

    #[test]
    fn parses_real_schema_sample() {
        let report = parse_report(FIXTURE).expect("parse ok");
        assert_eq!(report.score, 83);
        assert_eq!(report.window_days, 30);
        assert_eq!(report.total_msg, 739);
        assert_eq!(report.axes.len(), 10);
        assert_eq!(report.axes["team_naming"].score, 10);
        assert_eq!(
            report.axes["unread_hygiene"].note,
            "13 stale unread — dead identity?"
        );
    }

    #[test]
    fn rejects_malformed_json() {
        let error = parse_report("{not valid json").expect_err("should fail");
        assert!(error.to_string().contains("パース"));
    }

    #[tokio::test]
    async fn subprocess_failure_surfaces_stderr() {
        // false は exit 1 を返すだけの POSIX 標準コマンド。実バイナリ不要のfailure経路検証。
        // タイムアウト境路は tests/audit_test.rs (integration) 側でダミースクリプトを使って検証する。
        let runner = AuditRunner::with_binary("false");
        let error = runner.run().await.expect_err("should fail");
        assert!(error.to_string().contains("failed"));
    }
}
