# wallet-sweep

Quét số dư của nhiều ví EVM trên nhiều chain (Ethereum, Arbitrum, Optimism, Base, zkSync Era,
Linea, Scroll, Blast, Polygon, BNB Chain, Avalanche), xét token nào **có giá trị thật và bán/chuyển
được**, rồi xuất report để gom tiền về.

Lệnh `scan` **chỉ cần địa chỉ ví**, không đọc private key. Nếu file ví có cột trông giống private key,
app từ chối chạy.

## Chạy

```bash
cd apps/wallet-sweep
cp wallets.example.csv wallets.csv     # rồi điền địa chỉ của bạn: address,label
cargo run --release -- scan
```

Kết quả nằm trong `out/`:
- `report.csv`: mở bằng Excel / Google Sheets. Mỗi dòng là 1 tài sản có số dư > 0 của 1 ví trên 1 chain
  (ví có tiền ở 3 chain thì có ít nhất 3 dòng).
- `report.json`: cùng dữ liệu, dùng làm input cho bước gom tiền sau này.
- Terminal in bảng tóm tắt: tổng USD gom được theo chain, theo token, số ví cần nạp gas trước.

Tuỳ chọn hay dùng:

| Tuỳ chọn | Tác dụng |
|---|---|
| `--only ethereum,base` | Chỉ quét các chain này |
| `--min-usd 0.5` | Dòng có `net_usd` dưới $0.5 bị đánh `DUST` |
| `--only-ok` | Report chỉ có các dòng `OK` |
| `--skip-quote` | Không hỏi LI.FI, chỉ dựa vào giá DefiLlama (nhanh hơn, kém chắc chắn hơn) |
| `--wallets`, `--chains`, `--out` | Đổi đường dẫn file ví / cấu hình / thư mục kết quả |

Biến môi trường `LIFI_API_KEY` (không bắt buộc, lấy miễn phí ở portal của LI.FI) giúp hỏi quote nhanh hơn.

## App làm gì với mỗi chain

1. Đọc số dư native của mọi ví qua Multicall3 (mỗi request gộp tới 300 lần đọc).
2. Tìm các token mỗi ví từng nhận:
   - `blockscout`: hỏi API Blockscout (miễn phí, không cần key).
   - `logs`: làm giống indexer của explorer, tức là quét event `Transfer` gửi tới ví bằng `eth_getLogs`
     từ block 0. Tiến độ được lưu trong `.wallet-sweep-cache/`, nên dừng giữa chừng thì lần sau chạy
     tiếp, và các lần scan sau chỉ quét các block mới.
3. Đọc lại số dư từng token trên chain và lấy symbol / decimals.
4. Lấy giá USD từ DefiLlama.
5. Với mỗi token có số dư, gắn status theo thứ tự:

| Status | Nghĩa |
|---|---|
| `SPAM` | Tên/symbol có link, lời mời "claim/visit/reward", ký tự non-ASCII giả token thật |
| `NOT_TRANSFERABLE` | Chạy thử `transfer` toàn bộ số dư từ ví (`eth_call`, không gửi thật) bị revert, ví dụ token bị pause hoặc ví bị blacklist |
| `NO_LIQUIDITY` | LI.FI không tìm được route bán sang native coin (cột `note` vẫn ghi giá nếu có) |
| `NO_PRICE` | Không có giá và cũng không hỏi được route bán |
| `DUST` | Số USD thực nhận trừ phí gas ≤ 0 hoặc dưới `--min-usd` |
| `OK` | Bán/chuyển được và còn lời sau phí gas |

Cột `needs_gas = true`: ví giữ token nhưng không đủ native coin để trả phí chuyển, nên phải nạp gas
cho ví đó trước khi gom.

Các cột USD:
- `value_usd`: số dư × giá.
- `quote_usd`: số USD thực nhận nếu bán ngay trên DEX, đã tính slippage.
- `gas_usd`: phí gas ước tính cho 1 lần chuyển.
- `net_usd`: lấy `quote_usd` (không có thì `value_usd`) trừ `gas_usd`.

