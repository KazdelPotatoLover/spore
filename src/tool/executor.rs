use futures_util::{StreamExt, stream::FuturesOrdered};

use super::{ToolCall, ToolResult, Tools};

/// 只并行明确独立的连续调用；其他调用构成顺序屏障。
pub(crate) async fn batch(
    tools: &impl Tools,
    mut calls: &[ToolCall],
    permits: &std::sync::Arc<tokio::sync::Semaphore>,
) -> Vec<ToolResult> {
    let invoke = |call| async move {
        let call: &ToolCall = call;
        let permit = permits
            .clone()
            .acquire_owned()
            .await
            .expect("运行时持有工具池");
        #[cfg(feature = "console")]
        let event = crate::kernel::monitor::tool_started(
            tools
                .definitions()
                .iter()
                .find(|def| def.name == call.name)
                .map_or("未授权工具", |def| def.name),
        );
        let result = tools.invoke_permitted(call, permit).await;
        #[cfg(feature = "console")]
        if let Some(id) = event {
            crate::kernel::monitor::tool_finished(id, result.outcome.is_ok());
        }
        result
    };
    let mut results = Vec::with_capacity(calls.len());
    while let Some(first) = calls.first() {
        let count = calls
            .iter()
            .take_while(|call| tools.independent(call))
            .count();
        if count == 0 {
            results.push(invoke(first).await);
            calls = &calls[1..];
        } else {
            let mut pending = FuturesOrdered::new();
            for call in &calls[..count] {
                if pending.len() == 4 {
                    results.push(pending.next().await.unwrap());
                }
                pending.push_back(invoke(call));
            }
            while let Some(result) = pending.next().await {
                results.push(result);
            }
            calls = &calls[count..];
        }
    }
    results
}
