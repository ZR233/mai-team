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

fn owner() -> (AgentHost, mpsc::UnboundedReceiver<String>, Arc<Notify>) {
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
            registrations: Vec::new(),
            binding: RuntimeBinding::new(generation),
            facts: Vec::new(),
        },
        rendered_manifest: manifest.map(str::to_owned),
        is_current: Arc::new(|| true),
    }
}

#[tokio::test]
async fn installation_keeps_accepted_input_and_atomically_updates_facts_and_binding() {
    let (host, mut calls, _) = owner();
    let accepted = host
        .submit_input(queued_input("accepted-before-install"), None)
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
    host.close().await.expect("关闭 SDK owner");
}

#[tokio::test]
async fn submit_with_driver_reopens_paused_sdk_queue_and_exact_stop_keeps_other_input() {
    let (host, mut calls, finish) = owner();
    host.pause_execution().await.expect("暂停队列驱动");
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
        .expect("普通暂停不会阻止新输入启动模型")
        .expect("模型收到请求");
    let execution = host.snapshot().execution.clone().expect("已拥有执行");
    host.pause_execution().await.expect("暂停后续输入");
    let deferred = host
        .submit_input(queued_input("pending"), None)
        .await
        .expect("受理独立的待处理输入");

    let waiting = wait_for_reference_idle(&host);
    tokio::pin!(waiting);
    assert!(futures::poll!(&mut waiting).is_pending());
    assert_eq!(
        stop_reference_execution(&host, "previous-execution")
            .await
            .expect("过期停止意图"),
        ReferenceExecutionStop::AlreadyFinished,
    );
    assert_eq!(
        host.snapshot().execution.as_ref().map(|active| &active.id),
        Some(&execution.id),
    );
    assert_eq!(
        stop_reference_execution(&host, &execution.id)
            .await
            .expect("停止准确的执行身份"),
        ReferenceExecutionStop::StopRequested,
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
    host.close().await.expect("关闭 SDK owner");
}
