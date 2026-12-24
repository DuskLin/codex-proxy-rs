## 新增功能

- 支持导入 Command Code 订阅账号，按模型能力调用 Chat Completions、Responses 和 Messages
- 识别 Codex、Claude Code、DeepSeek Harness、Pi、ZCode、Kimi Code 和 Grok Build 的会话标识。独立请求默认关闭，启用后仅在管理端请求记录中标注
- 账号页展示 5 小时、7 天和总额度，流式请求记录展示首字延迟、生成速率和预估费用
- 个人版可通过管理端检查、安装和回滚同一大版本内的个人更新包

## 升级须知

- 从上游版本切换前，请备份数据库和配置，首次使用 Compose 替换网关镜像
- 管理端更新后请同步 Compose 的镜像版本，避免重建容器时退回旧版
