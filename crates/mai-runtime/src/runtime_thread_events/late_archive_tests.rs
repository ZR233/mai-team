//! 真实 SDK owner 与 SQLite 提交晚到的订阅边界。

use std::{sync::Arc, time::Duration};

use any_agent::{
    AgentHost, ModelStepLimit,
    context::{ContextContent, OpaquePayload},
    model::{
        DynModelSession, ModelError, ModelRequest, ModelSession, ModelStepOutput, ModelToolCall,
        PreparedModelCall,
    },
    thread::{TurnInput, input::InputDriverOptions},
};
use mai_docker::DockerClient;
use mai_protocol::{ThreadNotification, ThreadSubscriptionUpdate};
use pretty_assertions::assert_eq;
use tokio_util::sync::CancellationToken;

use super::*;
use crate::{RuntimeConfig, agent_registry::ResidentAgent, state::AgentRecord};

struct UnusedProgram(pl_agent_tool::ToolDefinition);

impl pl_agent_tool::Tool for UnusedProgram {
    type Input = any_agent::context::OpaquePayload;
    type Context = any_agent::tool::opaque::CallContext;
    type Output = any_agent::tool::ToolOutput;
    type Error = any_agent::tool::opaque::ToolError;

    fn definition(&self) -> &pl_agent_tool::ToolDefinition {
        &self.0
    }

    async fn execute(
        &self,
        _: Self::Input,
        _: Self::Context,
    ) -> std::result::Result<Self::Output, Self::Error> {
        panic!("此时间线夹具不应执行程序")
    }
}

#[derive(Default)]
struct FinalModel {
    emitted_commentary: bool,
}

