use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use agmsg_tui::audit::{AuditRunner, parse_report};

const FIXTURE: &str = r#"{"ts":"2026-07-20T11:37:00Z","window_days":30,"score":83,"total_msg":739,"total_teams":5,"total_agents":26,"unread":23,"unread_stale":13,"body_p95":2396,"burst_days":0,"asymmetric_pairs":0,"zombie_identities":0,"stale_run_files":0,"max_team_pct":46,"axes":{"team_naming":{"score":10,"note":"OK"},"agent_naming":{"score":4,"note":"3 anonymous/numeric agents"},"body_size":{"score":7,"note":"p95=2396B soft-over"},"burst_control":{"score":10,"note":"0 burst days"},"loop_prevention":{"score":10,"note":"OK"},"unread_hygiene":{"score":2,"note":"13 stale unread — dead identity?"},"zombie_cleanup":{"score":10,"note":"OK"},"state_hygiene":{"score":10,"note":"0 stale run/ files"},"traffic_spread":{"score":10,"note":"max 46%"},"activity":{"score":10,"note":"739 msgs"}}}"#;

/// 実 agmsg-audit --json の1行出力(サンプル)を、S-1 描画層が消費する全フィールドで
/// パースできることを保証する。
#[test]
fn parses_fixture_json_into_all_ten_axes() {
    let report = parse_report(FIXTURE).expect("fixture should parse");
    assert_eq!(report.score, 83);
    assert_eq!(report.total_teams, 5);
    assert_eq!(report.total_agents, 26);
    assert_eq!(
        report.axes.len(),
        10,
        "agmsg-conventions.md の10軸すべてが読めること"
    );
    let unread_hygiene = &report.axes["unread_hygiene"];
    assert_eq!(unread_hygiene.score, 2);
    assert!(unread_hygiene.note.contains("stale"));
}

/// subprocess が AUDIT_TIMEOUT を超えて応答しない場合、runner が hang せずエラーを返すこと。
/// (5s の実タイムアウトを毎回待つのはテスト時間が長すぎるため、runner側のtimeoutを
/// 50msに短縮したテスト用コンストラクタで境路のみ検証する)
#[tokio::test]
async fn subprocess_exceeding_timeout_returns_error_without_hanging() {
    let script_dir = tempfile::tempdir().expect("tempdir");
    let script_path = script_dir.path().join("slow-audit.sh");
    fs::write(&script_path, "#!/bin/sh\nsleep 5\necho '{}'\n").expect("write script");
    let mut perms = fs::metadata(&script_path).expect("metadata").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&script_path, perms).expect("chmod");

    let runner = AuditRunner::with_binary_and_timeout(
        script_path.to_string_lossy().into_owned(),
        Duration::from_millis(50),
    );
    let error = runner.run().await.expect_err("should time out, not hang");
    assert!(
        error.to_string().contains("秒以内に終了しませんでした"),
        "unexpected error: {error}"
    );
}

/// 存在しないバイナリを指した場合は spawn 時点でエラーになり、パニックしないこと。
#[tokio::test]
async fn missing_binary_returns_context_error() {
    let runner = AuditRunner::with_binary("agmsg-audit-does-not-exist-xyz");
    let error = runner.run().await.expect_err("should fail to spawn");
    assert!(error.to_string().contains("起動できません"));
}
