# DEVLOG

Nhật ký thay đổi. 1 dòng / task. Entry > 7 ngày tự dọn; > 30 dòng thì nén thành dòng tóm tắt.

- 2026-12-25: `wallet-sweep sweep`: chuyển thẳng các dòng OK trong report.json về 1 ví đích. Mặc định chạy thử (đọc lại số dư, `eth_estimateGas`, ghi `sweep-plan.csv`, không cần key); `--execute --keys` ký EIP-1559, hỏi gõ `yes`, gửi tuần tự chờ receipt, ghi `sweep-log.csv`. Token trước, native sau; bỏ qua ví thiếu gas / không có key. Test e2e trên anvil. Chưa có: tự nạp gas, bán, bridge.
- 2026-12-25: App `wallet-sweep` lệnh `scan`: số dư native + ERC-20 trên 11 chain EVM qua Multicall3; tìm token bằng Blockscout API hoặc tự quét log `Transfer` (có cache chạy tiếp); giá DefiLlama, quote bán LI.FI, chạy thử `transfer`, lọc spam → status OK/DUST/NO_PRICE/NO_LIQUIDITY/NOT_TRANSFERABLE/SPAM; xuất `report.csv` + `report.json`. Test e2e trên anvil + mock giá/quote. Chưa chạy với mạng thật (container chặn RPC/DefiLlama/LI.FI).
- 2026-12-25: Import skill từ `gpaul1999/base-project-require-skills` (chế độ init): vendored `self-review`, `vietnamese-writing`, `write-hld`, `playwright-e2e` (+ Playwright MCP `@0.0.77` trong `.mcp.json`); external mattpocock 7 skill @ `8b78b53` và `secure-coding` @ `b5ba80e` — lấy từ upstream tại đúng SHA pin vì fork `gpaul1999/*` không truy cập được. Tạo `CLAUDE.md` (base §1–5 + mục project + routing).
- 2026-12-25: Dựng Cargo workspace (`apps/*`) + app mẫu `hello`.
