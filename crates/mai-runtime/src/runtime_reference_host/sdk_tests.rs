use super::*;
use any_agent::{
    ModelStepLimit,
    context::OpaquePayload,
    model::{
        DynModelSession, ModelError, ModelFailureKind, ModelRequest, ModelSession,
        PreparedModelCall,
    },
    thread::{
        RuntimeBinding,
        input::{InputDriverOptions, InputPurpose, InputState, ThreadInput},
    },
};
use pretty_assertions::assert_eq;
use std::time::Duration;
use tokio::{
    sync::{Notify, mpsc},
    time::timeout,
};

const DEADLINE: Duration = Duration::from_secs(5);

struct HeldModel {
    requests: mpsc::UnboundedSender<String>,
    finish: Arc<Notify>,
}

impl ModelSession for HeldModel {
    async fn prepare(&mut self, request: ModelRequest) -> Result<PreparedModelCall, ModelError> {
        self.requests.send(request.turn_id).expect("记录模型请求");
        self.finish.notified().await;
        Err(ModelError {
            kind: ModelFailureKind::Cancelled,
            context_recovery: None,
            details: None,
            usage: Box::default(),
            source: None,
        })
    }

    async fn close(&mut self) -> Result<(), ModelError> {
        Ok(())
    }
}

async fn owner() -> (AgentHost, mpsc::UnboundedReceiver<String>, Arc<Notify>) {
    let (requests, received) = mpsc::unbounded_channel();
    let finish = Arc::new(Notify::new());
    let host = AgentHost::start(
        "reference-fixture".into(),
        DynModelSession::new(HeldModel {
            requests,
            finish: Arc::clone(&finish),
        }),
    )
    .expect("创建 SDK owner");
    host.register_tools(crate::turn::tool_sets::fixture_controls())
        .await
        .unwrap();
    (host, received, finish)
}

fn queued_input(id: &str) -> ThreadInput {
    ThreadInput {
        id: id.into(),
        purpose: InputPurpose::Queued,
        payload: OpaquePayload::text(id),
        context: Vec::new(),
    }
}

fn candidate(
    host: &AgentHost,
    generation: &'static str,
    manifest: Option<&str>,
) -> ReferenceRuntimeCandidate {
    ReferenceRuntimeCandidate {
        base: host.runtime_bundle_base(&host.snapshot()),
        identity: generation.into(),
        tools: RuntimeTools {
            registrations: crate::turn::tool_sets::fixture_controls(),
            binding: RuntimeBinding::new(generation),
            facts: Vec::new(),
        },
        model: None,
        rendered_manifest: manifest.map(str::to_owned),
        is_current: Arc::new(|| true),
    }
}

#[tokio::test]
async fn installation_keeps_accepted_input_and_atomically_updates_facts_and_binding() {
    let (host, mut calls, finish) = owner().await;
    let hold = host.hold_turn_admission().await.expect("保护发布");
    let accepted = host
        .submit_input(
            queued_input("accepted-before-install"),
            Some(InputDriverOptions {
                max_model_steps: ModelStepLimit::Unlimited,
            }),
        )
        .await
        .expect("受理排队输入");
    assert_eq!(accepted.state, InputState::Pending);

    let reader = host.runtime_binding();
    install_reference_runtime(&host, candidate(&host, "generation-1", Some("参考清单")))
        .await
        .expect("保留队列并发布第一代");

    let mut obsolete = candidate(&host, "rejected", None);
    obsolete.is_current = Arc::new(|| false);
    let rejected = install_reference_runtime(&host, obsolete)
        .await
        .expect_err("过期候选必须被拒绝");
    assert!(matches!(*rejected, ThreadError::StaleRuntimeBundle));
    assert_eq!(
        (
            reader.with_binding::<&str, _>(|binding| binding.copied()),
            host.snapshot().runtime_facts.as_ref(),
        ),
        (
            Some("generation-1"),
            &[reference_runtime_fact(Some("参考清单".into()))][..]
        ),
    );

    install_reference_runtime(&host, candidate(&host, "generation-2", None))
        .await
        .expect("发布第二代并使旧事实失效");
    assert_eq!(
        (
            reader.with_binding::<&str, _>(|binding| binding.copied()),
            host.snapshot().runtime_facts.as_ref(),
            host.snapshot().inputs.as_ref(),
        ),
        (
            Some("generation-2"),
            &[reference_runtime_fact(None)][..],
            &[accepted][..],
        ),
    );
    assert!(calls.try_recv().is_err());
    drop(hold);
    timeout(DEADLINE, calls.recv())
        .await
        .expect("发布后恢复原驱动")
        .expect("原输入启动推理");
    finish.notify_one();
    host.close().await.expect("关闭 SDK owner");
}

#[tokio::test]
async fn hold_keeps_accepted_input_and_stop_waits_for_real_execution_settlement() {
    let (host, mut calls, finish) = owner().await;
    host.submit_input(
        queued_input("first"),
        Some(InputDriverOptions {
            max_model_steps: ModelStepLimit::Unlimited,
        }),
    )
    .await
    .expect("提交带驱动的输入");
    timeout(DEADLINE, calls.recv())
        .await
        .expect("初始输入应启动模型")
        .expect("模型收到请求");
    let execution = host.snapshot().execution.clone().expect("已拥有执行");
    let hold = host.hold_turn_admission().await.expect("保护下一轮");
    let deferred = host
        .submit_input(queued_input("pending"), None)
        .await
        .expect("受理独立的待处理输入");

    let waiting = wait_for_reference_idle(&host);
    tokio::pin!(waiting);
    assert!(futures::poll!(&mut waiting).is_pending());
    assert!(matches!(
        host.cancel_execution("previous-execution".into()).await,
        Err(ThreadError::InvalidIdentity),
    ));
    assert_eq!(
        host.snapshot().execution.as_ref().map(|active| &active.id),
        Some(&execution.id),
    );
    assert!(
        host.cancel_execution(execution.id)
            .await
            .expect("停止准确的执行身份")
    );
    assert!(futures::poll!(&mut waiting).is_pending());
    finish.notify_one();
    timeout(DEADLINE, waiting)
        .await
        .expect("等待 SDK 执行收束")
        .expect("SDK owner 应保持打开");
    assert_eq!(
        host.snapshot()
            .inputs
            .iter()
            .find(|record| record.input.id == "pending"),
        Some(&deferred),
    );
    host.pause_execution().await.expect("用户暂停队列");
    drop(hold);
    assert!(matches!(
        host.snapshot().input_execution,
        any_agent::thread::input::InputExecution::Paused
    ));
    assert!(calls.try_recv().is_err());
    host.close().await.expect("关闭 SDK owner");
}
