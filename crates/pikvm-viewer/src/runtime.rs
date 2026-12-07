//! The tokio runtime that hosts the kvmd sessions.

/// Multi-thread runtime with two workers.
pub fn start_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .thread_name("kvmd")
        .build()
        .expect("tokio runtime")
}
