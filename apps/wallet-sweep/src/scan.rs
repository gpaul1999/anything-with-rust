//! Quét 1 chain: số dư native → tìm token → số dư token → metadata → giá → chạy thử
//! transfer → quote bán → xét status.

use crate::assess::{self, Facts, Quote};
use crate::config::{Chain, Config};
use crate::discovery::Discoverer;
use crate::http::Throttle;
use crate::pricing::{self, Price};
use crate::quote::Lifi;
use crate::report::Row;
use crate::rpc::{
    Rpc, RpcError, balanceOfCall, decimalsCall, decode_decimals, decode_text, decode_u256,
    getEthBalanceCall, is_revert, nameCall, symbolCall, transferCall,
};
use crate::wallets::Wallet;
use alloy_primitives::{Address, U256, address};
use alloy_sol_types::SolCall;
use anyhow::{Context, Result};
use std::collections::{BTreeSet, HashMap};

/// Địa chỉ nhận khi chạy thử `transfer` (chỉ là `eth_call`, không gửi giao dịch thật).
const SIM_RECEIVER: Address = address!("000000000000000000000000000000000000dEaD");

pub struct Shared<'a> {
    pub cfg: &'a Config,
    pub client: reqwest::Client,
    pub wallets: &'a [Wallet],
    pub price_throttle: Throttle,
    pub quote_throttle: Throttle,
    pub lifi_key: Option<String>,
    pub skip_quote: bool,
    pub min_usd: f64,
}

pub struct ChainResult {
    pub rows: Vec<Row>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone)]
struct Meta {
    symbol: String,
    name: String,
    decimals: Option<u8>,
}

