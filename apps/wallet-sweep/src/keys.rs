//! Đọc private key cho bước gom. Chỉ được gọi khi chạy `sweep --execute`.
//!
//! Mỗi dòng: `private_key` hoặc `address,private_key`. Địa chỉ luôn được tính lại từ key;
//! nếu dòng có ghi địa chỉ mà không khớp thì báo lỗi. Thông báo lỗi chỉ ghi số dòng,
//! không bao giờ chứa key.

use alloy_primitives::Address;
use alloy_signer_local::PrivateKeySigner;
use anyhow::{Result, bail};
use std::collections::HashMap;
use std::str::FromStr;

pub fn parse(text: &str) -> Result<HashMap<Address, PrivateKeySigner>> {
    let mut out = HashMap::new();
    for (i, raw) in text.lines().enumerate() {
        let line_no = i + 1;
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = line.split(',').map(str::trim).collect();
        if line_no == 1 && cols.iter().any(|c| c.eq_ignore_ascii_case("private_key")) {
            continue; // header
        }
        let (claimed, key) = match cols.as_slice() {
            [key] => (None, *key),
            [addr, key] => (Some(*addr), *key),
            _ => bail!("file key dòng {line_no}: cần `private_key` hoặc `address,private_key`"),
        };
        let Ok(signer) = PrivateKeySigner::from_str(key) else {
            bail!("file key dòng {line_no}: private key không hợp lệ");
        };
        if let Some(addr) = claimed {
            let Ok(addr) = Address::from_str(addr) else {
                bail!("file key dòng {line_no}: địa chỉ không hợp lệ");
            };
            if addr != signer.address() {
                bail!(
                    "file key dòng {line_no}: key không thuộc địa chỉ {addr} (key là của {})",
                    signer.address()
                );
            }
        }
        out.insert(signer.address(), signer);
    }
    if out.is_empty() {
        bail!("file key không có key nào");
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Khoá mặc định công khai của anvil/hardhat — không dùng cho tiền thật.
    const KEY: &str = "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80";
    const ADDR: &str = "0xf39Fd6e51aad88F6F4ce6aB8827279cffFb92266";

    #[test]
    fn derives_address_from_key_with_or_without_address_column() {
        let a = Address::from_str(ADDR).unwrap();
        assert!(parse(&format!("{KEY}\n")).unwrap().contains_key(&a));
        let with_header = format!("address,private_key\n{ADDR},{KEY}\n");
        assert!(parse(&with_header).unwrap().contains_key(&a));
    }

    #[test]
    fn mismatched_address_is_rejected_without_leaking_the_key() {
        let other = "0x70997970C51812dc3A010C7d01b50e0d17dc79C8";
        let err = parse(&format!("{other},{KEY}\n")).unwrap_err().to_string();
        assert!(err.contains("dòng 1"), "{err}");
        assert!(!err.contains(&KEY[2..]), "lỗi không được chứa key");
    }

    #[test]
    fn invalid_key_reports_line_only() {
        let err = parse("0x1234\n").unwrap_err().to_string();
        assert_eq!(err, "file key dòng 1: private key không hợp lệ");
    }
}
