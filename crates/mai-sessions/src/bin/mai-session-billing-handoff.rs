//! 显式停服账本接续；不会加载配置或启动服务。

#[cfg(target_os = "linux")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use mai_sessions::maintenance::{BillingHandoff, BillingHandoffDirection, handoff_billing};
    use std::{io::Write, path::Path};

    const USAGE: &str = "用法：停服后执行 mai-session-billing-handoff <forward|restore> <绝对数据目录>；restore 仅用于反向接续本次已改名的账本";
    let mut args = std::env::args_os().skip(1);
    let action = args.next().ok_or(USAGE)?;
    if action == "--help" || action == "-h" {
        println!("{USAGE}");
        return Ok(());
    }
    let root = args.next().ok_or(USAGE)?;
    if args.next().is_some() {
        return Err(USAGE.into());
    }
    let direction = match action.to_str() {
        Some("forward") => BillingHandoffDirection::Forward,
        Some("restore") => BillingHandoffDirection::Restore,
        _ => return Err(USAGE.into()),
    };
    let report = handoff_billing(Path::new(&root), direction)?;
    let mut out = std::io::stdout().lock();
    writeln!(out, "{}", serde_json::to_string(&report)?)?;
    out.flush()?;
    if matches!(
        report,
        BillingHandoff::Renamed {
            directory_synced: false,
            ..
        }
    ) {
        return Err("已改名但目录同步未确认；以上路径为本轮完成项，不要继续启动".into());
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn main() -> std::process::ExitCode {
    eprintln!("账本接续只支持 Linux 的无覆盖原子改名");
    std::process::ExitCode::FAILURE
}
