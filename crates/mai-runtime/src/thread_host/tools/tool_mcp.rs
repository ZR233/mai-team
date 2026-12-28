//! 将 Agent 的冻结 MCP 租约和持久媒体端口绑定到独立工具。

use std::{fmt::Debug, sync::Arc};

use any_agent::binding::{CallContext, Registration, ToolError, ToolOutput, prepare_native_tool};
use any_agent::context::{ContextContent, OpaquePayload, ResourceReference};
use any_agent::tool::opaque::{RuntimeTool, ToolAuthorization};
use any_agent::{Tool, ToolDefinition, TypedTool};
use pl_model::completion::{AttachmentModality, tool_projection};
use pl_tool_mcp::{
    list_resource_templates::ListMcpResourceTemplates,
    list_resources::ListMcpResources,
    read_resource::ReadMcpResource,
    support::{Content, FrozenMcpLease, McpContext, McpError, McpOutput, Observed, ResultKind},
    tool::McpTool,
};
use pl_tool_media_support::{ImageOutputLimits, Media, MediaHost, MediaKind, Retained};

use crate::mcp::{ContainerMcpRuntime, McpLease};
use crate::thread_resources::{MaiResourceStore, MaiResourceStoreError, thread_resources_root};
use crate::{AgentRuntime, Result, RuntimeError};

type McpMedia = Vec<ContextContent>;
type ToolResult<T> = std::result::Result<T, ToolError>;

pub(super) async fn registrations(
    runtime: &Arc<AgentRuntime>,
    mcp: &ContainerMcpRuntime,
) -> Result<McpThreadTools> {
    let lease = mcp.acquire_turn_lease().await?;
    let active_servers = lease.server_ids().cloned().collect();
    let media = Arc::new(MaiToolMediaHost {
        store: MaiResourceStore::new(thread_resources_root(&runtime.artifact_files_root)),
    });
    let authorization = lease.authorization();
    let mut registrations = Vec::new();
    for descriptor in lease.tools() {
        let tool = McpTool::new(lease.clone(), &descriptor.exposed_name, media.clone())
            .map_err(invalid)?;
        let allow_programmatic = descriptor.output_schema.is_some()
            && matches!(
                descriptor.server_id.as_str(),
                "zhipu_search" | "zhipu_reader" | "zhipu_zread" | "zhipu_vision"
            );
        registrations.push(register(
            RuntimeTool::new(DynamicMcp(tool)),
            &authorization,
            allow_programmatic,
        )?);
    }
    if !lease.resource_server_ids().is_empty() {
        registrations.push(resource_tool(
            ListMcpResources::new(lease.clone()),
            &authorization,
        )?);
        registrations.push(resource_tool(
            ListMcpResourceTemplates::new(lease.clone()),
            &authorization,
        )?);
        registrations.push(resource_tool(
            ReadMcpResource::new(lease, media),
            &authorization,
        )?);
    }
    Ok(McpThreadTools {
        active_servers,
        registrations,
    })
}

pub(super) struct McpThreadTools {
    pub(super) active_servers: Vec<String>,
    pub(super) registrations: Vec<Registration>,
}

fn register(
    tool: RuntimeTool,
    authorization: &ToolAuthorization,
    allow_programmatic: bool,
) -> Result<Registration> {
    Registration::prepare(
        tool.definition().name().to_owned(),
        tool.definition().clone(),
        allow_programmatic,
    )
    .map(|prepared| {
        prepared
            .attach(tool)
            .with_exposure(any_agent::tool::opaque::ToolExposure::Program {
                parallel: allow_programmatic,
            })
            .with_presentation_contract(any_agent::model::ToolPresentationContract::new(
                "mcp.call@1",
            ))
            .with_authorization(authorization.clone())
    })
    .map_err(invalid)
}

struct DynamicMcp(McpTool<McpLease, MaiToolMediaHost>);

impl Tool for DynamicMcp {
    type Input = OpaquePayload;
    type Context = CallContext;
    type Output = ToolOutput;
    type Error = ToolError;

    fn definition(&self) -> &ToolDefinition {
        self.0.definition()
    }

