//! Bước gom: lấy các dòng `OK` trong `report.json`, chuyển thẳng toàn bộ token rồi native coin
//! của từng ví về 1 ví đích.
//!
//! Mặc định chỉ chạy thử: đọc lại số dư hiện tại, chạy thử từng giao dịch bằng `eth_estimateGas`,
//! ghi kế hoạch ra `sweep-plan.csv` — không cần private key, không gửi gì.
//! Với `--execute`: đọc key, hỏi xác nhận, rồi gửi lần lượt từng giao dịch và chờ receipt;
//! mỗi giao dịch được ghi ngay vào `sweep-log.csv`.

use crate::config::{Chain, Config};
use crate::report::Row;
use crate::rpc::{Rpc, RpcError, balanceOfCall, decode_u256, getEthBalanceCall, transferCall};
use crate::scan::format_units;
use crate::tx::{self, TxParams};
use alloy_primitives::{Address, B256, U256};
use alloy_signer_local::PrivateKeySigner;
use alloy_sol_types::SolCall;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::str::FromStr;
use std::time::Duration;

/// Gas limit = gas ước tính + 20%.
const GAS_MARGIN_PERCENT: u64 = 20;
const RECEIPT_TIMEOUT: Duration = Duration::from_secs(180);
const RECEIPT_POLL: Duration = Duration::from_secs(2);
/// Report cũ hơn mức này thì cảnh báo (số dư có thể đã đổi).
const REPORT_MAX_AGE_SECS: u64 = 6 * 3600;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Token(Address),
    Native,
}

/// 1 giao dịch dự định gửi (hoặc lý do bỏ qua).
#[derive(Debug, Clone)]
pub struct Action {
    pub wallet: Address,
    pub label: String,
    pub asset: String,
    pub kind: Kind,
    pub decimals: u8,
    pub amount: U256,
    pub gas_limit: u64,
    pub skip: Option<String>,
}

#[derive(Debug, Clone, Copy)]
pub struct Fees {
    pub max_fee_per_gas: u128,
    pub max_priority_fee_per_gas: u128,
}

impl Fees {
    pub fn cost(&self, gas_limit: u64) -> U256 {
        U256::from(gas_limit) * U256::from(self.max_fee_per_gas)
    }
}

#[derive(Deserialize)]
struct JsonReport {
    generated_at_unix: u64,
    rows: Vec<Row>,
}

pub fn with_margin(gas: u64) -> u64 {
    gas.saturating_add(gas.saturating_mul(GAS_MARGIN_PERCENT) / 100)
}

/// Phí tối đa cho mỗi đơn vị gas: gấp đôi base fee hiện tại + tip, để giao dịch vẫn vào block
/// nếu base fee tăng trong lúc chờ. Chain không có base fee thì dùng `gas_price`.
pub fn fees(base_fee: Option<U256>, tip: U256, gas_price: U256) -> Fees {
    let to_u128 = |v: U256| u128::try_from(v).unwrap_or(u128::MAX);
    match base_fee {
        Some(base) => Fees {
            max_fee_per_gas: to_u128(base * U256::from(2) + tip),
            max_priority_fee_per_gas: to_u128(tip),
        },
        None => Fees {
            max_fee_per_gas: to_u128(gas_price),
            max_priority_fee_per_gas: to_u128(gas_price),
        },
    }
}

/// Lượng native gửi đi = số dư − phí đã dành cho các giao dịch token − phí của chính giao dịch
/// này − lượng chừa thêm. `None` nếu không còn gì để gửi.
pub fn native_amount(balance: U256, reserved: U256, own_fee: U256, keep: U256) -> Option<U256> {
    balance
        .checked_sub(reserved)?
        .checked_sub(own_fee)?
        .checked_sub(keep)
        .filter(|v| !v.is_zero())
}

/// chain → danh sách (ví, các dòng của ví đó).
pub type Selection<'a> = BTreeMap<String, Vec<(Address, Vec<&'a Row>)>>;

