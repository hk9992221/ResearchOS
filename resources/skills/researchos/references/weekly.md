# 周报

用 `researchos report list --project P --json` 检查已有周期，按需读取 `report get --help`。新建周期需要 period_start 和 period_end。用户要求生成正文时查看 `report generate --help` 并跟踪作业。导出报告用 `report export --help` 查看支持的格式与目标目录。确认操作需用户在桌面处理。

## 看板、活动汇总与顺延

~~~text
researchos task create --project P --title "整理结果" --week-plan 2026-W51 --key K
researchos task update --project P --task-id T --blocked true --blocked-info '{"reason":"数据不可用","next_step":"申请访问","review_date":"2026-12-18"}' --key K2
researchos task get --project P --task-id T --json
researchos report digest --project P --period-start 2026-12-14 --period-end 2026-12-20 --json
researchos report validate --project P --report-id R --json
researchos report confirm --input confirm.json --key K3
researchos report summary --project-ids '["P1","P2"]' --period-start 2026-10-01 --period-end 2026-12-31 --kind quarter --json
~~~

task update 也支持 week_plan，null 清除计划。解除受阻后原因随领域服务清除。摘要中的 planned 提供 carry_over 候选及 updatedAt。确认顺延时使用当前周报的 updated_at、content_hash 和候选任务版本构造 confirm.json。

~~~json
{
  "project_id": "P", "report_id": "R",
  "ack_fingerprints": [],
  "plan": {
    "expectedUpdatedAt": "周报版本",
    "expectedHash": "正文哈希",
    "targetWeek": "2026-W52",
    "carryOver": [{"taskId":"T","expectedUpdatedAt":"任务版本"}],
    "newTasks": [{"clientId":"unique-client-id","title":"下周新任务"}]
  }
}
~~~

确认请求需要用户在桌面批准，批准前任务计划保持原值。仅选中的 carry_over 顺延，计划与周报的提交由核心服务原子完成。若版本冲突重新读取报告及 digest。report summary 支持 month、quarter、meeting，按指定日期范围取有重叠的已确认周报，返回 JSON、Markdown 与 HTML；无周报的项目仍保留在结果中。
