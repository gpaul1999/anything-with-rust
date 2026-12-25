//! Đọc danh sách ví từ CSV: mỗi dòng `address[,label]`.
//!
//! Lệnh scan chỉ cần địa chỉ. Nếu file có cột trông giống private key thì từ chối đọc,
//! để key không bị chép sang label rồi bị ghi ra report.

use alloy_primitives::Address;
use anyhow::{Context, Result, bail};
use std::collections::HashSet;
use std::str::FromStr;

#[derive(Debug, Clone, PartialEq)]
pub struct Wallet {
    pub address: Address,
    pub label: String,
}

pub fn parse(text: &str) -> Result<Vec<Wallet>> {
    let mut wallets = Vec::new();
    let mut seen = HashSet::new();
    for (i, raw) in text.lines().enumerate() {
        let line_no = i + 1;
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = line.split(',').map(str::trim).collect();
        if cols.iter().any(|c| looks_like_private_key(c)) {
            bail!(
                "dòng {line_no}: có cột trông giống private key. Lệnh scan chỉ cần địa chỉ ví \
                 (address,label) — hãy bỏ cột key khỏi file này."
            );
        }
        if cols.len() > 2 {
            bail!(
                "dòng {line_no}: chỉ nhận 2 cột address,label (đang có {} cột)",
                cols.len()
            );
        }
        if line_no == 1 && cols[0].eq_ignore_ascii_case("address") {
            continue; // header
        }
        let address = Address::from_str(cols[0])
            .with_context(|| format!("dòng {line_no}: địa chỉ không hợp lệ: {:?}", cols[0]))?;
        if !seen.insert(address) {
            continue;
        }
        let label = cols.get(1).copied().unwrap_or("").to_string();
        wallets.push(Wallet { address, label });
    }
    if wallets.is_empty() {
        bail!("file ví không có địa chỉ nào");
    }
    Ok(wallets)
}

fn looks_like_private_key(s: &str) -> bool {
    let hex = s.strip_prefix("0x").unwrap_or(s);
    hex.len() == 64 && hex.chars().all(|c| c.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "0x00000000219ab540356cBB839Cbe05303d7705Fa";
    const B: &str = "0xd8dA6BF26964aF9D7eEd9e03E53415D37aA96045";

    #[test]
    fn reads_address_and_optional_label_skipping_header_comments_and_duplicates() {
        let text = format!("address,label\n# ví chính\n{A},main\n\n{B}\n{A},dup\n");
        let wallets = parse(&text).unwrap();
        assert_eq!(wallets.len(), 2);
        assert_eq!(wallets[0].address, Address::from_str(A).unwrap());
        assert_eq!(wallets[0].label, "main");
        assert_eq!(wallets[1].label, "");
    }

    #[test]
    fn refuses_file_that_contains_a_private_key_column() {
        let key = "4c0883a69102937d6231471b5dbb6204fe5129617082792ae468d01a3f362318";
        let err = parse(&format!("{A},0x{key}\n")).unwrap_err().to_string();
        assert!(err.contains("private key"), "{err}");
        assert!(!err.contains(key), "thông báo lỗi không được chứa key");
    }

    #[test]
    fn rejects_invalid_address_with_line_number() {
        let err = parse(&format!("{A}\nnot-an-address\n"))
            .unwrap_err()
            .to_string();
        assert!(err.contains("dòng 2"), "{err}");
    }
}
