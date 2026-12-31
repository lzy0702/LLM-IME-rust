# LLM IME 0.8.0 发布说明

## 前端里程碑

- M0：x64 TSF DLL、COM/类厂、命名管道与 Direct2D 骨架。
- M1：独立 zh-CN 注册、可逆安装、备份/回滚、版本资源与图标。
- M2：键盘状态机、inline preedit composition、异步后端候选。
- M3：Direct2D/DirectWrite 候选窗、caret 定位、DPI、多屏、鼠标与分页。
- M4：LIM1/MessagePack、packed 候选、JSON 回退、持久连接、取消重连与队列指标。
- M5：partial 连续选词、全部翻页键、鼠标翻页、full/half/auto 标点。
- M6：Windows 配置入口、语言栏、跨进程设置同步、后端启动发现。
- M7：UILess/UIA、InputPane、会话隔离、ACL 工具、脱敏日志、可选 crash dump、签名/多架构准备。
- M8：版本化分发包、升级/回滚矩阵、稳定性与发布文档。

## 协议与兼容

- 行 JSON：`json/1`，用于旧后端和回退。
- 二进制：`LIM1/1`，4 字节 magic + 4 字节大端长度 + MessagePack。
- 最低建议后端：`63782ce`（包含 `ipc_frames.ts` / `msgpack.ts`）。旧后端可走 JSON，但不会提供 packed 候选。
- 默认隔离：`\\.\pipe\llm_ime_s<SessionId>` 和 `llm-ime/sessions/<SessionId>`；显式 `LLM_IME_DATA_DIR` / `LLM_IME_PIPE` 优先，裸管道名会在前后端统一补全 `\\.\pipe\` 前缀。

## 当前验证边界

x64 Release 构建和隔离 CTest 已通过。UWP、低完整性 ACL、Narrator、触控、真实模型长跑、正式 CA 签名、x86/ARM64 实机及真实应用输入仍需按文档验证。分发包不包含私钥或生产签名。