/// Chọn các dòng `OK`, bỏ ví đích, gom theo chain → ví (giữ thứ tự ví như report).
pub fn select<'a>(rows: &'a [Row], dest: Address, only: &[String]) -> Result<Selection<'a>> {
    let mut out = Selection::new();
    for r in rows {
        if r.status != crate::assess::Status::Ok || (!only.is_empty() && !only.contains(&r.chain)) {
            continue;
        }
        let wallet = Address::from_str(&r.wallet)
            .with_context(|| format!("report có địa chỉ ví sai: {}", r.wallet))?;
        if wallet == dest {
            continue;
        }
        let per_chain = out.entry(r.chain.clone()).or_default();
        match per_chain.iter_mut().find(|(w, _)| *w == wallet) {
            Some((_, list)) => list.push(r),
            None => per_chain.push((wallet, vec![r])),
        }
    }
    Ok(out)
}

pub struct ChainPlan<'a> {
    pub chain: &'a Chain,
    pub rpc: Rpc,
    pub fees: Fees,
    pub actions: Vec<Action>,
}

pub async fn plan_chain<'a>(
    client: &reqwest::Client,
    chain: &'a Chain,
    wallets: &[(Address, Vec<&Row>)],
    dest: Address,
) -> Result<ChainPlan<'a>> {
    let log = |m: String| eprintln!("[{}] {m}", chain.name);
    let rpc = Rpc::new(
        client.clone(),
        chain.rpc_urls.clone(),
        chain.rpc_requests_per_second,
        chain.multicall,
        chain.multicall_batch,
    );

    let actual = rpc.chain_id().await.context("eth_chainId")?;
    if actual != chain.chain_id {
        bail!(
            "RPC trả chain id {actual}, chains.toml ghi {} — sai RPC?",
            chain.chain_id
        );
    }
    let base = rpc.base_fee().await.context("đọc base fee")?;
    let gas_price = rpc.gas_price().await.context("eth_gasPrice")?;
    let tip = match rpc.max_priority_fee().await {
        Ok(t) => t,
        Err(_) => base
            .map(|b| gas_price.saturating_sub(b))
            .unwrap_or(gas_price),
    };
    let fees = fees(base, tip, gas_price);

    // Đọc lại số dư hiện tại (report có thể đã cũ).
    let mc = rpc.multicall_address();
    let mut calls: Vec<(Address, Vec<u8>)> = Vec::new();
    for (w, rows) in wallets {
        calls.push((mc, getEthBalanceCall { addr: *w }.abi_encode()));
        for r in rows.iter().filter(|r| !r.token_address.is_empty()) {
            let token = Address::from_str(&r.token_address)
                .with_context(|| format!("token sai: {}", r.token_address))?;
            calls.push((token, balanceOfCall { owner: *w }.abi_encode()));
        }
    }
    let mut live = rpc
        .multicall(calls)
        .await
        .context("đọc số dư hiện tại")?
        .into_iter()
        .map(|r| r.as_ref().and_then(|b| decode_u256(b)));

    let mut actions = Vec::new();
    for (wallet, rows) in wallets {
        let native_live = live.next().flatten().unwrap_or_default();
        let mut wallet_actions = Vec::new();

        for r in rows.iter().filter(|r| !r.token_address.is_empty()) {
            let token = Address::from_str(&r.token_address)?;
            let amount = live.next().flatten().unwrap_or_default();
            let mut a = Action {
                wallet: *wallet,
                label: r.label.clone(),
                asset: r.asset.clone(),
                kind: Kind::Token(token),
                decimals: r.decimals,
                amount,
                gas_limit: 0,
                skip: None,
            };
            if amount.is_zero() {
                a.skip = Some("số dư hiện tại là 0".into());
            } else {
                let data = transferCall { to: dest, amount }.abi_encode();
                match rpc.estimate_gas(*wallet, token, U256::ZERO, data).await {
                    Ok(g) => a.gas_limit = with_margin(g),
                    Err(e) => a.skip = Some(format!("chạy thử bị lỗi: {e}")),
                }
            }
            wallet_actions.push(a);
        }

        let token_fees: U256 = wallet_actions
            .iter()
            .filter(|a| a.skip.is_none())
            .map(|a| fees.cost(a.gas_limit))
            .sum();
        if native_live < token_fees {
            let need = format_units(token_fees, 18);
            let have = format_units(native_live, 18);
            for a in wallet_actions.iter_mut().filter(|a| a.skip.is_none()) {
                a.skip = Some(format!(
                    "cần nạp gas: có {have} {}, cần ~{need}",
                    chain.native_symbol
                ));
            }
        }
        let reserved: U256 = wallet_actions
            .iter()
            .filter(|a| a.skip.is_none())
            .map(|a| fees.cost(a.gas_limit))
            .sum();

        if let Some(r) = rows.iter().find(|r| r.token_address.is_empty()) {
            let mut a = Action {
                wallet: *wallet,
                label: r.label.clone(),
                asset: r.asset.clone(),
                kind: Kind::Native,
                decimals: 18,
                amount: U256::ZERO,
                gas_limit: 0,
                skip: None,
            };
            match rpc
                .estimate_gas(*wallet, dest, U256::from(1), Vec::new())
                .await
            {
                Ok(g) => {
                    a.gas_limit = with_margin(g);
                    match native_amount(
                        native_live,
                        reserved,
                        fees.cost(a.gas_limit),
                        U256::from(chain.native_keep_wei),
                    ) {
                        Some(v) => a.amount = v,
                        None => a.skip = Some("số dư native không đủ trả phí".into()),
                    }
                }
                Err(e) => a.skip = Some(format!("chạy thử bị lỗi: {e}")),
            }
            wallet_actions.push(a);
        }
        actions.extend(wallet_actions);
    }
    let sends = actions.iter().filter(|a| a.skip.is_none()).count();
    log(format!(
        "{sends} giao dịch sẽ gửi, {} bỏ qua",
        actions.len() - sends
    ));
    Ok(ChainPlan {
        chain,
        rpc,
        fees,
        actions,
    })
}

