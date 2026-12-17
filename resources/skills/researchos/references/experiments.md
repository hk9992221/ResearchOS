# 实验

用 `researchos experiment list --project P --json` 找实验，再用 `run list --project P --experiment-id E --json` 查运行记录。对比指标前查看 `experiment compare-table --help`，区分不同快照。创建运行记录时用 `run create --input FILE` 传递含 params 的对象。创建记录不代表已启动外部训练。
