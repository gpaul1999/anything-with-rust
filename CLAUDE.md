# CLAUDE.md
Behavioral guidelines to reduce common LLM coding mistakes. Merge with project-specific instructions as needed.
**Tradeoff:** These guidelines bias toward caution over speed. For trivial tasks, use judgment.

## 1. Think Before Coding
**Don't assume. Don't hide confusion. Surface tradeoffs.**

Before implementing:
- State your assumptions explicitly. If uncertain, ask.
- If multiple interpretations exist, present them - don't pick silently.
- If a simpler approach exists, say so. Push back when warranted.
- If something is unclear, stop. Name what's confusing. Ask.

## 2. Simplicity First
**Minimum code that solves the problem. Nothing speculative.**

- No features beyond what was asked.
- No abstractions for single-use code.
- No "flexibility" or "configurability" that wasn't requested.
- No error handling for impossible scenarios.
- If you write 200 lines and it could be 50, rewrite it.

Ask yourself: "Would a senior engineer say this is overcomplicated?" If yes, simplify.

## 3. Surgical Changes
**Touch only what you must. Clean up only your own mess.**

When editing existing code:
- Don't "improve" adjacent code, comments, or formatting.
- Don't refactor things that aren't broken.
- Match existing style, even if you'd do it differently.
- If you notice unrelated dead code, mention it - don't delete it.

When your changes create orphans:
- Remove imports/variables/functions that YOUR changes made unused.
- Don't remove pre-existing dead code unless asked.

The test: Every changed line should trace directly to the user's request.

## 4. Goal-Driven Execution
**Define success criteria. Loop until verified.**

Transform tasks into verifiable goals:
- "Add validation" → "Write tests for invalid inputs, then make them pass"
- "Fix the bug" → "Write a test that reproduces it, then make it pass"
- "Refactor X" → "Ensure tests pass before and after"

For multi-step tasks, state a brief plan:
```
1. [Step] → verify: [check]
2. [Step] → verify: [check]
3. [Step] → verify: [check]
```

Strong success criteria let you loop independently. Weak criteria ("make it work") require constant clarification.

## 5. Session Start
**Read project files before doing anything.**

At the start of every session, read in this order:
1. `CLAUDE.md` in the project root — project memory: stack, structure, decisions, known issues
2. `DEVLOG.md` — what was done recently

Do not browse the file tree, ask questions, or write code until these are read.
If any of these files don't exist yet, create them before proceeding.

## 6. Project: anything-with-rust
Kho vibe code các app nhỏ bằng Rust. Mỗi app là 1 crate độc lập.

- **Stack**: Rust (edition 2024), Cargo workspace ở root (`members = ["apps/*"]`).
- **Cấu trúc**: `apps/<ten-app>/` — mỗi app 1 crate; tạo bằng `cargo new apps/<ten-app>` rồi đổi
  `version`/`edition` sang `.workspace = true`.
- **Lệnh**: `cargo run -p <app>`, `cargo test --workspace`, `cargo clippy --workspace`, `cargo fmt --all`.
- **Convention**:
  - App tự chứa trong thư mục của nó; không tạo crate dùng chung khi chưa có ≥2 app thật sự cần.
  - Dependency khai ở crate của app (chỉ đưa lên `[workspace.dependencies]` khi ≥2 app dùng chung).
  - Thêm app mới → cập nhật bảng "Danh sách app" trong `README.md` và 1 dòng `DEVLOG.md`.
  - Trước khi commit: `cargo fmt --all && cargo clippy --workspace && cargo test --workspace` phải sạch.

## Skills & toolkits
Tuân theo bộ quy tắc & bảng routing tại https://github.com/gpaul1999/base-project-require-skills/blob/main/skills/README.md.
Skill đã cài nằm trong `.claude/skills/` (nguồn & mốc pin: `.claude/skills/SOURCES.md`).
- Trước khi commit thay đổi không tầm thường → `self-review` (auto, 3 bảng A/B/C).
- Viết tiếng Việt về code (chat, doc, comment) → `vietnamese-writing` (auto). Viết HLD/design doc → `write-hld` (auto).
- E2E test / browser / screenshot (app web) → `playwright-e2e` (auto), dùng Playwright MCP trong `.mcp.json`.
- Coding discipline → `mattpocock`: `tdd`, `diagnosing-bugs`, `code-review` (review nhánh/PR),
  `domain-modeling`, `codebase-design`, `research`, `resolving-merge-conflicts` (auto).
- Code đụng bảo mật (input, endpoint, auth, secrets, subprocess, upload…) → `secure-coding`.
  Chưa có reference cho Rust → áp nguyên tắc chung trong SKILL.md, có thể tham khảo `references/c.md`/`cpp.md` cho phần `unsafe`/FFI.
- Chỉ dùng toolkit đã được cài (gstack, spec-kit, taste-skill, marketingskills, markitdown, html-anything: **chưa cài**);
  nếu cần, báo user cài trước.

---
**Companion files**:
- `CLAUDE.md` — project memory: stack, structure, conventions, known issues, module status
- `DEVLOG.md` — change history: one line per task, entries older than 7 days auto-deleted,
  compress to summary line when exceeding 30 lines