impl ModelSession for FinalModel {
    async fn prepare(
        &mut self,
        request: ModelRequest,
    ) -> std::result::Result<PreparedModelCall, ModelError> {
        let (text, tool_calls) = if std::mem::replace(&mut self.emitted_commentary, true) {
            ("最后回复", Vec::new())
        } else {
            (
                "先查看可用工具",
                vec![ModelToolCall {
                    call_id: "discover-once".into(),
                    tool_id: "discover_tools".into(),
                    arguments: OpaquePayload::text(r#"{"op":"list"}"#),
                    presentation_contract: None,
                    rejection: None,
                }],
            )
        };
        Ok(PreparedModelCall::new(async move {
            Ok(ModelStepOutput {
                attempt_id: request.attempt_id,
                base_context_revision: request.context.revision,
                content: vec![ContextContent::Text { text: text.into() }],
                tool_calls,
                usage: Default::default(),
                turn_action: Default::default(),
                private_context: None,
            })
        }))
    }

    async fn close(&mut self) -> std::result::Result<(), ModelError> {
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn late_archive_commit_wakes_thread_subscription_and_reveals_final_without_new_live_action() {
    let wait = Duration::from_secs(5);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let sessions = root.join("sessions");
    let runtime = AgentRuntime::new(
        DockerClient::new_with_binary("fixture", "true"),
        Arc::new(mai_store::MaiStore::open_in_data_dir(root).await.unwrap()),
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
    let id = AgentId::new_v4();
    let thread_id = id.to_string();
    let host = AgentHost::start(
        thread_id.clone(),
        DynModelSession::new(FinalModel::default()),
    )
    .unwrap();
    let definition = pl_tool_lua::run_code_definition();
    let program = any_agent::tool::opaque::Registration::prepare(
        "run_code".into(),
        definition.clone(),
        false,
    )
    .unwrap()
    .attach(pl_agent_tool::ToolHandle::new(UnusedProgram(definition)));
    let program =
        any_agent::control::register_run_code(program, |_| panic!("此夹具不应验证程序参数"))
            .unwrap();
    host.register_tools(vec![
        program,
        any_agent::control::submit_report::register().unwrap(),
        any_agent::control::discover_tools::register().unwrap(),
        any_agent::control::task_control::register().unwrap(),
    ])
    .await
    .unwrap();
    let lease = Arc::new(runtime.session_history.open(id).await.unwrap());
    lease.attach(&host).await.unwrap();
    lease.flush_history().await.unwrap();
    let resident = ResidentAgent {
        handle: host.clone(),
        input_driver: InputDriverOptions {
            max_model_steps: ModelStepLimit::Unlimited,
        },
        storage: Some(Arc::clone(&lease)),
    };
    runtime
        .agent_registry
        .get_or_start(id, async { Ok(resident) })
        .await
        .unwrap();
    runtime.state.agents.write().await.insert(
        id,
        Arc::new(AgentRecord {
            summary: tokio::sync::RwLock::new(super::tests::summary(id)),
            registration_pending: false.into(),
            container: Default::default(),
            mcp: Default::default(),
            active_mcp_servers: Default::default(),
            command_processes: Default::default(),
            review_context: Default::default(),
            skill_catalog: Default::default(),
            system_prompt: None,
        }),
    );

    let mut stream = runtime.subscribe_thread(thread_id.clone()).await.unwrap();
    assert!(matches!(
        stream.recv().await,
        Some(ThreadSubscriptionUpdate::Snapshot { .. })
    ));
    assert!(matches!(
        runtime.thread_timeline(&thread_id, Some("invalid"), Some("invalid"), 40).await,
        Err(crate::RuntimeError::InvalidInput(message)) if message.contains("互斥")
    ));
    let initial = runtime
        .thread_timeline(&thread_id, None, None, 40)
        .await
        .unwrap();
    let baseline = initial.durable_through;
    let lock = rusqlite::Connection::open(
        sessions
            .join("any-agent-v1/agents")
            .join(&thread_id)
            .join("archive-v2.sqlite3"),
    )
    .unwrap();
    lock.execute_batch("BEGIN IMMEDIATE").unwrap();

    let turn_host = host.clone();
    let turn = tokio::spawn(async move {
        turn_host
            .run_turn(TurnInput {
                turn_id: "final-turn".into(),
                attempt_prefix: "final-attempt".into(),
                content: Vec::new(),
                max_model_steps: ModelStepLimit::Unlimited,
                cancellation: CancellationToken::new(),
            })
            .await
    });
    let terminal = tokio::time::timeout(wait, async {
        loop {
            if let ThreadSubscriptionUpdate::Notification { notification } =
                stream.recv().await.unwrap()
                && let Some(turn) = notification.changes.iter().find_map(|change| match change {
                    ThreadNotification::TurnCompleted { turn } => Some(turn),
                    _ => None,
                })
            {
                break turn.revision;
            }
        }
    })
    .await
    .expect("终态必须在 SQLite 写锁释放前抵达");
    assert!(terminal > baseline);
    let early = runtime
        .thread_timeline(&thread_id, None, Some(&initial.refresh_cursor), 40)
        .await
        .unwrap();
    assert_eq!(early.durable_through, baseline);
    assert_eq!(
        stream.delivered_durable_cursor(),
        (baseline > 0).then_some(baseline)
    );
    lock.execute_batch("ROLLBACK").unwrap();
    drop(lock);
    turn.await.unwrap().unwrap();

    let watermark = tokio::time::timeout(wait, async {
        loop {
            if let ThreadSubscriptionUpdate::HistoryAdvanced {
                thread_id: actual,
                durable_through,
            } = stream.recv().await.unwrap()
                && durable_through >= terminal
            {
                assert_eq!(actual, thread_id);
                break durable_through;
            }
        }
    })
    .await
    .expect("没有下一次模型或外部动作时，归档提交必须唤醒 SSE");
    let page = runtime
        .thread_timeline(&thread_id, None, Some(&initial.refresh_cursor), 40)
        .await
        .unwrap();
    assert!(page.durable_through >= watermark);
    use crate::runtime_thread_timeline::{Channel, TimelineItem};
    assert_eq!(
        page.items
            .iter()
            .filter_map(|item| match item {
                TimelineItem::Message {
                    channel: Channel::Commentary,
                    text,
                    ..
                } => Some(("commentary", text.as_str())),
                TimelineItem::Message {
                    channel: Channel::Final,
                    text,
                    ..
                } => Some(("final", text.as_str())),
                TimelineItem::Message {
                    channel: Channel::User,
                    ..
                }
                | TimelineItem::WorkGroup { .. }
                | TimelineItem::Notice { .. } => None,
            })
            .collect::<Vec<_>>(),
        [("commentary", "先查看可用工具"), ("final", "最后回复")],
    );
    let delivered = stream.delivered_durable_cursor().unwrap();
    assert!(delivered <= watermark);
    let mut reconnect = runtime
        .subscribe_thread_after(thread_id, delivered)
        .await
        .unwrap();
    assert!(
        matches!(reconnect.recv().await, Some(ThreadSubscriptionUpdate::Snapshot { snapshot }) if snapshot.revision == delivered)
    );
    drop(reconnect);
    drop(stream);
    runtime.shutdown().await.unwrap();
}
