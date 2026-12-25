# anything-with-rust

Nơi vibe code các app nhỏ bằng Rust. Mỗi app là một crate trong `apps/`, tất cả chung một Cargo workspace.

## Dùng

```bash
cargo run -p hello        # chạy một app
cargo new apps/<ten-app>  # tạo app mới (tự vào workspace)
cargo test --workspace    # test tất cả
```

## Danh sách app

| App | Mô tả |
|-----|-------|
| `hello` | App mẫu |
| [`wallet-sweep`](apps/wallet-sweep) | Quét số dư nhiều ví EVM trên 11 chain, xét token nào có giá trị thật và bán được, xuất CSV/JSON |