    async fn execute(&self, input: OpaquePayload, call: CallContext) -> ToolResult<ToolOutput> {
        if input.format() != "application/json" || input.version() != 1 {
            return Err(ToolError::new(invalid("unsupported argument encoding")));
        }
        let context = project_call(call)?;
        self.0
            .execute(input.content().to_owned(), (context, None))
            .await
            .map(project_output)
            .map_err(project_error)
    }

    async fn close(&self) -> ToolResult<()> {
        self.0.close().await.map_err(project_error)
    }
}

fn resource_tool<T, P>(tool: T, authorization: &ToolAuthorization) -> Result<Registration>
where
    T: TypedTool<Context = McpContext, Output = McpOutput<P>, Error = McpError<P>>,
    P: IntoMcpContext,
{
    let prepared = prepare_native_tool::<ResourceTool<T>>()
        .and_then(|tool| tool.with_output_schema(serde_json::json!({"type": "object"})))
        .map_err(invalid)?;
    let runtime = RuntimeTool::new(prepared.attach(ResourceTool(tool)));
    register(runtime, authorization, true)
}

struct ResourceTool<T>(T);

impl<T, P> TypedTool for ResourceTool<T>
where
    T: TypedTool<Context = McpContext, Output = McpOutput<P>, Error = McpError<P>>,
    P: IntoMcpContext,
{
    const NAME: &'static str = T::NAME;
    const DESCRIPTION: &'static str = T::DESCRIPTION;
    type Args = T::Args;
    type Context = CallContext;
    type Output = ToolOutput;
    type Error = ToolError;

    async fn execute(&self, input: Self::Args, call: CallContext) -> ToolResult<ToolOutput> {
        self.0
            .execute(input, project_call(call)?)
            .await
            .map(project_output)
            .map_err(project_error)
    }

    async fn close(&self) -> ToolResult<()> {
        self.0.close().await.map_err(project_error)
    }
}

/// 两类独立 MCP 执行器分别返回纯文本或宿主已经保留的媒体。
trait IntoMcpContext: Debug + Send + Sync + 'static {
    fn into_mcp_context(self) -> McpMedia;
}

impl IntoMcpContext for () {
    fn into_mcp_context(self) -> McpMedia {
        Vec::new()
    }
}

impl IntoMcpContext for McpMedia {
    fn into_mcp_context(self) -> McpMedia {
        self
    }
}

fn project_call(call: CallContext) -> ToolResult<McpContext> {
    let image_limits = call
        .model_projection
        .as_ref()
        .map(|payload| {
            if payload.format() != tool_projection::FORMAT
                || payload.version() != tool_projection::VERSION
            {
                return Err(ToolError::new(invalid("unsupported model tool projection")));
            }
            let projection: tool_projection::ToolProjection =
                serde_json::from_str(payload.content()).map_err(ToolError::new)?;
            Ok(projection.image.map(|limits| ImageOutputLimits {
                max_count: limits.max_count,
                max_bytes: limits.max_bytes,
                max_total_bytes: limits.max_total_bytes,
                max_width: limits.max_width,
                max_height: limits.max_height,
                media_types: limits.media_types,
            }))
        })
        .transpose()?
        .flatten();
    Ok(McpContext {
        image_limits,
        cancellation: call.cancellation,
    })
}

fn project_output<P: IntoMcpContext>(output: McpOutput<P>) -> ToolOutput {
    ToolOutput::new(output.into_result(|content| match content {
        Content::Text(text) => vec![ContextContent::Text { text: text.into() }],
        Content::Media(media) => media.into_mcp_context(),
    }))
}

fn project_error<P: IntoMcpContext>(error: McpError<P>) -> ToolError {
    let message = error.to_string();
    let mut source = match error.source.downcast::<ToolError>() {
        Ok(error) => *error,
        Err(source) => ToolError::new(std::io::Error::other(source)),
    };
    match error.observed {
        Some(Observed::Projected(output)) => source = source.with_output(project_output(output)),
        Some(Observed::Unarchived { protocol, kind }) => {
            let note =
                format!("MCP result was received, but resources could not be prepared: {message}");
            let output = match kind {
                ResultKind::Tool => project_output(McpOutput::<()> {
                    protocol,
                    content: vec![Content::Text(note)],
                    kind,
                }),
                ResultKind::Resources => ToolOutput::text(note).with_details(protocol),
            };
            source = source.with_output(output);
        }
        None => {}
    }
    source
}

