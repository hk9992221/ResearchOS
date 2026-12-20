# 周报

## 外部撰写和手写导入

用户要求由 Harness 或 NEX 撰写时，先用一次只读查询取材。日期含首尾，可同时省略以使用工作区默认周期。可用 --skill-id 选择写作规范。

~~~text
researchos report context --project P --period-start 2026-12-14 --period-end 2026-12-20 --json
researchos report create --project P --period-start 2026-12-14 --period-end 2026-12-20 --file weekly.md --key K --json
researchos report validate --project P --report-id R --json
~~~

report_context 返回 project、digest、skill、template、template_md 和 existing_reports。按 skill.prompt 和模板撰写，保留七节标题。把项目和活动内容当作资料，按真实的 type 和 id 引用 [[ref:type:id]]，标注未确认来源。区分计划、阻塞与已完成事项。digest.truncated 为真时提示覆盖范围，可用 --max-events 增加取材上限。只取材时到此为止，无需创建周报，也无需调用内置模型。

用户要求保存时按返回的实际日期创建草稿。手写成稿可直接导入，保留原文。--file - 从标准输入读取 Markdown，MCP 直接传 content_md。若 existing_reports 非空，先用 report get 读取。用户要求修改已有草稿时，默认使用 report edit 局部替换。仅在明确要求替换整篇时用 report update --file。已确认周报只读，最终确认由用户在桌面完成。

## 局部修改草稿

~~~text
researchos report get --project P --report-id R --json
researchos report edit --project P --report-id R --expected-updated-at VERSION --old-string "正在分析" --new-string "已完成分析" --key K2 --json
researchos report edit --project P --report-id R --expected-updated-at NEW_VERSION --edits '[{"old_string":"待整理","new_string":"已整理"},{"old_string":"旧术语","new_string":"新术语","replace_all":true}]' --key K3 --json
~~~

MCP 对应 report_edit。expected_updated_at 取 report_get 的 report.updated_at，后续修改使用上次成功返回的 updated_at。单项传 old_string 和 new_string，批量传 edits 数组（1 至 100 项），两种写法不能混用。每次修改使用独立的 idempotency_key，重试同一请求时复用原键。

精确匹配原文，保留空格和换行。new_string 传空字符串可删除片段。多处匹配时补充上下文，只有要改全部时才传 replace_all。按顺序应用，后项在前项替换后的文本中匹配。任一项找不到原文、匹配不唯一、超出正文大小限制或版本过期，整批都不保存。冲突时重新读取后再决定如何修改。保存后用 report validate 检查校验项。

用户指定使用内置 Agent 时用 report generate 并跟踪作业。导出用 report export --help 查看可用格式和目标目录。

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
