# 项目、任务与想法

用 `researchos project list --json` 找活动项目，归档项目加 `--status archived`。用 `project overview --project P` 了解项目，用 `search --scope project --project P --query 关键词` 做项目内搜索。

看板先查 `column list --project P` 和 `task list --project P`，用返回的 ID 操作。想法与证据分别使用 `idea` 和 `evidence` 分组。只读模式会隐藏写入命令。

## 首页与工作续接

通过 `researchos tools --schemas --json` 读取已授权的工具名、命令与 JSON Schema。示例中 P、Q 是项目 ID，N 是笔记 ID，A 是论文 ID，K 表示每次逻辑写入独有的幂等键。重试同一操作时保持参数和键一致。

```text
researchos dashboard get --refresh --json
researchos dashboard get --inactive-days 14 --json
researchos dashboard tasks --project-ids '["P","Q"]' --group upcoming --limit 20 --json
researchos dashboard tasks --blocked true --json
researchos dashboard preferences-update --pinned-project-ids '["P","Q"]' --capture-project-id P --key K1
researchos dashboard capture --project P --kind task --title "复核样本" --key K2
researchos project resume --project P --json
researchos project end-session --project P --reminder "继续分析误差" --key K3
researchos project task-suggestions --project P --json
researchos project open-material --project P --kind note --entity-id N --split-paper-id A --page 4 --key K4
researchos project provenance --project P --from 2026-12-01T00:00:00+08:00 --until 2026-12-31T23:59:59.999+08:00 --granularity month --format markdown --out timeline.md
```

- `dashboard get` 同时提供统计、项目卡片、最近动态、按项目的可继续工作、待处理和截止任务。inactive_days 只筛选项目卡片。desktop_available 为 false 时，窗口本地偏好及阅读位置暂时不可用。
- `dashboard tasks` 默认查所有活动项目。group 可取 all、overdue、today、upcoming、future、undated。使用 next_cursor 继续查询时保持筛选条件不变。as_of 是本地日期基准，total 是过滤后总数。检查 unavailable_projects 以确认是否有项目未能统计。
- `dashboard capture` 的 kind 支持 task、note、idea。每次写入须明确指定项目。默认将其记作快速记录目标，可加 `--remember false`。置顶列表按传入顺序替换，空数组清空，目标项目用 null 清除。
- 续接与结束时可用 positions 指定最多 12 条位置，例如 `[{"kind":"note","entityId":"N","cursor":12,"at":"2026-12-18T08:00:00.000Z"}]`。省略时读取当前桌面的项目阅读位置。历史标题和笔记正文使用当前实体数据。
- `project open-material` 会改变桌面页面。支持 note、pdf、run、experiment、idea、task。笔记可传 block、cursor、split_note_id 或 split_paper_id。PDF 支持 page、annotation、query、offset。用 `--help --json` 查询参数。
- 科研脉络的 from 与 until 为带时区的时间戳，含端点，均可省略。按 week 或 month 分组，可附加 `--milestones true` 及 `--focus-idea-id I`。用 JSON 获取分组与节点，或用 --format markdown 导出叙述。