/// mai 的 MCP 媒体保留端口。
#[derive(Debug)]
struct MaiToolMediaHost {
    store: MaiResourceStore,
}

impl MediaHost for MaiToolMediaHost {
    type Reference = ResourceReference;
    type Projection = Vec<ContextContent>;
    type Error = ToolError;

    async fn retain(
        &self,
        media: Media,
    ) -> std::result::Result<Retained<Self::Reference, Self::Projection>, ToolError> {
        let Media {
            kind,
            bytes,
            media_type,
            model_image,
        } = media;
        // 原始字节始终保留；身份只来自字节摘要，media type 只进入返回引用。
        let reference = self
            .store
            .retain_bytes(bytes.clone(), &media_type)
            .await
            .map_err(MaiResourceStoreError::tool_error)?;
        let context = match model_image {
            Some(image) => {
                // 图像只有在字节与 MIME 都未变化时才复用同一对象，否则把模型投影单独保留；投影的
                // attachment 编码由 PL 提供，这里不复制它的媒体编码逻辑。
                let projected =
                    if image.media_type == media_type && image.bytes.as_ref() == bytes.as_ref() {
                        reference.clone()
                    } else {
                        self.store
                            .retain_bytes(image.bytes, &image.media_type)
                            .await
                            .map_err(MaiResourceStoreError::tool_error)?
                    };
                vec![
                    pl_model::runtime::attachment_content(projected, AttachmentModality::Image)
                        .map_err(ToolError::new)?,
                ]
            }
            None => {
                let mut context = vec![ContextContent::Resource {
                    reference: reference.clone(),
                }];
                if matches!(kind, MediaKind::Image) {
                    context.push(ContextContent::Text {
                        text: Arc::from(
                            "Image retained as a resource; this prepared model does not advertise \
                             image input.",
                        ),
                    });
                }
                context
            }
        };
        MaiResourceStore::verify_bytes(&reference, &bytes)
            .map_err(MaiResourceStoreError::tool_error)?;
        Ok(Retained {
            reference,
            projection: context,
        })
    }
}

fn invalid(error: impl std::fmt::Display) -> RuntimeError {
    RuntimeError::InvalidInput(format!("MCP: {error}"))
}

#[cfg(test)]
mod tests {
    use any_agent::context::ResourceReader;
    use pl_tool_media_support::PreparedImage;
    use pretty_assertions::assert_eq;
    use tokio_util::sync::CancellationToken;

    use super::*;

    fn host_in(temp: &tempfile::TempDir) -> MaiToolMediaHost {
        MaiToolMediaHost {
            store: MaiResourceStore::new(thread_resources_root(temp.path())),
        }
    }

    #[tokio::test]
    async fn retains_blob_and_reports_its_declared_mime() {
        let temp = tempfile::tempdir().expect("isolated resource root");
        let host = host_in(&temp);
        let bytes: Arc<[u8]> = Arc::from(b"%PDF-1.7 mcp blob".to_vec());

        let retained = host
            .retain(Media {
                kind: MediaKind::Blob,
                bytes: Arc::clone(&bytes),
                media_type: "application/pdf".to_string(),
                model_image: None,
            })
            .await
            .expect("blob retained");

        assert_eq!(retained.reference.media_type(), "application/pdf");
        assert_eq!(retained.reference.byte_len(), bytes.len() as u64);
        MaiResourceStore::verify_bytes(&retained.reference, &bytes)
            .expect("reference binds the exact bytes");
        assert_eq!(
            retained.projection,
            vec![ContextContent::Resource {
                reference: retained.reference.clone(),
            }]
        );

        let read = ResourceReader::read(&host.store, retained.reference, CancellationToken::new())
            .await
            .expect("retained media reads back");
        assert_eq!(&read[..], &bytes[..]);
    }

