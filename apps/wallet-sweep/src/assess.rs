//! Quyết định status của 1 dòng (ví, chain, tài sản) từ các dữ kiện đã thu thập.
//! Không gọi mạng — mọi dữ kiện được truyền vào.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, PartialOrd, Ord)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Status {
    /// Có giá trị thật, chuyển/bán được, còn lời sau phí gas.
    Ok,
    /// Có giá trị nhưng sau phí gas không còn bao nhiêu (dưới `min_usd`).
    Dust,
    /// Có route bán nhưng không lấy được giá ở đâu cả.
    NoPrice,
    /// Có giá nhưng aggregator không tìm được route bán.
    NoLiquidity,
    /// Chạy thử lệnh `transfer` từ ví thì bị revert.
    NotTransferable,
    /// Tên/symbol giống token rác airdrop.
    Spam,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Ok => "OK",
            Status::Dust => "DUST",
            Status::NoPrice => "NO_PRICE",
            Status::NoLiquidity => "NO_LIQUIDITY",
            Status::NotTransferable => "NOT_TRANSFERABLE",
            Status::Spam => "SPAM",
        }
    }
}

/// Kết quả hỏi aggregator bán toàn bộ số dư sang native coin.
#[derive(Debug, Clone, PartialEq)]
pub enum Quote {
    Route {
        to_usd: f64,
    },
    NoRoute {
        reason: String,
    },
    /// Gọi aggregator lỗi (mạng, rate limit…) — không kết luận được gì.
    Failed {
        reason: String,
    },
}