#[derive(Serialize)]
struct PlanRow<'a> {
    chain: &'a str,
    wallet: String,
    label: &'a str,
    asset: &'a str,
    token_address: String,
    amount: String,
    gas_limit: u64,
    max_fee_native: String,
    action: &'static str,
    note: &'a str,
}

pub fn write_plan(path: &Path, plans: &[ChainPlan<'_>]) -> Result<()> {
    let mut w = csv::Writer::from_path(path)
        .with_context(|| format!("không ghi được {}", path.display()))?;
    for p in plans {
        for a in &p.actions {
            w.serialize(PlanRow {
                chain: &p.chain.name,
                wallet: a.wallet.to_checksum(None),
                label: &a.label,
                asset: &a.asset,
                token_address: match a.kind {
                    Kind::Token(t) => t.to_checksum(None),
                    Kind::Native => String::new(),
                },
                amount: format_units(a.amount, a.decimals),
                gas_limit: a.gas_limit,
                max_fee_native: format_units(p.fees.cost(a.gas_limit), 18),
                action: if a.skip.is_some() { "SKIP" } else { "SEND" },
                note: a.skip.as_deref().unwrap_or(""),
            })?;
        }
    }
    w.flush()?;
    Ok(())
}

pub fn print_plan(plans: &[ChainPlan<'_>], dest: Address) {
    println!("\n=== Kế hoạch gom về {dest} ===");
    for p in plans {
        let sends: Vec<&Action> = p.actions.iter().filter(|a| a.skip.is_none()).collect();
        let fee: U256 = sends.iter().map(|a| p.fees.cost(a.gas_limit)).sum();
        let wallets = sends
            .iter()
            .map(|a| a.wallet)
            .collect::<std::collections::BTreeSet<_>>()
            .len();
        println!(
            "  {:<12} {:>4} giao dịch từ {:>3} ví, phí tối đa ~{} {}, bỏ qua {}",
            p.chain.name,
            sends.len(),
            wallets,
            format_units(fee, 18),
            p.chain.native_symbol,
            p.actions.len() - sends.len()
        );
    }
    let gas_needed = plans
        .iter()
        .flat_map(|p| &p.actions)
        .filter(|a| {
            a.skip
                .as_deref()
                .is_some_and(|s| s.starts_with("cần nạp gas"))
        })
        .count();
    if gas_needed > 0 {
        println!(
            "  {gas_needed} token bị bỏ qua vì ví thiếu gas (chưa tự nạp gas — xem sweep-plan.csv)"
        );
    }
}

pub fn report_rows(path: &Path) -> Result<Vec<Row>> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("không đọc được {} — chạy `scan` trước", path.display()))?;
    let report: JsonReport =
        serde_json::from_str(&text).with_context(|| format!("{} sai định dạng", path.display()))?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default();
    let age = now.saturating_sub(report.generated_at_unix);
    if age > REPORT_MAX_AGE_SECS {
        eprintln!(
            "⚠ report đã cũ {} giờ — số dư được đọc lại trên chain, nhưng nên chạy lại `scan`",
            age / 3600
        );
    }
    Ok(report.rows)
}

