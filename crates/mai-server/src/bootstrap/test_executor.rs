//! 启动测试仅模拟 helper 的握手与物理工作区校验。业务工具的测试使用真实 helper。

use serde_json::json;
use tokio::net::TcpListener;

pub(super) async fn listen() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((io, _)) = listener.accept().await {
            tokio::spawn(async move {
                let Ok(mut connection) = h2::server::handshake(io).await else {
                    return;
                };
                while let Some(Ok((request, mut reply))) = connection.accept().await {
                    tokio::spawn(async move {
                        let (parts, mut body) = request.into_parts();
                        let value = match parts.uri.path() {
                            "/hello" => json!({
                                "wire": pl_remote_helper::EXECUTOR_WIRE_VERSION,
                                "build": "fixture",
                                "supervised": true,
                                "target": {
                                    "os": "linux", "arch": "x86_64", "home": null,
                                    "initial_directory": "/workspace", "shell": "/bin/sh"
                                }
                            }),
                            "/fs/metadata" => {
                                let mut bytes = Vec::new();
                                while let Some(Ok(chunk)) = body.data().await {
                                    bytes.extend_from_slice(&chunk);
                                    let _ = body.flow_control().release_capacity(chunk.len());
                                }
                                assert_eq!(
                                    serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
                                    json!({ "Canonicalize": "/workspace" })
                                );
                                json!({ "Canonical": "/workspace" })
                            }
                            path => panic!("启动测试收到未知 helper 请求 {path}"),
                        };
                        if let Ok(mut stream) = reply.send_response(http::Response::new(()), false)
                        {
                            let _ =
                                stream.send_data(serde_json::to_vec(&value).unwrap().into(), true);
                        }
                    });
                }
            });
        }
    });
    port
}
