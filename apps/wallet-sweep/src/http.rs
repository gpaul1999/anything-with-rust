//! HTTP client dùng chung: các request tới cùng 1 dịch vụ được giãn cách theo `Throttle`,
//! gặp 429 / 5xx / lỗi mạng thì chờ rồi thử lại.

use anyhow::{Result, anyhow};
use reqwest::{RequestBuilder, StatusCode};
use std::time::Duration;
use tokio::sync::Mutex;
use tokio::time::{Instant, sleep};

const MAX_ATTEMPTS: u32 = 8;
const MAX_BACKOFF: Duration = Duration::from_secs(60);

/// Các request đi qua cùng 1 `Throttle` cách nhau ít nhất `interval`.
pub struct Throttle {
    interval: Duration,
    next: Mutex<Instant>,
}

impl Throttle {
    pub fn per_second(rps: f64) -> Self {
        Throttle {
            interval: Duration::from_secs_f64(1.0 / rps),
            next: Mutex::new(Instant::now()),
        }
    }

    pub async fn wait(&self) {
        let mut next = self.next.lock().await;
        let now = Instant::now();
        if *next > now {
            sleep(*next - now).await;
        }
        *next = Instant::now() + self.interval;
    }

    /// Bị 429: đẩy lượt kế tiếp của mọi request dùng chung throttle này ra sau `delay`.
    async fn pause(&self, delay: Duration) {
        let mut next = self.next.lock().await;
        let until = Instant::now() + delay;
        if *next < until {
            *next = until;
        }
    }
}

pub fn client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .timeout(Duration::from_secs(60))
        .user_agent("wallet-sweep/0.1")
        .build()?)
}

/// Gửi request, thử lại khi gặp lỗi tạm thời. Trả về status + body cho mọi status khác
/// (kể cả 4xx) để nơi gọi tự diễn giải.
pub async fn send(
    throttle: &Throttle,
    build: impl Fn() -> RequestBuilder,
) -> Result<(StatusCode, String)> {
    let mut backoff = Duration::from_secs(1);
    let mut last_err = String::new();
    for _ in 0..MAX_ATTEMPTS {
        throttle.wait().await;
        match build().send().await {
            Ok(resp) => {
                let status = resp.status();
                let retry_after = resp
                    .headers()
                    .get(reqwest::header::RETRY_AFTER)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.parse::<u64>().ok())
                    .map(Duration::from_secs);
                let body = resp.text().await.unwrap_or_default();
                if status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
                    last_err = format!("HTTP {status}: {}", truncate(&body, 200));
                    let delay = retry_after.unwrap_or(backoff).min(MAX_BACKOFF);
                    throttle.pause(delay).await;
                } else {
                    return Ok((status, body));
                }
            }
            Err(e) => {
                last_err = e.to_string();
                sleep(backoff).await;
            }
        }
        backoff = (backoff * 2).min(MAX_BACKOFF);
    }
    Err(anyhow!("hết {MAX_ATTEMPTS} lần thử: {last_err}"))
}

pub fn truncate(s: &str, max: usize) -> &str {
    match s.char_indices().nth(max) {
        Some((i, _)) => &s[..i],
        None => s,
    }
}