pub fn find_chain<'a>(cfg: &'a Config, name: &str) -> Result<&'a Chain> {
    cfg.chains
        .iter()
        .find(|c| c.name == name)
        .with_context(|| format!("report có chain {name} nhưng chains.toml không có"))
}

#[derive(Serialize)]
struct LogRow<'a> {
    time_unix: u64,
    chain: &'a str,
    wallet: String,
    asset: &'a str,
    amount: String,
    tx_hash: String,
    result: &'a str,
    note: String,
}

/// Ghi từng giao dịch vào `sweep-log.csv` ngay khi có kết quả (append, không ghi đè lần chạy trước).
pub struct TxLog {
    w: csv::Writer<std::fs::File>,
}

impl TxLog {
    pub fn open(path: &Path) -> Result<Self> {
        let is_new = !path.exists();
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .with_context(|| format!("không mở được {}", path.display()))?;
        let w = csv::WriterBuilder::new()
            .has_headers(is_new)
            .from_writer(file);
        Ok(TxLog { w })
    }

    fn record(
        &mut self,
        chain: &str,
        a: &Action,
        amount: U256,
        hash: Option<B256>,
        result: &str,
        note: String,
    ) -> Result<()> {
        let time_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or_default();
        self.w.serialize(LogRow {
            time_unix,
            chain,
            wallet: a.wallet.to_checksum(None),
            asset: &a.asset,
            amount: format_units(amount, a.decimals),
            tx_hash: hash.map(|h| h.to_string()).unwrap_or_default(),
            result,
            note,
        })?;
        self.w.flush()?;
        Ok(())
    }
}

#[derive(Debug, Default)]
pub struct ExecStats {
    pub ok: usize,
    pub failed: usize,
    pub skipped: usize,
}

