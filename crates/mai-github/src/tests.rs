use std::io::{Cursor, Write};

use pretty_assertions::assert_eq;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::*;

#[test]
fn log_endpoints_have_explicit_formats_and_validate_ids() {
    let cases = [
        ("/repos/o/r/actions/jobs/42/logs", ActionsLogFormat::Text),
        (
            "/repos/o/r/actions/jobs/42/steps/3/logs",
            ActionsLogFormat::Text,
        ),
        ("/repos/o/r/actions/runs/43/logs", ActionsLogFormat::Zip),
        (
            "/repos/o/r/actions/runs/43/attempts/2/logs",
            ActionsLogFormat::Zip,
        ),
    ];
    for (path, format) in cases {
        let target = ActionsLogTarget::parse(path).unwrap().unwrap();
        assert_eq!((target.path(), target.format()), (path, format));
    }
    for path in ["/repos/o/r/pulls/1", "/repos/o/r/actions/jobs/42"] {
        assert_eq!(ActionsLogTarget::parse(path).unwrap(), None);
    }
    for path in [
        "/repos/o/r/actions/jobs/0/logs",
        "/repos/o/r/actions/runs/bad/logs",
        "/repos/o/r/actions/jobs/1/logs?download=1",
        "/repos/../r/actions/jobs/1/logs",
    ] {
        assert!(matches!(
            ActionsLogTarget::parse(path),
            Err(ActionsLogError::InvalidEndpoint)
        ));
    }
}

fn zip_bytes(files: &[(&str, &str)]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, text) in files {
        writer
            .start_file(
                *name,
                zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Deflated),
            )
            .unwrap();
        writer.write_all(text.as_bytes()).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

async fn response(content_type: &str, body: Vec<u8>) -> reqwest::Response {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let header = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        body.len()
    );
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        request_headers(&mut socket).await;
        socket.write_all(header.as_bytes()).await.unwrap();
        let _ = socket.write_all(&body).await;
    });
    reqwest::get(format!("http://{address}/logs"))
        .await
        .unwrap()
}

async fn request_headers(stream: &mut tokio::net::TcpStream) -> String {
    let mut headers = Vec::new();
    loop {
        let mut chunk = [0; 1024];
        let count = stream.read(&mut chunk).await.unwrap();
        assert!(count > 0, "测试请求的头部必须完整");
        headers.extend_from_slice(&chunk[..count]);
        assert!(headers.len() <= 16 * 1024, "测试请求头部超限");
        if headers.windows(4).any(|end| end == b"\r\n\r\n") {
            return String::from_utf8(headers).unwrap().to_ascii_lowercase();
        }
    }
}

#[tokio::test]
async fn plain_text_and_zip_keep_the_full_log_evidence() {
    let plain = "中文回归 PASSED\nsecond line\n";
    assert_eq!(
        reader::decode(
            response("text/plain; charset=utf-8", plain.as_bytes().to_vec()).await,
            ActionsLogFormat::Text,
            1024
        )
        .await
        .unwrap(),
        plain
    );
    let zipped = zip_bytes(&[
        ("job/1_build.txt", "case FOUND\n"),
        ("job/2_test.txt", "case PASSED\n"),
    ]);
    assert_eq!(
        reader::decode(
            response("application/zip", zipped).await,
            ActionsLogFormat::Zip,
            4096
        )
        .await
        .unwrap(),
        "===== job/1_build.txt =====\ncase FOUND\n\n===== job/2_test.txt =====\ncase PASSED\n\n"
    );
}

#[tokio::test]
async fn declared_download_limit_and_expansion_limit_are_hard_failures() {
    assert!(matches!(
        reader::decode(
            response("text/plain", vec![b'x'; 65]).await,
            ActionsLogFormat::Text,
            64
        )
        .await,
        Err(ActionsLogError::TooLarge { limit: 64 })
    ));
    let zipped = zip_bytes(&[("bomb.txt", &"x".repeat(8192))]);
    assert!(zipped.len() < 512);
    assert!(matches!(
        reader::decode(
            response("application/zip", zipped).await,
            ActionsLogFormat::Zip,
            512
        )
        .await,
        Err(ActionsLogError::TooLarge { limit: 512 })
    ));
}

#[tokio::test]
async fn chunked_download_cannot_bypass_the_byte_limit() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        request_headers(&mut stream).await;
        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n4\r\n1234\r\n4\r\n5678\r\n0\r\n\r\n").await;
    });
    let response = reqwest::get(format!("http://{address}")).await.unwrap();
    assert!(matches!(
        reader::decode(response, ActionsLogFormat::Text, 6).await,
        Err(ActionsLogError::TooLarge { limit: 6 })
    ));
}

#[tokio::test]
async fn invalid_json_binary_and_corrupt_archives_are_not_converted_to_success() {
    assert!(matches!(
        reader::decode(
            response("application/json", b"{\"error\":\"not logs\"}".to_vec()).await,
            ActionsLogFormat::Text,
            1024
        )
        .await,
        Err(ActionsLogError::ContentType(_))
    ));
    assert!(matches!(
        reader::decode(
            response("text/plain", vec![255]).await,
            ActionsLogFormat::Text,
            1024
        )
        .await,
        Err(ActionsLogError::Utf8(_))
    ));
    assert!(
        reader::decode(
            response("application/zip", b"PK bad archive".to_vec()).await,
            ActionsLogFormat::Zip,
            1024
        )
        .await
        .is_err()
    );
    let zipped = zip_bytes(&[("../escape.txt", "no")]);
    assert!(matches!(
        reader::decode(
            response("application/zip", zipped).await,
            ActionsLogFormat::Zip,
            4096
        )
        .await,
        Err(ActionsLogError::ArchiveEntry)
    ));
}

#[tokio::test]
async fn signed_redirect_is_followed_without_forwarding_project_credentials() {
    let destination = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let source = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = source.local_addr().unwrap();
    let destination_address = destination.local_addr().unwrap();
    let source_task = tokio::spawn(async move {
        let (mut stream, _) = source.accept().await.unwrap();
        let request = request_headers(&mut stream).await;
        assert!(request.contains("authorization: bearer project-secret"));
        let header = format!(
            "HTTP/1.1 302 Found\r\nlocation: http://{destination_address}/signed?signature=private\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
        );
        stream.write_all(header.as_bytes()).await.unwrap();
    });
    let destination_task = tokio::spawn(async move {
        let (mut stream, _) = destination.accept().await.unwrap();
        let request = request_headers(&mut stream).await;
        assert!(!request.contains("authorization:"));
        stream.write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\ncontent-length: 7\r\nconnection: close\r\n\r\nPASSED\n").await.unwrap();
    });
    let target = ActionsLogTarget::parse("/repos/o/r/actions/jobs/1/logs")
        .unwrap()
        .unwrap();
    assert_eq!(
        read_actions_log(
            &reqwest::Client::new(),
            &format!("http://{address}"),
            "project-secret",
            &target
        )
        .await
        .unwrap(),
        "PASSED\n"
    );
    source_task.await.unwrap();
    destination_task.await.unwrap();
}
