## 职责

- `library/service-proxy/`：平台无关的 Rust 服务客户端。Network 处理认证和传输：每个请求占用一条 iroh QUIC 双向流，在流上完成一次 HTTP/1.1 交换，绑定凭据注入 ~Authorization~ 头，业务自定义头与 JSON 或原始字节请求体透传。ServiceProxy 缓存类型化元数据、配置与状态，并分别发布状态更新和刷新事件。调试 HTTP 服务监听回环地址，提供当前电脑刷新入口，按路径和方法分发已注册的测试处理函数；~/service/~ 前缀路径将任意方法、请求头与原始请求体透传给电脑，响应原样返回。邮件与 Slack 各自声明业务类型及业务逻辑，界面组件由应用维护。
- `library/org-parser/`：平台无关的 Org 与 Markdown 片段解析。使用 orgize 和 pulldown-cmark 输出供展示层消费的 HTML 片段。

- `library/xbloom/recipes/`：账号配方导出和公开分享读取，通过 `HttpTransport` 对接客户端的 HTTP 实现。
- `library/xbloom/device/`：xBloom Studio 的 BLE 会话、配方编码与冲煮指令，通过 `BleTransport` 对接客户端的蓝牙实现。

各 crate 均可作为 Cargo 路径依赖独立使用。平台相关的 HTTP 与蓝牙实现由调用方维护。命令行入口位于 `apps/xbloom/`，从仓库根目录执行 `make xbloom-test` 验证库与命令行的工作流。
