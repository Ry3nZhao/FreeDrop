# 参与贡献 / Contributing

感谢你愿意帮忙！FreeDrop 欢迎 bug 报告、真机测试结果、文档改进和代码。
*English speakers are welcome too — issues and pull requests in English are fine.*

## 先开 issue 再动大改动

- 修 bug、改文档、补测试：直接发 pull request 即可。
- 新功能、协议改动、换依赖、大范围重构：请先开一个 issue 说明想法，避免做完了方向不合适。
- 协议（`docs/PROTOCOL.md`）是各平台互通的约定，改它需要同时说明对旧版本的影响。

## 开发环境

| 部分 | 需要 |
|------|------|
| 核心库和命令行（`crates/`） | Rust stable（见 `rust-toolchain.toml`，最低 1.89） |
| 桌面应用（`apps/desktop`） | 上面这些，加 Node.js 22+ 和 pnpm；Linux 上还要 Tauri 的系统依赖（WebKitGTK 等） |
| Android | Android SDK / NDK，见 `docs/ANDROID.md` |

构建和运行方式见 `README.md` 的“构建”一节；界面有一个假数据的演示模式，不需要真设备就能调界面。

## 提交前请跑一遍

```sh
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# 改了桌面应用时
cd apps/desktop
pnpm install
pnpm build                                   # 含 vue-tsc 类型检查
cd src-tauri && cargo clippy --all-targets -- -D warnings
```

CI 会在 Windows 和 Linux 上跑同样的检查。会改写真实系统剪贴板的测试默认不跑（`--ignored`），见 README。

## 写代码的约定

- **从零实现，不抄代码。** 不要把其他项目（包括其他 AirDrop / Quick Share 类实现）的代码复制进来，
  也不要提交来自逆向工程、泄露资料或许可证不兼容的内容。可以参考公开的规范和文档，但请用自己的话写。
- `unsafe` 在工作区里默认禁止；确实需要的平台代码（例如 Win32 剪贴板）要局部放开并写清楚理由。
- 面向用户的文字同时改 `apps/desktop/src/i18n/zh-CN.ts` 和 `en.ts`。
- 平台专属的行为要按平台隔离（Rust 用 `cfg`，前端按 `platform` 判断），不要让一个平台的改动影响其他平台。
- 行为变了就同步改文档（`README.md`、`docs/`）。在真机上验证过什么、没验证什么，请如实写明。

## Pull request

- 一个 PR 只做一件事；提交信息第一行简短说明改了什么。
- 描述里写清楚：为什么改、怎么测的（在哪些系统 / 设备上）、有没有没测到的地方。
- 涉及界面的改动请附截图。

## 安全问题

请不要在公开 issue 里报告安全漏洞，做法见 [SECURITY.md](SECURITY.md)。

## 许可证

FreeDrop 以 GNU 通用公共许可证第 3 版发布，仅此版本（GPL-3.0-only，见 `LICENSE`）。
除非你另有声明，你提交的贡献都按同样的许可证授权，不附加其他条款。
引入新的依赖或数据之前，请确认它的许可证与 GPL-3.0 兼容，并在 `NOTICE` 里注明出处。

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in FreeDrop
shall be licensed under GPL-3.0-only, without any additional terms or conditions.
