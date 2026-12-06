use std::future::Future;
use std::sync::LazyLock;

/// The tokio runtime that database drivers, tunnels and file work run on, beside GPUI's own executor.
static RUNTIME: LazyLock<tokio::runtime::Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .thread_name("juiz-io")
        .enable_all()
        .build()
        .expect("failed to start the tokio runtime")
});

/// Runs `future` on the tokio runtime and returns a future GPUI can await for its output.
/// The output is `None` only if the task panicked.
pub fn spawn<F, T>(future: F) -> impl Future<Output = Option<T>> + 'static
where
    F: Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    let (sender, receiver) = tokio::sync::oneshot::channel();
    RUNTIME.spawn(async move {
        let _ = sender.send(future.await);
    });
    async move { receiver.await.ok() }
}

/// The runtime's handle, for code that has to start tasks without waiting for them.
pub fn handle() -> tokio::runtime::Handle {
    RUNTIME.handle().clone()
}
