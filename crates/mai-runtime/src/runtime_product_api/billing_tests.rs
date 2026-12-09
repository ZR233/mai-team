//! 用真实产品库和落盘账本验证 Review 账单的输入键与分页边界。

use super::*;
use mai_docker::DockerClient;
use mai_protocol::{
    ProjectCloneStatus, ProjectReviewRunStatus, ProjectReviewStatus, ProjectStatus,
};
use pretty_assertions::assert_eq;
use rusqlite::{Connection, params};
use serde_json::json;

#[tokio::test]
async fn review_billing_reads_the_accepted_input_before_and_after_completion() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let sessions = root.join("sessions");
    let store = Arc::new(mai_store::MaiStore::open_in_data_dir(root).await.unwrap());
    let runtime = AgentRuntime::new(
        DockerClient::new_with_binary("fixture", "true"),
        Arc::clone(&store),
        RuntimeConfig {
            references_policy_path: None,
            reference_application_observer: None,
            repo_root: root.to_owned(),
            projects_root: root.join("projects"),
            sessions_root: sessions.clone(),
            cache_root: root.join("cache"),
            artifact_files_root: root.join("artifacts"),
            sidecar_image: "fixture".into(),
            github_api_base_url: None,
            git_binary: None,
            system_skills_root: None,
            system_agents_root: None,
        },
    )
    .await
    .unwrap();
    let now = mai_protocol::now();
    let project_id = Uuid::new_v4();
    let project = ProjectSummary {
        id: project_id,
        name: "owner/review-fixture".into(),
        status: ProjectStatus::Ready,
        owner: "owner".into(),
        repo: "review-fixture".into(),
        repository_full_name: "owner/review-fixture".into(),
        git_account_id: None,
        repository_id: 1,
        installation_id: 1,
        installation_account: "owner".into(),
        branch: "main".into(),
        docker_image: "fixture".into(),
        clone_status: ProjectCloneStatus::Ready,
        maintainer_agent_id: Uuid::new_v4(),
        created_at: now,
        updated_at: now,
        last_error: None,
        auto_review_enabled: false,
        reviewer_extra_prompt: None,
        review_status: ProjectReviewStatus::Disabled,
        current_reviewer_agent_ids: Vec::new(),
        max_concurrent_reviews: Default::default(),
        last_review_started_at: None,
        last_review_finished_at: None,
        next_review_at: None,
        last_review_outcome: None,
        review_last_error: None,
    };
    runtime
        .state
        .projects
        .write()
        .await
        .insert(project_id, Arc::new(ProjectRecord::new(project)));

    let agent_id = Uuid::new_v4();
    let input_id = Uuid::new_v4().to_string();
    let turn_id = format!("input:{input_id}:canonical");
    let ledger = sessions.join("any-agent-v1").join("billing-v2.sqlite3");
    std::fs::create_dir_all(ledger.parent().unwrap()).unwrap();
    {
        // 复刻当前账本的持久布局，用不同轮次 ID、其他输入及其他 Agent 当干扰数据。
        let db = Connection::open(ledger).unwrap();
        db.execute_batch(
            "PRAGMA application_id=0x4D414942;
             PRAGMA user_version=1;
             CREATE TABLE ledger(cursor INTEGER PRIMARY KEY, inference_id TEXT UNIQUE NOT NULL,
                 agent_id TEXT NOT NULL, turn_id TEXT, record BLOB NOT NULL);
             CREATE TABLE turn_inputs(agent_id TEXT NOT NULL, turn_id TEXT NOT NULL,
                 input_id TEXT NOT NULL, PRIMARY KEY(agent_id,turn_id)) WITHOUT ROWID;",
        )
        .unwrap();
        let other_agent = Uuid::new_v4();
        let other_input = Uuid::new_v4().to_string();
        let other_turn = format!("input:{other_input}:unrelated");
        for (agent, turn, input, attempts) in [
            (
                agent_id,
                turn_id.as_str(),
                input_id.as_str(),
                &["first", "second"][..],
            ),
            (
                agent_id,
                other_turn.as_str(),
                other_input.as_str(),
                &["other-input"][..],
            ),
            (
                other_agent,
                turn_id.as_str(),
                input_id.as_str(),
                &["other-agent"][..],
            ),
        ] {
            db.execute(
                "INSERT INTO turn_inputs VALUES (?1,?2,?3)",
                params![agent.to_string(), turn, input],
            )
            .unwrap();
            for attempt in attempts {
                let receipt = json!({
                    "inferenceId": attempt, "accountId": "fixture-account", "modelId": "fixture-model",
                    "attempt": {
                        "logicalRequestId": attempt, "coreAttemptId": attempt, "generation": 0,
                        "stage": "stream", "outcome": "succeeded", "usageIsTerminal": true
                    },
                    "accounting": {"usage": {}, "costs": {
                        "standard": {"value": {"kind": "unknown", "reason": "missingPrice"}},
                        "actual": {"value": {"kind": "unknown", "reason": "missingPrice"}}
                    }}, "recordedAt": 42
                });
                db.execute(
                    "INSERT INTO ledger(inference_id,agent_id,turn_id,record) VALUES (?1,?2,?3,?4)",
                    params![
                        attempt,
                        agent.to_string(),
                        turn,
                        serde_json::to_vec(&receipt).unwrap()
                    ],
                )
                .unwrap();
            }
        }
    }

    let mut run = ProjectReviewRunDetail {
        summary: mai_protocol::ProjectReviewRunSummary {
            id: Uuid::new_v4(),
            job_id: None,
            attempt_index: 1,
            project_id,
            reviewer_agent_id: Some(agent_id),
            input_id: Some(input_id.clone()),
            turn_id: None,
            started_at: now,
            finished_at: None,
            status: ProjectReviewRunStatus::Running,
            outcome: None,
            review_event: None,
            pr: Some(3130),
            summary: None,
            error: None,
            failure: None,
            usage: RuntimeUsageSnapshot::default(),
            history_status: Default::default(),
            history_archive_id: None,
            history_archived_at: None,
        },
        history: None,
    };
    let run_id = run.summary.id;

    for (status, stored_input, stored_turn, finished) in [
        (
            ProjectReviewRunStatus::Running,
            Some(input_id.clone()),
            None,
            None,
        ),
        (
            ProjectReviewRunStatus::Succeeded,
            Some(input_id.clone()),
            Some(turn_id.clone()),
            Some(now),
        ),
        (
            ProjectReviewRunStatus::Succeeded,
            None,
            Some(input_id),
            Some(now),
        ),
    ] {
        run.summary.status = status;
        run.summary.input_id = stored_input;
        run.summary.turn_id = stored_turn;
        run.summary.finished_at = finished;
        store.save_project_review_run(&run).await.unwrap();
        let first = runtime
            .list_project_review_run_billing(project_id, run_id, None, 1)
            .await
            .unwrap();
        assert_eq!(first.next_before_sequence, Some(2));
        let second = runtime
            .list_project_review_run_billing(project_id, run_id, first.next_before_sequence, 1)
            .await
            .unwrap();
        assert_eq!(second.next_before_sequence, None);
        assert_eq!(
            first
                .records
                .iter()
                .chain(&second.records)
                .map(|record| (
                    record.effect_sequence,
                    record.turn_id.as_str(),
                    record.attempt_id.as_str()
                ))
                .collect::<Vec<_>>(),
            [
                (2, turn_id.as_str(), "second"),
                (1, turn_id.as_str(), "first")
            ]
        );
    }
    runtime.shutdown().await.unwrap();
}
