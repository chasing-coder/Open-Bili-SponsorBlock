<div align="center">
  <img src="docs/assets/mascot.svg" width="174" alt="OBSB 小电视">
  <h1>Open Bili SponsorBlock</h1>
  <p><strong>为 B 站搭一台自己的空降助手服务器。</strong></p>
  <p>分享跳过时间，审核社区标注，让同一个视频的每一分 P 都有独立的片段记录。</p>
  <p><img src="docs/assets/stack.svg" width="454" alt="Rust 2024 · Axum 0.8 · SQLite WAL · Apache 2.0"></p>
  <p>
    <a href="https://chasing.dev/">官网 · chasing.dev</a> ·
    <a href="#quickstart">快速启动</a> ·
    <a href="#preview">界面预览</a> ·
    <a href="#deploy">生产部署</a> ·
    <a href="https://github.com/chasing-coder/Open-Bili-SponsorBlock/issues">反馈问题</a>
  </p>
</div>

---

假设一个视频有两集，第一集的赞助口播在 01:22 开始，第二集同一时刻正在讲正题。OBSB 使用 **BV 号和 CID** 一起查找片段。兼容客户端会拿到当前分 P 的时间区间、分类和建议动作，决定何时跳过或静音。

| 你想做什么 | OBSB 提供什么 |
| --- | --- |
| 看视频 | 查询已公开片段，按分 P 区分结果。访客无需登录即可查询 |
| 参与标注 | 提交片段、投票、修改分类，查看自己的贡献统计 |
| 维护站点 | 在后台审核投稿、管理用户、分配 Lua 策略，按 UUID 追溯操作 |
| 接入推理 | 在没有人工标注时调度外部程序，查看排队、处理和重试状态 |

> [!IMPORTANT]
> **首次启动会创建空数据库。** 仓库包含服务端、网页和推理接口，不分发社区数据集、专有模型、权重或训练数据。无需 GPU 或模型即可部署、投稿和审核。[为什么暂不开源模型？](#model)

<a id="quickstart"></a>
## 快速启动

准备好 [Rust 稳定版与 Cargo](https://rustup.rs/)、[Python 3.10+](https://www.python.org/downloads/) 和本机 C 编译工具链。前端使用原生 HTML、CSS 和 JavaScript，无需 Node.js。

```sh
git clone https://github.com/chasing-coder/Open-Bili-SponsorBlock.git
cd Open-Bili-SponsorBlock
```

**Windows · PowerShell**

```powershell
.\obsb.cmd dev
```

**Linux / macOS · Python 入口**

```sh
python3 scripts/obsb.py dev
```

打开 [本地首页](http://127.0.0.1:8082/)，再在另一个终端试一次只读查询。

```sh
curl "http://127.0.0.1:8082/api/skipSegments?videoID=BV0000000001&cid=1"
```

示例使用虚构的 BV 号。新库返回 HTTP 200 和 `[]` 就说明服务可以接收请求了。

### 接入客户端

1. 在兼容客户端的「空降助手 → 服务器地址」填写服务根地址。同机开发使用 `http://127.0.0.1:8082`，其他设备需填写它们能访问的服务器地址。
2. 只查询已有片段时，可以跳过登录。需要个人凭证时，先由站长配置 GitHub 或 Google 登录。
3. 在用户中心按设备创建凭证，保存只显示一次的 Token 和服务器地址。不要在截图、日志或 Issue 中公开它们。

<a id="preview"></a>
## 界面预览

<table>
  <tr>
    <td width="50%"><a href="docs/assets/home.png"><img src="docs/assets/home.png" alt="宣传首页"></a><br><strong>首页</strong> · 进入用户中心或查看队列</td>
    <td width="50%"><a href="docs/assets/account.png"><img src="docs/assets/account.png" alt="用户中心"></a><br><strong>用户中心</strong> · 管理设备凭证和队列隐私</td>
  </tr>
  <tr>
    <td><a href="docs/assets/queue.png"><img src="docs/assets/queue.png" alt="AI 分析队列"></a><br><strong>分析队列</strong> · 按 BV、CID、触发人或状态筛选</td>
    <td><a href="docs/assets/admin.png"><img src="docs/assets/admin.png" alt="片段审核后台"></a><br><strong>管理后台</strong> · 核对时间区间并审核投稿</td>
  </tr>
</table>

截图使用演示数据，点击可查看原图。AI 配额和任务取决于站点是否启用外部推理。

<a id="deploy"></a>
## 部署到生产环境

在项目根目录运行以下命令。非 Windows 环境可将 `.\obsb.cmd` 换成 `python3 scripts/obsb.py`。

```powershell
.\obsb.cmd publish
.\obsb.cmd admin setup ops
.\obsb.cmd start
```

第二步仅在首次创建管理员时执行。把输出的密钥保存到身份验证器，再访问 [本机管理后台](http://127.0.0.1:8081/admindashboard/)。远程访问后台需要 HTTPS。

| | 开发 | 生产 |
| --- | --- | --- |
| 默认监听地址 | `127.0.0.1:8082` | `127.0.0.1:8081` |
| 配置和数据库 | `development/` | `production/` |
| 前端资源 | `development/frontend/` | `production/releases/<版本号>/frontend/` |

**更新时可以保持旧服务在线。** `publish` 会测试、编译并用临时数据库试跑新版本。验证通过后，下次 `start` 才会使用它。切换同一端口需要短暂重启。

## 深入了解

- [生产配置模板](development/examples/obsb.example.toml) · [开发配置模板](development/examples/development.toml) · [Lua 策略示例](development/examples/policy.example.lua)
- [Rust 服务端](development/backend/) · [浏览器界面](development/frontend/) · [反馈采集](development/training-feedback/) · [发布脚本](scripts/obsb.py)

服务基于 [Axum](https://github.com/tokio-rs/axum) 和 [SQLite WAL](https://www.sqlite.org/wal.html)。

<a id="model"></a>
## 为什么暂不开源模型？

OBSB 开放了服务端、前端和外部推理接口。目前用于识别赞助片段的模型及其权重暂不公开，主要有四方面考虑。

- **识别效果还不稳定。** 模型有时会漏掉赞助口播，也可能把正常内容误判为广告，导致观众跳过想看的部分。
- **降低针对性规避的风险。** 公开权重后，针对特定版本反复测试、调整口播以绕过识别会更容易。
- **技术路线还没定型。** 我们仍在比较不同的识别方案，现有模型未必会成为长期维护的版本。
- **数据来源仍有争议。** 社区标注等数据能否用于训练、基于这些数据训练的模型能否分发，都需要进一步厘清。

自部署时，你可以直接使用片段查询、投稿、投票和审核功能。如果需要自动分析，也可以通过外部推理接口接入自己的模型。

## 致谢

感谢 **Bilibili SponsorBlock（小电视空降助手）** 社区的每一位标注者。你们逐段标出的起止时间为 OBSB 提供了高质量数据，也启发了这个项目。OBSB 参照原有接口设计，方便空降助手生态中的兼容客户端接入。

感谢 [SponsorBlock](https://github.com/ajayyy/SponsorBlock) 提出的社区协作方式，让一个人标出的片段可以帮更多人跳过赞助口播。

[![Built with OpenAI Codex](docs/assets/codex.svg)](https://openai.com/codex/)

开发过程中，我们使用 **OpenAI Codex** 作为编程工具，由 **GPT 6.3 Astra** 辅助代码重构、界面设计和文档编写。

## 许可证

本仓库代码按 [Apache License 2.0](LICENSE) 发布。仓库外的专有模型、权重和数据集不在本次授权范围内。