pub async fn scan_chain(sh: &Shared<'_>, chain: &Chain) -> Result<ChainResult> {
    let log = |m: String| eprintln!("[{}] {m}", chain.name);
    let mut warnings = Vec::new();
    let rpc = Rpc::new(
        sh.client.clone(),
        chain.rpc_urls.clone(),
        chain.rpc_requests_per_second,
        chain.multicall,
        chain.multicall_batch,
    );

    let latest = rpc.block_number().await.context("eth_blockNumber")?;
    let gas_price = rpc.gas_price().await.context("eth_gasPrice")?;
    let addrs: Vec<Address> = sh.wallets.iter().map(|w| w.address).collect();

    // 1. Số dư native
    let mc = rpc.multicall_address();
    let calls = addrs
        .iter()
        .map(|a| (mc, getEthBalanceCall { addr: *a }.abi_encode()))
        .collect();
    let native: Vec<U256> = rpc
        .multicall(calls)
        .await
        .with_context(|| {
            format!("đọc số dư native qua Multicall3 {mc} (kiểm tra `multicall` trong chains.toml)")
        })?
        .into_iter()
        .map(|r| r.as_ref().and_then(|b| decode_u256(b)).unwrap_or_default())
        .collect();
    log(format!(
        "block {latest}, {} ví có native > 0",
        native.iter().filter(|b| !b.is_zero()).count()
    ));

    // 2. Tìm token
    let disc = Discoverer {
        chain,
        rpc: &rpc,
        client: &sh.client,
        cache_dir: &sh.cfg.cache_dir,
    };
    let tokens_by_wallet = disc.discover(&addrs, latest).await.context("tìm token")?;

    // 3. Số dư token
    let pairs: Vec<(usize, Address)> = addrs
        .iter()
        .enumerate()
        .flat_map(|(i, a)| {
            tokens_by_wallet
                .get(a)
                .into_iter()
                .flatten()
                .map(move |t| (i, *t))
        })
        .collect();
    let calls = pairs
        .iter()
        .map(|(i, t)| (*t, balanceOfCall { owner: addrs[*i] }.abi_encode()))
        .collect();
    let balances = rpc.multicall(calls).await.context("đọc số dư token")?;
    let held: Vec<(usize, Address, U256)> = pairs
        .iter()
        .zip(balances)
        .filter_map(|((i, t), r)| {
            r.as_ref()
                .and_then(|b| decode_u256(b))
                .filter(|b| !b.is_zero())
                .map(|b| (*i, *t, b))
        })
        .collect();
    log(format!(
        "{} cặp (ví, token) cần xét, {} có số dư > 0",
        pairs.len(),
        held.len()
    ));

    // 4. Metadata token
    let tokens: Vec<Address> = held
        .iter()
        .map(|h| h.1)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let calls = tokens
        .iter()
        .flat_map(|t| {
            [
                (*t, symbolCall {}.abi_encode()),
                (*t, nameCall {}.abi_encode()),
                (*t, decimalsCall {}.abi_encode()),
            ]
        })
        .collect();
    let raw = rpc
        .multicall(calls)
        .await
        .context("đọc symbol/name/decimals")?;
    let meta: HashMap<Address, Meta> = tokens
        .iter()
        .zip(raw.chunks(3))
        .map(|(t, r)| {
            let text = |i: usize| {
                r[i].as_ref()
                    .and_then(|b| decode_text(b))
                    .unwrap_or_default()
            };
            let decimals = r[2].as_ref().and_then(|b| decode_decimals(b));
            (
                *t,
                Meta {
                    symbol: text(0),
                    name: text(1),
                    decimals,
                },
            )
        })
        .collect();

    // 5. Giá
    let mut keys = vec![chain.native_price_id.clone()];
    keys.extend(
        tokens
            .iter()
            .map(|t| pricing::token_key(&chain.defillama_chain, *t)),
    );
    let prices = match pricing::fetch(
        &sh.client,
        &sh.price_throttle,
        &sh.cfg.pricing.defillama_url,
        &keys,
    )
    .await
    {
        Ok(p) => p,
        Err(e) => {
            let msg = format!("không lấy được giá DefiLlama: {e:#}");
            log(msg.clone());
            warnings.push(msg);
            HashMap::new()
        }
    };
    let native_price = prices.get(&chain.native_price_id.to_lowercase()).copied();
    let gas_cost_usd = |gas: u64| -> Option<f64> {
        native_price.map(|p| units_to_f64(gas_price * U256::from(gas), 18) * p.usd)
    };
    let erc20_gas_wei = gas_price * U256::from(chain.transfer_gas_erc20);

    let mut rows = Vec::new();

    // 6. Dòng native
    for (i, bal) in native.iter().enumerate() {
        if bal.is_zero() {
            continue;
        }
        let facts = Facts {
            is_native: true,
            symbol: chain.native_symbol.clone(),
            value_usd: native_price.map(|p| units_to_f64(*bal, 18) * p.usd),
            price_confidence: native_price.and_then(|p| p.confidence),
            gas_usd: gas_cost_usd(chain.transfer_gas_native),
            min_usd: sh.min_usd,
            ..Default::default()
        };
        let a = assess::assess(&facts);
        rows.push(make_row(
            sh,
            chain,
            i,
            &facts,
            native_price,
            None,
            18,
            *bal,
            *bal,
            false,
            None,
            a,
        ));
    }

    // 7. Dòng token: chạy thử transfer, hỏi quote, xét status
    let lifi = Lifi {
        client: &sh.client,
        throttle: &sh.quote_throttle,
        base: &sh.cfg.quote.lifi_url,
        slippage: sh.cfg.quote.slippage,
        api_key: sh.lifi_key.clone(),
    };
    for (n, (i, token, bal)) in held.iter().enumerate() {
        let m = &meta[token];
        let wallet = addrs[*i];
        let Some(decimals) = m.decimals else {
            let facts = Facts {
                symbol: m.symbol.clone(),
                name: m.name.clone(),
                ..Default::default()
            };
            let a = assess::Assessment {
                status: assess::Status::NoPrice,
                net_usd: None,
                note: "không đọc được decimals() — có thể không phải ERC-20 chuẩn".into(),
            };
            rows.push(make_row(
                sh,
                chain,
                *i,
                &facts,
                None,
                Some(*token),
                0,
                *bal,
                native[*i],
                false,
                None,
                a,
            ));
            continue;
        };
        let price = prices
            .get(&pricing::token_key(&chain.defillama_chain, *token))
            .copied();
        let mut facts = Facts {
            symbol: m.symbol.clone(),
            name: m.name.clone(),
            value_usd: price.map(|p| units_to_f64(*bal, decimals) * p.usd),
            price_confidence: price.and_then(|p| p.confidence),
            gas_usd: gas_cost_usd(chain.transfer_gas_erc20),
            min_usd: sh.min_usd,
            ..Default::default()
        };

        let mut extra_note = None;
        if assess::spam_reason(&m.symbol, &m.name).is_none() {
            let data = transferCall {
                to: SIM_RECEIVER,
                amount: *bal,
            }
            .abi_encode();
            facts.transferable = match rpc.eth_call(Some(wallet), *token, data).await {
                // Token không chuẩn (vd. USDT trên Ethereum) không trả gì khi thành công.
                Ok(ret) if ret.is_empty() => Some(true),
                Ok(ret) => Some(decode_u256(&ret).is_some_and(|v| !v.is_zero())),
                Err(RpcError::Node { code, message }) if is_revert(code, &message) => Some(false),
                Err(e) => {
                    extra_note = Some(format!("không chạy thử được transfer: {e}"));
                    None
                }
            };
            if facts.transferable != Some(false) && !sh.skip_quote {
                facts.quote = Some(lifi.quote(chain.chain_id, *token, *bal, wallet).await);
            }
        }

        let mut a = assess::assess(&facts);
        if let Some(extra) = extra_note {
            a.note = if a.note.is_empty() {
                extra
            } else {
                format!("{}; {extra}", a.note)
            };
        }
        let needs_gas = native[*i] < erc20_gas_wei;
        let quote_usd = match &facts.quote {
            Some(Quote::Route { to_usd }) => Some(*to_usd),
            _ => None,
        };
        rows.push(make_row(
            sh,
            chain,
            *i,
            &facts,
            price,
            Some(*token),
            decimals,
            *bal,
            native[*i],
            needs_gas,
            quote_usd,
            a,
        ));
        if (n + 1) % 20 == 0 {
            log(format!("đã xét {}/{} token", n + 1, held.len()));
        }
    }

    log(format!("xong: {} dòng", rows.len()));
    Ok(ChainResult { rows, warnings })
}

