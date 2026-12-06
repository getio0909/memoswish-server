[English](README.md)

# 忆刷服务端 Memoswish Server

[![CI](https://github.com/getio0909/memoswish-server/actions/workflows/server.yml/badge.svg)](https://github.com/getio0909/memoswish-server/actions/workflows/server.yml) [![License](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)

> **只读镜像仓库：** 本仓库是服务端的只读镜像。完整公开源码见 [**getio0909/memoswish**](https://github.com/getio0909/memoswish)。请通过下方的 Issues 和 Discussions 链接提交反馈，漏洞请按 [SECURITY.md](SECURITY.md) 私下报告。在完成单一公开上游切换（OPEN7）前，代码变更经由唯一可写上游合入，公开仓库暂不接收直接的 Pull Request。本仓库的 [GitHub Releases](https://github.com/getio0909/memoswish-server/releases) 当前提供 `v1.0.0-rc.1`；最终 `1.0.0` Linux 服务端发行包和 GHCR 容器镜像文档将在资格验证并推广后在此发布。

官网与文档：<https://getio0909.github.io/memoswish-website/zh-cn/>

忆刷（Memoswish）是一款单一的 Apache-2.0 开源滑动闪卡微学习应用，目前处于 1.0 候选版阶段，并将持续公开开发，本仓库是它的 Rust 服务端镜像。服务端提供应用用到的 HTTP API，用 FSRS 生成复习信息流，也支持导入 Anki 卡组和忆刷 DeckPack。MCP 客户端可以通过 stdio 或 Streamable HTTP 管理学习内容。默认使用 SQLite 和本地资产存储；换一种部署方式，也可以用 PostgreSQL 和兼容 S3 的存储。

## 下载发行版

当前公开的服务端下载为本仓库 [GitHub Releases](https://github.com/getio0909/memoswish-server/releases) 中的 `v1.0.0-rc.1`。最终 `1.0.0` 预构建 Linux 压缩包（`x86_64` 与 `aarch64`）、CycloneDX SBOM、`SHA256SUMS` 校验清单、Sigstore 签名包以及 GHCR 容器镜像摘要将在资格验证并推广后仅通过 [GitHub Releases](https://github.com/getio0909/memoswish-server/releases) 和 GHCR 发布（不上架应用商店）。当前 `v1.0.0-rc.1` 的校验命令与文件清单见[官网下载页](https://getio0909.github.io/memoswish-website/zh-cn/download/)。

对于 `1.0.0`，`x86_64` 为 Tier 1（资格待验），覆盖单实例 SQLite 或 PostgreSQL 和本地磁盘。`aarch64` 压缩包和两种 OCI 架构均为 Tier 2（尽力支持），提供 CI 冒烟与尽力支持。由单维护者对最新 `1.x` 版本提供尽力维护。实际认定以对应版本说明为准。

`1.0.0` 推广后，将 `tag` 设为下载的版本标签，把七个附件下载到空目录，验证后再解开对应架构的压缩包和 `memoswish-deployment-helpers.tar.gz`（当前 `v1.0.0-rc.1` 请按[官网下载页](https://getio0909.github.io/memoswish-website/zh-cn/download/)的步骤验证）：

```sh
tag=v1.0.0
gh attestation verify SHA256SUMS --bundle provenance.sigstore.json --repo getio0909/memoswish-server \
  --cert-identity "https://github.com/getio0909/memoswish-server/.github/workflows/release.yml@refs/tags/$tag" --source-ref "refs/tags/$tag"
sha256sum --strict -c SHA256SUMS
```

## 环境要求

需要带有 Cargo、rustfmt 和 Clippy 的稳定版 Rust。本次验证用的是 Rust 1.100.0。构建需要 C/C++ 工具链和 CMake，下面的命令还要用到 GNU Make 和 curl。

## 快速开始

在仓库根目录运行以下命令。

```sh
make run-server
```

服务端监听 `127.0.0.1:8787`，首次启动时会写入演示卡片。在另一个终端里检查服务是否已经起来。

```sh
curl --fail http://127.0.0.1:8787/v1/server-info
```

用[忆刷客户端](https://github.com/getio0909/memoswish-app)（或从[完整主仓库](https://github.com/getio0909/memoswish)构建）连接服务端。如果要从本地 MCP 客户端启动服务端，可以用 `make mcp-stdio`。

## 配置

参考[内嵌部署配置示例](server/config/memoswishd.example.toml)，用全局参数 `--config` 把配置文件传给 `memoswishd`。对于可以覆盖的选项，优先级从高到低依次是命令行参数、环境变量、TOML 文件和内置默认值。单用户模式不需要登录，本地开发时请保留默认监听地址。语音合成默认未配置。

[水平部署配置示例](server/config/memoswishd.horizontal.example.toml)需要外部的 PostgreSQL、Redis 和兼容 S3 的对象存储。如果选用外部认证、语音或邮件服务，需要分别配置。

## 构建与测试

在仓库根目录运行以下命令。

```sh
cargo build --locked --manifest-path server/Cargo.toml -p memoswishd
make server-check
```

默认的工作区测试使用 SQLite。标记为忽略的集成测试各有运行前提，例如 PostgreSQL、Redis、espeak-ng 或备份工具。

## 目录结构

- `server/` 包含 Cargo 工作区、配置示例和容器构建文件。
- `protocol/` 包含 JSON Schema 和协议测试数据。`compatibility/` 包含历史协议及数据库迁移测试数据。
- `brand/` 提供共享构建信息。`scripts/` 提供测试和备份工具。
- `deploy/` 包含单实例服务、反向代理和监控配置示例。

## 贡献、支持与安全

请在公开主仓库 [getio0909/memoswish](https://github.com/getio0909/memoswish) 提交 [Issue](https://github.com/getio0909/memoswish/issues) 或参与 [Discussions](https://github.com/getio0909/memoswish/discussions)；在完成单一公开上游切换（OPEN7）前，代码变更经由唯一可写上游合入，公开仓库暂不接收直接的 Pull Request。请阅读[贡献指南](CONTRIBUTING.md)、[支持说明](SUPPORT.md)、[维护者说明](MAINTAINERS.md)和[行为准则](CODE_OF_CONDUCT.md)（[官方简体中文译本](https://www.contributor-covenant.org/zh-cn/version/2/1/code_of_conduct/)）。请按[安全政策](SECURITY.md)私下报告漏洞。

## 许可证

[Apache-2.0](LICENSE)。依赖项的授权声明见 [THIRD_PARTY_NOTICES.txt](THIRD_PARTY_NOTICES.txt)。仓库中的品牌图稿同样采用该许可证。根据其第 6 条，该许可证不授予将 Memoswish 名称或标志用作商标的权利。
