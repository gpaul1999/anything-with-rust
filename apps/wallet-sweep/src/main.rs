mod assess;
mod config;
mod discovery;
mod http;
mod pricing;
mod quote;
mod report;
mod rpc;
mod scan;
mod wallets;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser)]
#[command(about = "Quét số dư nhiều ví trên nhiều chain EVM, xét token nào gom được")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Quét số dư và xuất report (chỉ cần địa chỉ ví, không cần private key).
    Scan(ScanArgs),
}

#[derive(Parser)]
struct ScanArgs {
    /// CSV mỗi dòng `address[,label]`.
    #[arg(long, default_value = "wallets.csv")]
    wallets: PathBuf,
    #[arg(long, default_value = "chains.toml")]
    chains: PathBuf,
    /// Thư mục ghi report.csv / report.json.
    #[arg(long, default_value = "out")]
    out: PathBuf,
    /// Chỉ quét các chain này (theo `name` trong chains.toml), vd. `--only ethereum,base`.
    #[arg(long, value_delimiter = ',')]
    only: Vec<String>,
    /// Ghi đè `min_usd` trong chains.toml.
    #[arg(long)]
    min_usd: Option<f64>,
    /// Không hỏi LI.FI (nhanh hơn, chỉ dựa vào giá DefiLlama).
    #[arg(long)]
    skip_quote: bool,
    /// Chỉ ghi các dòng status OK vào report.
    #[arg(long)]
    only_ok: bool,
}

#[tokio::main]
async fn main() -> Result<()> {
    match Cli::parse().cmd {
        Cmd::Scan(args) => run_scan(args).await,
    }
}

async fn run_scan(args: ScanArgs) -> Result<()> {
    let cfg = config::load(&args.chains)?;
    let text = std::fs::read_to_string(&args.wallets)
        .with_context(|| format!("không đọc được {}", args.wallets.display()))?;
    let wallets = wallets::parse(&text)?;

    let chains: Vec<&config::Chain> = cfg
        .chains
        .iter()
        .filter(|c| args.only.is_empty() || args.only.contains(&c.name))
        .collect();
    if chains.is_empty() {
        bail!("không có chain nào khớp --only {:?}", args.only);
    }
    eprintln!("Quét {} ví trên {} chain…", wallets.len(), chains.len());

    let shared = scan::Shared {
        cfg: &cfg,
        client: http::client()?,
        wallets: &wallets,
        price_throttle: http::Throttle::per_second(cfg.pricing.requests_per_second),
        quote_throttle: http::Throttle::per_second(cfg.quote.requests_per_minute / 60.0),
        lifi_key: std::env::var("LIFI_API_KEY").ok().filter(|k| !k.is_empty()),
        skip_quote: args.skip_quote,
        min_usd: args.min_usd.unwrap_or(cfg.min_usd),
    };

    // Các chain chạy song song; mỗi chain có giới hạn request RPC riêng.
    let results =
        futures::future::join_all(chains.iter().map(|c| scan::scan_chain(&shared, c))).await;

    let mut rows = Vec::new();
    let mut errors = Vec::new();
    for (chain, result) in chains.iter().zip(results) {
        match result {
            Ok(r) => {
                rows.extend(r.rows);
                errors.extend(r.warnings.into_iter().map(|w| report::ChainError {
                    chain: chain.name.clone(),
                    error: w,
                    fatal: false,
                }));
            }
            Err(e) => errors.push(report::ChainError {
                chain: chain.name.clone(),
                error: format!("{e:#}"),
                fatal: true,
            }),
        }
    }

    // Giữ thứ tự ví như file input, rồi theo thứ tự chain, rồi giá trị giảm dần.
    let wallet_index: std::collections::HashMap<String, usize> = wallets
        .iter()
        .enumerate()
        .map(|(i, w)| (w.address.to_checksum(None), i))
        .collect();
    let wallet_pos = |w: &str| wallet_index.get(w).copied().unwrap_or(usize::MAX);
    let chain_pos = |c: &str| {
        chains
            .iter()
            .position(|x| x.name == c)
            .unwrap_or(usize::MAX)
    };
    rows.sort_by(|a, b| {
        wallet_pos(&a.wallet)
            .cmp(&wallet_pos(&b.wallet))
            .then(chain_pos(&a.chain).cmp(&chain_pos(&b.chain)))
            .then(
                b.net_usd
                    .unwrap_or(f64::MIN)
                    .total_cmp(&a.net_usd.unwrap_or(f64::MIN)),
            )
    });
    if args.only_ok {
        rows.retain(|r| r.status == assess::Status::Ok);
    }

    report::write(&args.out, &rows, &errors)?;
    report::print_summary(&rows, &errors, &args.out);
    if errors.iter().any(|e| e.fatal) {
        std::process::exit(1);
    }
    Ok(())
}
