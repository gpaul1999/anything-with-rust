//! JSON-RPC tối giản cho 1 chain + Multicall3 để gộp nhiều lần đọc vào 1 request.

use crate::http::{self, Throttle};
use alloy_primitives::{Address, B256, Bytes, U256};
use alloy_sol_types::{SolCall, SolValue, sol};
use anyhow::{Result, anyhow};
use futures::future::BoxFuture;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::fmt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

sol! {
    struct Call3 { address target; bool allowFailure; bytes callData; }
    struct Result3 { bool success; bytes returnData; }
    function aggregate3(Call3[] calls) external payable returns (Result3[] returnData);
    function getEthBalance(address addr) external view returns (uint256 balance);
    function balanceOf(address owner) external view returns (uint256 balance);
    function decimals() external view returns (uint8 value);
    function symbol() external view returns (string value);
    function name() external view returns (string value);
    function transfer(address to, uint256 amount) external returns (bool ok);
    event Transfer(address indexed from, address indexed to, uint256 value);
}

#[derive(Debug)]
pub enum RpcError {
    /// Node trả lời bằng JSON-RPC error (vd. revert, range quá rộng).
    Node { code: i64, message: String },
    /// Không gọi được node nào (mạng, hết lượt thử…).
    Transport(anyhow::Error),
}

impl fmt::Display for RpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RpcError::Node { code, message } => write!(f, "RPC error {code}: {message}"),
            RpcError::Transport(e) => write!(f, "{e:#}"),
        }
    }
}

impl std::error::Error for RpcError {}

pub struct Rpc {
    client: reqwest::Client,
    urls: Vec<String>,
    current: AtomicUsize,
    throttle: Throttle,
    multicall: Address,
    multicall_batch: usize,
}

#[derive(Debug, Deserialize)]
pub struct Log {
    pub address: Address,
    pub topics: Vec<B256>,
}

impl Rpc {
    pub fn new(
        client: reqwest::Client,
        urls: Vec<String>,
        rps: f64,
        multicall: Address,
        multicall_batch: usize,
    ) -> Self {
        Rpc {
            client,
            urls,
            current: AtomicUsize::new(0),
            throttle: Throttle::per_second(rps),
            multicall,
            multicall_batch,
        }
    }

    /// Gọi lần lượt các URL, bắt đầu từ URL đang dùng; URL nào không gọi được thì chuyển URL kế.
    async fn call<T: DeserializeOwned>(&self, method: &str, params: Value) -> Result<T, RpcError> {
        let mut backoff = Duration::from_secs(2);
        let mut attempts = 0;
        loop {
            match self.call_any_url(method, &params).await {
                Err(RpcError::Node { message, .. })
                    if is_rate_limited(&message) && attempts < 8 =>
                {
                    attempts += 1;
                    tokio::time::sleep(backoff).await;
                    backoff = (backoff * 2).min(Duration::from_secs(60));
                }
                other => return other,
            }
        }
    }

    async fn call_any_url<T: DeserializeOwned>(
        &self,
        method: &str,
        params: &Value,
    ) -> Result<T, RpcError> {
        let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
        let start = self.current.load(Ordering::Relaxed);
        let mut last = None;
        for i in 0..self.urls.len() {
            let idx = (start + i) % self.urls.len();
            let url = &self.urls[idx];
            match self.call_url(url, &body).await {
                Ok(v) => {
                    self.current.store(idx, Ordering::Relaxed);
                    return Ok(v);
                }
                Err(RpcError::Transport(e)) => last = Some(e.context(format!("{url} ({method})"))),
                Err(node_err) => return Err(node_err),
            }
        }
        Err(RpcError::Transport(
            last.unwrap_or_else(|| anyhow!("không có rpc url")),
        ))
    }

    async fn call_url<T: DeserializeOwned>(&self, url: &str, body: &Value) -> Result<T, RpcError> {
        let (status, text) = http::send(&self.throttle, || self.client.post(url).json(body))
            .await
            .map_err(RpcError::Transport)?;
        #[derive(Deserialize)]
        struct Resp<T> {
            result: Option<T>,
            error: Option<NodeErr>,
        }
        #[derive(Deserialize)]
        struct NodeErr {
            code: i64,
            message: String,
        }
        let resp: Resp<T> = serde_json::from_str(&text).map_err(|e| {
            RpcError::Transport(anyhow!(
                "HTTP {status}, body không phải JSON-RPC ({e}): {}",
                http::truncate(&text, 200)
            ))
        })?;
        if let Some(err) = resp.error {
            return Err(RpcError::Node {
                code: err.code,
                message: err.message,
            });
        }
        match resp.result {
            Some(v) => Ok(v),
            // `"result": null` là câu trả lời hợp lệ cho kiểu `Option<_>` (vd. receipt chưa có).
            None => serde_json::from_value(Value::Null).map_err(|_| {
                RpcError::Transport(anyhow!("thiếu result: {}", http::truncate(&text, 200)))
            }),
        }
    }

