//! Giá USD từ DefiLlama coins API (miễn phí, không cần key).
//! Khoá giá: `coingecko:ethereum` cho native, `{defillama_chain}:{token}` cho token.

use crate::http::{self, Throttle};
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::collections::HashMap;

/// Số khoá giá mỗi request (giới hạn độ dài URL).
const BATCH: usize = 60;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Price {
    pub usd: f64,
    pub confidence: Option<f64>,
}

pub fn token_key(defillama_chain: &str, token: alloy_primitives::Address) -> String {
    format!("{defillama_chain}:{token:#x}")
}

#[derive(Deserialize)]
struct Resp {
    coins: HashMap<String, Coin>,
}

#[derive(Deserialize)]
struct Coin {
    price: f64,
    confidence: Option<f64>,
}

/// Khoá trả về được đưa về chữ thường để so với khoá đã gửi.
pub fn parse(body: &str) -> Result<HashMap<String, Price>> {
    let resp: Resp = serde_json::from_str(body).context("JSON DefiLlama không đúng dạng")?;
    Ok(resp
        .coins
        .into_iter()
        .map(|(k, c)| {
            (
                k.to_lowercase(),
                Price {
                    usd: c.price,
                    confidence: c.confidence,
                },
            )
        })
        .collect())
}

pub async fn fetch(
    client: &reqwest::Client,
    throttle: &Throttle,
    base: &str,
    keys: &[String],
) -> Result<HashMap<String, Price>> {
    let mut out = HashMap::new();
    let mut keys: Vec<String> = keys.iter().map(|k| k.to_lowercase()).collect();
    keys.sort();
    keys.dedup();
    for chunk in keys.chunks(BATCH) {
        let url = format!(
            "{}/prices/current/{}?searchWidth=6h",
            base.trim_end_matches('/'),
            chunk.join(",")
        );
        let (status, body) = http::send(throttle, || client.get(&url)).await?;
        if !status.is_success() {
            bail!("DefiLlama HTTP {status}: {}", http::truncate(&body, 200));
        }
        out.extend(parse(&body)?);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_prices_and_normalises_keys_to_lowercase() {
        let body = r#"{"coins":{
            "coingecko:ethereum":{"price":3000.5,"symbol":"ETH","timestamp":1,"confidence":0.99},
            "arbitrum:0xFd086bC7CD5C481DCC9C85ebE478A1C0b69FCbb9":{"decimals":6,"symbol":"USDT","price":1.0,"timestamp":1}
        }}"#;
        let p = parse(body).unwrap();
        assert_eq!(
            p["coingecko:ethereum"],
            Price {
                usd: 3000.5,
                confidence: Some(0.99)
            }
        );
        assert_eq!(
            p["arbitrum:0xfd086bc7cd5c481dcc9c85ebe478a1c0b69fcbb9"].confidence,
            None
        );
    }
}
