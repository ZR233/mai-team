use any_agent::{
    ModelStepLimit,
    context::OpaquePayload,
    control::{ProgramTiming, api, register_run_code, return_control_now, task_control, wait},
    model::{
        DynModelSession, Model, ModelError, ModelFactory, ModelFailureKind, ModelRequest,
        ModelSession, PreparedModelCall,
    },
    thread::{
        ContinuationDisposition, ContinuationNotExecuted, ExecutionPhase, ResumeRequest,
        RuntimeBundle, RuntimeModel, ThreadSnapshot, TurnInput, input::InputDriverOptions,
    },
    tool::{
        ToolOutput,
        opaque::{CallContext, Registration, ToolError},
    },
};

use super::*;
use crate::session_history::SessionHistory;

const WAIT: Duration = Duration::from_secs(5);
const DRIVER: InputDriverOptions = InputDriverOptions {
    max_model_steps: ModelStepLimit::Unlimited,
};

struct HoldModel;

impl ModelSession for HoldModel {
    async fn prepare(
        &mut self,
        request: ModelRequest,
    ) -> std::result::Result<PreparedModelCall, ModelError> {
        Ok(PreparedModelCall::new(async move {
            request.cancellation.cancelled().await;
            Err(ModelError {
                context_recovery: None,
                kind: ModelFailureKind::Cancelled,
                details: None,
                usage: Box::default(),
                source: None,
            })
        }))
    }

    async fn close(&mut self) -> std::result::Result<(), ModelError> {
        Ok(())
    }
}

struct UnusedProgram(pl_agent_tool::ToolDefinition);

impl pl_agent_tool::Tool for UnusedProgram {
    type Input = OpaquePayload;
    type Context = CallContext;
    type Output = ToolOutput;
    type Error = ToolError;

    fn definition(&self) -> &pl_agent_tool::ToolDefinition {
        &self.0
    }

    async fn execute(
        &self,
        _: OpaquePayload,
        _: CallContext,
    ) -> std::result::Result<ToolOutput, ToolError> {
        panic!("门闩场景不运行程序")
    }
}

#[derive(Default, Clone)]
struct RejectModel {
    entered: CancellationToken,
    release: CancellationToken,
}

impl Model for RejectModel {
    async fn open_session(&self) -> std::result::Result<DynModelSession, ModelError> {
        self.entered.cancel();
        self.release.cancelled().await;
        Err(ModelError {
            context_recovery: None,
            kind: ModelFailureKind::Unavailable,
            details: None,
            usage: Box::default(),
            source: None,
        })
    }
}

async fn snapshot_when(
    host: &AgentHost,
    condition: impl Fn(&ThreadSnapshot) -> bool,
) -> ThreadSnapshot {
    let mut snapshots = host.subscribe();
    tokio::time::timeout(WAIT, async {
        while let Some(snapshot) = snapshots.next().await {
            if condition(&snapshot) {
                return snapshot;
            }
        }
        panic!("SDK owner 已退出");
    })
    .await
    .expect("未观察到 SDK 状态")
}

fn run_held_turn(
    host: &AgentHost,
    turn_id: &str,
) -> tokio::task::JoinHandle<std::result::Result<any_agent::thread::TurnCompletion, ThreadError>> {
    let (host, turn_id) = (host.clone(), turn_id.to_owned());
    tokio::spawn(async move {
        host.run_turn(TurnInput {
            attempt_prefix: turn_id.clone(),
            turn_id,
            content: Vec::new(),
            max_model_steps: ModelStepLimit::Unlimited,
            cancellation: CancellationToken::new(),
        })
        .await
    })
}

