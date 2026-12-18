# 实验

用 `researchos experiment list --project P --json` 找实验，再用 `run list --project P --experiment-id E --json` 查运行记录。对比指标前查看 `experiment compare-table --help`，区分不同快照。创建运行记录时用 `run create --input FILE` 传递含 params 的对象。创建记录不代表已启动外部训练。

## 快照统计、来源与序列

```text
researchos experiment statistics --project P --experiment-ids '["E"]' --versions '{"R1":"S1","R2":"S2"}' --json
researchos experiment statistics-export --project P --experiment-ids '["E"]' --versions '{"R1":"S1"}' --format raw_csv --out raw.csv
researchos experiment statistics-export --project P --experiment-ids '["E"]' --versions '{}' --format json --out manifest.json
researchos experiment statistics-export --project P --experiment-ids '["E"]' --versions '{}' --format svg --mode errorBars --out chart.svg
researchos experiment statistics-export --project P --experiment-ids '["E"]' --versions '{}' --format pdf --mode errorBars --out chart.pdf
researchos experiment series --project P --run-id R --file metrics.csv --json
researchos experiment series-export --project P --run-id R --file metrics.csv --x step --y loss --sha256 H --format csv --out curve.csv
researchos experiment series-export --project P --run-id R --file metrics.csv --x step --y loss --sha256 H --format pdf --out curve.pdf
researchos job get --job-id J --json
researchos job cancel --job-id J
```

versions 必传，空对象以生产统计服务选择的最新快照为准。选择和冻结运行使用 selected、run_versions；按条件指标完整键使用 measure，metric_indices 指定有歧义的具体指标位置。reviewed 与 repeat_note 明确记录未知条件的人工复查及无随机种子的重复试验依据。统计结果保存 n、mean、样本标准差、最大最小值、排除项、指标来源与实验/运行/快照版本。

statistics-export 支持 csv（组汇总）、raw_csv（观测）、json（来源清单）、svg 或 pdf（errorBars、scatter、heat，后两种需 x 参数，heat 还需 y）。baseline_id 指定基准组 ID。空数据可能无法生成图形。

series 输入路径必须为已登记运行目录扫描清单中的可读 CSV/TSV 相对路径，读取时重新核对真实路径、大小和 SHA256，不能读取外部任意路径。仅提供文件名可探测列名并得到哈希；提供 x 和 y 后返回数值和段编号。series-export 需要此前读取获得的 sha256，支持 csv、json、svg、pdf，使用 --out 自动等待保存，或不带 --out 后通过 job get 获取结果。读写模式下可用 job cancel 尽力取消。PDF 使用桌面打印端口生成同一图形，含 base64 编码；CLI --out 保存二进制 PDF，--json 可读取编码内容和来源清单。
