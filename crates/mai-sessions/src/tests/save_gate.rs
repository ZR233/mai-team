use std::{fs, path::PathBuf, sync::Arc, time::Duration};

use any_agent::{
    AgentHost, ModelStepLimit, Tool, ToolDefinition,
    context::OpaquePayload,
    control::task_control::TaskControlKind,
    model::{
        DynModelSession, ModelError, ModelRequest, ModelSession, ModelStepOutput, ModelToolCall,
        PreparedModelCall,
    },
    thread::{ToolOutcome, TurnInput},
    tool::{
        ToolOutput,
        opaque::{CallContext, Registration, RuntimeTool, ToolError},
    },
};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use tokio::{
    sync::{Semaphore, mpsc},
    time::timeout,
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid as AgentId;

use super::paths;
use crate::SessionStores;

struct Plan(Vec<ModelToolCall>);

impl ModelSession for Plan {
    async fn prepare(&mut self, request: ModelRequest) -> Result<PreparedModelCall, ModelError> {
        let calls = std::mem::take(&mut self.0);
        Ok(PreparedModelCall::new(async move {
            Ok(ModelStepOutput {
                attempt_id: request.attempt_id,
                base_context_revision: request.context.revision,
                tool_calls: calls,
                content: vec![],
                turn_action: Default::default(),
                private_context: None,
                usage: Default::default(),
            })
        }))
    }

    async fn close(&mut self) -> Result<(), ModelError> {
        Ok(())
    }
}

#[derive(Debug)]
struct MarkerTool {
    definition: ToolDefinition,
    path: PathBuf,
    current: PathBuf,
}

impl Tool for MarkerTool {
    type Input = OpaquePayload;
    type Context = CallContext;
    type Output = ToolOutput;
    type Error = ToolError;

    fn definition(&self) -> &ToolDefinition {
        &self.definition
    }

    async fn execute(&self, _: OpaquePayload, _: CallContext) -> Result<ToolOutput, ToolError> {
        let snapshot = fs::read(&self.current).map_err(ToolError::new)?;
        fs::write(&self.path, snapshot).map_err(ToolError::new)?;
        Ok(ToolOutput::text("marked".into()))
    }
}

fn call(id: &str, tool: &str, arguments: Value) -> ModelToolCall {
    ModelToolCall {
        call_id: id.into(),
        tool_id: tool.into(),
        arguments: OpaquePayload::new("application/json", 1, arguments.to_string()).unwrap(),
        presentation_contract: None,
        rejection: None,
    }
}

#[tokio::test]
async fn tool_tail_reads_the_confirmed_current_and_stays_blocked_on_write_failure() {
    for fail in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let stores = SessionStores::new(root.path().to_owned());
        let id = AgentId::new_v4();
        let current = paths(root.path(), id).current();
        let marker = root.path().join("observed-current.json");
        let wait = TaskControlKind::Wait.register().unwrap();
        let result =
            ToolDefinition::json("marker", "记录执行开始", json!({"type":"object"})).unwrap();
        let tool = Registration::prepare("marker".into(), result.clone(), false)
            .unwrap()
            .attach(RuntimeTool::new(MarkerTool {
                definition: result,
                path: marker.clone(),
                current: current.clone(),
            }))
            .foreground_coexisting();
        let plan = Plan(vec![
            call("wait-call", "wait", json!({"kind":"delay","durationMs":20})),
            call("original-tail", "marker", json!({})),
        ]);
        let host =
            AgentHost::start_current(id.to_string(), Some(DynModelSession::new(plan))).unwrap();
        let lease = stores.open(id).await.unwrap();
        lease.attach(&host).await.unwrap();
        host.register_tools(vec![wait, tool]).await.unwrap();
        if fail {
            fs::remove_file(&current).unwrap();
            fs::create_dir(&current).unwrap();
        }
        let result = timeout(
            Duration::from_secs(15),
            host.run_turn(TurnInput {
                turn_id: "tool-turn".into(),
                attempt_prefix: "attempt".into(),
                content: vec![],
                max_model_steps: ModelStepLimit::Limited(1.try_into().unwrap()),
                cancellation: CancellationToken::new(),
            }),
        )
        .await
        .unwrap();
        if fail {
            assert!(result.is_err());
            assert!(!marker.exists());
            fs::remove_dir(&current).unwrap();
        } else {
            assert!(result.is_ok(), "{result:?}");
            let written = fs::read(marker).unwrap();
            let cut: Value = serde_json::from_slice(&written).unwrap();
            assert_eq!(
                cut["state"]["planTail"]["callIds"],
                json!(["original-tail"])
            );
        }
        lease.close().await.unwrap();
    }
}

