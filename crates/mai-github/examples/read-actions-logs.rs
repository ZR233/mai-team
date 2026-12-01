//! 真实 API 验证入口：token 只从 stdin 读取，不放进 argv、日志或产物。
use std::io::Read;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args()
        .nth(1)
        .ok_or("需要 Actions 日志 API 路径")?;
    let target = mai_github::ActionsLogTarget::parse(&path)?.ok_or("不是 Actions 日志路径")?;
    let mut token = String::new();
    std::io::stdin().read_to_string(&mut token)?;
    let client = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .build()?;
    let output =
        mai_github::read_actions_log(&client, "https://api.github.com", token.trim(), &target)
            .await?;
    print!("{output}");
    Ok(())
}
