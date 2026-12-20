<p align="center">
  <img src="resources/appicon.png" width="100" height="100" alt="">
</p>

<h1 align="center">ResearchOS</h1>

<p align="center">
  在一个本地工作区里读论文、记实验、写周报。
</p>

<p align="center">
  <a href="README.md">English</a> · <strong>简体中文</strong> ·
  <a href="https://github.com/hk9992221/ResearchOS/releases">下载</a> ·
  <a href="LICENSE">Apache 2.0</a>
</p>

ResearchOS 是一款以项目为单位的桌面科研工具。读文献时，你可以把几篇论文的方法和结论放在一起比较，回到 PDF 核对原文，再把待验证的想法记成任务。做完实验后，可以按日期回顾项目活动，整理成周报。

工作区保存在你选择的本地文件夹中。阅读 PDF、写笔记、管理任务和使用关键词搜索都无需配置 AI 服务。

## 下载安装

从 [GitHub Releases](https://github.com/hk9992221/ResearchOS/releases) 下载与你的系统和处理器匹配的文件。下表列出文件名末尾的标识。

| 系统 | 处理器 | 安装包 | 免安装包 |
| --- | --- | --- | --- |
| Windows | x64 | `win-x64-setup.exe` | `win-x64-portable.exe` |
| macOS | Apple 芯片 | `mac-arm64.dmg` | `mac-arm64.zip` |
| macOS | Intel | `mac-x64.dmg` | `mac-x64.zip` |
| Linux | x64 | `linux-amd64.deb` 或 `linux-x86_64.rpm` | `linux-x86_64.AppImage` |

可用同一版本的 `SHA256SUMS.txt` 核对下载文件。已安装的用户可在欢迎页或「设置 → 软件更新」检查更新。应用会校验下载文件的大小和 SHA-256，Windows 用户点击「更新并重启」即可自动安装并重新打开应用。macOS 和 Linux 用户请手动安装校验通过的安装包。

如果匿名检查更新遇到 GitHub 限流，可在「设置 → 软件更新 → GitHub Token」保存[个人访问令牌](https://github.com/settings/personal-access-tokens/new)。只需公开仓库的只读权限。令牌保存在系统凭据库中，仅用于查询发布信息。点击「移除」即可恢复匿名检查。

**升级前请备份工作区。** 使用免安装版时，单独复制程序文件不会带走工作区和设置。

## 从第一篇论文开始

1. **创建项目。** 首次启动时选择一个空文件夹创建工作区，或打开已有的 ResearchOS 工作区。为当前课题新建一个项目。
2. **导入文献。** 打开项目中的「文献」，选择本地 PDF 文件夹，或从 Zotero 选择要导入的条目。可以把近期反复阅读的论文置顶。
3. **比较论文。** 勾选几篇论文，点击「对比所选文献」。试着添加「研究对象」「方法」「局限」三列，记录每篇论文的差异。带页码的证据可以跳回 PDF 核对。
4. **安排验证。** 在研究笔记里写下判断，把待验证的问题放到看板上。实验时记录每次运行的参数和结果，方便之后比较。
5. **整理周报。** 在「项目周报」里选择起止日期和撰写方式。选择「手写或粘贴」即可输入 Markdown，留空则从模板开始。也可以用内置 AI 起草，或让外部助手按相同日期范围取材。

## 常用功能

| 工作 | 可以做什么 |
| --- | --- |
| 文献整理 | 导入 BibTeX、RIS 和 EndNote XML，按标签或智能文件夹整理文献，导出所选条目的 BibTeX。 |
| 阅读与批注 | 把 PDF 高亮段落摘录到论文笔记，或用作想法的证据。使用 MinerU 批量转写时可跳过已完成的文献。双语阅读支持分段翻译，失败后可重试缺失的段落。 |
| 笔记与检索 | 用 Markdown 和数学公式记笔记，跨文献、笔记、想法和实验搜索。向量服务不可用时仍可用关键词查找。 |
| 实验与追溯 | 比较多次运行的结果，查看关联 Git 仓库的代码差异，追溯实验条件的变化。 |
| 插件 | 在「插件 → 发现」浏览插件，点开详情阅读 README。在「已安装」中管理启用状态和插件设置。 |

[插件市场](https://github.com/hk9992221/researchos-plugin-registrmain)提供项目资源库、论文阅读器增强和知识图谱与研究分析的源码及使用说明。如果 ResearchOS 2.0.0 的「发现」页为空，请按[插件源设置说明](https://github.com/hk9992221/researchos-plugin-registrmain#researchos-200)更新地址，刷新后在「发现」中安装。

## 可选服务与数据

- **PDF 解析**　确认转写后，选中的 PDF 会上传到 MinerU。轻量解析免令牌，精准解析需要在 [MinerU API 管理](https://mineru.net/apiManage/token) 获取令牌。设置里可以查看和修改令牌到期日。
- **AI 与搜索**　翻译、生成和语义检索会按任务向所选服务商发送相关文本或查询。只想在本地搜索时，选择「本地关键词」。
- **批量处理**　如果服务商支持 Files 和 Batch 接口，可在「AI 请求模式」中选择 OpenAI Batch，自动上传 JSONL 并取回结果。每批可能需要 24 小时，交互操作建议使用即时模式。
- **备份与恢复**　配置 AWS CLI v2 后，可将项目、笔记、受管附件和共享 PDF 加密备份到 S3。外部目录、设备授权、运行中的作业和插件私有数据不在备份内。**请单独保存恢复密钥。丢失密钥后无法恢复备份。**

### 连接外部助手

在「设置 → MCP 与命令行」中启用本地 MCP 服务，选择只读或读写权限。只需检索资料时选只读。要让助手保存周报草稿或局部替换其中一段，需开启读写权限。

这里也可以为 Codex 或 Claude Code 安装 ResearchOS 命令行工具和 Skill。命令行工具和脚本插件需要本机安装 Node.js。连接后，可以先试试这个只读请求。

> 列出当前项目本周完成的实验和仍受阻的任务，附上来源。先给我看提纲，不要写入周报。

更多示例见[项目与任务](resources/skills/researchos/references/projects.md)、[文献](resources/skills/researchos/references/literature.md)和[周报](resources/skills/researchos/references/weekly.md)。

## 本地开发

桌面端使用 Tauri 2、Rust、React 和 TypeScript，数据存储使用 SQLite。请准备 Node.js 22+、pnpm 10.11.0、稳定版 Rust 和对应平台的 [Tauri 构建依赖](https://v2.tauri.app/start/prerequisites/)。

```bash
git clone https://github.com/hk9992221/ResearchOS.git
cd ResearchOS
pnpm install --frozen-lockfile
pnpm rebuild
pnpm dev
```

| 命令 | 用途 |
| --- | --- |
| `pnpm typecheck` | 检查 TypeScript 类型 |
| `pnpm test` | 运行 Vitest 测试，适用于包含测试文件的工作树 |
| `pnpm test:native` | 运行 Rust 测试 |
| `pnpm build` | 构建前端和优化后的桌面程序 |
| `pnpm dist` | 为当前平台打包，输出到 `release/` |
| `pnpm generate:mcp` | 修改工具定义后重新生成 MCP 工具清单，构建时会检查清单是否同步 |

界面和桌面通信层在 [packages/desktop](packages/desktop/)，共享类型和插件 API 在 [packages/shared](packages/shared/)，核心模块和命令行工具在 [packages/core](packages/core/)。[native](native/) 包含 Rust 桌面服务、工作区存储、MCP 服务和插件宿主。

## 许可证

Copyright © 2026 hk9992221。ResearchOS 采用 [Apache License 2.0](LICENSE)。项目声明见 [NOTICE](NOTICE)，第三方依赖的声明和许可条款见 [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md) 和 [licenses](licenses/)。
