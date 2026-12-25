mod assess;
mod config;
mod discovery;
mod http;
mod keys;
mod pricing;
mod quote;
mod report;
mod rpc;
mod scan;
mod sweep;
mod tx;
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
    /// Gom các dòng OK trong report.json về 1 ví đích. Mặc định chỉ chạy thử.
    Sweep(SweepArgs),
}

#[derive(Parser)]
struct SweepArgs {
    /// Ví đích nhận toàn bộ token và native.
    #[arg(long)]
    to: alloy_primitives::Address,
    /// report.json do lệnh `scan` tạo.
    #[arg(long, default_value = "out/report.json")]
    report: PathBuf,
    #[arg(long, default_value = "chains.toml")]
    chains: PathBuf,
    /// Thư mục ghi sweep-plan.csv / sweep-log.csv.
    #[arg(long, default_value = "out")]
    out: PathBuf,
    /// Chỉ gom trên các chain này, vd. `--only base,arbitrum`.
    #[arg(long, value_delimiter = ',')]
    only: Vec<String>,
    /// Gửi giao dịch thật (cần --keys). Không có cờ này thì chỉ chạy thử.
    #[arg(long, requires = "keys")]
    execute: bool,
    /// File private key, mỗi dòng `private_key` hoặc `address,private_key`. Chỉ đọc khi có --execute.
    #[arg(long)]
    keys: Option<PathBuf>,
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
        Cmd::Sweep(args) => run_sweep(args).await,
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

async fn run_sweep(args: SweepArgs) -> Result<()> {
    if args.to.is_zero() {
        bail!("--to không được là địa chỉ 0x000…0");
    }
    let cfg = config::load(&args.chains)?;
    let rows = sweep::report_rows(&args.report)?;
    let selected = sweep::select(&rows, args.to, &args.only)?;
    if selected.is_empty() {
        println!("Không có dòng OK nào cần gom.");
        return Ok(());
    }
    for name in selected.keys() {
        sweep::find_chain(&cfg, name)?;
    }
    // Đọc key trước khi gọi mạng, để file key sai thì dừng ngay.
    let keys = match (&args.keys, args.execute) {
        (Some(path), true) => {
            let text = std::fs::read_to_string(path)
                .with_context(|| format!("không đọc được {}", path.display()))?;
            Some(keys::parse(&text)?)
        }
        _ => None,
    };

    let client = http::client()?;
    let mut plans = Vec::new();
    let mut failed_chains = Vec::new();
    // Theo thứ tự chain trong chains.toml.
    for chain in &cfg.chains {
        let Some(wallets) = selected.get(&chain.name) else {
            continue;
        };
        match sweep::plan_chain(&client, chain, wallets, args.to).await {
            Ok(p) => plans.push(p),
            Err(e) => {
                eprintln!("⚠ chain {} không lập được kế hoạch: {e:#}", chain.name);
                failed_chains.push(chain.name.clone());
            }
        }
    }

    std::fs::create_dir_all(&args.out)?;
    let plan_path = args.out.join("sweep-plan.csv");
    sweep::write_plan(&plan_path, &plans)?;
    sweep::print_plan(&plans, args.to);
    println!("Chi tiết: {}", plan_path.display());

    let Some(keys) = keys else {
        println!(
            "\nĐây là chạy thử, chưa gửi giao dịch nào. Gửi thật: thêm --execute --keys <file>."
        );
        if !failed_chains.is_empty() {
            std::process::exit(1);
        }
        return Ok(());
    };

    let total: usize = plans
        .iter()
        .map(|p| p.actions.iter().filter(|a| a.skip.is_none()).count())
        .sum();
    if total == 0 {
        println!("Không có giao dịch nào để gửi.");
        return Ok(());
    }
    let missing: std::collections::BTreeSet<_> = plans
        .iter()
        .flat_map(|p| &p.actions)
        .filter(|a| a.skip.is_none() && !keys.contains_key(&a.wallet))
        .map(|a| a.wallet)
        .collect();
    if !missing.is_empty() {
        println!(
            "⚠ thiếu key cho {} ví — giao dịch của các ví đó sẽ bị bỏ qua",
            missing.len()
        );
    }
    println!(
        "\nSẽ GỬI THẬT {total} giao dịch về {}. Gõ `yes` để tiếp tục:",
        args.to
    );
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    if answer.trim() != "yes" {
        println!("Đã huỷ, không gửi gì.");
        return Ok(());
    }

    let log_path = args.out.join("sweep-log.csv");
    let mut txlog = sweep::TxLog::open(&log_path)?;
    let mut stats = sweep::ExecStats::default();
    for plan in &plans {
        let s = sweep::execute_chain(plan, &keys, args.to, &mut txlog).await?;
        stats.ok += s.ok;
        stats.failed += s.failed;
        stats.skipped += s.skipped;
    }
    println!(
        "\nXong: {} thành công, {} lỗi, {} bỏ qua. Nhật ký: {}",
        stats.ok,
        stats.failed,
        stats.skipped,
        log_path.display()
    );
    if stats.failed > 0 || !failed_chains.is_empty() {
        std::process::exit(1);
    }
    Ok(())
}
