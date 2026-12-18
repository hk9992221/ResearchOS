# 笔记与数据表

用 `researchos note list --project P --q 关键词 --json` 定位笔记，用 `note get --project P --note-id N --include-body` 读正文。保存时通过 `note save-body --input FILE` 传入 project_id、note_id、body_md 和从刚读到的版本取得的 expected_hash。遇到冲突要重新读取并核对差异。

论文笔记请查看 `paper note-get --help` 或 `paper note-save-body --help`。数据表与行记录分别用 `database --help`、`record --help`。

## 课堂笔记

课堂笔记仍使用自由笔记，新增 lecture 对象。以下 JSON 参数示例通过 --input 传入也可。正文省略时自动生成课程提纲。

~~~text
researchos note create --project P --kind scratchpad --title "线性系统" --lecture '{"course":"Dynamics","session":"1","date":"2026-12-18","topic":"Linear systems","reviewed":false}' --key K
researchos note list --project P --lecture '{"course":"Dynamics","reviewed":false}' --json
researchos note update-meta --project P --note-id N --lecture '{"course":"Dynamics","session":"1","date":"2026-12-18","topic":"Linear systems","reviewed":true}' --expected-updated-at VERSION --key K2
researchos note course-database-create --project P --name "课程" --key K3 --json
researchos note course-record-upsert --project P --note-id N --database-id D --mapping '{"course":"F1","session":"F2","date":"F3","reviewed":"F4"}' --key K4
researchos note linked-record --project P --note-id N --json
researchos note promote --project P --note-id N --database-id D --key K5
~~~

课程表新建返回四种字段的 mapping，直接供 course-record-upsert 使用。已有课程表须提供四个不同、类型相符的字段 ID。课堂信息同步读取持久化笔记并使用同一关联记录，讲义通过 lecture.handoutPaperId 指向当前项目论文。可先读取 note get 取得 body_hash，再生成文本块链接或将问题转成 Idea/任务。

~~~text
researchos note block-anchor --project P --note-id N --text "待研究的问题" --expected-hash HASH --json
researchos note question-convert --project P --note-id N --text "待研究的问题" --expected-hash HASH --kind idea --key K6
~~~

text 必须存在于当前 Markdown 正文。可额外提供 offset（桌面编辑器的文本位置）；结果 href 指向笔记文本块，正文哈希用于拒绝过期请求。转换为 task 时替换 kind，Idea 同时关联来源笔记。分屏及实时编辑视图需桌面显示。

## 想法与证据

~~~text
researchos idea update --project P --idea-id I --verification-plan '{"support":"支持条件","oppose":"反对条件","boundary":"适用边界"}' --key K
researchos evidence create --project P --idea-id I --direction support --content "原始观察" --source-type note --source-id N --locator '{"heading":"Questions"}' --condition "实验条件" --key K2
researchos evidence get --project P --evidence-id E --json
researchos idea change-status --project P --idea-id I --status Supported --decision '{"evidence_ids":["E"],"include_verification_plan":true,"alternatives":"替代方案","review_condition":"复查条件"}' --key K3
researchos idea history --project P --idea-id I --kinds '["status"]' --limit 20 --json
~~~

运行结果证据可在 evidence create 传 result 对象，包含 snapshotId、metricKey、metricIndex、sourceVersion、value、unit。比较对象 comparison 使用 runId 和 basis。所有来源按核心服务校验。pending=true 保存待判断材料，后续须用 evidence confirm 加 direction 提交确认请求，等待用户在桌面批准。读取的 provenance 与 decision 保留来源版本信息和历史依据。历史分页读取 next_cursor 后传 cursor。
