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

## 矩阵、文献对比和订阅

- `researchos literature matrix-get --project P --ids A B --json` 获得布局 base、列、论文和单元格 revision。也支持项目文献筛选，不能与 IDs 混用。`literature overview-comparison --project P --ids A B --offset 0 --limit 20 --json` 返回多论文比较及缺失 IDs。
- `researchos literature matrix-suggest --project P --ids A B --language zh --json` 对应只读 MCP 工具 `literature_matrix_suggest`。使用前先征得用户同意，仅指定 1–50 篇项目内文献。配置的 AI 会收到标题、摘要（缺失时取 PDF 开头片段）和已有列名。语言可选 zh（默认）或 en。结果包含当前 base、原有 columns 和候选 suggestions（name、instruction），不写入项目。先展示候选并按用户意见修改。确认追加后，使用返回的 base，将保留原 id 的 columns 与选中的 suggestions 合并，调用 matrix-configure。遇到版本冲突先重新核对。填表另用 matrix-extract。
- `researchos literature matrix-configure --input columns.json --key K` 提交 project_id、当前 base 和有序 columns（每列 name、instruction，已有列必须带 id）。移除列会删除同列结果。
- `researchos literature matrix-save --input cell.json --key K` 提交 project_id、paper_id、column_id、base（新单元格 null，旧单元格为 revision）和 entry。entry 包含 value、missing、confirmed、source、page、quote、locator，可选 annotationId；清空时 entry=null。先核实待确认结果。
- `researchos literature matrix-extract --project P --paper-id A --column-ids '["C"]' --base HASH --include-notes false --key K` 会调用配置的 AI 并发送选定来源；只有用户授权后使用，确认是否包含个人笔记。提取结果需要核对后再确认。
- `researchos literature matrix-freeze --project P --paper-id A --column-id C --json` 返回已确认且非空的写作素材 source，保留其 version。
- `researchos literature subscription-list --project P --json` 和 `literature subscription-results --project P --json` 查询订阅与去重后的结果。`literature subscription-create --project P --kind keyword --value "beam dynamics" --key K` 添加订阅（kind 还支持 author、journal）。`literature subscription-refresh --project P --subscription-id S --key K` 刷新，`literature subscription-delete --project P --subscription-id S --key K` 取消且保留已获取历史。`literature subscription-state --project P --result-id R --read true --disposition later --key K` 更新结果，`literature subscription-seen --project P --batch 2 --key K` 确认批次已查看。

## PDF 查找与高亮

- `researchos paper pdf-find --project P --paper-id A --query "beam dynamics" --start-page 1 --max-pages 25 --json` 按阅读顺序查找管理副本。用 next_page 续查，并传 `--expected-file-hash HASH` 锁定版本。返回每页状态、精确字符区间（Unicode、左闭右开）、quote 和上下文。空文本或失败页不可当作全文没有命中。
- `researchos paper annotation-list --project P --paper-id A --json` 读取高亮、来源与更新时间。`paper annotation-create --input annotation.json --key K` 参数为 project_id、paper_id、page_no、char_start、char_end、quote、expected_file_hash，全部从已核对的查找结果取得，可附带 color、note_id、evidence_id。
- `researchos paper annotation-update --project P --paper-id A --annotation-id M --expected-updated-at TIME --color "#ffff00" --key K` 修改属性，精确高亮 quote 不可另行改写。`paper annotation-delete --project P --paper-id A --annotation-id M --expected-updated-at TIME --key K` 删除指定高亮。
- 每次 PDF 查找最多 100 页，副本上限 256 MiB；扫描件没有文字层时不会生成猜测结果。CLI 返回授权项目范围内的页码和高亮 ID，可在桌面阅读器定位。
