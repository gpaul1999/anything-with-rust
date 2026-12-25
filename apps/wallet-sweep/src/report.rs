//! Ghi kết quả scan: `report.csv` (mở bằng Excel/Sheets), `report.json` (input cho bước gom),
//! và bảng tóm tắt in ra terminal.

use crate::assess::Status;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

/// 1 dòng = 1 tài sản có số dư > 0 của 1 ví trên 1 chain.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Row {
    pub wallet: String,
    pub label: String,
    pub chain: String,
    pub chain_id: u64,
    pub asset: String,
    /// Rỗng với native coin.
    pub token_address: String,
    pub balance: String,
    pub balance_raw: String,
    pub decimals: u8,
    pub price_usd: Option<f64>,
    pub value_usd: Option<f64>,
    pub quote_usd: Option<f64>,
    pub gas_usd: Option<f64>,
    pub net_usd: Option<f64>,
    /// Ví không đủ native coin để trả phí chuyển token này.
    pub needs_gas: bool,
    pub native_balance: String,
    pub status: Status,
    pub note: String,
}

#[derive(Debug, Serialize)]
pub struct ChainError {
    pub chain: String,
    pub error: String,
    /// `true` = cả chain không quét được; `false` = cảnh báo, chain vẫn có kết quả.
    pub fatal: bool,
}

#[derive(Serialize)]
struct JsonReport<'a> {
    generated_at_unix: u64,
    rows: &'a [Row],
    errors: &'a [ChainError],
}

pub fn write(dir: &Path, rows: &[Row], errors: &[ChainError]) -> Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("không tạo được {}", dir.display()))?;

    let csv_path = dir.join("report.csv");
    let mut w = csv::Writer::from_path(&csv_path)
        .with_context(|| format!("không ghi được {}", csv_path.display()))?;
    for r in rows {
        let mut r = r.clone();
        r.label = csv_safe(&r.label);
        r.asset = csv_safe(&r.asset);
        r.note = csv_safe(&r.note);
        w.serialize(&r)?;
    }
    w.flush()?;

    let generated_at_unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default();
    let json = serde_json::to_vec_pretty(&JsonReport {
        generated_at_unix,
        rows,
        errors,
    })?;
    std::fs::write(dir.join("report.json"), json)?;
    Ok(())
}

/// Symbol token do người tạo token tự đặt. Ô bắt đầu bằng `= + - @` sẽ bị Excel/Sheets
/// chạy như công thức (vd. `=HYPERLINK(...)`) → thêm `'` ở đầu để chỉ hiện dạng chữ.
fn csv_safe(s: &str) -> String {
    if s.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        format!("'{s}")
    } else {
        s.to_string()
    }
}

pub fn print_summary(rows: &[Row], errors: &[ChainError], out_dir: &Path) {
    let mut by_status: BTreeMap<Status, usize> = BTreeMap::new();
    let mut by_chain: BTreeMap<&str, (usize, f64)> = BTreeMap::new();
    let mut by_asset: BTreeMap<(&str, &str), f64> = BTreeMap::new();
    let mut wallets_ok = std::collections::BTreeSet::new();
    let mut needs_gas = 0;
    for r in rows {
        *by_status.entry(r.status).or_default() += 1;
        if r.status == Status::Ok {
            let net = r.net_usd.unwrap_or(0.0);
            let e = by_chain.entry(&r.chain).or_default();
            e.0 += 1;
            e.1 += net;
            *by_asset.entry((&r.chain, &r.asset)).or_default() += net;
            wallets_ok.insert(&r.wallet);
            if r.needs_gas {
                needs_gas += 1;
            }
        }
    }

    println!("\n=== Kết quả scan ===");
    println!("Số dòng có số dư: {}", rows.len());
    for (s, n) in &by_status {
        println!("  {:<17} {n}", s.as_str());
    }

    println!("\nCó thể gom (status OK), theo chain:");
    let mut chains: Vec<_> = by_chain.into_iter().collect();
    chains.sort_by(|a, b| b.1.1.total_cmp(&a.1.1));
    for (chain, (n, usd)) in &chains {
        println!("  {chain:<12} {n:>4} dòng   ${usd:>12.2}");
    }

    println!("\nTài sản giá trị nhất (OK):");
    let mut assets: Vec<_> = by_asset.into_iter().collect();
    assets.sort_by(|a, b| b.1.total_cmp(&a.1));
    for ((chain, asset), usd) in assets.iter().take(15) {
        println!("  {asset:<12} {chain:<12} ${usd:>12.2}");
    }

    let total: f64 = chains.iter().map(|c| c.1.1).sum();
    println!("\nTổng có thể gom: ${total:.2} từ {} ví", wallets_ok.len());
    if needs_gas > 0 {
        println!(
            "Cần nạp gas trước: {needs_gas} dòng token OK nằm ở ví không đủ native để trả phí"
        );
    }
    for e in errors {
        let kind = if e.fatal {
            "lỗi, không có kết quả"
        } else {
            "cảnh báo"
        };
        println!("⚠ chain {} {kind}: {}", e.chain, e.error);
    }
    println!(
        "\nĐã ghi {} và {}",
        out_dir.join("report.csv").display(),
        out_dir.join("report.json").display()
    );
}

#[cfg(test)]
mod tests {
    use super::csv_safe;

    #[test]
    fn cells_that_spreadsheets_would_run_as_formulas_are_neutralised() {
        assert_eq!(
            csv_safe("=HYPERLINK(\"http://x\")"),
            "'=HYPERLINK(\"http://x\")"
        );
        assert_eq!(csv_safe("@SUM(A1)"), "'@SUM(A1)");
        assert_eq!(csv_safe("USDC"), "USDC");
    }
}
