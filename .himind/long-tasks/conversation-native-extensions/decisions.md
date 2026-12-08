# 实施决策

- 以最新已提交 main 作为唯一初始基线，现有并行工作树用于只读核对来源。
- 复用仓库已核对的 T3 Code MIT 提交 d51d8c4766f6c8760d5db9428596b98c4f81eab1。CodexAdapterV2 的原生轮次寻址和 ClaudeAdapterV2 的权限/恢复路径已经落实在现有 session_service/runtime 适配器。沿用本地请求账本与桌面授权，补齐技能引用，不移植上游执行状态机。参考 docs/reviews/t3-provider-adapter-reference-20261121.md。
- Codex 的工作区原生投影只有路径、锁、声明和实际文件一致时才与 HiMind 包归并。原生引用以独立字段携带已确认的包版本，原有仅有 id、name、revision 的引用继续解码。可移植指导在支持它的执行器间沿用同一身份。
- 日报验收包在隔离构建根复用 work-log 的 WL-REPORT 和产物契约。完整包前置与收集回调失败保留原件。