#[allow(clippy::too_many_arguments)]
fn make_row(
    sh: &Shared<'_>,
    chain: &Chain,
    wallet_idx: usize,
    facts: &Facts,
    price: Option<Price>,
    token: Option<Address>,
    decimals: u8,
    balance: U256,
    native_balance: U256,
    needs_gas: bool,
    quote_usd: Option<f64>,
    a: assess::Assessment,
) -> Row {
    let w = &sh.wallets[wallet_idx];
    Row {
        wallet: w.address.to_checksum(None),
        label: w.label.clone(),
        chain: chain.name.clone(),
        chain_id: chain.chain_id,
        asset: facts.symbol.clone(),
        token_address: token.map(|t| t.to_checksum(None)).unwrap_or_default(),
        balance: format_units(balance, decimals),
        balance_raw: balance.to_string(),
        decimals,
        price_usd: price.map(|p| p.usd),
        value_usd: facts.value_usd.map(round4),
        quote_usd: quote_usd.map(round4),
        gas_usd: facts.gas_usd.map(round4),
        net_usd: a.net_usd.map(round4),
        needs_gas,
        native_balance: format_units(native_balance, 18),
        status: a.status,
        note: a.note,
    }
}

fn round4(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}

/// Số nguyên `v` với `decimals` chữ số thập phân → chuỗi thập phân, bỏ số 0 thừa ở cuối.
pub fn format_units(v: U256, decimals: u8) -> String {
    let s = v.to_string();
    let d = decimals as usize;
    if d == 0 {
        return s;
    }
    let padded = format!("{s:0>width$}", width = d + 1);
    let (int, frac) = padded.split_at(padded.len() - d);
    let frac = frac.trim_end_matches('0');
    if frac.is_empty() {
        int.to_string()
    } else {
        format!("{int}.{frac}")
    }
}

fn units_to_f64(v: U256, decimals: u8) -> f64 {
    // format_units luôn cho chuỗi số hợp lệ; f64 đủ chứa cả U256::MAX.
    format_units(v, decimals).parse().unwrap_or(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_units_places_decimal_point_and_trims_zeros() {
        assert_eq!(format_units(U256::from(1_500_000u64), 6), "1.5");
        assert_eq!(format_units(U256::from(42u64), 18), "0.000000000000000042");
        assert_eq!(
            format_units(U256::from(3_000_000_000_000_000_000u128), 18),
            "3"
        );
        assert_eq!(format_units(U256::from(7u64), 0), "7");
    }
}