    pub async fn block_number(&self) -> Result<u64, RpcError> {
        let n: U256 = self.call("eth_blockNumber", json!([])).await?;
        u64::try_from(n).map_err(|_| RpcError::Transport(anyhow!("eth_blockNumber vô lý: {n}")))
    }

    pub async fn gas_price(&self) -> Result<U256, RpcError> {
        self.call("eth_gasPrice", json!([])).await
    }

    pub async fn eth_call(
        &self,
        from: Option<Address>,
        to: Address,
        data: Vec<u8>,
    ) -> Result<Bytes, RpcError> {
        let mut tx = json!({ "to": to, "data": Bytes::from(data) });
        if let Some(from) = from {
            tx["from"] = json!(from);
        }
        self.call("eth_call", json!([tx, "latest"])).await
    }

    pub async fn chain_id(&self) -> Result<u64, RpcError> {
        let n: U256 = self.call("eth_chainId", json!([])).await?;
        u64::try_from(n).map_err(|_| RpcError::Transport(anyhow!("eth_chainId vô lý: {n}")))
    }

    /// Nonce kế tiếp của ví, tính cả giao dịch đang chờ.
    pub async fn nonce(&self, addr: Address) -> Result<u64, RpcError> {
        let n: U256 = self
            .call("eth_getTransactionCount", json!([addr, "pending"]))
            .await?;
        u64::try_from(n).map_err(|_| RpcError::Transport(anyhow!("nonce vô lý: {n}")))
    }

    pub async fn native_balance(&self, addr: Address) -> Result<U256, RpcError> {
        self.call("eth_getBalance", json!([addr, "latest"])).await
    }

    /// `baseFeePerGas` của block mới nhất (`None` nếu chain không có EIP-1559).
    pub async fn base_fee(&self) -> Result<Option<U256>, RpcError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Block {
            base_fee_per_gas: Option<U256>,
        }
        let b: Block = self
            .call("eth_getBlockByNumber", json!(["latest", false]))
            .await?;
        Ok(b.base_fee_per_gas)
    }

    pub async fn max_priority_fee(&self) -> Result<U256, RpcError> {
        self.call("eth_maxPriorityFeePerGas", json!([])).await
    }

    pub async fn estimate_gas(
        &self,
        from: Address,
        to: Address,
        value: U256,
        data: Vec<u8>,
    ) -> Result<u64, RpcError> {
        let tx = json!({ "from": from, "to": to, "value": value, "data": Bytes::from(data) });
        let n: U256 = self.call("eth_estimateGas", json!([tx])).await?;
        u64::try_from(n).map_err(|_| RpcError::Transport(anyhow!("estimateGas vô lý: {n}")))
    }

    pub async fn send_raw(&self, raw: &Bytes) -> Result<B256, RpcError> {
        self.call("eth_sendRawTransaction", json!([raw])).await
    }

    /// `None` = chưa có receipt (giao dịch còn chờ); `Some(true)` = thành công.
    pub async fn receipt_status(&self, hash: B256) -> Result<Option<bool>, RpcError> {
        #[derive(Deserialize)]
        struct Receipt {
            status: Option<U256>,
        }
        let r: Option<Receipt> = self
            .call("eth_getTransactionReceipt", json!([hash]))
            .await?;
        Ok(r.map(|r| r.status == Some(U256::from(1))))
    }

    pub async fn get_logs(&self, from: u64, to: u64, topics: Value) -> Result<Vec<Log>, RpcError> {
        let filter = json!({
            "fromBlock": format!("{from:#x}"),
            "toBlock": format!("{to:#x}"),
            "topics": topics,
        });
        self.call("eth_getLogs", json!([filter])).await
    }

    /// Chạy nhiều lời gọi view qua Multicall3, chia lô `multicall_batch` lời gọi / request.
    /// Mỗi phần tử kết quả là `None` nếu lời gọi đó revert.
    pub async fn multicall(
        &self,
        calls: Vec<(Address, Vec<u8>)>,
    ) -> Result<Vec<Option<Bytes>>, RpcError> {
        let mut out = Vec::with_capacity(calls.len());
        for chunk in calls.chunks(self.multicall_batch) {
            out.extend(self.multicall_split(chunk).await?);
        }
        Ok(out)
    }

    /// Một token "độc" (vd. `balanceOf` ăn hết gas) làm node từ chối cả lô → chia đôi lô
    /// cho tới khi cô lập được lời gọi đó; lời gọi lẻ vẫn bị từ chối thì coi như revert.
    fn multicall_split<'a>(
        &'a self,
        chunk: &'a [(Address, Vec<u8>)],
    ) -> BoxFuture<'a, Result<Vec<Option<Bytes>>, RpcError>> {
        Box::pin(async move {
            match self.multicall_once(chunk).await {
                Err(RpcError::Node { .. }) if chunk.len() > 1 => {
                    let (a, b) = chunk.split_at(chunk.len() / 2);
                    let mut out = self.multicall_split(a).await?;
                    out.extend(self.multicall_split(b).await?);
                    Ok(out)
                }
                Err(RpcError::Node { .. }) => Ok(vec![None]),
                other => other,
            }
        })
    }

    async fn multicall_once(
        &self,
        chunk: &[(Address, Vec<u8>)],
    ) -> Result<Vec<Option<Bytes>>, RpcError> {
        let call3: Vec<Call3> = chunk
            .iter()
            .map(|(target, data)| Call3 {
                target: *target,
                allowFailure: true,
                callData: data.clone().into(),
            })
            .collect();
        let data = aggregate3Call { calls: call3 }.abi_encode();
        let raw = self.eth_call(None, self.multicall, data).await?;
        let results = aggregate3Call::abi_decode_returns(&raw).map_err(|e| {
            RpcError::Transport(anyhow!(
                "không giải mã được kết quả multicall (Multicall3 có ở {} không?): {e}",
                self.multicall
            ))
        })?;
        if results.len() != chunk.len() {
            return Err(RpcError::Transport(anyhow!(
                "multicall trả {} kết quả cho {} lời gọi",
                results.len(),
                chunk.len()
            )));
        }
        Ok(results
            .into_iter()
            .map(|r| r.success.then_some(r.returnData))
            .collect())
    }

    pub fn multicall_address(&self) -> Address {
        self.multicall
    }
}

