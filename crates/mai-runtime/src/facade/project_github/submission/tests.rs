use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use chrono::TimeDelta;
use mai_protocol::{
    AgentSummary, ProjectReviewJobSource, ProjectReviewJobStatus, ProjectReviewRunStatus,
};
use mai_store::ReviewSubmissionRunIdentity;
use pretty_assertions::assert_eq;
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use super::*;
use crate::projects::review::job::{NewProjectReviewJob, new_project_review_job};

#[derive(Clone, Copy, Debug)]
enum Revocation {
    Disable,
    Supersede,
}

async fn revoke(store: &MaiStore, project: &ProjectSummary, revocation: Revocation) {
    match revocation {
        Revocation::Disable => {
            let change = store
                .patch_project_settings(
                    project.clone(),
                    mai_protocol::UpdateProjectRequest {
                        auto_review_enabled: Some(false),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
            assert!(change.review_disabled);
        }
        Revocation::Supersede => {
            store
                .enqueue_project_review_job(new_project_review_job(NewProjectReviewJob {
                    project_id: project.id,
                    pr: 7,
                    head_sha: "new-head".into(),
                    source: ProjectReviewJobSource::Webhook,
                    delivery_id: None,
                    reason: "new head".into(),
                }))
                .await
                .unwrap();
        }
    }
}

async fn fixture(
    store: &MaiStore,
) -> (
    ProjectSummary,
    ReviewSubmissionCaller,
    ProjectReviewSubmissionIntent,
) {
    let project: ProjectSummary = serde_json::from_value(json!({
        "id": Uuid::new_v4(), "name": "fixture", "status": "ready", "owner": "owner", "repo": "repo",
        "repository_id": 1, "installation_id": 0, "installation_account": "owner", "branch": "main",
        "docker_image": "unused", "clone_status": "ready", "maintainer_agent_id": Uuid::new_v4(),
        "created_at": Utc::now(), "updated_at": Utc::now(), "auto_review_enabled": true
    })).unwrap();
    store.insert_project(&project).await.unwrap();
    let job = new_project_review_job(NewProjectReviewJob {
        project_id: project.id,
        pr: 7,
        head_sha: "old-head".into(),
        source: ProjectReviewJobSource::Webhook,
        delivery_id: None,
        reason: "fixture".into(),
    });
    store.enqueue_project_review_job(job.clone()).await.unwrap();
    let reviewer: AgentSummary = serde_json::from_value(json!({
        "id": Uuid::new_v4(), "project_id": project.id, "role": "reviewer",
        "parent_id": project.maintainer_agent_id, "review_run_id": job.id,
        "name": "reviewer", "resource": {"state":"ready"},
        "model": "fixture", "provider_id": "fixture", "provider_name": "fixture",
        "docker_image": "unused", "created_at": Utc::now(), "updated_at": Utc::now()
    }))
    .unwrap();
    store.insert_agent(&reviewer, None).await.unwrap();
    let owner = "first-owner".to_owned();
    let at = Utc::now();
    let run_id = Uuid::new_v4();
    store
        .claim_due_project_review_job(project.id, owner.clone(), at, at + TimeDelta::minutes(1))
        .await
        .unwrap()
        .unwrap();
    let mut attempt = store
        .begin_claimed_project_review_attempt(job.id, owner.clone(), run_id, at)
        .await
        .unwrap();
    attempt.status = ProjectReviewJobStatus::Running;
    attempt.reviewer_agent_id = Some(reviewer.id);
    assert!(
        store
            .save_claimed_project_review_job(attempt, owner.clone())
            .await
            .unwrap()
    );
    store
        .bind_active_project_review_run_turn(project.id, run_id, reviewer.id, "sdk-turn".into())
        .await
        .unwrap();
    let caller = ReviewSubmissionCaller {
        project_id: project.id,
        run_id,
        reviewer_id: reviewer.id,
        owner,
        identity: ReviewSubmissionRunIdentity::Turn("sdk-turn".into()),
    };
    let intent = ProjectReviewSubmissionIntent {
        job_id: job.id,
        head_sha: job.head_sha,
        event: ProjectReviewDecision::Approve,
        body_hash: "fixture-body".into(),
        comment_count: 0,
        created_at: at,
    };
    (project, caller, intent)
}

#[tokio::test]
async fn review_post_is_fenced_and_late_github_results_remain_durable() {
    for (revocation, after_send, lost) in [
        (Revocation::Disable, false, false),
        (Revocation::Supersede, false, false),
        (Revocation::Disable, true, false),
        (Revocation::Supersede, true, false),
        (Revocation::Disable, true, true),
        (Revocation::Supersede, true, true),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("db.sqlite");
        let config = dir.path().join("config.toml");
        let store = MaiStore::open_with_config_path(&db, &config).await.unwrap();
        let other = MaiStore::open_with_config_path(&db, &config).await.unwrap();
        let (project, caller, intent) = fixture(&store).await;
        let mut old_turn = caller.clone();
        old_turn.identity = ReviewSubmissionRunIdentity::Turn("another-attempt-turn".into());
        assert!(
            store
                .record_project_review_submission_intent(old_turn, intent.clone())
                .await
                .is_err()
        );
        let mut old_owner = caller.clone();
        old_owner.owner = "retired-owner".into();
        assert!(
            store
                .record_project_review_submission_intent(old_owner, intent.clone())
                .await
                .is_err()
        );
        if !after_send {
            revoke(&other, &project, revocation).await;
        }
        let posts = AtomicUsize::new(0);
        let response_json = json!({
            "id": 1234, "commit_id": intent.head_sha, "state": "APPROVED",
            "submitted_at": Utc::now().to_rfc3339(), "body": review_job_marker(intent.job_id),
        })
        .to_string();
        let send = async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/reviews", listener.local_addr().unwrap());
            let remote = async {
                let (socket, _) = listener.accept().await.unwrap();
                let mut io = BufReader::new(socket);
                let mut line = String::new();
                io.read_line(&mut line).await.unwrap();
                assert!(line.starts_with("POST /reviews "));
                loop {
                    line.clear();
                    assert_ne!(io.read_line(&mut line).await.unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                }
                posts.fetch_add(1, Ordering::Relaxed);
                // 独立连接只在 GitHub 已收到 POST 后撤销。
                revoke(&other, &project, revocation).await;
                if !lost {
                    io.get_mut().write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        response_json.len(), response_json).as_bytes()).await.unwrap();
                }
            };
            let call = async {
                let client = reqwest::Client::builder()
                    .timeout(Duration::from_secs(5))
                    .build()
                    .unwrap();
                let response = client.post(url).send().await?;
                Ok(ExecOutput {
                    status: 0,
                    stdout: response.text().await?,
                    stderr: String::new(),
                })
            };
            let (_, result) = tokio::join!(remote, call);
            result
        };
        let result = tokio::time::timeout(
            Duration::from_secs(8),
            dispatch_review_submission(
                &store,
                caller.clone(),
                intent.clone(),
                "fixture-token",
                || true,
                send,
                |_| async { panic!("首次尝试不能进入只读分支") },
            ),
        )
        .await
        .unwrap();
        assert_eq!(
            usize::from(after_send),
            posts.load(Ordering::Relaxed),
            "{revocation:?}"
        );
        let revoked = match revocation {
            Revocation::Disable => ProjectReviewJobStatus::Cancelled,
            Revocation::Supersede => ProjectReviewJobStatus::Superseded,
        };
        let saved = other
            .load_project_review_job(project.id, intent.job_id)
            .await
            .unwrap()
            .unwrap();
        if !after_send {
            assert!(result.is_err());
            assert_eq!(
                (
                    saved.status,
                    saved.submission_intent,
                    saved.submission_receipt
                ),
                (revoked, None, None)
            );
            continue;
        }
        let expected_receipt =
            review_submission_receipt_from_response(&intent, &response_json).unwrap();
        if !lost {
            assert!(result.is_ok());
            assert_eq!(
                (
                    saved.status,
                    saved.submission_intent,
                    saved.submission_receipt
                ),
                (
                    ProjectReviewJobStatus::Succeeded,
                    Some(intent),
                    Some(expected_receipt)
                )
            );
            continue;
        }
        assert!(result.is_err());
        assert_eq!(
            (
                saved.status,
                saved.submission_intent,
                saved.submission_receipt
            ),
            (revoked.clone(), Some(intent.clone()), None)
        );
        // 归档或接管后不再使用旧工具调用进行核对。只有终态只读消费者可以领取。
        let at = Utc::now();
        let mut run = store
            .load_project_review_run(project.id, caller.run_id)
            .await
            .unwrap()
            .unwrap();
        run.summary.status = ProjectReviewRunStatus::Interrupted;
        run.summary.finished_at = Some(at);
        store.finish_project_review_run(&run).await.unwrap();
        let mut released = store
            .load_project_review_job(project.id, intent.job_id)
            .await
            .unwrap()
            .unwrap();
        released.lease_owner = None;
        released.lease_expires_at = None;
        assert!(
            store
                .save_claimed_project_review_job(released, caller.owner.clone())
                .await
                .unwrap()
        );
        let read_only = other
            .claim_due_project_review_job(
                project.id,
                "read-only".into(),
                at,
                at + TimeDelta::minutes(1),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (read_only.id, read_only.status, read_only.submission_intent),
            (intent.job_id, revoked, Some(intent.clone()))
        );
        let retry = dispatch_review_submission(
            &store,
            caller,
            intent.clone(),
            "fixture",
            || true,
            async { panic!("旧代际不得再次 POST") },
            |_| async { panic!("旧代际不得核对") },
        )
        .await;
        assert!(retry.is_err());
        let get = AtomicUsize::new(0);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/reviews", listener.local_addr().unwrap());
        let mut wrong_generation: Value = serde_json::from_str(&response_json).unwrap();
        wrong_generation["id"] = json!(991);
        wrong_generation["body"] = json!(review_job_marker(Uuid::new_v4()));
        let body = json!([
            wrong_generation,
            serde_json::from_str::<Value>(&response_json).unwrap()
        ])
        .to_string();
        let remote = async {
            let (socket, _) = listener.accept().await.unwrap();
            let mut io = BufReader::new(socket);
            let mut line = String::new();
            io.read_line(&mut line).await.unwrap();
            assert!(line.starts_with("GET /reviews?page=1 "));
            loop {
                line.clear();
                assert_ne!(io.read_line(&mut line).await.unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
            }
            get.fetch_add(1, Ordering::Relaxed);
            io.get_mut()
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
        };
        let read = reconcile_review_receipt(&other, &intent, |page| {
            let url = format!("{url}?page={page}");
            async move { Ok(reqwest::get(url).await?.json().await?) }
        });
        let (_, read) =
            tokio::time::timeout(Duration::from_secs(8), async { tokio::join!(remote, read) })
                .await
                .unwrap();
        assert_eq!(read.unwrap(), Some(expected_receipt.clone()));
        assert_eq!(1, get.load(Ordering::Relaxed));
        let confirmed = other
            .load_project_review_job(project.id, intent.job_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (confirmed.status, confirmed.submission_receipt),
            (ProjectReviewJobStatus::Succeeded, Some(expected_receipt))
        );
        assert_eq!(1, posts.load(Ordering::Relaxed));
    }
}

#[tokio::test]
async fn confirmed_validation_rejection_allows_corrected_retry_once() {
    let dir = tempfile::tempdir().unwrap();
    let store = MaiStore::open_with_config_path(
        dir.path().join("db.sqlite"),
        dir.path().join("config.toml"),
    )
    .await
    .unwrap();
    let (project, caller, mut intent) = fixture(&store).await;
    let response = r#"{"message":"Invalid request.\n\nFor 'properties/comments', {} is not an array.","documentation_url":"https://docs.github.com/rest/pulls/reviews#create-a-review-for-a-pull-request","status":"422"}"#;
    let diagnostic =
        "gh: Invalid request.\n\nFor 'properties/comments', {} is not an array. (HTTP 422)\n";
    let first_posts = AtomicUsize::new(0);
    let first = dispatch_review_submission(
        &store,
        caller.clone(),
        intent.clone(),
        "fixture-token",
        || true,
        async {
            first_posts.fetch_add(1, Ordering::Relaxed);
            Ok(ExecOutput {
                status: 1,
                stdout: response.into(),
                stderr: diagnostic.into(),
            })
        },
        |_| async { panic!("首次请求不应对账") },
    )
    .await;
    assert!(first.is_err());
    assert_eq!(1, first_posts.load(Ordering::Relaxed));
    let rejected = store
        .load_project_review_job(project.id, intent.job_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (
            rejected.status,
            rejected.submission_intent,
            rejected.submission_receipt
        ),
        (ProjectReviewJobStatus::Running, None, None)
    );
    assert_eq!(
        rejected.failure.unwrap().code.as_deref(),
        Some("github_review_validation_failed")
    );

    intent.body_hash = "corrected-body".into();
    let accepted = json!({
        "id": 456, "commit_id": intent.head_sha, "state": "APPROVED",
        "submitted_at": Utc::now().to_rfc3339(), "body": review_job_marker(intent.job_id),
    })
    .to_string();
    let second_posts = AtomicUsize::new(0);
    let result = dispatch_review_submission(
        &store,
        caller.clone(),
        intent.clone(),
        "fixture-token",
        || true,
        async {
            second_posts.fetch_add(1, Ordering::Relaxed);
            Ok(ExecOutput {
                status: 0,
                stdout: accepted,
                stderr: String::new(),
            })
        },
        |_| async { panic!("首次修正提交不应对账") },
    )
    .await;
    assert!(result.is_ok());
    assert_eq!(1, second_posts.load(Ordering::Relaxed));
    let confirmed = store
        .load_project_review_job(project.id, intent.job_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(confirmed.status, ProjectReviewJobStatus::Succeeded);

    let replay_posts = AtomicUsize::new(0);
    let replay = dispatch_review_submission(
        &store,
        caller,
        intent,
        "fixture-token",
        || true,
        async {
            replay_posts.fetch_add(1, Ordering::Relaxed);
            panic!("已有回执不得再次发送")
        },
        |_| async { panic!("已有回执不应对账") },
    )
    .await;
    assert!(replay.is_ok());
    assert_eq!(0, replay_posts.load(Ordering::Relaxed));
}

#[tokio::test]
async fn uncertain_response_keeps_intent_and_retries_only_reconciliation() {
    let dir = tempfile::tempdir().unwrap();
    let store = MaiStore::open_with_config_path(
        dir.path().join("db.sqlite"),
        dir.path().join("config.toml"),
    )
    .await
    .unwrap();
    let (project, caller, intent) = fixture(&store).await;
    let posts = AtomicUsize::new(0);
    let first = dispatch_review_submission(
        &store,
        caller.clone(),
        intent.clone(),
        "fixture-token",
        || true,
        async {
            posts.fetch_add(1, Ordering::Relaxed);
            Ok(ExecOutput {
                status: 1,
                stdout: "not json".into(),
                stderr: "gh: HTTP 500".into(),
            })
        },
        |_| async { panic!("首次请求不应对账") },
    )
    .await;
    assert!(first.is_err());
    assert_eq!(1, posts.load(Ordering::Relaxed));
    let pending = store
        .load_project_review_job(project.id, intent.job_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(pending.status, ProjectReviewJobStatus::Reconciling);
    assert_eq!(pending.submission_intent, Some(intent.clone()));

    let second = dispatch_review_submission(
        &store,
        caller,
        intent.clone(),
        "fixture-token",
        || true,
        async {
            posts.fetch_add(1, Ordering::Relaxed);
            panic!("未判明结果不得再次发送")
        },
        |seen| async move {
            assert_eq!(seen, intent);
            Ok(None)
        },
    )
    .await;
    assert!(second.is_err());
    assert_eq!(1, posts.load(Ordering::Relaxed));
}

#[tokio::test]
async fn inline_validation_keeps_its_dedicated_rejection_code() {
    let dir = tempfile::tempdir().unwrap();
    let store = MaiStore::open_with_config_path(
        dir.path().join("db.sqlite"),
        dir.path().join("config.toml"),
    )
    .await
    .unwrap();
    let (project, caller, mut intent) = fixture(&store).await;
    intent.comment_count = 1;
    let response =
        r#"{"message":"Validation Failed","errors":["Line could not be resolved"],"status":"422"}"#;
    let result = dispatch_review_submission(
        &store,
        caller,
        intent.clone(),
        "fixture-token",
        || true,
        async {
            Ok(ExecOutput {
                status: 1,
                stdout: response.into(),
                stderr: "gh: Validation Failed (HTTP 422)\n".into(),
            })
        },
        |_| async { panic!("确定拒绝不应对账") },
    )
    .await;
    assert!(result.is_err());
    let job = store
        .load_project_review_job(project.id, intent.job_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(job.submission_intent, None);
    assert_eq!(
        job.failure.unwrap().code.as_deref(),
        Some("invalid_inline_position")
    );
}
