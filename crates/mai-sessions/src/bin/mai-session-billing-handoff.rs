//! 显式停服账本接续；不会加载配置或启动服务。

#[cfg(target_os = "linux")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use mai_sessions::maintenance::{BillingHandoff, BillingHandoffDirection, handoff_billing};
    use std::{
        fs::File,
        io::{Read, Write},
        path::Path,
    };

    const USAGE: &str = "停服后执行：\n  mai-session-billing-handoff forward <绝对数据目录> > <本轮回执文件>\n  mai-session-billing-handoff restore <绝对数据目录> <本轮 forward 回执文件>";
    const MAX_RECEIPT_BYTES: u64 = 64 * 1024;
    let mut args = std::env::args_os().skip(1);
    let action = args.next().ok_or(USAGE)?;
    if action == "--help" || action == "-h" {
        println!("{USAGE}");
        return Ok(());
    }
    let root = args.next().ok_or(USAGE)?;
    let receipt: BillingHandoff;
    let direction = match (action.to_str(), args.next(), args.next()) {
        (Some("forward"), None, None) => BillingHandoffDirection::Forward,
        (Some("restore"), Some(path), None) => {
            let file = File::open(path)?;
            if !file.metadata()?.is_file() {
                return Err("接续回执必须是普通文件".into());
            }
            let mut bytes = Vec::new();
            file.take(MAX_RECEIPT_BYTES + 1).read_to_end(&mut bytes)?;
            if bytes.len() as u64 > MAX_RECEIPT_BYTES {
                return Err("接续回执超过大小限制".into());
            }
            receipt = serde_json::from_slice(&bytes).map_err(|_| "无效的接续 JSON 回执")?;
            BillingHandoffDirection::Restore(&receipt)
        }
        _ => return Err(USAGE.into()),
    };
    let report = handoff_billing(Path::new(&root), direction)?;
    let mut out = std::io::stdout().lock();
    writeln!(out, "{}", serde_json::to_string(&report)?)?;
    out.flush()?;
    if report.directory_sync_failed() {
        return Err("已改名但目录同步未确认；以上回执记录了实际移动，不要继续启动".into());
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn main() -> std::process::ExitCode {
    eprintln!("账本接续只支持 Linux 的无覆盖原子改名");
    std::process::ExitCode::FAILURE
}