#[derive(Debug, Clone, Default)]
pub struct Facts {
    pub is_native: bool,
    pub symbol: String,
    pub name: String,
    /// số dư × giá DefiLlama
    pub value_usd: Option<f64>,
    pub price_confidence: Option<f64>,
    /// `None` = không kiểm tra (native) hoặc kiểm tra lỗi.
    pub transferable: Option<bool>,
    pub quote: Option<Quote>,
    /// Phí gas ước tính để chuyển tài sản này đi.
    pub gas_usd: Option<f64>,
    pub min_usd: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Assessment {
    pub status: Status,
    /// Số USD thực nhận (quote hoặc giá) trừ phí gas.
    pub net_usd: Option<f64>,
    pub note: String,
}

/// Giá có confidence thấp hơn mức này bị coi như không có giá (khi không có quote).
pub const MIN_PRICE_CONFIDENCE: f64 = 0.8;
/// Quote thấp hơn tỉ lệ này so với giá thị trường thì ghi chú "thanh khoản mỏng".
const THIN_LIQUIDITY_RATIO: f64 = 0.5;

pub fn assess(f: &Facts) -> Assessment {
    let mut notes: Vec<String> = Vec::new();

    if !f.is_native {
        if let Some(reason) = spam_reason(&f.symbol, &f.name) {
            return done(Status::Spam, None, format!("token rác: {reason}"));
        }
        if f.transferable == Some(false) {
            return done(
                Status::NotTransferable,
                None,
                "chạy thử transfer bị revert".into(),
            );
        }
    }

    let price_usd = match (f.value_usd, f.price_confidence) {
        (Some(v), Some(c)) if c < MIN_PRICE_CONFIDENCE => {
            notes.push(format!("giá DefiLlama độ tin cậy thấp ({c:.2}) ≈ ${v:.2}"));
            None
        }
        (v, _) => v,
    };

    let usable = if f.is_native {
        price_usd
    } else {
        match &f.quote {
            Some(Quote::Route { to_usd }) => {
                if let Some(v) = price_usd
                    && *to_usd < v * THIN_LIQUIDITY_RATIO
                {
                    notes.push(format!(
                        "thanh khoản mỏng: bán được ${to_usd:.2} so với giá ${v:.2}"
                    ));
                }
                Some(*to_usd)
            }
            Some(Quote::NoRoute { reason }) => {
                notes.push(format!("không có route bán: {reason}"));
                let value = price_usd
                    .map(|v| format!(" (giá ≈ ${v:.2})"))
                    .unwrap_or_default();
                return done(
                    Status::NoLiquidity,
                    None,
                    format!("{}{value}", notes.join("; ")),
                );
            }
            Some(Quote::Failed { reason }) => {
                notes.push(format!("không lấy được quote: {reason}"));
                price_usd
            }
            None => price_usd,
        }
    };

    let Some(usable) = usable else {
        return done(Status::NoPrice, None, notes.join("; "));
    };

    if f.gas_usd.is_none() {
        notes.push("chưa trừ phí gas (thiếu giá native coin)".into());
    }
    let net = usable - f.gas_usd.unwrap_or(0.0);
    let status = if net <= 0.0 || net < f.min_usd {
        Status::Dust
    } else {
        Status::Ok
    };
    done(status, Some(net), notes.join("; "))
}

fn done(status: Status, net_usd: Option<f64>, note: String) -> Assessment {
    Assessment {
        status,
        net_usd,
        note,
    }
}

/// Token rác airdrop thường nhét link/lời mời vào tên hoặc symbol, hoặc dùng ký tự
/// non-ASCII để giả token thật (vd. "USDС" với chữ С Cyrillic).
pub fn spam_reason(symbol: &str, name: &str) -> Option<&'static str> {
    const MARKERS: &[(&str, &str)] = &[
        ("http", "có link"),
        ("www.", "có link"),
        ("t.me", "có link Telegram"),
        (".com", "có tên miền"),
        (".io", "có tên miền"),
        (".org", "có tên miền"),
        (".net", "có tên miền"),
        (".xyz", "có tên miền"),
        (".app", "có tên miền"),
        (".fi", "có tên miền"),
        ("claim", "mời claim"),
        ("visit", "mời truy cập"),
        ("reward", "mời nhận thưởng"),
        ("airdrop", "mời nhận airdrop"),
        ("voucher", "voucher"),
        ("gift", "quà tặng"),
    ];
    for text in [symbol, name] {
        let lower = text.to_lowercase();
        if let Some((_, reason)) = MARKERS.iter().find(|(m, _)| lower.contains(m)) {
            return Some(reason);
        }
        if !text.is_ascii() {
            return Some("có ký tự non-ASCII");
        }
        if text.chars().any(char::is_control) {
            return Some("có ký tự điều khiển");
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token(symbol: &str) -> Facts {
        Facts {
            symbol: symbol.into(),
            name: format!("{symbol} Token"),
            transferable: Some(true),
            ..Default::default()
        }
    }

    #[test]
    fn token_with_sell_route_worth_more_than_gas_is_ok_and_net_is_quote_minus_gas() {
        let f = Facts {
            value_usd: Some(10.0),
            price_confidence: Some(0.99),
            quote: Some(Quote::Route { to_usd: 9.8 }),
            gas_usd: Some(0.3),
            ..token("ARB")
        };
        let a = assess(&f);
        assert_eq!(a.status, Status::Ok);
        assert!((a.net_usd.unwrap() - 9.5).abs() < 1e-9);
        assert_eq!(a.note, "");
    }

    #[test]
    fn half_dollar_is_still_ok_when_gas_is_cheap_and_no_minimum_set() {
        let f = Facts {
            quote: Some(Quote::Route { to_usd: 0.5 }),
            gas_usd: Some(0.01),
            ..token("OP")
        };
        assert_eq!(assess(&f).status, Status::Ok);
    }

    #[test]
    fn value_eaten_by_gas_or_below_minimum_is_dust() {
        let eaten = Facts {
            quote: Some(Quote::Route { to_usd: 2.0 }),
            gas_usd: Some(3.0),
            ..token("UNI")
        };
        assert_eq!(assess(&eaten).status, Status::Dust);

        let below_min = Facts {
            quote: Some(Quote::Route { to_usd: 2.0 }),
            gas_usd: Some(0.5),
            min_usd: 5.0,
            ..token("UNI")
        };
        let a = assess(&below_min);
        assert_eq!(a.status, Status::Dust);
        assert_eq!(a.net_usd, Some(1.5));
    }

    #[test]
    fn airdrop_spam_is_rejected_before_anything_else() {
        let f = Facts {
            name: "Visit uniswap-claim.com to claim".into(),
            quote: Some(Quote::Route { to_usd: 100.0 }),
            ..token("UNI-V4")
        };
        assert_eq!(assess(&f).status, Status::Spam);

        let homoglyph = Facts {
            quote: Some(Quote::Route { to_usd: 100.0 }),
            ..token("USDС")
        };
        assert_eq!(assess(&homoglyph).status, Status::Spam);
    }

    #[test]
    fn symbol_with_terminal_escape_codes_is_spam() {
        assert!(spam_reason("OK\u{1b}[2J", "x").is_some());
    }

    #[test]
    fn missing_gas_estimate_is_called_out_in_note() {
        let f = Facts {
            quote: Some(Quote::Route { to_usd: 3.0 }),
            ..token("UNI")
        };
        let a = assess(&f);
        assert_eq!(a.status, Status::Ok);
        assert!(a.note.contains("chưa trừ phí gas"), "{}", a.note);
    }

    #[test]
    fn token_whose_transfer_reverts_is_not_transferable() {
        let f = Facts {
            transferable: Some(false),
            value_usd: Some(50.0),
            ..token("PAUSED")
        };
        assert_eq!(assess(&f).status, Status::NotTransferable);
    }

    #[test]
    fn priced_token_without_sell_route_is_no_liquidity_and_note_keeps_the_price() {
        let f = Facts {
            value_usd: Some(12.0),
            price_confidence: Some(0.95),
            quote: Some(Quote::NoRoute {
                reason: "No available quotes".into(),
            }),
            ..token("XYZ")
        };
        let a = assess(&f);
        assert_eq!(a.status, Status::NoLiquidity);
        assert!(a.note.contains("$12.00"), "{}", a.note);
    }

    #[test]
    fn token_without_any_price_but_with_route_is_valued_by_the_route() {
        let f = Facts {
            quote: Some(Quote::Route { to_usd: 4.0 }),
            gas_usd: Some(0.1),
            ..token("NEW")
        };
        assert_eq!(assess(&f).status, Status::Ok);
    }

    #[test]
    fn quote_far_below_market_price_is_flagged_thin_liquidity() {
        let f = Facts {
            value_usd: Some(100.0),
            price_confidence: Some(0.99),
            quote: Some(Quote::Route { to_usd: 20.0 }),
            ..token("THIN")
        };
        let a = assess(&f);
        assert_eq!(a.status, Status::Ok);
        assert!(a.note.contains("thanh khoản mỏng"), "{}", a.note);
    }

    #[test]
    fn when_quote_call_failed_fall_back_to_confident_price_only() {
        let failed = || {
            Some(Quote::Failed {
                reason: "429".into(),
            })
        };
        let confident = Facts {
            value_usd: Some(7.0),
            price_confidence: Some(0.99),
            quote: failed(),
            ..token("A")
        };
        assert_eq!(assess(&confident).status, Status::Ok);

        let shaky = Facts {
            value_usd: Some(7.0),
            price_confidence: Some(0.3),
            quote: failed(),
            ..token("B")
        };
        assert_eq!(assess(&shaky).status, Status::NoPrice);
    }

    #[test]
    fn native_coin_uses_price_and_is_never_checked_for_spam() {
        let f = Facts {
            is_native: true,
            symbol: "ETH".into(),
            value_usd: Some(0.02),
            price_confidence: Some(0.99),
            gas_usd: Some(0.05),
            ..Default::default()
        };
        assert_eq!(assess(&f).status, Status::Dust);

        let rich = Facts {
            value_usd: Some(30.0),
            ..f
        };
        assert_eq!(assess(&rich).status, Status::Ok);
    }
}
