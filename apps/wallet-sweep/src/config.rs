//! Cấu hình chain đọc từ `chains.toml`.

use alloy_primitives::{Address, address};
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::path::{Path, PathBuf};

/// Multicall3 có cùng địa chỉ trên hầu hết chain EVM (zkSync Era là ngoại lệ — khai `multicall`).
pub const MULTICALL3: Address = address!("cA11bde05977b3631167028862bE2a173976CA11");

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Bỏ qua dòng có net_usd thấp hơn mức này (status DUST). Mặc định 0: còn lời là giữ.
    #[serde(default)]
    pub min_usd: f64,
    #[serde(default = "default_cache_dir")]
    pub cache_dir: PathBuf,
    #[serde(default)]
    pub pricing: Pricing,
    #[serde(default)]
    pub quote: QuoteCfg,
    pub chains: Vec<Chain>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pricing {
    #[serde(default = "default_defillama")]
    pub defillama_url: String,
    #[serde(default = "default_pricing_rps")]
    pub requests_per_second: f64,
}

impl Default for Pricing {
    fn default() -> Self {
        Pricing {
            defillama_url: default_defillama(),
            requests_per_second: default_pricing_rps(),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuoteCfg {
    #[serde(default = "default_lifi")]
    pub lifi_url: String,
    /// Không có API key thì LI.FI giới hạn khá chặt — để thấp, gặp 429 sẽ tự chờ rồi thử lại.
    #[serde(default = "default_quote_rpm")]
    pub requests_per_minute: f64,
    #[serde(default = "default_slippage")]
    pub slippage: f64,
}

impl Default for QuoteCfg {
    fn default() -> Self {
        QuoteCfg {
            lifi_url: default_lifi(),
            requests_per_minute: default_quote_rpm(),
            slippage: default_slippage(),
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Discovery {
    /// Hỏi API Blockscout danh sách token của ví (nhanh, không cần key).
    /// Ví nào hỏi lỗi thì chuyển sang quét log.
    Blockscout,
    /// Tự quét event `Transfer` gửi tới ví bằng `eth_getLogs` từ `logs_start_block`.
    Logs,
    /// Chỉ kiểm tra native coin.
    None,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Chain {
    pub name: String,
    pub chain_id: u64,
    pub native_symbol: String,
    /// Khoá giá native trên DefiLlama, vd. `coingecko:ethereum`.
    pub native_price_id: String,
    /// Tên chain trong khoá giá token của DefiLlama, vd. `ethereum`, `arbitrum`, `era`.
    pub defillama_chain: String,
    pub rpc_urls: Vec<String>,
    #[serde(default = "default_rpc_rps")]
    pub rpc_requests_per_second: f64,
    pub discovery: Discovery,
    #[serde(default)]
    pub blockscout_url: Option<String>,
    #[serde(default)]
    pub logs_start_block: u64,
    #[serde(default = "default_logs_max_chunk")]
    pub logs_max_chunk: u64,
    #[serde(default = "default_logs_address_batch")]
    pub logs_address_batch: usize,
    #[serde(default = "default_multicall")]
    pub multicall: Address,
    #[serde(default = "default_multicall_batch")]
    pub multicall_batch: usize,
    /// Gas ước tính cho 1 lần chuyển native / ERC-20 (dùng để tính phí gas).
    #[serde(default = "default_gas_native")]
    pub transfer_gas_native: u64,
    #[serde(default = "default_gas_erc20")]
    pub transfer_gas_erc20: u64,
    /// Khi gom native, chừa lại thêm lượng này (wei) ngoài phí gas. Dùng cho chain tính phí dữ liệu
    /// L1 riêng ngoài gas (Optimism, Base, Blast, Scroll) — thiếu thì giao dịch bị từ chối vì không đủ tiền.
    #[serde(default)]
    pub native_keep_wei: u64,
}

pub fn load(path: &Path) -> Result<Config> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("không đọc được {}", path.display()))?;
    let cfg: Config =
        toml::from_str(&text).with_context(|| format!("{} sai định dạng", path.display()))?;
    for c in &cfg.chains {
        if c.rpc_urls.is_empty() {
            bail!("chain {}: cần ít nhất 1 rpc_urls", c.name);
        }
        if c.discovery == Discovery::Blockscout && c.blockscout_url.is_none() {
            bail!(
                "chain {}: discovery = \"blockscout\" cần blockscout_url",
                c.name
            );
        }
        if c.rpc_requests_per_second <= 0.0 || c.logs_max_chunk == 0 || c.multicall_batch == 0 {
            bail!(
                "chain {}: rpc_requests_per_second, logs_max_chunk, multicall_batch phải > 0",
                c.name
            );
        }
    }
    if cfg.pricing.requests_per_second <= 0.0 || cfg.quote.requests_per_minute <= 0.0 {
        bail!("requests_per_second / requests_per_minute phải > 0");
    }
    Ok(cfg)
}

fn default_cache_dir() -> PathBuf {
    ".wallet-sweep-cache".into()
}
fn default_defillama() -> String {
    "https://coins.llama.fi".into()
}
fn default_pricing_rps() -> f64 {
    2.0
}
fn default_lifi() -> String {
    "https://li.quest/v1".into()
}
fn default_quote_rpm() -> f64 {
    20.0
}
fn default_slippage() -> f64 {
    0.03
}
fn default_rpc_rps() -> f64 {
    5.0
}
fn default_logs_max_chunk() -> u64 {
    100_000
}
fn default_logs_address_batch() -> usize {
    50
}
fn default_multicall() -> Address {
    MULTICALL3
}
fn default_multicall_batch() -> usize {
    300
}
fn default_gas_native() -> u64 {
    21_000
}
fn default_gas_erc20() -> u64 {
    65_000
}

#[cfg(test)]
mod tests {
    #[test]
    fn bundled_chains_toml_loads() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("chains.toml");
        let cfg = super::load(&path).unwrap();
        assert!(cfg.chains.len() >= 11);
    }
}
