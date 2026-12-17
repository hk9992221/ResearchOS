# 文献与引用

- `researchos paper import-bibliography --project P --format bibtex --file refs.bib` 导入书目，也支持 ris 和 endnote（XML）。只导入用户指定的文件。
- `researchos paper organize --project P --ids A B --reading-status read --add-tags '[{"name":"CV","color":"#058980"}]'` 批量整理。阅读状态可选 unread、reading、read、studied。
- `researchos paper list --project P --author Sun --year 2024 --tag CV --reading-status read` 的筛选也可用于 paper bibtex 和 paper smart-create（另加 --name）。
- `researchos paper organization --project P` 列出智能文件夹及标签。用 `--view duplicates` 获取候选组，核对版本后用 `paper versions --project P --action merge --primary-id A --ids B C`，撤销用 `--action unmerge --primary-id A`。

- `researchos folder tree --project P --json` 获取层级和去重数量。父目录包含子目录。
- `researchos paper search "Transformer" --project P --fields paper_id,title --json` 查文献。未归类用 `paper list --project P --unfiled`。
- `researchos folder create --project P --parent-id F --name "方法"` 新建子目录。批量归类用 `folder file --project P --folder F --ids A B --action add`。move 清掉其他归类，remove 取消子树中的归类。
- `researchos folder import --project P --folder F` 等待用户在桌面选目录，按 job_id 跟踪。导入 Zotero 分类用 `paper import --project P --collection-keys '["KEY"]' --include-subcollections`。
- `researchos paper bibtex --project P --ids A B --out refs.bib` 只导出指定文献。CLI 无法读取界面勾选，缺少 ID 时先核对条目。按目录导出把 `--ids A B` 换成 `--folder F`。仅在要导出整个项目时用 `--all`。报告条数和 incomplete。
