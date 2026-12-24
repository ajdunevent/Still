use std::future::Future;
use std::time::{Duration, Instant};

use still_rest::ApiError;

use crate::runtime;

const GIVE_UP_AFTER: Duration = Duration::from_secs(60);

struct AbortOnDrop(tokio::task::AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Tries for about a minute. Dropping the future cancels it.
pub async fn persist<T, F, Fut>(mut request: F) -> Result<T, ApiError>
where
    T: Send + 'static,
    F: FnMut() -> Fut + Send + 'static,
    Fut: Future<Output = Result<T, ApiError>> + Send + 'static,
{
    let task = runtime().spawn(async move {
        let started = Instant::now();
        let mut attempt = 0;
        loop {
            let limit = Duration::from_secs(10 + 5 * attempt);
            let error = match tokio::time::timeout(limit, request()).await {
                Ok(Err(ApiError::Unreachable(e))) => e,
                Ok(result) => return result,
                Err(_) => "timed out".to_string(),
            };
            let wait = Duration::from_secs(1 << attempt.min(3));
            if started.elapsed() + wait >= GIVE_UP_AFTER {
                return Err(ApiError::Unreachable(error));
            }
            eprintln!("[retry] attempt {} failed: {error}", attempt + 1);
            tokio::time::sleep(wait).await;
            attempt += 1;
        }
    });
    let _guard = AbortOnDrop(task.abort_handle());
    task.await.unwrap_or_else(|e| Err(ApiError::Unreachable(e.to_string())))
}
