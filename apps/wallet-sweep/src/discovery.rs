//! Tìm các token ERC-20 mà mỗi ví từng nhận.
//!
//! - `logs`: làm giống indexer của explorer — quét event `Transfer(from, to, value)` có `to`
//!   là ví, từ `logs_start_block` tới block mới nhất. Tiến độ được ghi vào cache sau mỗi
//!   vài đoạn block, nên dừng giữa chừng thì lần chạy sau đi tiếp, không quét lại từ đầu.
//! - `blockscout`: hỏi API Blockscout `/api/v2/addresses/{ví}/token-balances`.
//!   Ví nào hỏi lỗi thì chuyển sang quét log.
//!
//! Kết quả chỉ là danh sách token cần xét; số dư luôn được đọc lại trên chain.

use crate::config::{Chain, Discovery};
use crate::http::{self, Throttle};
use crate::rpc::{Rpc, RpcError, Transfer};
use alloy_primitives::{Address, B256};
use alloy_sol_types::SolEvent;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub type TokensByWallet = HashMap<Address, BTreeSet<Address>>;

/// Chia khoảng block `[start, end]` thành các đoạn. Node báo lỗi (range quá rộng, quá nhiều
/// log…) thì đoạn sau nhỏ đi một nửa; thành công thì đoạn sau gấp đôi, tối đa `max_chunk`.
#[derive(Debug, Clone)]
pub struct RangeScan {
    next: u64,
    end: u64,
    chunk: u64,
    max_chunk: u64,
}

impl RangeScan {
    pub fn new(start: u64, end: u64, max_chunk: u64) -> Self {
        RangeScan {
            next: start,
            end,
            chunk: max_chunk,
            max_chunk,
        }
    }

    pub fn current(&self) -> Option<(u64, u64)> {
        (self.next <= self.end).then(|| (self.next, self.end.min(self.next + self.chunk - 1)))
    }

    pub fn on_success(&mut self) {
        if let Some((_, to)) = self.current() {
            self.next = to + 1;
            self.chunk = (self.chunk * 2).min(self.max_chunk);
        }
    }

    /// Trả `false` khi đoạn đã chỉ còn 1 block mà vẫn lỗi — không chia nhỏ được nữa.
    pub fn on_error(&mut self) -> bool {
        if self.chunk == 1 {
            return false;
        }
        self.chunk /= 2;
        true
    }

