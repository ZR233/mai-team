use chrono::TimeDelta;
use pretty_assertions::assert_eq;
use tempfile::{TempDir, tempdir};
use uuid::Uuid;

use super::*;

async fn store() -> (TempDir, MaiStore) {
    let dir = tempdir().expect("临时目录");
    let store = MaiStore::open_with_config_and_artifact_index_path(
        dir.path().join("config.sqlite3"),
        dir.path().join("config.toml"),
        dir.path().join("artifacts/index"),
    )
    .await
    .expect("打开测试 store");
    (dir, store)
}

fn watch(project: u128, pr: u64, now: DateTime<Utc>) -> ProjectReviewCiWatch {
    ProjectReviewCiWatch {
        project_id: Uuid::from_u128(project),
        pr,
        head_sha: format!("head-{pr}"),
        delivery_id: Some("原始投递".to_string()),
        reason: "synchronize".to_string(),
        next_check_at: now,
        created_at: now,
        updated_at: now,
    }
}

#[tokio::test]
async fn due_ci_watches_interleave_projects_and_keep_old_backlog_ahead_of_rechecks() {
    let (_dir, store) = store().await;
    let now = Utc::now();
    let oldest = watch(1, 1, now - TimeDelta::hours(3));
    let backlog = watch(1, 2, now - TimeDelta::hours(2));
    let other = watch(2, 3, now - TimeDelta::hours(1));
    for watch in [&oldest, &backlog, &other] {
        store
            .upsert_project_review_ci_watch(watch.clone())
            .await
            .expect("持久化");
    }

    assert_eq!(
        vec![oldest.clone(), other],
        store
            .load_due_project_review_ci_watches(now, 2)
            .await
            .expect("交错项目")
    );
    let next = now + TimeDelta::seconds(60);
    store
        .reschedule_project_review_ci_watch(
            oldest.project_id,
            oldest.pr,
            oldest.head_sha,
            next,
            now,
        )
        .await
        .expect("延期已处理记录");

    assert_eq!(
        vec![backlog],
        store
            .load_due_project_review_ci_watches(next, 1)
            .await
            .expect("旧积压优先")
    );
}

#[tokio::test]
async fn due_ci_watch_projects_rotate_when_projects_exceed_budget() {
    let (_dir, store) = store().await;
    let now = Utc::now();
    let first = watch(1, 1, now - TimeDelta::hours(3));
    let second = watch(2, 1, now - TimeDelta::hours(2));
    let third = watch(3, 1, now - TimeDelta::hours(1));
    for watch in [&first, &second, &third] {
        store
            .upsert_project_review_ci_watch(watch.clone())
            .await
            .expect("持久化");
    }
    assert_eq!(
        vec![first.clone(), second.clone()],
        store
            .load_due_project_review_ci_watches(now, 2)
            .await
            .expect("首批")
    );
    let next = now + TimeDelta::seconds(60);
    for watch in [first, second] {
        store
            .reschedule_project_review_ci_watch(
                watch.project_id,
                watch.pr,
                watch.head_sha,
                next,
                now,
            )
            .await
            .expect("延期已处理项目");
    }
    assert_eq!(
        vec![third],
        store
            .load_due_project_review_ci_watches(next, 1)
            .await
            .expect("未处理项目优先")
    );
}

#[tokio::test]
async fn duplicate_pending_head_preserves_persisted_cooldown_and_due_boundary() {
    let (_dir, store) = store().await;
    let now = Utc::now();
    let initial = watch(1, 1, now);
    store
        .upsert_project_review_ci_watch(initial.clone())
        .await
        .expect("持久化");
    let cooldown = now + TimeDelta::hours(1);
    store
        .reschedule_project_review_ci_watch(
            initial.project_id,
            initial.pr,
            initial.head_sha.clone(),
            cooldown,
            now,
        )
        .await
        .expect("持久化限流等待");

    // 重复 pending 既不能拉近冷却时间，也不能因连续投递推迟到期记录。
    for next_check_at in [now + TimeDelta::seconds(60), cooldown + TimeDelta::hours(1)] {
        store
            .upsert_project_review_ci_watch(ProjectReviewCiWatch {
                next_check_at,
                updated_at: now + TimeDelta::seconds(1),
                delivery_id: Some("重复投递".to_string()),
                ..initial.clone()
            })
            .await
            .expect("重复 pending");
    }
    let cooled = ProjectReviewCiWatch {
        next_check_at: cooldown,
        ..initial.clone()
    };
    assert_eq!(
        Some(cooled.clone()),
        store
            .load_project_review_ci_watch(initial.project_id, initial.pr)
            .await
            .expect("持久化检查")
    );
    assert_eq!(
        Vec::<ProjectReviewCiWatch>::new(),
        store
            .load_due_project_review_ci_watches(cooldown - TimeDelta::nanoseconds(1), 10)
            .await
            .expect("到期前")
    );
    assert_eq!(
        vec![cooled],
        store
            .load_due_project_review_ci_watches(cooldown, 10)
            .await
            .expect("恰好到期")
    );

    let replacement = ProjectReviewCiWatch {
        head_sha: "新 head".to_string(),
        delivery_id: Some("新投递".to_string()),
        reason: "新 head 的事件".to_string(),
        next_check_at: now + TimeDelta::seconds(60),
        updated_at: now + TimeDelta::seconds(2),
        ..initial.clone()
    };
    store
        .upsert_project_review_ci_watch(replacement.clone())
        .await
        .expect("更新 head");
    assert_eq!(
        Some(replacement),
        store
            .load_project_review_ci_watch(initial.project_id, initial.pr)
            .await
            .expect("新 head")
    );
}
