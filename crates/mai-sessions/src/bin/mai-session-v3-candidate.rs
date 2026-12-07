//! 只接受显式路径的离线候选工具；不会安装候选，也不加载产品配置。
use mai_sessions::maintenance::{V3CandidateRequest, prepare_v3_candidate};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.len() != 4 {
        return Err("用法：mai-session-v3-candidate <静止Agent目录> <静止资源根> <Agent UUID> <不存在的候选根>".into());
    }
    let report = prepare_v3_candidate(&V3CandidateRequest {
        source_agent: args[0].clone().into(),
        source_resources: args[1].clone().into(),
        agent_id: args[2].parse()?,
        output: args[3].clone().into(),
    })?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}
