use super::*;
use any_agent::{
    ModelStepLimit,
    context::OpaquePayload,
    model::{
        DynModelSession, Model, ModelError, ModelFactory, ModelFailureKind, ModelRequest,
        ModelSession, PreparedModelCall,
    },
    thread::{
        ExecutionPhase, RuntimeBundle, RuntimeModel,
        input::{InputDriverOptions, InputExecution, InputPurpose, InputState, ThreadInput},
    },
};
use pretty_assertions::assert_eq;
use tokio::{
    sync::{Notify, mpsc},
    time::{Duration, timeout},
};

async fn install_controls(host: &AgentHost) {
    host.register_tools(vec![
        any_agent::control::api::register().unwrap(),
        any_agent::control::task_control::register().unwrap(),
        any_agent::control::wait::register().unwrap(),
        any_agent::control::return_control_now::register().unwrap(),
        pl_tool::lua::LuaTool::new().registration().unwrap(),
    ])
    .await
    .unwrap();
}

struct ProbeModel(mpsc::UnboundedSender<()>);

impl ModelSession for ProbeModel {
    async fn prepare(
        &mut self,
        _: ModelRequest,
    ) -> std::result::Result<PreparedModelCall, ModelError> {
        self.0.send(()).expect("记录推理调用");
        Err(ModelError {
            context_recovery: None,
            kind: ModelFailureKind::Unavailable,
            details: None,
            usage: Box::default(),
            source: None,
        })
    }

    async fn close(&mut self) -> std::result::Result<(), ModelError> {
        Ok(())
    }
}

#[tokio::test]
async fn owner_attach_restores_pending_revision_and_preserves_independent_reasons() {
    let (calls, mut received) = mpsc::unbounded_channel();
    let host = AgentHost::start(
        "references-admission".into(),
        DynModelSession::new(ProbeModel(calls)),
    )
    .expect("初始化 SDK");
    install_controls(&host).await;
    let admission = AgentAdmission::default();
    admission.block(4);
    admission.attach_sdk(&host).await.expect("恢复参考准入原因");
    admission
        .begin_change()
        .await
        .expect("暂停配置事务")
        .commit(5);
    drop(admission.begin_change().await.expect("模拟配置事务回滚"));
    admission.published(4);
    assert_eq!(admission.pending_revision(), Some(5));

    let independent = host.hold_turn_admission().await.expect("独立 SDK 暂停原因");
    let input = host
        .submit_input(
            ThreadInput {
                id: "queued".into(),
                purpose: InputPurpose::Queued,
                payload: OpaquePayload::text("测试"),
                context: Vec::new(),
            },
            Some(InputDriverOptions {
                max_model_steps: ModelStepLimit::Unlimited,
            }),
        )
        .await
        .expect("SDK 继续受理排队输入");
    assert_eq!(input.state, InputState::Pending);
    assert!(host.snapshot().execution.is_none());

    host.pause_execution().await.expect("用户暂停");
    admission.published(5);
    assert_eq!(admission.pending_revision(), None);
    assert!(matches!(
        host.snapshot().input_execution,
        InputExecution::Paused
    ));
    host.drive_pending(InputDriverOptions {
        max_model_steps: ModelStepLimit::Unlimited,
    })
    .await
    .expect("显式授权执行");
    assert!(
        timeout(Duration::from_millis(30), received.recv())
            .await
            .is_err()
    );
    drop(independent);
    timeout(Duration::from_secs(2), received.recv())
        .await
        .expect("独立原因释放后唤醒队列")
        .expect("记录一次推理");
    host.close().await.expect("关闭 SDK");
    admission.detach_sdk(&host).await;
    assert!(admission.sdk_host().is_none());
}

struct OpeningModel {
    ready: Arc<Notify>,
    release: Arc<Notify>,
    calls: mpsc::UnboundedSender<()>,
}

impl Model for OpeningModel {
    async fn open_session(&self) -> std::result::Result<DynModelSession, ModelError> {
        self.ready.notify_one();
        self.release.notified().await;
        Ok(DynModelSession::new(ProbeModel(self.calls.clone())))
    }
}

#[tokio::test]
async fn stop_held_execution_cancels_preparing_without_discarding_or_pausing_input() {
    let host = AgentHost::start_current("references-preparing".into(), None).expect("初始化 SDK");
    install_controls(&host).await;
    let admission = AgentAdmission::default();
    admission.attach_sdk(&host).await.expect("接入 SDK owner");
    let ready = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let (calls, mut received) = mpsc::unbounded_channel();
    let model = RuntimeModel::new(
        "opening".into(),
        ModelFactory::new(OpeningModel {
            ready: Arc::clone(&ready),
            release: Arc::clone(&release),
            calls,
        }),
        None,
    );
    let mut bundle = RuntimeBundle::model_only(&host, &host.snapshot(), model);
    bundle.wait_for_model_before_input = true;
    let receipt = host
        .apply_runtime_update(bundle)
        .await
        .expect("登记模型候选");
    timeout(Duration::from_secs(2), ready.notified())
        .await
        .expect("模型开始装配");
    let mut snapshots = host.subscribe();
    let input = host
        .submit_input(
            ThreadInput {
                id: "preparing".into(),
                purpose: InputPurpose::Queued,
                payload: OpaquePayload::text("测试"),
                context: Vec::new(),
            },
            Some(InputDriverOptions {
                max_model_steps: ModelStepLimit::Unlimited,
            }),
        )
        .await
        .expect("受理准备中的输入");
    timeout(Duration::from_secs(2), async {
        while let Some(snapshot) = snapshots.next().await {
            if let Some(execution) = snapshot.execution {
                assert_eq!(
                    (execution.phase, execution.turn_id),
                    (ExecutionPhase::Preparing, None)
                );
                return;
            }
        }
        panic!("SDK owner 提前退出");
    })
    .await
    .expect("执行进入准备阶段");

    admission.block_online(3).await.expect("保护后续执行");
    admission
        .stop_held_execution()
        .await
        .expect("停止准备中的执行");
    timeout(Duration::from_secs(2), async {
        while let Some(snapshot) = snapshots.next().await {
            if snapshot.execution.is_none() {
                assert_eq!(
                    (snapshot.inputs.as_ref(), snapshot.continuation),
                    (&[input][..], None)
                );
                return;
            }
        }
        panic!("SDK owner 提前退出");
    })
    .await
    .expect("准备中的执行已停止");

    release.notify_one();
    receipt.installed().await.expect("模型安装完成");
    assert!(received.try_recv().is_err());
    admission.published(3);
    timeout(Duration::from_secs(2), received.recv())
        .await
        .expect("原驱动可以在发布后继续")
        .expect("准备中的输入重新执行");
    host.close().await.expect("关闭 SDK");
}

#[test]
fn retirement_marker_is_non_blocking_and_reference_counted() {
    let admission = Arc::new(AgentAdmission::default());
    let first = admission.retire();
    let second = admission.retire();
    assert!(admission.lifecycle.try_lock().is_ok());
    drop(first);
    assert!(admission.is_retired());
    drop(second);
    assert!(!admission.is_retired());
}
