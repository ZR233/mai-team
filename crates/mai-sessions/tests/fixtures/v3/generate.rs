use any_agent::{
    AgentHost, ModelStepLimit, Tool, ToolDefinition, WakePolicy,
    context::{ContextContent, OpaquePayload, ResourceReference},
    model::{
        DynModelSession, ModelError, ModelRequest, ModelSession, ModelStepOutput, ModelToolCall,
        PreparedModelCall,
    },
    thread::{TurnInput, inbox::ThreadMessage},
    tool::{
        ToolOutput,
        opaque::{CallContext, Registration, RuntimeTool, ToolError},
    },
};
use mai_sessions::{HistoryQuery, SessionStores};
use serde_json::json;
use tokio_util::sync::CancellationToken;

struct Model(u8);
impl ModelSession for Model {
    async fn prepare(&mut self, r: ModelRequest) -> Result<PreparedModelCall, ModelError> {
        let step = self.0;
        self.0 += 1;
        Ok(PreparedModelCall::new(async move {
            Ok(ModelStepOutput {
                attempt_id: r.attempt_id,
                base_context_revision: r.context.revision,
                tool_calls: if step == 0 {
                    vec![call("resource-call", "resource")]
                } else {
                    vec![ModelToolCall {
                        arguments: OpaquePayload::new(
                            "application/json",
                            1,
                            json!({"message":"旧 SDK 报告：资源已保留。"}).to_string(),
                        )
                        .unwrap(),
                        ..call("report-call", "finish_turn")
                    }]
                },
                content: vec![ContextContent::Text {
                    text: "旧 SDK assistant 文本".into(),
                }],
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
fn call(id: &str, tool: &str) -> ModelToolCall {
    ModelToolCall {
        call_id: id.into(),
        tool_id: tool.into(),
        arguments: OpaquePayload::new("application/json", 1, "{}").unwrap(),
        presentation_contract: None,
        rejection: None,
    }
}
#[derive(Debug)]
struct ResourceTool {
    definition: ToolDefinition,
    reference: ResourceReference,
}
impl Tool for ResourceTool {
    type Input = OpaquePayload;
    type Context = CallContext;
    type Output = ToolOutput;
    type Error = ToolError;
    fn definition(&self) -> &ToolDefinition {
        &self.definition
    }
    async fn execute(&self, _: OpaquePayload, _: CallContext) -> Result<ToolOutput, ToolError> {
        Ok(ToolOutput::from_data(
            json!({"summary":"原始工具数据，不改写"}),
            vec![
                ContextContent::Text {
                    text: "原始资源输出".into(),
                },
                ContextContent::Resource {
                    reference: self.reference.clone(),
                },
            ],
        ))
    }
}
#[tokio::main]
async fn main() {
    let root = std::path::PathBuf::from(std::env::args().nth(1).expect("isolated output root"));
    assert!(!root.exists(), "fixture output must not exist");
    std::fs::create_dir_all(root.join("thread-resources")).unwrap();
    let id: uuid::Uuid = "018fa111-1111-7111-8111-111111111111".parse().unwrap();
    let bytes = b"abc";
    let hash = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    std::fs::write(root.join("thread-resources").join(hash), bytes).unwrap();
    let reference = ResourceReference::new(
        format!("mai.thread.resource:{hash}"),
        format!("sha256:{hash}"),
        3,
        "text/plain".into(),
    )
    .unwrap();
    let host =
        AgentHost::start_current(id.to_string(), Some(DynModelSession::new(Model(0)))).unwrap();
    let stores = SessionStores::new(root.clone());
    let lease = stores.open(id).await.unwrap();
    lease.attach(&host).await.unwrap();
    let tool = ResourceTool {
        definition: ToolDefinition::json("resource", "真实旧资源工具", json!({"type":"object"}))
            .unwrap(),
        reference: reference.clone(),
    };
    let registration = Registration::prepare("resource".into(), tool.definition().clone(), false)
        .unwrap()
        .attach(RuntimeTool::new(tool));
    host.register_tools(vec![
        registration,
        any_agent::control::finish_turn::register().unwrap(),
    ])
    .await
    .unwrap();
    host.deliver_message(
        ThreadMessage {
            id: "fixture-message".into(),
            source_id: "fixture-sender".into(),
            kind: Default::default(),
            payload: OpaquePayload::text("旧 SDK 消息正文"),
            context: vec![ContextContent::Resource {
                reference: reference.clone(),
            }],
        },
        WakePolicy::StoreOnly,
    )
    .await
    .unwrap();
    host.run_turn(TurnInput {
        turn_id: "fixture-turn".into(),
        attempt_prefix: "fixture-attempt".into(),
        content: vec![ContextContent::Text {
            text: "旧 SDK 用户文本".into(),
        }],
        max_model_steps: ModelStepLimit::Limited(2.try_into().unwrap()),
        cancellation: CancellationToken::new(),
    })
    .await
    .unwrap();
    lease.close().await.unwrap();
    let current = stores
        .read(id)
        .await
        .unwrap()
        .load_state()
        .await
        .unwrap()
        .unwrap();
    assert_eq!(current.clone().into_current().schema_version, 3);
    let recovered = any_agent::Agent::restore_without_model(current.clone()).unwrap();
    let cut = recovered
        .host()
        .capture_current(CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(cut.schema_version, 3);
    assert!(cut.state.context.records.iter().flat_map(|record| &record.content).any(
        |content| matches!(content, ContextContent::Text { text } if text.as_ref() == "旧 SDK 用户文本")
    ));
    recovered.host().close().await.unwrap();

    let history = stores
        .history(
            id,
            HistoryQuery {
                limit: 1000,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(history.events.len() > 1);
    assert!(
        stores
            .tool_delivery(id, "resource-call")
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(
        stores
            .tool_resource(id, "resource-call", reference.id())
            .await
            .unwrap(),
        Some(reference)
    );
    assert!(
        stores
            .completed_turn(id, "fixture-turn")
            .await
            .unwrap()
            .is_some()
    );
    println!(
        "old SDK readback: current v3; {} commits; resource/report/turn readable",
        history.events.len()
    );
    std::fs::write(root.join("old-readback.json"),serde_json::to_vec_pretty(&json!({
        "current":current,"effects":history.events.iter().map(|entry|&entry.export.effect).collect::<Vec<_>>(),
        "resourceDelivery":stores.tool_delivery(id,"resource-call").await.unwrap(),
        "reportDelivery":stores.tool_delivery(id,"report-call").await.unwrap(),
        "turn":stores.completed_turn(id,"fixture-turn").await.unwrap(),
    })).unwrap()).unwrap();
}
