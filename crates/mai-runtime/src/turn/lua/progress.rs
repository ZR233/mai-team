use any_agent::{model::ToolProgressUpdate, thread::TaskAccess};
use std::{future::Future, sync::Arc};
use tokio::sync::watch;

const PRINTS: &str = "lua-print";

/// 观察任务只活在当前 Lua Program 中，不能拖延已结束的 Program。
pub(super) async fn drive<F: Future>(
    program: F,
    previews: watch::Receiver<Arc<str>>,
    tasks: &TaskAccess,
) -> F::Output {
    tokio::pin!(program);
    tokio::select! {
        biased;
        result = &mut program => result,
        () = report(previews, tasks) => program.await,
    }
}

async fn report(mut previews: watch::Receiver<Arc<str>>, tasks: &TaskAccess) {
    let mut delivered: Arc<str> = Arc::from("");
    while previews.changed().await.is_ok() {
        let latest = previews.borrow_and_update().clone();
        let update = match latest.strip_prefix(delivered.as_ref()) {
            Some("") => continue,
            Some(appended) => ToolProgressUpdate::append(PRINTS, Arc::from(appended)),
            None => ToolProgressUpdate::replace(PRINTS, latest.clone()),
        };
        if let Err(error) = tasks.report_output(update).await {
            tracing::debug!(%error, "Lua preview observer stopped");
            return;
        }
        delivered = latest;
    }
}