/// Gửi các giao dịch của 1 chain. Mỗi ví: token trước, native sau cùng (native trả phí cho token).
/// Một giao dịch của ví lỗi/treo thì dừng các giao dịch còn lại của ví đó, chuyển sang ví khác.
pub async fn execute_chain(
    plan: &ChainPlan<'_>,
    keys: &HashMap<Address, PrivateKeySigner>,
    dest: Address,
    txlog: &mut TxLog,
) -> Result<ExecStats> {
    let chain = plan.chain;
    let rpc = &plan.rpc;
    let mut stats = ExecStats::default();
    let mut by_wallet: Vec<(Address, Vec<&Action>)> = Vec::new();
    for a in plan.actions.iter().filter(|a| a.skip.is_none()) {
        match by_wallet.iter_mut().find(|(w, _)| *w == a.wallet) {
            Some((_, list)) => list.push(a),
            None => by_wallet.push((a.wallet, vec![a])),
        }
    }

    for (wallet, actions) in by_wallet {
        let Some(signer) = keys.get(&wallet) else {
            for a in &actions {
                txlog.record(
                    &chain.name,
                    a,
                    a.amount,
                    None,
                    "SKIPPED",
                    "không có key cho ví này".into(),
                )?;
            }
            stats.skipped += actions.len();
            continue;
        };
        let mut nonce = match rpc.nonce(wallet).await {
            Ok(n) => n,
            Err(e) => {
                for a in &actions {
                    txlog.record(
                        &chain.name,
                        a,
                        a.amount,
                        None,
                        "SKIPPED",
                        format!("không đọc được nonce: {e}"),
                    )?;
                }
                stats.skipped += actions.len();
                continue;
            }
        };

        for (i, a) in actions.iter().enumerate() {
            let (to, value, input, amount) = match a.kind {
                Kind::Token(token) => (
                    token,
                    U256::ZERO,
                    transferCall {
                        to: dest,
                        amount: a.amount,
                    }
                    .abi_encode(),
                    a.amount,
                ),
                Kind::Native => {
                    // Số dư native đã giảm sau các giao dịch token → tính lại.
                    let bal = match rpc.native_balance(wallet).await {
                        Ok(b) => b,
                        Err(e) => {
                            txlog.record(
                                &chain.name,
                                a,
                                U256::ZERO,
                                None,
                                "SKIPPED",
                                format!("không đọc được số dư native: {e}"),
                            )?;
                            stats.skipped += 1;
                            continue;
                        }
                    };
                    match native_amount(
                        bal,
                        U256::ZERO,
                        plan.fees.cost(a.gas_limit),
                        U256::from(chain.native_keep_wei),
                    ) {
                        Some(v) => (dest, v, Vec::new(), v),
                        None => {
                            txlog.record(
                                &chain.name,
                                a,
                                U256::ZERO,
                                None,
                                "SKIPPED",
                                "native còn lại không đủ trả phí".into(),
                            )?;
                            stats.skipped += 1;
                            continue;
                        }
                    }
                }
            };
            let raw = tx::sign(
                signer,
                TxParams {
                    chain_id: chain.chain_id,
                    nonce,
                    gas_limit: a.gas_limit,
                    max_fee_per_gas: plan.fees.max_fee_per_gas,
                    max_priority_fee_per_gas: plan.fees.max_priority_fee_per_gas,
                    to,
                    value,
                    input,
                },
            )?;
            let outcome = match rpc.send_raw(&raw).await {
                Err(e) => Err((None, format!("gửi bị từ chối: {e}"))),
                Ok(hash) => {
                    nonce += 1;
                    match wait_receipt(rpc, hash).await {
                        Ok(Some(true)) => Ok(hash),
                        Ok(Some(false)) => Err((Some(hash), "giao dịch bị revert".into())),
                        Ok(None) => Err((
                            Some(hash),
                            format!(
                                "chưa có receipt sau {}s — kiểm tra trên explorer",
                                RECEIPT_TIMEOUT.as_secs()
                            ),
                        )),
                        Err(e) => Err((Some(hash), format!("không đọc được receipt: {e}"))),
                    }
                }
            };
            match outcome {
                Ok(hash) => {
                    eprintln!(
                        "[{}] ✓ {} {} {} → {hash}",
                        chain.name,
                        wallet,
                        format_units(amount, a.decimals),
                        a.asset
                    );
                    txlog.record(&chain.name, a, amount, Some(hash), "OK", String::new())?;
                    stats.ok += 1;
                }
                Err((hash, note)) => {
                    eprintln!("[{}] ✗ {} {}: {note}", chain.name, wallet, a.asset);
                    txlog.record(&chain.name, a, amount, hash, "FAILED", note)?;
                    stats.failed += 1;
                    for rest in &actions[i + 1..] {
                        txlog.record(
                            &chain.name,
                            rest,
                            rest.amount,
                            None,
                            "SKIPPED",
                            "dừng vì giao dịch trước của ví bị lỗi".into(),
                        )?;
                        stats.skipped += 1;
                    }
                    break;
                }
            }
        }
    }
    Ok(stats)
}

