use axum::{extract::Request, middleware::Next, response::Response};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
static PUSH: [[AtomicU64; 4]; 2] = [const { [const { AtomicU64::new(0) }; 4] }; 2];
pub fn push(ntfy: bool, outcome: usize) {
    PUSH[usize::from(ntfy)][outcome].fetch_add(1, Relaxed);
}
static REQUESTS: AtomicU64 = AtomicU64::new(0);
static ERRORS: AtomicU64 = AtomicU64::new(0);
static ELAPSED: AtomicU64 = AtomicU64::new(0);
static INFLIGHT: AtomicU64 = AtomicU64::new(0);
struct Active;
impl Drop for Active {
    fn drop(&mut self) {
        INFLIGHT.fetch_sub(1, Relaxed);
    }
}
pub async fn record(req: Request, next: Next) -> Response {
    let start = std::time::Instant::now();
    INFLIGHT.fetch_add(1, Relaxed);
    let _active = Active;
    let res = next.run(req).await;
    REQUESTS.fetch_add(1, Relaxed);
    if res.status().is_server_error() {
        ERRORS.fetch_add(1, Relaxed);
    }
    ELAPSED.fetch_add(start.elapsed().as_micros() as u64, Relaxed);
    res
}
pub async fn metrics(axum::extract::State(app): axum::extract::State<crate::Shared>) -> String {
    let mut output = format!(
        "tg_process_id {}\ntg_requests_total {}\ntg_http_5xx_total {}\ntg_http_elapsed_microseconds_total {}\ntg_inflight {}\ntg_db_connections {}\ntg_db_idle {}\ntg_waiters {}\n",
        std::process::id(),
        REQUESTS.load(Relaxed),
        ERRORS.load(Relaxed),
        ELAPSED.load(Relaxed),
        INFLIGHT.load(Relaxed),
        app.db.size(),
        app.db.num_idle(),
        4096 - app.waiting.available_permits()
    );
    for (i, provider) in ["fcm", "ntfy"].iter().enumerate() {
        for (j, status) in ["accepted", "invalid", "deferred", "exhausted"]
            .iter()
            .enumerate()
        {
            output.push_str(&format!(
                "tg_push_total{{provider=\"{provider}\",status=\"{status}\"}} {}\n",
                PUSH[i][j].load(Relaxed)
            ));
        }
    }
    output
}