#[derive(Debug)]
struct HeldTool {
    definition: ToolDefinition,
    starts: mpsc::UnboundedSender<String>,
    release: Arc<Semaphore>,
}

impl Tool for HeldTool {
    type Input = OpaquePayload;
    type Context = CallContext;
    type Output = ToolOutput;
    type Error = ToolError;

    fn definition(&self) -> &ToolDefinition {
        &self.definition
    }

    async fn execute(
        &self,
        _: OpaquePayload,
        context: CallContext,
    ) -> Result<ToolOutput, ToolError> {
        self.starts.send(context.call_id).unwrap();
        self.release.acquire().await.unwrap().forget();
        Ok(ToolOutput::text("completed".into()))
    }
}

#[tokio::test]
async fn tool_batch_resumes_after_history_capacity_is_released() {
    let root = tempfile::tempdir().unwrap();
    let stores = SessionStores::new(root.path().to_owned());
    let id = AgentId::new_v4();
    let calls: Vec<_> = (0..8).map(|index| format!("call-{index}")).collect();
    let plan = Plan(calls.iter().map(|id| call(id, "hold", json!({}))).collect());
    let host = AgentHost::start_current(id.to_string(), Some(DynModelSession::new(plan))).unwrap();
    let lease = stores.open(id).await.unwrap();
    lease.attach(&host).await.unwrap();

    let (starts, mut started) = mpsc::unbounded_channel();
    let release = Arc::new(Semaphore::new(0));
    let definition =
        ToolDefinition::json("hold", "等待测试释放执行", json!({"type":"object"})).unwrap();
    let registration = Registration::prepare("hold".into(), definition.clone(), false)
        .unwrap()
        .attach(RuntimeTool::new(HeldTool {
            definition,
            starts,
            release: Arc::clone(&release),
        }));
    host.register_tools(vec![registration]).await.unwrap();
    let mut snapshots = host.subscribe();
    let run = {
        let host = host.clone();
        tokio::spawn(async move {
            host.run_turn(TurnInput {
                turn_id: "capacity-turn".into(),
                attempt_prefix: "capacity-attempt".into(),
                content: vec![],
                max_model_steps: ModelStepLimit::Limited(1.try_into().unwrap()),
                cancellation: CancellationToken::new(),
            })
            .await
        })
    };
    let first = timeout(Duration::from_secs(10), async {
        let first = started.recv().await.unwrap();
        while !snapshots.next().await.unwrap().persistence.pressure_paused {}
        first
    })
    .await
    .expect("工具批次应等待 History 输出额度");

    release.add_permits(calls.len());
    let result = timeout(Duration::from_secs(10), run)
        .await
        .expect("History 容量释放后应继续批次")
        .unwrap()
        .unwrap();
    assert_eq!(result.model_steps, 1);
    lease.close().await.unwrap();

    let mut actual = vec![first];
    actual.extend(std::iter::from_fn(|| started.try_recv().ok()));
    actual.sort();
    assert_eq!(actual, calls);

    let history = stores.read(id).await.unwrap();
    for call_id in calls {
        let delivery = history.tool_delivery(&call_id).await.unwrap().unwrap();
        assert!(
            matches!(delivery.outcome, ToolOutcome::Succeeded),
            "{call_id} 的终态为 {:?}",
            delivery.outcome
        );
    }
}