    pub fn next_block(&self) -> u64 {
        self.next
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct LogsCache {
    /// Theo từng ví: đã quét tới block nào và các token tìm được.
    pub wallets: BTreeMap<Address, WalletProgress>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct WalletProgress {
    pub scanned_to: Option<u64>,
    pub tokens: BTreeSet<Address>,
}

impl LogsCache {
    fn path(dir: &Path, chain: &str) -> PathBuf {
        dir.join(format!("logs-{chain}.json"))
    }

    pub fn load(dir: &Path, chain: &str) -> Result<Self> {
        let path = Self::path(dir, chain);
        match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text)
                .with_context(|| format!("cache hỏng: {}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("không đọc được {}", path.display())),
        }
    }

    pub fn save(&self, dir: &Path, chain: &str) -> Result<()> {
        std::fs::create_dir_all(dir)?;
        let path = Self::path(dir, chain);
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(&tmp, &path)?;
        Ok(())
    }
}

pub struct Discoverer<'a> {
    pub chain: &'a Chain,
    pub rpc: &'a Rpc,
    pub client: &'a reqwest::Client,
    pub cache_dir: &'a Path,
}

impl Discoverer<'_> {
    pub async fn discover(&self, wallets: &[Address], latest: u64) -> Result<TokensByWallet> {
        let mut found = TokensByWallet::new();
        let mut for_logs: Vec<Address> = Vec::new();
        match self.chain.discovery {
            Discovery::None => return Ok(found),
            Discovery::Logs => for_logs.extend_from_slice(wallets),
            Discovery::Blockscout => {
                let base = self.chain.blockscout_url.as_deref().unwrap_or_default();
                let throttle = Throttle::per_second(5.0);
                let mut consecutive_failures = 0;
                for (i, w) in wallets.iter().enumerate() {
                    match blockscout_tokens(self.client, &throttle, base, *w).await {
                        Ok(tokens) => {
                            consecutive_failures = 0;
                            found.insert(*w, tokens);
                        }
                        Err(e) => {
                            self.log(format!(
                                "Blockscout lỗi cho {w}, chuyển sang quét log: {e:#}"
                            ));
                            for_logs.push(*w);
                            consecutive_failures += 1;
                        }
                    }
                    // Mỗi ví lỗi đã tốn vài phút chờ thử lại; lỗi liền 3 ví thì coi như
                    // Blockscout đang sập, các ví còn lại quét log luôn.
                    if consecutive_failures >= 3 {
                        self.log(
                            "Blockscout lỗi liên tiếp, các ví còn lại chuyển sang quét log".into(),
                        );
                        for_logs.extend_from_slice(&wallets[i + 1..]);
                        break;
                    }
                    if (i + 1) % 25 == 0 {
                        self.log(format!("Blockscout: {}/{} ví", i + 1, wallets.len()));
                    }
                }
            }
        }
        if !for_logs.is_empty() {
            for (w, tokens) in self.scan_logs(&for_logs, latest).await? {
                found.entry(w).or_default().extend(tokens);
            }
        }
        Ok(found)
    }

    fn log(&self, msg: String) {
        eprintln!("[{}] {msg}", self.chain.name);
    }

    async fn scan_logs(&self, wallets: &[Address], latest: u64) -> Result<TokensByWallet> {
        let name = &self.chain.name;
        let mut cache = LogsCache::load(self.cache_dir, name)?;

        // Ví cùng tiến độ thì quét chung 1 filter.
        let mut groups: BTreeMap<u64, Vec<Address>> = BTreeMap::new();
        for w in wallets {
            let p = cache.wallets.entry(*w).or_default();
            let start = p
                .scanned_to
                .map(|b| b + 1)
                .unwrap_or(self.chain.logs_start_block);
            if start <= latest {
                groups.entry(start).or_default().push(*w);
            }
        }

        for (start, group) in groups {
            for batch in group.chunks(self.chain.logs_address_batch) {
                self.scan_batch(&mut cache, batch, start, latest).await?;
            }
        }
        cache.save(self.cache_dir, name)?;

        Ok(wallets
            .iter()
            .map(|w| {
                (
                    *w,
                    cache
                        .wallets
                        .get(w)
                        .map(|p| p.tokens.clone())
                        .unwrap_or_default(),
                )
            })
            .collect())
    }

    async fn scan_batch(
        &self,
        cache: &mut LogsCache,
        batch: &[Address],
        start: u64,
        latest: u64,
    ) -> Result<()> {
        let name = &self.chain.name;
        let to_topics: Vec<B256> = batch.iter().map(|a| a.into_word()).collect();
        let topics = json!([Transfer::SIGNATURE_HASH, null, to_topics]);
        let mut scan = RangeScan::new(start, latest, self.chain.logs_max_chunk);
        let total = latest.saturating_sub(start) + 1;
        let mut last_report = Instant::now();
        let mut last_save = Instant::now();

        self.log(format!(
            "quét log {} ví, block {start}..{latest}",
            batch.len()
        ));
        while let Some((from, to)) = scan.current() {
            match self.rpc.get_logs(from, to, topics.clone()).await {
                Ok(logs) => {
                    for log in logs {
                        // ERC-20 Transfer có 3 topic; ERC-721 có 4 (tokenId cũng indexed).
                        if log.topics.len() != 3 {
                            continue;
                        }
                        let wallet = Address::from_word(log.topics[2]);
                        if let Some(p) = cache.wallets.get_mut(&wallet) {
                            p.tokens.insert(log.address);
                        }
                    }
                    for w in batch {
                        cache.wallets.entry(*w).or_default().scanned_to = Some(to);
                    }
                    scan.on_success();
                }
                Err(RpcError::Node { message, .. }) => {
                    if !scan.on_error() {
                        cache.save(self.cache_dir, name)?;
                        bail!("eth_getLogs vẫn lỗi ở block {from}: {message}");
                    }
                }
                Err(e @ RpcError::Transport(_)) => {
                    cache.save(self.cache_dir, name)?;
                    return Err(e).context("eth_getLogs");
                }
            }
            if last_save.elapsed() > Duration::from_secs(30) {
                cache.save(self.cache_dir, name)?;
                last_save = Instant::now();
            }
            if last_report.elapsed() > Duration::from_secs(15) {
                let done = scan.next_block().saturating_sub(start);
                self.log(format!(
                    "quét log: {:.1}% (block {})",
                    done as f64 * 100.0 / total as f64,
                    scan.next_block()
                ));
                last_report = Instant::now();
            }
        }
        Ok(())
    }
}

#[derive(Debug, Deserialize)]
struct BsTokenBalance {
    token: BsToken,
}

#[derive(Debug, Deserialize)]
struct BsToken {
    #[serde(alias = "address_hash")]
    address: Address,
    #[serde(rename = "type")]
    kind: Option<String>,
}

pub fn parse_blockscout(body: &str) -> Result<BTreeSet<Address>> {
    let items: Vec<BsTokenBalance> =
        serde_json::from_str(body).context("JSON Blockscout không đúng dạng")?;
    Ok(items
        .into_iter()
        .filter(|i| i.token.kind.as_deref() == Some("ERC-20"))
        .map(|i| i.token.address)
        .collect())
}

async fn blockscout_tokens(
    client: &reqwest::Client,
    throttle: &Throttle,
    base: &str,
    wallet: Address,
) -> Result<BTreeSet<Address>> {
    let url = format!(
        "{}/api/v2/addresses/{wallet}/token-balances",
        base.trim_end_matches('/')
    );
    let (status, body) = http::send(throttle, || client.get(&url)).await?;
    if status == reqwest::StatusCode::NOT_FOUND {
        return Ok(BTreeSet::new()); // ví chưa từng có giao dịch trên chain này
    }
    if !status.is_success() {
        bail!("HTTP {status}: {}", http::truncate(&body, 200));
    }
    parse_blockscout(&body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    #[test]
    fn range_scan_covers_every_block_once_and_adapts_chunk_size() {
        let mut s = RangeScan::new(10, 100, 40);
        assert_eq!(s.current(), Some((10, 49)));
        assert!(s.on_error()); // node từ chối 40 block → còn 20
        assert_eq!(s.current(), Some((10, 29)));
        s.on_success(); // xong 10..29, đoạn sau gấp đôi lên 40
        assert_eq!(s.current(), Some((30, 69)));
        s.on_success();
        assert_eq!(s.current(), Some((70, 100))); // không vượt quá end
        s.on_success();
        assert_eq!(s.current(), None);
    }

    #[test]
    fn range_scan_gives_up_when_a_single_block_still_fails() {
        let mut s = RangeScan::new(5, 5, 2);
        assert!(s.on_error());
        assert_eq!(s.current(), Some((5, 5)));
        assert!(!s.on_error());
    }

    #[test]
    fn blockscout_response_keeps_only_erc20_and_accepts_both_address_field_names() {
        let body = r#"[
          {"token":{"address":"0xA0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48","type":"ERC-20","symbol":"USDC"},"value":"1000"},
          {"token":{"address_hash":"0xdAC17F958D2ee523a2206206994597C13D831ec7","type":"ERC-20"},"value":"5"},
          {"token":{"address":"0xBC4CA0EdA7647A8aB7C2061c2E118A18a936f13D","type":"ERC-721"},"value":"1"}
        ]"#;
        let tokens = parse_blockscout(body).unwrap();
        assert_eq!(tokens.len(), 2);
        assert!(
            tokens.contains(
                &Address::from_str("0xdAC17F958D2ee523a2206206994597C13D831ec7").unwrap()
            )
        );
    }

    #[test]
    fn logs_cache_round_trips_through_disk() {
        let dir = std::env::temp_dir().join(format!("wallet-sweep-test-{}", std::process::id()));
        let w = Address::from_str("0xd8dA6BF26964aF9D7eEd9e03E53415D37aA96045").unwrap();
        let t = Address::from_str("0xA0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48").unwrap();
        let mut c = LogsCache::default();
        c.wallets.insert(
            w,
            WalletProgress {
                scanned_to: Some(123),
                tokens: [t].into(),
            },
        );
        c.save(&dir, "eth").unwrap();
        let back = LogsCache::load(&dir, "eth").unwrap();
        assert_eq!(back.wallets[&w].scanned_to, Some(123));
        assert!(back.wallets[&w].tokens.contains(&t));
        assert!(LogsCache::load(&dir, "missing").unwrap().wallets.is_empty());
        std::fs::remove_dir_all(dir).ok();
    }
}
