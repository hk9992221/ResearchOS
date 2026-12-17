# 笔记与数据表

用 `researchos note list --project P --q 关键词 --json` 定位笔记，用 `note get --project P --note-id N --include-body` 读正文。保存时通过 `note save-body --input FILE` 传入 project_id、note_id、body_md 和从刚读到的版本取得的 expected_hash。遇到冲突要重新读取并核对差异。

论文笔记请查看 `paper note-get --help` 或 `paper note-save-body --help`。数据表与行记录分别用 `database --help`、`record --help`。
