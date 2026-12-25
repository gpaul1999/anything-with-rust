//! Hỏi LI.FI (aggregator gom nhiều DEX) giá bán toàn bộ số dư token sang native coin
//! trên cùng chain. Có route = bán được thật, kèm số USD thực nhận sau slippage.
//! Biến môi trường `LIFI_API_KEY` (không bắt buộc) giúp được gọi nhiều hơn.

use crate::assess::Quote;
use crate::http::{self, Throttle};
use alloy_primitives::{Address, U256};
use anyhow::Result;
use serde::Deserialize;

const NATIVE: &str = "0x0000000000000000000000000000000000000000";

pub struct Lifi<'a> {
    pub client: &'a reqwest::Client,
    pub throttle: &'a Throttle,
    pub base: &'a str,
    pub slippage: f64,
    pub api_key: Option<String>,
}

impl Lifi<'_> {
    pub async fn quote(
        &self,
        chain_id: u64,
        token: Address,
        amount: U256,
        wallet: Address,
    ) -> Quote {
        match self.request(chain_id, token, amount, wallet).await {
            Ok((status, body)) => parse(status.as_u16(), &body),
            Err(e) => Quote::Failed {
                reason: format!("{e:#}"),
            },
        }
    }

    async fn request(
        &self,
        chain_id: u64,
        token: Address,
        amount: U256,
        wallet: Address,
    ) -> Result<(reqwest::StatusCode, String)> {
        let url = format!("{}/quote", self.base.trim_end_matches('/'));
        let query = [
            ("fromChain", chain_id.to_string()),
            ("toChain", chain_id.to_string()),
            ("fromToken", format!("{token:#x}")),
            ("toToken", NATIVE.to_string()),
            ("fromAmount", amount.to_string()),
            ("fromAddress", format!("{wallet:#x}")),
            ("slippage", self.slippage.to_string()),
        ];
        http::send(self.throttle, || {
            let req = self.client.get(&url).query(&query);
            match &self.api_key {
                Some(k) => req.header("x-lifi-api-key", k),
                None => req,
            }
        })
        .await
    }
}

#[derive(Deserialize)]
struct Resp {
    estimate: Estimate,
}

#[derive(Deserialize)]
struct Estimate {
    #[serde(rename = "toAmountUSD")]
    to_amount_usd: Option<String>,
}

#[derive(Deserialize)]
struct ErrResp {
    message: Option<String>,
}

/// 2xx có `estimate.toAmountUSD` → có route. 400/404 → LI.FI trả lời "không có route"
/// (token không bán được hoặc số lượng không hợp lệ). Status khác → lỗi, không kết luận.
pub fn parse(status: u16, body: &str) -> Quote {
    if (200..300).contains(&status) {
        return match serde_json::from_str::<Resp>(body) {
            Ok(r) => match r.estimate.to_amount_usd.and_then(|s| s.parse::<f64>().ok()) {
                Some(to_usd) => Quote::Route { to_usd },
                None => Quote::Failed {
                    reason: "quote thiếu toAmountUSD".into(),
                },
            },
            Err(e) => Quote::Failed {
                reason: format!("JSON quote không đúng dạng: {e}"),
            },
        };
    }
    let message = serde_json::from_str::<ErrResp>(body)
        .ok()
        .and_then(|e| e.message)
        .unwrap_or_else(|| http::truncate(body, 200).to_string());
    if status == 400 || status == 404 {
        Quote::NoRoute { reason: message }
    } else {
        Quote::Failed {
            reason: format!("HTTP {status}: {message}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn successful_quote_yields_usd_received() {
        let body = r#"{"id":"x","estimate":{"toAmount":"1","toAmountUSD":"12.34","fromAmountUSD":"12.50","gasCosts":[]}}"#;
        assert_eq!(parse(200, body), Quote::Route { to_usd: 12.34 });
    }

    #[test]
    fn not_found_means_no_route_and_keeps_lifi_message() {
        let body = r#"{"message":"No available quotes for the requested transfer","code":1002}"#;
        assert_eq!(
            parse(404, body),
            Quote::NoRoute {
                reason: "No available quotes for the requested transfer".into()
            }
        );
    }

    #[test]
    fn other_errors_are_inconclusive() {
        assert!(matches!(parse(403, "forbidden"), Quote::Failed { .. }));
        assert!(matches!(parse(200, "{}"), Quote::Failed { .. }));
    }
}