async fn wait_receipt(rpc: &Rpc, hash: B256) -> Result<Option<bool>, RpcError> {
    let deadline = tokio::time::Instant::now() + RECEIPT_TIMEOUT;
    while tokio::time::Instant::now() < deadline {
        if let Some(ok) = rpc.receipt_status(hash).await? {
            return Ok(Some(ok));
        }
        tokio::time::sleep(RECEIPT_POLL).await;
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assess::Status;

    fn row(wallet: &str, chain: &str, asset: &str, token: &str, status: Status) -> Row {
        Row {
            wallet: wallet.into(),
            label: String::new(),
            chain: chain.into(),
            chain_id: 1,
            asset: asset.into(),
            token_address: token.into(),
            balance: "1".into(),
            balance_raw: "1".into(),
            decimals: 18,
            price_usd: None,
            value_usd: None,
            quote_usd: None,
            gas_usd: None,
            net_usd: None,
            needs_gas: false,
            native_balance: "0".into(),
            status,
            note: String::new(),
        }
    }

    const W1: &str = "0x1000000000000000000000000000000000000001";
    const W2: &str = "0x2000000000000000000000000000000000000002";
    const DEST: &str = "0x9000000000000000000000000000000000000009";
    const T: &str = "0xA0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48";

    #[test]
    fn selects_only_ok_rows_groups_by_chain_and_wallet_and_skips_destination() {
        let rows = vec![
            row(W1, "base", "ETH", "", Status::Ok),
            row(W1, "base", "USDC", T, Status::Ok),
            row(W1, "base", "SCAM", T, Status::Spam),
            row(W2, "arbitrum", "ETH", "", Status::Dust),
            row(DEST, "base", "ETH", "", Status::Ok),
        ];
        let sel = select(&rows, Address::from_str(DEST).unwrap(), &[]).unwrap();
        assert_eq!(sel.keys().collect::<Vec<_>>(), vec!["base"]);
        let base = &sel["base"];
        assert_eq!(base.len(), 1);
        assert_eq!(
            base[0]
                .1
                .iter()
                .map(|r| r.asset.as_str())
                .collect::<Vec<_>>(),
            vec!["ETH", "USDC"]
        );

        let only = select(
            &rows,
            Address::from_str(DEST).unwrap(),
            &["arbitrum".into()],
        )
        .unwrap();
        assert!(only.is_empty());
    }

    #[test]
    fn native_amount_leaves_room_for_token_fees_own_fee_and_keep() {
        let v = |n: u64| U256::from(n);
        assert_eq!(native_amount(v(1000), v(300), v(100), v(50)), Some(v(550)));
        assert_eq!(native_amount(v(1000), v(900), v(100), v(0)), None); // vừa đủ phí → không gửi 0
        assert_eq!(native_amount(v(100), v(300), v(10), v(0)), None);
    }

    #[test]
    fn max_fee_is_double_base_plus_tip_and_falls_back_to_gas_price() {
        let f = fees(Some(U256::from(10)), U256::from(2), U256::from(99));
        assert_eq!((f.max_fee_per_gas, f.max_priority_fee_per_gas), (22, 2));
        let legacy = fees(None, U256::from(2), U256::from(99));
        assert_eq!(
            (legacy.max_fee_per_gas, legacy.max_priority_fee_per_gas),
            (99, 99)
        );
        assert_eq!(f.cost(21_000), U256::from(462_000));
    }

    #[test]
    fn gas_margin_adds_twenty_percent() {
        assert_eq!(with_margin(21_000), 25_200);
    }
}
