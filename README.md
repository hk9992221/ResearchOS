<p align="center">
  <img src="resources/appicon.png" width="100" height="100" alt="">
</p>

<h1 align="center">ResearchOS</h1>

<p align="center">
  Read papers, track experiments, and write weekly reports in one local workspace.
</p>

<p align="center">
  <strong>English</strong> · <a href="README.zh-CN.md">简体中文</a> ·
  <a href="https://github.com/hk9992221/ResearchOS/releases">Download</a> ·
  <a href="LICENSE">Apache 2.0</a>
</p>

ResearchOS is a desktop app that organizes research by project. Compare the methods and findings of several papers side by side, jump back to the source PDF to check a claim, and turn open questions into tasks. After running an experiment, review the project's activity over a date range and use it to write your weekly report.

Your workspace lives in a local folder you choose. Reading PDFs, taking notes, managing tasks, and searching by keyword all work without an AI provider.

## Download and install

Choose a file from [GitHub Releases](https://github.com/hk9992221/ResearchOS/releases) that matches your operating system and processor. Look for the following filename endings.

| System | Processor | Installer | Standalone |
| --- | --- | --- | --- |
| Windows | x64 | `win-x64-setup.exe` | `win-x64-portable.exe` |
| macOS | Apple silicon | `mac-arm64.dmg` | `mac-arm64.zip` |
| macOS | Intel | `mac-x64.dmg` | `mac-x64.zip` |
| Linux | x64 | `linux-amd64.deb` or `linux-x86_64.rpm` | `linux-x86_64.AppImage` |

You can verify a download against the matching `SHA256SUMS.txt`. If you already use ResearchOS, check for updates on the welcome screen or under **Settings → Updates**. The app verifies the file size and SHA-256 checksum of each update it downloads. On Windows, choose **Update and restart** to install the verified Setup package automatically. On macOS and Linux, install the verified package manually.

If GitHub limits anonymous checks, save a [personal access token](https://github.com/settings/personal-access-tokens/new) under **Settings → Updates → GitHub Token**. Read-only access to public repositories is enough. ResearchOS stores the token in your system credential store and uses it only to check releases. Choose **Remove** to resume anonymous checks.

**Back up your workspace before upgrading.** Copying a standalone executable leaves your workspace and settings behind.

## Start with a paper

1. **Create a project.** On first launch, choose an empty folder for a new workspace or open an existing ResearchOS workspace. Create a project for your research question.
2. **Import papers.** Open **Literature** in the project. Import a local folder of PDFs or select items from Zotero. Pin the papers you return to most often.
3. **Compare findings.** Select a few papers and choose **Compare selected papers**. Try adding columns for the study population, method, and limitations. Follow a page reference back to the PDF to check the evidence.
4. **Plan a test.** Write down your interpretation in a research note and add open questions to the Kanban board. Record the parameters and results of each experiment run so you can compare them later.
5. **Review the week.** Open **Project Weekly**, choose a date range, and select **Write or paste** to enter Markdown. Leave the text blank to start from a template. You can also generate a draft with the built-in AI or ask an external assistant to gather material for the same dates.

## Everyday tools

| Task | What you can do |
| --- | --- |
| Organize a library | Import BibTeX, RIS, and EndNote XML. Organize papers with tags and smart folders, then export selected entries as BibTeX. |
| Read and annotate | Turn PDF highlights into paper notes or evidence for an idea. Skip previously parsed files in MinerU batches. For bilingual reading, retry missing translation segments without starting over. |
| Take notes and search | Write Markdown with math notation. Search across papers, notes, ideas, and experiments. Keyword search stays available if the embedding service fails. |
| Trace experiments | Compare results across runs and check changes in a linked Git repository to see how the code evolved. |
| Manage plugins | Browse **Plugins → Discover** and open a plugin's details to read its README. Use **Installed** to enable plugins and adjust their settings. |

Open the [plugin catalog](https://github.com/hk9992221/researchos-plugin-registrmain) for the source and guides for all three plugins. If **Discover** is empty in ResearchOS 2.0.0, [update the registry URL](https://github.com/hk9992221/researchos-plugin-registrmain#researchos-200), then refresh and install from **Discover**.

## Optional services and your data

- **PDF parsing** uploads selected PDFs to MinerU after you confirm. Lite mode works without a token. For precision mode, get a token from [MinerU API management](https://mineru.net/apiManage/token). You can view or edit its expiry date in settings.
- **AI and search** send relevant text or queries to your chosen provider for translation, generation, or semantic search. Select **Local keywords** to keep searches on your device.
- **Batch processing** requires a provider with Files and Batch endpoints. Choose OpenAI Batch under **AI request mode** to upload JSONL requests and retrieve results automatically. A batch can take up to 24 hours. Use instant mode for interactive work.
- **Backup and restore** uses AWS CLI v2 to back up projects, notes, managed attachments, and shared PDFs to S3 with encryption. External folders, device authorizations, running jobs, and private plugin data are excluded. **Keep the recovery key separately. You need it to restore a backup.**

### Connect an external assistant

Enable the local MCP server under **Settings → MCP & CLI**. Choose read-only access for research queries. To let an assistant save a weekly draft or replace a passage in it, enable read-write access.

The same panel can install the ResearchOS CLI and companion skill for Codex or Claude Code. The CLI and script plugins require a local Node.js runtime. After connecting, try a read-only request.

> List the experiments completed this week and the tasks still blocked in this project. Include sources. Show me an outline first and leave the weekly report unchanged.

See the command examples for [projects and tasks](resources/skills/researchos/references/projects.md), [literature](resources/skills/researchos/references/literature.md), and [weekly reports](resources/skills/researchos/references/weekly.md).

## Local development

The desktop app uses Tauri 2, Rust, React, TypeScript, and SQLite. Install Node.js 22+, pnpm 10.11.0, stable Rust, and the [Tauri build prerequisites](https://v2.tauri.app/start/prerequisites/) for your platform.

```bash
git clone https://github.com/hk9992221/ResearchOS.git
cd ResearchOS
pnpm install --frozen-lockfile
pnpm rebuild
pnpm dev
```

| Command | Purpose |
| --- | --- |
| `pnpm typecheck` | Check TypeScript types |
| `pnpm test` | Run Vitest in a checkout that contains test files |
| `pnpm test:native` | Run Rust tests |
| `pnpm build` | Build the UI and optimized desktop executable |
| `pnpm dist` | Package the app for the current platform in `release/` |
| `pnpm generate:mcp` | Regenerate the MCP catalog after editing tool definitions. The build checks that it is current. |

The UI and desktop bridge live in [packages/desktop](packages/desktop/), shared types and the plugin API in [packages/shared](packages/shared/), and core modules and the CLI in [packages/core](packages/core/). The [native](native/) directory contains the Rust desktop services, workspace storage, MCP server, and plugin host.

## License

Copyright © 2026 hk9992221. ResearchOS is distributed under the [Apache License 2.0](LICENSE). See [NOTICE](NOTICE) for project notices and [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md) and [licenses](licenses/) for third-party terms.