## Gom tiền: `sweep`

Lấy các dòng `OK` trong `out/report.json` và chuyển **thẳng** toàn bộ về 1 ví đích (chưa bán, chưa
bridge, chưa tự nạp gas). **Mặc định chỉ chạy thử.**

```bash
cargo run --release -- sweep --to 0xVÍ_ĐÍCH
```

Chạy thử không cần private key và không gửi gì:
- Đọc lại số dư hiện tại trên chain (report có thể đã cũ).
- Chạy thử từng giao dịch bằng `eth_estimateGas` để lấy gas limit.
- In tóm tắt và ghi `out/sweep-plan.csv`: mỗi dòng là `SEND` hoặc `SKIP` kèm lý do.

Lý do bị `SKIP` thường gặp:
- `cần nạp gas`: ví có token nhưng không đủ native để trả phí.
- `số dư hiện tại là 0`: tiền đã được chuyển đi sau lúc scan.
- `chạy thử bị lỗi`: giao dịch sẽ thất bại nếu gửi.

Gửi thật:

```bash
cargo run --release -- sweep --to 0xVÍ_ĐÍCH --execute --keys keys.csv
```

- `keys.csv`: mỗi dòng `private_key` hoặc `address,private_key`. Địa chỉ được tính lại từ key; nếu ghi
  địa chỉ mà không khớp thì app dừng. Key không bao giờ được in ra hay ghi vào file nào.
  `.gitignore` đã chặn `keys*.csv`, `*.key`, `*.keys`.
- App in kế hoạch rồi **hỏi xác nhận: gõ `yes`** mới gửi. Kiểm tra kỹ địa chỉ `--to`, vì giao dịch
  đã gửi thì không lấy lại được.
- Ví không có key trong file: các giao dịch của ví đó bị bỏ qua.
- Mỗi ví: chuyển token trước, chuyển native sau cùng (native trả phí cho các giao dịch token).
  Lượng native gửi = số dư − phí tối đa − `native_keep_wei`. Phần dư rất nhỏ sẽ còn lại trong ví,
  vì phí thực trả thường thấp hơn phí tối đa.
- Gửi lần lượt từng giao dịch và chờ receipt (tối đa 180 giây). Một giao dịch lỗi hoặc treo thì
  dừng các giao dịch còn lại **của ví đó** và chuyển sang ví khác.
- Mỗi giao dịch được ghi ngay vào `out/sweep-log.csv` (ghi nối, không đè lần trước):
  tx hash, `OK` / `FAILED` / `SKIPPED`, lý do.
- Phí tối đa mỗi gas = 2 × base fee + tip.

Chưa làm (chờ quyết định): tự nạp gas cho ví thiếu, bán token sang một loại tiền chung,
bridge về 1 chain.

## Cấu hình `chains.toml`

RPC công khai miễn phí hay giới hạn số request và độ rộng của `eth_getLogs`. Chain nào chậm hoặc lỗi
thì thêm URL RPC riêng (Alchemy, Infura, QuickNode…, gói free là đủ) lên **đầu** `rpc_urls`.
Quét log trên chain nhiều block (BNB Chain, Avalanche) có thể mất cả giờ với RPC công khai.

Phí gas là ước tính: `transfer_gas_*` × gas price hiện tại. Trên các chain OP Stack (Optimism, Base,
Blast) chưa cộng phần phí dữ liệu L1, phần này thường dưới 1 cent.

## Giới hạn hiện tại

- Chỉ có token ERC-20 và native coin. Chưa có NFT, vị thế staking/LP, chain không phải EVM.
- Token không phát event `Transfer` khi được cộng số dư (hiếm) sẽ không được tìm thấy.
- `sweep` mới chuyển thẳng; chưa tự nạp gas, chưa bán hay bridge.
- Giao dịch gửi dạng EIP-1559 (type 2). Chain nào không nhận type 2 thì `sweep` báo lỗi khi gửi.