#[tokio::test]
async fn review_stop_addresses_preparing_sdk_continuation_by_its_own_receipt() {
    use ContinuationNotExecuted::{PreparationFailed, Stopped};

    for expected in [Stopped, PreparationFailed] {
        let directory = tempfile::tempdir().unwrap();
        let history = SessionHistory::new(directory.path().into());
        let id = AgentId::new_v4();
        let host = AgentHost::start(id.to_string(), DynModelSession::new(HoldModel)).unwrap();
        let definition = pl_tool_lua::run_code_definition();
        let program = Registration::prepare("run_code".into(), definition.clone(), false)
            .unwrap()
            .attach(pl_agent_tool::ToolHandle::new(UnusedProgram(definition)));
        host.register_tools(vec![
            register_run_code(program, |_| {
                Ok(ProgramTiming {
                    wake: any_agent::control::ProgramWake::Disabled,
                    timeout: None,
                })
            })
            .unwrap(),
            api::register().unwrap(),
            task_control::register().unwrap(),
            wait::register().unwrap(),
            return_control_now::register().unwrap(),
        ])
        .await
        .unwrap();
        let lease = history.open(id).await.unwrap();
        lease.attach(&host).await.unwrap();
        let source = run_held_turn(&host, "source");
        let snapshot = snapshot_when(&host, |snapshot| {
            snapshot
                .execution
                .as_ref()
                .is_some_and(|execution| execution.turn_id.as_deref() == Some("source"))
        })
        .await;
        tokio::time::timeout(
            WAIT,
            host.interrupt_execution(snapshot.execution.unwrap().id),
        )
        .await
        .expect("停止用于形成恢复点的轮次")
        .unwrap();
        assert!(matches!(
            tokio::time::timeout(WAIT, source)
                .await
                .expect("等待原轮退出")
                .unwrap(),
            Err(ThreadError::Cancelled)
        ));
        let paused = snapshot_when(&host, |snapshot| snapshot.execution.is_none()).await;

        // SDK 的模型装配门闩在 begin_turn 之前，不靠调度速度碰撞 Preparing。
        let factory = RejectModel::default();
        let _release_on_failure = factory.release.clone().drop_guard();
        let mut bundle = RuntimeBundle::model_only(
            &host,
            &paused,
            RuntimeModel::new(
                "hold-preparation".into(),
                ModelFactory::new(factory.clone()),
                None,
            ),
        );
        bundle.wait_for_model_before_input = true;
        let installation = host.apply_runtime_update(bundle).await.unwrap();
        tokio::time::timeout(WAIT, factory.entered.cancelled())
            .await
            .unwrap();

        let request = ResumeRequest {
            operation_id: "review-resume".into(),
            expected_continuation_token: paused.continuation.unwrap().id,
            request_digest: None,
        };
        let operation = tokio::time::timeout(WAIT, host.resume_execution(request, DRIVER))
            .await
            .expect("准备门闩不阻塞续跑受理回执")
            .unwrap();
        assert_eq!(ContinuationDisposition::Scheduled, operation.disposition);
        let bound = ReviewTurnIdentity::Turn(operation.turn_id.clone());
        let snap = host.snapshot();
        let execution = snap.execution.as_ref().unwrap();
        assert_eq!(
            (&operation.execution_id, ExecutionPhase::Preparing, None),
            (&execution.id, execution.phase, execution.turn_id.as_deref())
        );
        assert!(
            !snap
                .turns
                .iter()
                .any(|turn| turn.turn_id == operation.turn_id)
        );

        // 另一身份不能把当前无 Turn 引用的 execution 当作自己的目标。
        request_review_stop(&host, &ReviewTurnIdentity::Turn("source".into()))
            .await
            .unwrap();
        assert_eq!(snap.execution, host.snapshot().execution);
        if expected == Stopped {
            request_review_stop(&host, &bound).await.unwrap();
        } else {
            factory.release.cancel();
            assert!(installation.installed().await.is_err());
        }
        let settled = tokio::time::timeout(WAIT, async {
            let mut snapshots = host.subscribe();
            while let Some(snapshot) = snapshots.next().await {
                if snapshot.continuation_operations.iter().any(|receipt| {
                    receipt.turn_id == operation.turn_id
                        && receipt.disposition == ContinuationDisposition::NotExecuted(expected)
                }) {
                    return snapshot;
                }
            }
            panic!("SDK owner 已退出");
        })
        .await
        .expect("已受理的 Preparing 续跑必须在模型装配门闩仍关闭时收到精确停止");
        assert!(settled.execution.is_none());
        lease.flush_history().await.unwrap();
        let reader = history.read(id).await.unwrap();
        let terminal = reader
            .completed_turn(&operation.turn_id)
            .await
            .unwrap()
            .unwrap();
        reader.release();
        match expected {
            Stopped => assert_eq!(TurnState::Interrupted, terminal.state),
            PreparationFailed => assert!(matches!(terminal.state, TurnState::Failed { .. })),
            ContinuationNotExecuted::Closed | ContinuationNotExecuted::RestoredPaused => {
                unreachable!()
            }
        }
        factory.release.cancel();

        // 已提前拒绝或停止的同一回执，不能中断后来启动的另一个 execution。
        let successor = run_held_turn(&host, "unrelated");
        let active = snapshot_when(&host, |snapshot| {
            snapshot
                .execution
                .as_ref()
                .is_some_and(|execution| execution.turn_id.as_deref() == Some("unrelated"))
        })
        .await;
        request_review_stop(&host, &bound).await.unwrap();
        assert_eq!(active.execution, host.snapshot().execution);
        host.interrupt_execution(active.execution.unwrap().id)
            .await
            .unwrap();
        assert!(matches!(
            tokio::time::timeout(WAIT, successor)
                .await
                .expect("等待无关轮退出")
                .unwrap(),
            Err(ThreadError::Cancelled)
        ));
        tokio::time::timeout(WAIT, lease.close())
            .await
            .expect("关闭测试会话")
            .unwrap();
    }
}
