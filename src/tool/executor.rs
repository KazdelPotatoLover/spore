use futures_util::{StreamExt, stream};

use super::{ToolCall, ToolResult, Tools};

/// 只并行明确独立的连续调用；其他调用构成顺序屏障。
pub(crate) async fn batch(
    tools: &impl Tools,
    mut calls: &[ToolCall],
    permits: &tokio::sync::Semaphore,
) -> Vec<ToolResult> {
    let invoke = |call| async move {
        let _permit = permits.acquire().await.expect("运行时持有工具池");
        tools.invoke(call).await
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
            let mut pending = stream::iter(&calls[..count]).map(invoke).buffered(4);
            while let Some(result) = pending.next().await {
                results.push(result);
            }
            calls = &calls[count..];
        }
    }
    results
}
