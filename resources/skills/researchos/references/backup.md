# 本地 S3 备份与恢复

`researchos backup status --json` 读取运行状态、进度、计划周期、上次备份时间和失败标记。只读模式仅提供此命令。其他操作要求读写授权。云端访问、启用计划、恢复及停用由桌面确认，返回 pending 时用 `researchos confirmation get --confirmation-id ID --json` 查询。只有 executed 表示成功。确认动作只能在桌面完成。

已有计划时可直接使用工作区对应的系统钥匙串凭据。示例中的 K1 等为不同的幂等键。

```text
researchos backup save --key K1 --json
researchos backup list --key K2 --json
researchos backup restore --id RESTORE_POINT_UUID --target "F:/empty-directory" --key K3 --json
researchos backup schedule --days 7 --key K4 --json
researchos backup cancel --key K5 --json
researchos backup disable --key K6 --json
```

手动备份、列出恢复点、恢复、设定计划均可改用 `--input -` 从标准输入传入完整 JSON。请由本地凭据管理工具注入以下占位字段。不要把密钥放在命令参数、助手对话、日志或仓库文件中。AWS 身份使用本机 AWS CLI v2 的 profile。

```json
{
  "remote": {
    "bucket": "example-bucket",
    "prefix": "researchos",
    "region": "us-east-1",
    "profile": "research",
    "endpoint": ""
  },
  "recovery": "<64位十六进制恢复密钥>"
}
```

- 新建计划使用 `researchos backup schedule --days 7 --input - --key K --json`。days 为 1 或 7。批准后先备份，成功后才保存计划和本机钥匙串凭据。定时调度依赖桌面应用运行。
- 在桌面核对目标 bucket、prefix、endpoint、profile、周期或恢复路径。提交时提供的密钥只在当前进程中等待确认，切换工作区或重启后请重新申请并使用新键。保留用户自己的恢复密钥副本。
- list 的确认结果中 items 是可验证的恢复点。restore 接受已存在的、与当前工作区无包含关系的独立空目录，成功后返回验证过的新工作区路径，不自动切换。
- cancel 只请求取消正在执行的操作。未批准的请求用 `confirmation cancel --confirmation-id ID` 取消。disable 停用本机计划及凭据，不删除云端备份。
