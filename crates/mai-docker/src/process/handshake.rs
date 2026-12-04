//! 容器内原子启动门。取消与 launcher 争用同一个随机目录名。
use crate::shell_quote_word;

pub(super) const LAUNCH: &str = r#"gate=$1
shift
# 取消先占门时，迟到的 launcher 不能启动业务命令。
mkdir -m 700 "$gate" || exit 125
start=$(sed 's/^.*) //' "/proc/$$/stat" | awk '{print $20}')
test -n "$start" || exit 125
printf '%s %s\n' "$$" "$start" > "$gate/identity" || exit 125
printf '%s\n' "$$" > "$gate/pid.tmp" || exit 125
mv "$gate/pid.tmp" "$gate/pid" || exit 125
"$@"
status=$?
: > "$gate/done" || exit 125
exit "$status""#;

/// 抢到空门可证明业务命令未启动；否则等完整登记或结束标记，不以文件缺失确认。
pub(super) fn stop(gate: &str) -> String {
    format!(
        r#"gate={}
if mkdir -m 700 "$gate" 2>/dev/null; then exit 0; fi
while ! test -f "$gate/pid"; do
  test ! -f "$gate/done" || exit 0
  sleep 0.05
done
test ! -f "$gate/done" || exit 0
IFS=' ' read -r pid start < "$gate/identity" || exit 1
case "$pid:$start" in *[!0-9:]*|:*|*:) exit 1;; esac
# 返回原身份的状态；1 表示确实不再是这个进程，2 表示无法读取。
process_state() {{
  actual=$(sed 's/^.*) //' "/proc/$1/stat" 2>/dev/null) || {{
    test -d "/proc/$1" && return 2
    return 1
  }}
  stamp=$2
  set -- $actual
  test "$#" -ge 20 || return 2
  test "${{20}}" = "$stamp" || return 1
  printf '%s\n' "$1"
}}
stop_tree() (
  pid=$1
  stamp=$2
  state=$(process_state "$pid" "$stamp")
  case $? in 1) exit 0;; 2) exit 1;; esac
  case "$state" in Z|X) exit 0;; esac
  kill -STOP "$pid" 2>/dev/null
  # 确认父进程被冻结后才枚举后代，避免信号已发但仍能 fork。
  while :; do
    state=$(process_state "$pid" "$stamp")
    case $? in 1) exit 0;; 2) exit 1;; esac
    case "$state" in Z|X) exit 0;; T|t) break;; esac
    sleep 0.05
  done
  children=$(cat "/proc/$pid/task/"*/children) || exit 1
  for child in $children; do
    current=$(sed 's/^.*) //' "/proc/$child/stat" 2>/dev/null) || {{
      test ! -d "/proc/$child" || exit 1
      continue
    }}
    set -- $current
    test "$#" -ge 20 || exit 1
    stop_tree "$child" "${{20}}" || exit 1
  done
  kill -KILL "$pid" 2>/dev/null
  while :; do
    state=$(process_state "$pid" "$stamp")
    case $? in 1) exit 0;; 2) exit 1;; esac
    case "$state" in Z|X) exit 0;; esac
    sleep 0.05
  done
)
stop_tree "$pid" "$start" || exit 1
: > "$gate/done"
"#,
        shell_quote_word(gate)
    )
}

/// CLI 退出后只回收已确认的门。取消方抢先留下的墓碑随容器销毁。
pub(super) fn reap(gate: &str) -> String {
    format!(
        "gate={}; if test -f \"$gate/done\"; then rm -rf -- \"$gate\"; fi",
        shell_quote_word(gate)
    )
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use std::{process::Stdio, time::Duration};
    use tokio::{process::Command, time::timeout};

    #[tokio::test]
    async fn cancellation_reserves_gate_against_late_launcher() {
        let dir = tempfile::tempdir().unwrap();
        let gate = dir.path().join("gate");
        let ran = dir.path().join("ran");
        assert!(
            Command::new("sh")
                .args(["-c", &stop(gate.to_str().unwrap())])
                .status()
                .await
                .unwrap()
                .success()
        );
        let exit = Command::new("sh")
            .args(["-c", LAUNCH, "fixture"])
            .arg(&gate)
            .arg("touch")
            .arg(&ran)
            .stderr(Stdio::null())
            .status()
            .await
            .unwrap();
        assert_eq!(exit.code(), Some(125));
        assert!(!ran.exists());
        assert!(gate.is_dir());
    }

    #[tokio::test]
    async fn cancellation_cannot_confirm_when_pid_is_not_registered() {
        let dir = tempfile::tempdir().unwrap();
        let gate = dir.path().join("gate");
        let release = dir.path().join("release");
        let script = LAUNCH.replace(
            "start=$(sed",
            "while ! test -e \"$BARRIER\"; do sleep 0.02; done\nstart=$(sed",
        );
        let mut launcher = Command::new("sh")
            .args(["-c", &script, "fixture"])
            .arg(&gate)
            .args(["sleep", "20"])
            .env("BARRIER", &release)
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        timeout(Duration::from_secs(2), async {
            while !gate.exists() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let mut stop = Command::new("sh")
            .args(["-c", &super::stop(gate.to_str().unwrap())])
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        assert!(
            timeout(Duration::from_millis(200), stop.wait())
                .await
                .is_err()
        );
        tokio::fs::write(release, b"").await.unwrap();
        assert!(
            timeout(Duration::from_secs(3), stop.wait())
                .await
                .unwrap()
                .unwrap()
                .success()
        );
        assert!(
            !timeout(Duration::from_secs(3), launcher.wait())
                .await
                .unwrap()
                .unwrap()
                .success()
        );
        assert!(gate.join("done").is_file());
    }
}
