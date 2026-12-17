# 项目、任务与想法

用 `researchos project list --json` 找活动项目，归档项目加 `--status archived`。用 `project overview --project P` 了解项目，用 `search --scope project --project P --query 关键词` 做项目内搜索。

看板先查 `column list --project P` 和 `task list --project P`，用返回的 ID 操作。想法与证据分别使用 `idea` 和 `evidence` 分组。只读模式会隐藏写入命令。
