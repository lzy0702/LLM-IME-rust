# LLM IME 稳定性与诊断

## 1. 已隔离的测试

- `protocol_stress_tests`：30 代次取消/重连、LIM1 与 JSON 回退、partial/final commit。
- `stability_tests`：1000 次顺序二进制候选往返，每 100 次断线一次，再执行 25 次 worker 启动/停止。
- 资源检查：比较测试前后进程句柄数和私有内存增量；当前阈值分别为 `+4` 个句柄和 `+32 MiB`，只用于发现明显泄漏，不代表形式化内存证明。
- 其余覆盖：composition mock、隐藏渲染、DPI、多屏、UIA/UILess、目录监听、设置 POST、ACL、MiniDump 和升级/回滚矩阵。

这些测试使用独立命名管道、临时目录和 loopback HTTP，不访问真实模型或用户输入法。

## 2. 真实模型长跑设计

在测试账户或 VM 中运行至少 2 小时，建议分别覆盖：

- 连续拼音、partial 链、翻页和鼠标选择；
- 1–10 Hz 输入、长拼音、超大候选集、应用间快速切换；
- 后端停止/重启、模型冷启动、高延迟和系统睡眠/唤醒；
- 单屏/多屏/混合 DPI、最大化/全屏、触控和 Narrator；
- 同用户多应用、不同 Windows 用户和多个登录会话。

记录 queue/round-trip、候选陈旧率、错误率、重连次数、进程句柄/GDI 对象/私有内存、宿主崩溃和 dump。每 15 分钟采样一次，稳定状态下不应持续增长。真实模型延迟不能用 mock 时间替代，需分别记录引擎耗时和 TSF/UI 耗时。

## 3. 滚动日志与 crash dump 分析

当前会话 `diagnostics/frontend.log` 记录实际管道路径、连接成功/失败及 Win32 错误码、后端启动 HRESULT、候选数量和 offline 元数据。候选 UI 另记录 show 判定、自绘/UILess 分支、caret/fallback 矩形及 Create/ShowAt HRESULT，配置入口记录发现和 Show HRESULT。达到 256 KiB 时滚动为 `frontend.log.1`，只保留一个旧文件。日志使用 UTF-8，不记录 raw keys、候选词、commit 文本、后端 sessionId 或后端错误原文；写入失败会被忽略，不影响输入。

仅在诊断时设置 `LLM_IME_CRASH_DUMP=1`。Dump 位于当前会话 `diagnostics` 目录，采用 `MiniDumpNormal`，仍可能含宿主敏感内存，不要外发。

建议流程：

1. 保存应用、DLL 版本、Windows 版本、输入场景和 queue/round-trip 日志。
2. 用 WinDbg 打开 dump，先执行 `!analyze -v`、`.ecxr`、`kc`，确认异常模块和调用栈。
3. 对照同版本 PDB（本地构建产物，不进入分发包）排查 TSF key/composition、UIA、worker 或候选窗生命周期。
4. 区分自研前端异常与宿主/后端异常；不要仅凭模块名归因。
5. 修复后执行同一 CTest 与真实复现场景，随后删除 dump 和敏感日志。

## 4. 升级与发布验证

- 每次升级先备份当前版本和用户数据，保留 `manifest.json`、checksums 和签名状态。
- 执行全新安装、重复安装、旧版升级、回滚、卸载和重复卸载。
- 验证 JSON 回退、LIM1、会话隔离、后端重启、用户设置/词库保留。
- 正式分发前由用户完成 CA 签名、签名验证和 Windows SmartScreen/企业策略检查。