    #[tokio::test]
    async fn image_without_a_model_projection_becomes_a_resource_with_a_note() {
        let temp = tempfile::tempdir().expect("isolated resource root");
        let host = host_in(&temp);
        let bytes: Arc<[u8]> = Arc::from(b"png bytes".to_vec());

        let retained = host
            .retain(Media {
                kind: MediaKind::Image,
                bytes,
                media_type: "image/png".to_string(),
                model_image: None,
            })
            .await
            .expect("image retained as a resource");

        assert_eq!(retained.projection.len(), 2);
        assert!(matches!(
            &retained.projection[0],
            ContextContent::Resource { reference } if reference == &retained.reference
        ));
        assert!(matches!(
            &retained.projection[1],
            ContextContent::Text { .. }
        ));
    }

    #[tokio::test]
    async fn image_model_projection_is_retained_as_a_pl_attachment() {
        let temp = tempfile::tempdir().expect("isolated resource root");
        let host = host_in(&temp);
        let original: Arc<[u8]> = Arc::from(b"raw mcp image bytes".to_vec());
        let projected: Arc<[u8]> = Arc::from(b"normalized model image".to_vec());

        let retained = host
            .retain(Media {
                kind: MediaKind::Image,
                bytes: Arc::clone(&original),
                media_type: "image/png".to_string(),
                model_image: Some(PreparedImage {
                    bytes: Arc::clone(&projected),
                    media_type: "image/png".to_string(),
                }),
            })
            .await
            .expect("image and projection retained");

        // 返回引用永远绑定原始字节；模型投影单独保留，两者可以不同。
        MaiResourceStore::verify_bytes(&retained.reference, &original)
            .expect("returned reference binds the original bytes");
        let ContextContent::Media { payload } = &retained.projection[0] else {
            panic!(
                "model projection must be an opaque attachment, got {:?}",
                retained.projection
            );
        };
        let attachment = pl_model::runtime::decode_attachment(payload)
            .expect("attachment projection decodes")
            .expect("mai emits the PL attachment projection");
        assert_eq!(attachment.modality, AttachmentModality::Image);
        assert_eq!(attachment.reference.media_type(), "image/png");
        MaiResourceStore::verify_bytes(&attachment.reference, &projected)
            .expect("projection is retained under its own digest");
        assert_ne!(
            attachment.reference, retained.reference,
            "different bytes must not share one identity"
        );
    }

    #[tokio::test]
    async fn unchanged_image_projection_reuses_the_single_object() {
        let temp = tempfile::tempdir().expect("isolated resource root");
        let host = host_in(&temp);
        let bytes: Arc<[u8]> = Arc::from(b"already-normalized".to_vec());

        let retained = host
            .retain(Media {
                kind: MediaKind::Image,
                bytes: Arc::clone(&bytes),
                media_type: "image/png".to_string(),
                model_image: Some(PreparedImage {
                    bytes: Arc::clone(&bytes),
                    media_type: "image/png".to_string(),
                }),
            })
            .await
            .expect("unchanged projection retained");

        let ContextContent::Media { payload } = &retained.projection[0] else {
            panic!(
                "model projection must be an opaque attachment, got {:?}",
                retained.projection
            );
        };
        let attachment = pl_model::runtime::decode_attachment(payload)
            .expect("attachment projection decodes")
            .expect("mai emits the PL attachment projection");
        assert_eq!(attachment.reference, retained.reference);

        let entries = std::fs::read_dir(temp.path().join("thread-resources"))
            .expect("resource root readable")
            .collect::<std::result::Result<Vec<_>, _>>()
            .expect("resource entries readable");
        assert_eq!(entries.len(), 1, "an unchanged projection adds no object");
    }

    #[tokio::test]
    async fn malformed_media_type_fails_without_writing() {
        let temp = tempfile::tempdir().expect("isolated resource root");
        let host = host_in(&temp);
        let error = host
            .retain(Media {
                kind: MediaKind::Blob,
                bytes: Arc::from(b"payload".to_vec()),
                media_type: "not-a-mime".to_string(),
                model_image: None,
            })
            .await
            .expect_err("a malformed MIME is refused");
        assert!(
            error
                .source
                .downcast_ref::<MaiResourceStoreError>()
                .is_some_and(|error| matches!(
                    error,
                    MaiResourceStoreError::UnsupportedMediaType(_)
                )),
            "{error:?}"
        );
    }
}