/// Một số RPC báo vượt giới hạn request bằng JSON-RPC error (HTTP 200) thay vì HTTP 429.
fn is_rate_limited(message: &str) -> bool {
    let m = message.to_lowercase();
    [
        "rate limit",
        "too many requests",
        "capacity",
        "exceeded the quota",
        "throughput",
    ]
    .iter()
    .any(|p| m.contains(p))
}

/// Lỗi của `eth_call` có phải do contract revert (khác với lỗi của node)?
pub fn is_revert(code: i64, message: &str) -> bool {
    code == 3 || message.to_lowercase().contains("revert")
}

pub fn decode_u256(data: &[u8]) -> Option<U256> {
    U256::abi_decode(data).ok()
}

pub fn decode_decimals(data: &[u8]) -> Option<u8> {
    // Vài token cũ trả uint256 thay vì uint8.
    let v = U256::abi_decode(data).ok()?;
    u8::try_from(v).ok()
}

/// `symbol()`/`name()` chuẩn trả `string`; token cũ (vd. MKR) trả `bytes32`.
pub fn decode_text(data: &[u8]) -> Option<String> {
    if let Ok(s) = String::abi_decode(data) {
        return Some(s);
    }
    if data.len() == 32 {
        let end = data.iter().position(|&b| b == 0).unwrap_or(32);
        return Some(String::from_utf8_lossy(&data[..end]).into_owned());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_string_symbol_and_legacy_bytes32_symbol() {
        let modern = "USDC".to_string().abi_encode();
        assert_eq!(decode_text(&modern).as_deref(), Some("USDC"));

        let mut legacy = [0u8; 32];
        legacy[..3].copy_from_slice(b"MKR");
        assert_eq!(decode_text(&legacy).as_deref(), Some("MKR"));

        assert_eq!(decode_text(&[1, 2, 3]), None);
    }

    #[test]
    fn tells_rate_limit_and_revert_apart_from_other_node_errors() {
        assert!(is_rate_limited(
            "Your app has exceeded its compute units per second capacity"
        ));
        assert!(is_rate_limited("Too Many Requests"));
        assert!(!is_rate_limited("query returned more than 10000 results"));
        assert!(is_revert(3, "execution reverted: Pausable: paused"));
        assert!(is_revert(-32000, "execution reverted"));
        assert!(!is_revert(-32000, "header not found"));
    }

    #[test]
    fn decimals_accepts_uint256_encoding_but_rejects_out_of_range() {
        assert_eq!(decode_decimals(&U256::from(18).abi_encode()), Some(18));
        assert_eq!(decode_decimals(&U256::from(300).abi_encode()), None);
    }
}
