//! T29：临时项目的普通 Maintainer 在活动轮次中保留旧租约，排队输入从新绑定读取。

#[path = "race/invariants.rs"]
mod invariants;
#[path = "race/references.rs"]
mod references;
#[path = "race/support.rs"]
mod support;

use mai_protocol::ProjectReferenceConfiguration;
use serde_json::json;

use crate::error::{Result, error};
use crate::evidence::Evidence;
use crate::fixtures;
use crate::host::RuntimeHost;
use crate::probe::{self, Probe, ProbeCall, Watch};

use super::support::ProjectHandles;

/// 检查活动轮、应用收据及两个轮次各自的真实工具结果。失败后仍尝试还原原配置。
pub async fn scenario(
    host: &RuntimeHost,
    handles: &ProjectHandles,
    evidence: &mut Evidence,
) -> Result<()> {
    let original = references::configuration(host, handles.project).await?;
    let fixed_before = invariants::fixed_project_snapshot(host).await?;
    evidence.fact("t29.original_configuration", json!(&original));
    evidence.fact("t29.fixed_projects_before", json!(&fixed_before));

    let executed = exercise_switch(host, handles, &original, evidence).await;
    let restored = references::restore(host, handles, &original, evidence).await;
    evidence.fact(
        "t29.outcomes",
        json!({
            "execute": format!("{executed:?}"),
            "restore": format!("{restored:?}"),
        }),
    );
    restored?;
    let restored_config = references::configuration(host, handles.project).await?;
    let fixed_after = invariants::fixed_project_snapshot(host).await?;
    evidence.fact("t29.fixed_projects_after", json!(&fixed_after));
    evidence.check(
        "t29.original_configuration_restored",
        restored_config.bindings == original.bindings,
        "临时项目的原始参考配置已还原",
        format!("还原后的绑定与原配置不符：{:?}", restored_config.bindings),
    );
    evidence.check(
        "t29.fixed_projects_unchanged",
        fixed_before == fixed_after,
        "固定 A/B 项目的配置、绑定和容器身份保持一致",
        "临时项目的应用影响了固定 A/B 项目",
    );
    executed
}

async fn exercise_switch(
    host: &RuntimeHost,
    handles: &ProjectHandles,
    original: &ProjectReferenceConfiguration,
    evidence: &mut Evidence,
) -> Result<()> {
    let agent = handles.maintainer;
    let summary = support::bounded(host, "t29_maintainer_summary", host.agent(agent)).await?;
    if summary.project_id != Some(handles.project) {
        return Err(error(
            "t29_maintainer_project_mismatch",
            "Maintainer 未归属 T18 创建的临时项目",
        ));
    }
    let before = support::bounded(
        host,
        "t29_original_binding",
        host.store.reference_binding(agent),
    )
    .await?
    .ok_or_else(|| {
        error(
            "t29_original_binding_missing",
            "Maintainer 缺少已发布的原始参考绑定",
        )
    })?;
    let tag = probe::run_tag();
    let old_alias = fixtures::ALIAS_PRIVATE;
    let new_alias = "private-fixture-t29";
    let paths = [old_alias, new_alias]
        .map(|alias| format!("{}/README.md", fixtures::container_path(alias)));
    let target_bindings = references::retarget(original, old_alias, new_alias)?;
    let old = Probe::new(
        format!("t29-active-{tag}"),
        paths
            .iter()
            .map(|path| ProbeCall::new("read_file", json!({ "path": path })))
            .collect(),
    )
    .with_provider_delay(support::PROVIDER_DELAY_SECS);
    let queued = Probe::new(
        format!("t29-queued-{tag}"),
        paths
            .iter()
            .map(|path| ProbeCall::new("read_file", json!({ "path": path })))
            .collect(),
    );

    let active_input =
        support::bounded(host, "t29_submit_active", probe::send(host, agent, &old)).await?;
    let limit = support::turn_limit(host);
    probe::watch(host, agent, &active_input, Watch::Active, limit).await?;
    let saved =
        references::save_and_apply(host, handles.project, original.revision, target_bindings)
            .await?;
    evidence.fact("t29.apply_requested", json!(&saved));
    let queued_input =
        support::bounded(host, "t29_submit_queued", probe::send(host, agent, &queued)).await?;
    let active_state = support::bounded(
        host,
        "t29_active_state",
        probe::snapshot(host, agent, &active_input),
    )
    .await?;
    let queued_state = support::bounded(
        host,
        "t29_queued_state",
        probe::snapshot(host, agent, &queued_input),
    )
    .await?;
    if active_state.state != "running" {
        return Err(error(
            "t29_activity_window_closed",
            "受理排队输入前，旧轮次已离开活动窗口",
        ));
    }
    evidence.check(
        "t29.queued_waits_during_old_execution",
        matches!(queued_state.state.as_str(), "queued" | "not_started"),
        "旧轮次活动期间已受理的新输入仍在等待",
        format!("旧轮次活动期间排队输入状态为 {}", queued_state.state),
    );

    let old_terminal = probe::watch(host, agent, &active_input, Watch::Terminal, limit).await?;
    let old_read = probe::collect(host, agent, &old, &active_input, old_terminal).await?;
    evidence.fact("t29.old_lease_read", json!(&old_read));
    evidence.check(
        "t29.active_turn_reads_old_lease",
        old_read.turn_state == "completed"
            && old_read
                .call(0)
                .is_some_and(|call| call.success == Some(true))
            && old_read
                .call(1)
                .is_some_and(|call| call.success == Some(false)),
        "旧轮次在原挂载中读到旧别名，新别名仍不可读",
        format!("旧轮次没有保留原参考视图：{:?}", old_read.calls),
    );

    references::wait_applied(
        host,
        handles.project,
        saved.configuration.revision,
        evidence,
    )
    .await?;
    let after = support::bounded(host, "t29_new_binding", host.store.reference_binding(agent))
        .await?
        .ok_or_else(|| {
            error(
                "t29_new_binding_missing",
                "Maintainer 缺少已发布的新参考绑定",
            )
        })?;
    let mounts = support::bounded(
        host,
        "t29_new_reference_targets",
        host.reference_targets(agent),
    )
    .await?;
    evidence.fact(
        "t29.bindings",
        json!({ "before": &before, "after": &after, "mounts": &mounts }),
    );
    evidence.check(
        "t29.physical_generation_switched",
        before.container_id != after.container_id
            && before.generation != after.generation
            && after.applied_revision == saved.configuration.revision
            && mounts.contains(&fixtures::container_path(new_alias))
            && !mounts.contains(&fixtures::container_path(old_alias)),
        "真实容器已换代，并发布新修订的参考挂载",
        format!("应用后容器身份、generation、修订或挂载不匹配：{mounts:?}"),
    );

    let queued_terminal = probe::watch(host, agent, &queued_input, Watch::Terminal, limit).await?;
    let new_read = probe::collect(host, agent, &queued, &queued_input, queued_terminal).await?;
    evidence.fact("t29.new_lease_read", json!(&new_read));
    evidence.check(
        "t29.queued_turn_reads_new_lease",
        new_read.turn_state == "completed"
            && new_read.turn_id != old_read.turn_id
            && new_read
                .call(0)
                .is_some_and(|call| call.success == Some(false))
            && new_read
                .call(1)
                .is_some_and(|call| call.success == Some(true)),
        "另一轮实际读取新别名，旧别名已不可读",
        format!("排队输入没有从新参考视图读取：{:?}", new_read.calls),
    );
    Ok(())
}
